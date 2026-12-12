# SPDX-License-Identifier: MIT OR Apache-2.0

locals {
  # With DHCP, the first IPv4 address the guest agent reports on an
  # interface other than loopback.
  reported_ipv4 = try(
    [for a in flatten([
      for name, addrs in proxmox_cloudinit_bootstrap.host.ipv4_addresses : addrs if name != "lo"
    ]) : a if !startswith(a, "127.") && !startswith(a, "169.254.")][0],
    null,
  )

  address = local.static ? split("/", var.ipv4_address)[0] : local.reported_ipv4
}

output "vm_id" {
  description = "The VM's ID in Proxmox."
  value       = proxmox_virtual_environment_vm.host.vm_id
}

output "address" {
  description = "The VM's IPv4 address (null if the guest agent reported none yet: run tofu refresh)."
  value       = local.address
}

output "ssh" {
  description = "The command to log in."
  value       = local.address == null ? null : "ssh ${var.login_user}@${local.address}"
}

# The `hammerwright` group with this one host, for deploy/ingotyard/site.yml.
# The release and the sites are given separately (README.md), so this
# never needs changing when they do.
output "ansible_inventory" {
  description = "An Ansible inventory for deploy/ingotyard/site.yml: tofu output -raw ansible_inventory > hosts.yml"
  value = local.address == null ? null : join("\n", [
    "# Written by deploy/ingotyard/tofu/proxmox (tofu output -raw ansible_inventory).",
    yamlencode({
      hammerwright = {
        hosts = {
          (var.vm_name) = {
            ansible_host               = local.address
            ansible_user               = var.login_user
            ansible_python_interpreter = "/usr/bin/python3"
          }
        }
      }
    }),
  ])
}
