# SPDX-License-Identifier: MIT OR Apache-2.0
# OpenTofu 1.9 or later (a validation that reads another variable); checked with 1.13.11.
# The provider is pinned to one version; .terraform.lock.hcl holds its
# checksums. Change both on purpose, after reading the provider's changelog.
terraform {
  required_version = ">= 1.9.0"

  required_providers {
    proxmox = {
      source  = "bpg/proxmox"
      version = "0.125.2"
    }
  }
}

# Endpoint and API token come only from the environment:
#   PROXMOX_VE_ENDPOINT   https://pve.example.internal:8006/
#   PROXMOX_VE_API_TOKEN  user@realm!tokenid=secret
#   PROXMOX_VE_INSECURE   true, only for a self-signed certificate you can't
#                         replace (prefer a trusted one)
# Nothing here needs SSH to the Proxmox nodes: every call is the API.
provider "proxmox" {}
