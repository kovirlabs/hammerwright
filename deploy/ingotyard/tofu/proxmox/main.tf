# SPDX-License-Identifier: MIT OR Apache-2.0
# One Ubuntu 26.04 LTS VM on Proxmox VE, ready for the Ingotyard role
# (deploy/ingotyard/site.yml): a login user with the operator's SSH keys
# and passwordless sudo, and qemu-guest-agent, set up by cloud-init on the
# first boot. Nothing Hammerwright is installed here; Ansible does that
# from the operator's machine (README.md, "Why Ansible from your machine").
#
#   1. Proxmox downloads the pinned cloud image (checked by SHA-256), or
#      image_file_id names one already on the node.
#   2. The VM is made, stopped, with the image as its disk.
#   3. proxmox_cloudinit_bootstrap uploads a NoCloud seed ISO, starts the
#      VM, waits through the guest agent until cloud-init has finished, then
#      ejects and deletes the ISO.
#
# Everything goes through the Proxmox API; no SSH to the nodes.

locals {
  static        = var.ipv4_address != "dhcp"
  image_file_id = var.image_file_id != null ? var.image_file_id : proxmox_download_file.ubuntu[0].id

  user_data = join("\n", ["#cloud-config", yamlencode({
    hostname         = var.vm_name
    fqdn             = var.vm_name
    manage_etc_hosts = true
    users = [{
      name                = var.login_user
      groups              = ["sudo"]
      shell               = "/bin/bash"
      lock_passwd         = true
      sudo                = "ALL=(ALL) NOPASSWD:ALL"
      ssh_authorized_keys = [for k in var.ssh_public_keys : trimspace(k)]
    }]
    disable_root    = true
    ssh_pwauth      = false
    package_update  = true
    package_upgrade = false
    packages        = ["qemu-guest-agent"]
    runcmd          = [["systemctl", "enable", "--now", "qemu-guest-agent"]]
  })])

  # Netplan (network config version 2) for the VM's one interface, a
  # virtio NIC, keeping the name the guest gives it.
  nic_match = { match = { driver = "virtio_net" } }
  network_config = local.static ? yamlencode({
    version = 2
    ethernets = {
      nic = merge(local.nic_match, {
        dhcp4     = false
        addresses = [var.ipv4_address]
        routes    = [{ to = "default", via = var.ipv4_gateway }]
        nameservers = {
          addresses = var.dns_servers
          search    = var.dns_search
        }
      })
    }
    }) : yamlencode({
    version = 2
    ethernets = {
      nic = merge(local.nic_match, { dhcp4 = true })
    }
  })
}

# Skipped when image_file_id names an image already on the node (uploaded
# by hand): the token then needs no Sys.Modify on the node.
resource "proxmox_download_file" "ubuntu" {
  count = var.image_file_id == null ? 1 : 0

  node_name    = var.node_name
  datastore_id = var.image_datastore_id
  content_type = "import"
  url          = var.image_url
  # Ubuntu's .img is a qcow2 image; Proxmox's import content wants the name.
  file_name          = "${trimsuffix(basename(var.image_url), ".img")}-${substr(var.image_sha256, 0, 12)}.qcow2"
  checksum           = var.image_sha256
  checksum_algorithm = "sha256"
  # The URL names one dated build: never re-download it because a HEAD
  # request reports another size.
  overwrite      = false
  upload_timeout = 1800
}

resource "proxmox_virtual_environment_vm" "host" {
  node_name   = var.node_name
  vm_id       = var.vm_id
  name        = var.vm_name
  pool_id     = var.pool_id
  tags        = var.tags
  description = "Hammerwright test host (deploy/ingotyard/tofu/proxmox). Set up by the Ingotyard role."

  machine = "q35"
  operating_system {
    type = "l26"
  }

  # proxmox_cloudinit_bootstrap starts it once the seed ISO is attached.
  started         = false
  on_boot         = true
  stop_on_destroy = true

  cpu {
    cores = var.cores
    type  = var.cpu_type
  }

  memory {
    dedicated = var.memory_mib
  }

  scsi_hardware = "virtio-scsi-single"
  disk {
    datastore_id = var.disk_datastore_id
    import_from  = local.image_file_id
    interface    = "scsi0"
    size         = var.disk_gib
    iothread     = true
    discard      = "on"
  }

  # The empty drive the seed ISO is attached to (q35 has ide0 and ide2).
  cdrom {
    interface = "ide0"
    file_id   = "none"
  }

  network_device {
    bridge  = var.bridge
    vlan_id = var.vlan_id
    model   = "virtio"
  }

  # A serial console: cloud-init's progress shows in Proxmox's xterm.js.
  serial_device {}

  agent {
    enabled = true
    trim    = true
  }

  lifecycle {
    # The bootstrap starts the VM; don't stop it again on the next apply.
    ignore_changes = [started]

    precondition {
      condition     = !local.static || var.ipv4_gateway != null
      error_message = "A static ipv4_address needs ipv4_gateway."
    }
    precondition {
      condition     = !local.static || length(var.dns_servers) > 0
      error_message = "A static ipv4_address needs dns_servers."
    }
  }
}

resource "proxmox_cloudinit_bootstrap" "host" {
  vm_id          = proxmox_virtual_environment_vm.host.vm_id
  datastore_id   = var.seed_datastore_id
  interface      = "ide0"
  user_data      = local.user_data
  network_config = local.network_config
  meta_data = yamlencode({
    "instance-id"    = "${var.vm_name}-${proxmox_virtual_environment_vm.host.vm_id}"
    "local-hostname" = var.vm_name
  })
  timeout = var.bootstrap_timeout

  lifecycle {
    # A new VM gets a new bootstrap. cloud-init reads the seed only on the
    # first boot, so changing the user data later means replacing the VM:
    #   tofu apply -replace=proxmox_virtual_environment_vm.host
    replace_triggered_by = [proxmox_virtual_environment_vm.host.id]
  }
}
