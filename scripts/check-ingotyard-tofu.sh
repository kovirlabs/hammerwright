#!/bin/sh
# The OpenTofu configuration for a Proxmox VE test host
# (deploy/ingotyard/tofu/proxmox; DECISIONS.md, "Ingotyard: a Proxmox VE
# test host with OpenTofu"), checked without any Proxmox:
#
#   - formatting (tofu fmt -check);
#   - the pinned provider installs and matches .terraform.lock.hcl
#     (tofu init -backend=false -lockfile=readonly);
#   - the configuration is valid (tofu validate);
#   - tests/*.tftest.hcl against a mocked provider: the pinned image and its
#     checksum, the VM's disk, sizes, network and guest agent, the
#     cloud-init user and network data, the address and Ansible inventory
#     outputs, and the refusals (a static address without a gateway, a
#     private key given as a public one, an address without a prefix);
#   - no private-network address (RFC 1918) in the folder: examples use
#     192.0.2.0/24 (RFC 5737).
#
# Needs `tofu` (OpenTofu 1.8 or later; CI pins 1.13.11) and network access to
# registry.opentofu.org for the provider. Never contacts a Proxmox server:
# the provider's endpoint and token variables are cleared for the run.
#
#   scripts/check-ingotyard-tofu.sh
set -eu
cd "$(dirname "$0")/../deploy/ingotyard/tofu/proxmox"

command -v tofu >/dev/null 2>&1 || {
  echo "check-ingotyard-tofu: needs tofu (OpenTofu) on PATH" >&2
  exit 2
}
unset PROXMOX_VE_ENDPOINT PROXMOX_VE_API_TOKEN PROXMOX_VE_USERNAME \
  PROXMOX_VE_PASSWORD PROXMOX_VE_AUTH_TICKET PROXMOX_VE_CSRF_PREVENTION_TOKEN
export TF_IN_AUTOMATION=1 TF_INPUT=0

echo "== private addresses"
if grep -rnE '(^|[^0-9.])(10\.[0-9]+\.[0-9]+\.[0-9]+|192\.168\.[0-9]+\.[0-9]+|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]+\.[0-9]+)' \
  --exclude-dir=.terraform --exclude='*.tfstate*' --exclude=terraform.tfvars --exclude=hosts.yml --exclude=test-host.yml .; then
  echo "check-ingotyard-tofu: a private-network address above; use 192.0.2.0/24 placeholders" >&2
  exit 1
fi

echo "== tofu fmt"
tofu fmt -check -recursive -diff

echo "== tofu init"
tofu init -backend=false -lockfile=readonly -no-color >/dev/null

echo "== tofu validate"
tofu validate -no-color

echo "== tofu test (mocked provider)"
tofu test -no-color

echo "check-ingotyard-tofu: ok"
