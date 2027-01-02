# SPDX-License-Identifier: MIT OR Apache-2.0
# Where the VM goes, how big it is, and who may log in. Nothing secret:
# the API token is read from PROXMOX_VE_API_TOKEN, never from a variable.

variable "node_name" {
  description = "The Proxmox VE node that runs the VM."
  type        = string
}

variable "os" {
  description = "The system: debian-13, rocky-10 or ubuntu-26.04. Set it to ubuntu-26.04 for a VM made before this variable existed (README.md)."
  type        = string
  default     = "debian-13"

  validation {
    condition     = contains(["debian-13", "rocky-10", "ubuntu-26.04"], var.os)
    error_message = "os must be debian-13, rocky-10 or ubuntu-26.04."
  }
}

variable "vm_name" {
  description = "The VM's name in Proxmox and its hostname."
  type        = string
  default     = "hammerwright-test"

  validation {
    condition     = can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", var.vm_name))
    error_message = "vm_name must be a DNS label: a-z, 0-9 and -, 1 to 63 characters."
  }
}

variable "vm_id" {
  description = "The VM's ID. Null takes the next free one; set it to scope the API token to /vms/<id>."
  type        = number
  default     = null

  validation {
    condition     = var.vm_id == null || (var.vm_id >= 100 && var.vm_id <= 999999999)
    error_message = "vm_id must be between 100 and 999999999."
  }
}

variable "pool_id" {
  description = "A resource pool to put the VM in (null for none); the API token can then be scoped to /pool/<pool>."
  type        = string
  default     = null
}

variable "cores" {
  description = "CPU cores."
  type        = number
  default     = 2

  validation {
    condition     = var.cores >= 1 && floor(var.cores) == var.cores
    error_message = "cores must be a whole number, 1 or more."
  }
}

variable "cpu_type" {
  description = "The emulated CPU type. Null takes the system's: x86-64-v2-AES (Proxmox's default for new VMs), or x86-64-v3 for Rocky Linux 10, which needs it (a node from about 2013 or later). host is fastest but ties the VM to the node's CPU."
  type        = string
  default     = null

  validation {
    condition     = var.cpu_type == null || var.os != "rocky-10" || !can(regex("^(kvm|qemu|x86-64-v2)", var.cpu_type))
    error_message = "Rocky Linux 10 needs an x86-64-v3 CPU: leave cpu_type unset, or use x86-64-v3, x86-64-v4 or host."
  }
}

variable "memory_mib" {
  description = "Memory in MiB. PostgreSQL, Caddy and a site's first build want 2048 at least."
  type        = number
  default     = 4096

  validation {
    condition     = var.memory_mib >= 2048
    error_message = "memory_mib must be 2048 or more."
  }
}

variable "disk_gib" {
  description = "The system disk in GiB (the cloud image is grown to this size)."
  type        = number
  default     = 20

  validation {
    condition     = var.disk_gib >= 10
    error_message = "disk_gib must be 10 or more."
  }
}

variable "disk_datastore_id" {
  description = "The datastore for the VM's disk (any type that holds VM disks, e.g. local-lvm or a ZFS pool)."
  type        = string
  default     = "local-lvm"
}

variable "image_datastore_id" {
  description = "The datastore the cloud image is downloaded to. It must allow the Import content type (Datacenter > Storage; off by default)."
  type        = string
  default     = "local"
}

variable "seed_datastore_id" {
  description = "The datastore for the temporary cloud-init seed ISO. It must allow the ISO image content type."
  type        = string
  default     = "local"
}

variable "image_url" {
  description = "Another cloud image of the system in os (x86-64, qcow2), a dated build. Null takes the one pinned in images.json."
  type        = string
  default     = null

  validation {
    condition     = var.image_url == null || can(regex("^https://", var.image_url))
    error_message = "image_url must be an https:// URL."
  }
}

