# SPDX-License-Identifier: MIT OR Apache-2.0
# The configuration against a mocked provider: no Proxmox, no network, no
# credentials (scripts/check-ingotyard-tofu.sh). `apply` here only computes
# what would be sent; the mock makes up the provider's values.

mock_provider "proxmox" {
  mock_resource "proxmox_virtual_environment_vm" {
    defaults = {
      vm_id = 9100
      id    = "9100"
    }
  }
  mock_resource "proxmox_download_file" {
    defaults = {
      id = "local:import/ubuntu-26.04-server-cloudimg-amd64-28e6cfe70a19.qcow2"
    }
  }
}

variables {
  node_name       = "pve1"
  ssh_public_keys = ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleExampleExampleExampleExampleExample you@example.org"]
}

run "dhcp" {
  command = apply

  override_resource {
    target = proxmox_cloudinit_bootstrap.host
    values = {
      ipv4_addresses = {
        lo   = ["127.0.0.1"]
        eth0 = ["192.0.2.77"]
      }
    }
  }

  # The pinned image, checked by Proxmox, as an importable qcow2.
  assert {
    condition     = proxmox_download_file.ubuntu[0].url == "https://cloud-images.ubuntu.com/releases/26.04/release-20261129/ubuntu-26.04-server-cloudimg-amd64.img"
    error_message = "the image URL is not the pinned 26.04 build"
  }
  assert {
    condition     = proxmox_download_file.ubuntu[0].checksum == "28e6cfe70a195c262710462f8047639f7948b48adcb4a3f1417fe1a53850ab6d" && proxmox_download_file.ubuntu[0].checksum_algorithm == "sha256"
    error_message = "the image is not checked by its SHA-256"
  }
  assert {
    condition     = proxmox_download_file.ubuntu[0].content_type == "import" && endswith(proxmox_download_file.ubuntu[0].file_name, ".qcow2")
    error_message = "the image must be stored as import content with a .qcow2 name"
  }

  # The VM: its disk from the image, stopped until the bootstrap, the agent on.
  assert {
    condition     = proxmox_virtual_environment_vm.host.disk[0].import_from == proxmox_download_file.ubuntu[0].id
    error_message = "the disk is not imported from the downloaded image"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.disk[0].size == 20 && proxmox_virtual_environment_vm.host.disk[0].datastore_id == "local-lvm"
    error_message = "disk size or datastore is not the default"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.cpu[0].cores == 2 && proxmox_virtual_environment_vm.host.memory[0].dedicated == 4096
    error_message = "cores or memory is not the default"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.started == false && proxmox_virtual_environment_vm.host.agent[0].enabled == true
    error_message = "the VM must be created stopped with the guest agent enabled"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.network_device[0].bridge == "vmbr0" && proxmox_virtual_environment_vm.host.network_device[0].vlan_id == null
    error_message = "the network device is not on vmbr0 untagged"
  }
  assert {
    condition     = length(proxmox_virtual_environment_vm.host.initialization) == 0
    error_message = "the VM must have no Proxmox cloud-init drive (the bootstrap brings the seed)"
  }

  # cloud-init: the login user with the key, no passwords, the guest agent.
  assert {
    condition     = proxmox_cloudinit_bootstrap.host.vm_id == 9100
    error_message = "the bootstrap is not for the VM"
  }
  assert {
    condition = (
      startswith(local.user_data, "#cloud-config\n")
      && yamldecode(local.user_data).users[0].name == "deploy"
      && yamldecode(local.user_data).users[0].lock_passwd == true
      && yamldecode(local.user_data).users[0].ssh_authorized_keys == var.ssh_public_keys
      && yamldecode(local.user_data).ssh_pwauth == false
      && yamldecode(local.user_data).disable_root == true
      && contains(yamldecode(local.user_data).packages, "qemu-guest-agent")
    )
    error_message = "the user data does not set up the login user, key-only SSH and the guest agent"
  }
  assert {
    condition     = yamldecode(local.network_config).ethernets.nic.dhcp4 == true
    error_message = "DHCP is not configured"
  }

  # Outputs: the address the agent reported, and an inventory for site.yml.
  assert {
    condition     = output.address == "192.0.2.77"
    error_message = "the address is not the agent's non-loopback IPv4 address"
  }
  assert {
    condition = (
      yamldecode(output.ansible_inventory).hammerwright.hosts["hammerwright-test"].ansible_host == "192.0.2.77"
      && yamldecode(output.ansible_inventory).hammerwright.hosts["hammerwright-test"].ansible_user == "deploy"
    )
    error_message = "the inventory does not name the host in the hammerwright group"
  }
}

run "static_address_on_a_vlan" {
  command = apply

  variables {
    vm_name      = "hw-test"
    vlan_id      = 20
    ipv4_address = "192.0.2.50/24"
    ipv4_gateway = "192.0.2.1"
    dns_servers  = ["192.0.2.1"]
    dns_search   = ["example.internal"]
    cores        = 4
    memory_mib   = 8192
    disk_gib     = 40
  }

  assert {
    condition     = proxmox_virtual_environment_vm.host.network_device[0].vlan_id == 20
    error_message = "the VLAN tag is not set"
  }
  assert {
    condition = (
      yamldecode(local.network_config).ethernets.nic.dhcp4 == false
      && yamldecode(local.network_config).ethernets.nic.addresses == ["192.0.2.50/24"]
      && yamldecode(local.network_config).ethernets.nic.routes[0].via == "192.0.2.1"
      && yamldecode(local.network_config).ethernets.nic.nameservers.addresses == ["192.0.2.1"]
    )
    error_message = "the static address is not configured"
  }
  assert {
    condition     = output.address == "192.0.2.50"
    error_message = "the address is not the static one"
  }
  assert {
    condition     = yamldecode(output.ansible_inventory).hammerwright.hosts["hw-test"].ansible_host == "192.0.2.50"
    error_message = "the inventory does not use the static address"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.cpu[0].cores == 4 && proxmox_virtual_environment_vm.host.memory[0].dedicated == 8192 && proxmox_virtual_environment_vm.host.disk[0].size == 40
    error_message = "the sizes are not passed through"
  }
}

run "image_already_on_the_node" {
  command = plan

  variables {
    image_file_id = "local:import/ubuntu-26.04-server-cloudimg-amd64.qcow2"
  }

  assert {
    condition     = length(proxmox_download_file.ubuntu) == 0
    error_message = "the image is downloaded although image_file_id is set"
  }
  assert {
    condition     = proxmox_virtual_environment_vm.host.disk[0].import_from == "local:import/ubuntu-26.04-server-cloudimg-amd64.qcow2"
    error_message = "the disk is not imported from image_file_id"
  }
}

run "static_address_needs_a_gateway" {
  command = plan

  variables {
    ipv4_address = "192.0.2.50/24"
    dns_servers  = ["192.0.2.1"]
  }

  expect_failures = [proxmox_virtual_environment_vm.host]
}

run "refuses_a_private_key" {
  command = plan

  variables {
    ssh_public_keys = ["-----BEGIN OPENSSH PRIVATE KEY-----"]
  }

  expect_failures = [var.ssh_public_keys]
}

run "refuses_a_bad_address" {
  command = plan

  variables {
    ipv4_address = "192.0.2.50"
  }

  expect_failures = [var.ipv4_address]
}