variable "image_checksum" {
  description = "image_url's checksum from its publisher's list: SHA-256 or SHA-512. Set the two together."
  type        = string
  default     = null

  validation {
    condition     = var.image_checksum == null || can(regex("^([0-9a-f]{64}|[0-9a-f]{128})$", var.image_checksum))
    error_message = "image_checksum must be 64 (SHA-256) or 128 (SHA-512) lowercase hex digits."
  }
  validation {
    condition     = (var.image_checksum == null) == (var.image_url == null)
    error_message = "Set image_url and image_checksum together, or neither."
  }
}

variable "image_file_id" {
  description = "An image of the system in os already on the node, as <datastore>:import/<file>.qcow2, instead of downloading image_url (then the token needs no Sys.Modify on the node). Check its SHA-256 yourself."
  type        = string
  default     = null

  validation {
    condition     = var.image_file_id == null || can(regex("^[A-Za-z0-9_.-]+:import/[A-Za-z0-9_.-]+\\.qcow2$", var.image_file_id))
    error_message = "image_file_id must look like local:import/debian-13-generic-amd64.qcow2."
  }
}

variable "bridge" {
  description = "The Proxmox network bridge."
  type        = string
  default     = "vmbr0"
}

variable "vlan_id" {
  description = "A VLAN tag on the bridge (null for none; the bridge must be VLAN-aware)."
  type        = number
  default     = null

  validation {
    condition     = var.vlan_id == null || (var.vlan_id >= 1 && var.vlan_id <= 4094)
    error_message = "vlan_id must be between 1 and 4094, or null."
  }
}

variable "mac_address" {
  description = "The VM's MAC address, e.g. for a DHCP reservation. Null lets Proxmox choose."
  type        = string
  default     = null

  validation {
    condition     = var.mac_address == null || can(regex("^[0-9A-Fa-f][02468ACEace](:[0-9A-Fa-f]{2}){5}$", var.mac_address))
    error_message = "mac_address must be a unicast address like BC:24:11:12:34:56."
  }
}

variable "ipv4_address" {
  description = "\"dhcp\", or a static address with its prefix length, e.g. 192.0.2.50/24."
  type        = string
  default     = "dhcp"

  validation {
    condition     = var.ipv4_address == "dhcp" || can(cidrnetmask(var.ipv4_address))
    error_message = "ipv4_address must be \"dhcp\" or an IPv4 address with a prefix length, e.g. 192.0.2.50/24."
  }
}

variable "ipv4_gateway" {
  description = "The default gateway for a static address (ignored with DHCP)."
  type        = string
  default     = null
}

variable "dns_servers" {
  description = "Name servers for a static address (ignored with DHCP)."
  type        = list(string)
  default     = []
}

variable "dns_search" {
  description = "Search domains for a static address (ignored with DHCP)."
  type        = list(string)
  default     = []
}

variable "login_user" {
  description = "The login user cloud-init makes (key-only SSH, passwordless sudo, which the Ansible role needs)."
  type        = string
  default     = "deploy"

  validation {
    condition     = can(regex("^[a-z_][a-z0-9_-]{0,31}$", var.login_user)) && var.login_user != "root"
    error_message = "login_user must be a lowercase Linux user name, not root."
  }
}

variable "ssh_public_keys" {
  description = "The login user's SSH public keys (the contents of ~/.ssh/id_ed25519.pub and the like)."
  type        = list(string)

  validation {
    condition = length(var.ssh_public_keys) > 0 && alltrue([
      for k in var.ssh_public_keys : can(regex("^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp[0-9]+|sk-ssh-ed25519@openssh.com|sk-ecdsa-sha2-nistp256@openssh.com) [A-Za-z0-9+/=]+( .*)?$", trimspace(k)))
    ])
    error_message = "ssh_public_keys must hold at least one OpenSSH public key (never a private key)."
  }
}

variable "tags" {
  description = "Proxmox tags on the VM."
  type        = list(string)
  default     = ["hammerwright", "test"]
}

variable "bootstrap_timeout" {
  description = "Seconds to wait for cloud-init's first boot to finish (it installs packages)."
  type        = number
  default     = 1800
}
