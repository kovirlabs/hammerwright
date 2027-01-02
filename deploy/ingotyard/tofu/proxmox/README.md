# A Hammerwright test host on Proxmox VE, with OpenTofu

An OpenTofu configuration that makes one VM on a Proxmox VE server from the
cloud image of Debian 13 (the default), Rocky Linux 10 or Ubuntu 26.04 LTS,
ready for the Ingotyard role
(`deploy/ingotyard/site.yml`): a login user with your SSH keys
(passwordless sudo, no password at all), qemu-guest-agent, and the size,
node, datastores, bridge, VLAN and address you choose. Its outputs are the
VM's address and an Ansible inventory for the role. It installs nothing of
Hammerwright itself: you run the role from your machine afterwards.

Licensed MIT OR Apache-2.0, like the rest of `deploy/ingotyard/`.

- Provider: [`bpg/proxmox`](https://search.opentofu.org/provider/bpg/proxmox)
  0.125.2, pinned in `versions.tf`, checksums in `.terraform.lock.hcl`
  (Linux and macOS on x86-64 and ARM64, Windows on x86-64).
- OpenTofu 1.9 or later; checked with 1.13.11.
- Proxmox VE 9 (8.4 works with the privilege change noted below; older
  versions lack the Import content type).
- The images, for x86-64: one dated build of each system, pinned in
  `images.json` ("The images" below). Proxmox downloads it itself and
  refuses it if the checksum differs.

## The images

Set `os` in `terraform.tfvars`:

| `os` | Build | Checksum from | CPU type |
|---|---|---|---|
| `debian-13` (default) | `20261231-2709`, "generic" | Debian's `SHA512SUMS` | `x86-64-v2-AES` |
| `rocky-10` | 10.3, `20261112.0`, "GenericCloud-Base" | Rocky's `CHECKSUM` (SHA-256) | `x86-64-v3` |
| `ubuntu-26.04` | `release-20261129` | Ubuntu's `SHA256SUMS` | `x86-64-v2-AES` |

- **CPU type:** Rocky Linux 10 is built for x86-64-v3, so the node needs a
  processor from about 2013 or later; a lower `cpu_type` is refused. Debian
  and Ubuntu run on any x86-64 processor, and get Proxmox's default type.
- **Rocky's image moves** to `https://dl.rockylinux.org/vault/rocky/10.3/`
  when 10.4 is released, and the pinned address then answers 404. Use the
  new address and the same checksum in `image_url` and `image_checksum`.
- **Another build:** set `image_url` and `image_checksum` together (SHA-256
  or SHA-512). They replace `image_sha256`, which is gone.
- **On Rocky**, the guest agent may not read files, and SELinux refuses it
  too, so the bootstrap could not see cloud-init finish. The user data
  allows both until the VM's first restart, not for good; SELinux stays
  enforcing.

### If you already have an Ubuntu VM from this configuration

The default used to be Ubuntu 26.04 and is now Debian 13. Before the next
`tofu plan`, add this line to `terraform.tfvars`:

```hcl
os = "ubuntu-26.04"
```

The VM then stays as it is: same image, user data, network settings and CPU
type (tested with a mocked provider, not on a real server). `tofu plan` may
show the downloaded image under its new name in the
state (`proxmox_download_file.image`), which moves nothing on the server.
If you set `image_url` and `image_sha256` yourself, rename the second to
`image_checksum`.

Without the line, `tofu plan` wants to replace the downloaded Ubuntu image
with Debian's. That does not turn the VM into Debian: its disk was made from
the image once and keeps its system and data. But the next VM made from this
folder, also with `-replace`, would be Debian. To move a site to Debian, make a second VM (its own folder or workspace, and another `vm_name`)
and restore a backup there.

## How it works

1. Proxmox downloads the pinned image to `image_datastore_id` as Import
   content (`proxmox_download_file`), or you name one already there
   (`image_file_id`).
2. The VM is made, stopped, with that image as its disk, grown to
   `disk_gib`.
3. `proxmox_cloudinit_bootstrap` puts the cloud-init seed (user data and
   network config) on a small ISO in `seed_datastore_id`, starts the VM,
   waits through the guest agent until cloud-init has finished (packages
   installed), then ejects and deletes the ISO. The VM is left with no
   cloud-init drive.

Every step is a Proxmox API call: the provider needs no SSH access to the
nodes, and the API token is the only credential.

## Why Ansible from your machine (and not cloud-init running the role)

Two flows were possible:

- **(a) OpenTofu makes a plain VM; you run the role from your machine.**
  This is what is here. It works today, with no published release: the
  role takes a release archive from a path on your machine, so you build
  one from this checkout and hand it over. It also gives the clearest
  failures (Ansible's output on your terminal, not in the VM's
  journal), and running the playbook again after
  a change is one command.
- **(b) The VM's cloud-init runs the role itself**
  (`deploy/ingotyard/cloud-init/user-data.yml`). That file clones this
  repository at the tag `v0.1.0` and downloads the release archive from
  GitHub, neither of which exists yet, and it can't take an archive from
  your machine. The file itself works: `scripts/check-ingotyard-vm.sh` boots
  Debian 13 and Rocky Linux 10 with it, given a local archive and role. Once `v0.1.0` is released, (b) is a small change: give that
  file as `user_data` (plus the login user) and drop the Ansible step.

## What you need

- On your machine: OpenTofu, ansible-core 2.21 (`pip install
  'ansible-core==2.21.2'`), an SSH key, and, to build the release archive,
  this repository's Rust toolchain (`rustup` reads `rust-toolchain.toml`)
  and OpenSSH 8.1 or later. The archive's engine is static, so it runs on all
  three systems whatever you build it on.
- On Proxmox, once:
  - the datastore for the image (`local` by default) allows the **Import**
    content type (Datacenter > Storage > Edit > Content), and the one for
    the seed (`local` by default) allows **ISO image**;
  - an API token with the role below.

### The API token (least privilege)

One role, granted to the token only on the paths it needs. Proxmox VE 9:

```sh
pveum role add HammerwrightTofu -privs "VM.Allocate,VM.Audit,VM.Config.CDROM,VM.Config.CPU,VM.Config.Disk,VM.Config.HWType,VM.Config.Memory,VM.Config.Network,VM.Config.Options,VM.PowerMgmt,VM.GuestAgent.Audit,VM.GuestAgent.FileRead,Datastore.Audit,Datastore.AllocateSpace,Datastore.AllocateTemplate,Datastore.Allocate,Sys.Audit,Sys.Modify,SDN.Use,SDN.Audit"

pveum user add tofu@pve --comment "OpenTofu: Hammerwright test hosts"
pveum user token add tofu@pve hammerwright --privsep 1   # prints the secret once
pveum pool add hammerwright

T='tofu@pve!hammerwright'
pveum acl modify /pool/hammerwright         --tokens "$T" --roles HammerwrightTofu  # the VM (set pool_id = "hammerwright")
pveum acl modify /storage/local             --tokens "$T" --roles HammerwrightTofu  # image and seed ISO
pveum acl modify /storage/local-lvm         --tokens "$T" --roles HammerwrightTofu  # the VM's disk
pveum acl modify /nodes/pve1                --tokens "$T" --roles HammerwrightTofu  # the image download
pveum acl modify /sdn/zones/localnetwork/vmbr0 --tokens "$T" --roles HammerwrightTofu  # the bridge
```

A privilege-separated token (`--privsep 1`) has only what is granted to the
token itself, never more than its user. What each part is for:

| Privileges | On | For |
|---|---|---|
| `VM.Allocate`, `VM.Audit`, `VM.Config.*`, `VM.PowerMgmt` | `/pool/hammerwright` (or `/vms/<vm_id>`) | make, change, start, stop and remove the VM |
| `VM.GuestAgent.Audit`, `VM.GuestAgent.FileRead` | the same | read the VM's addresses, and cloud-init's result file while bootstrapping |
| `Datastore.AllocateTemplate`, `Datastore.Allocate`, `Datastore.Audit` | the image and seed datastore | download the image, upload the seed ISO, delete both later |
| `Datastore.AllocateSpace`, `Datastore.Audit` | the disk datastore | the VM's disk |
| `Sys.Audit`, `Sys.Modify` | `/nodes/<node>` | the image download (Proxmox's `download-url` asks for both) |
| `SDN.Use`, `SDN.Audit` | `/sdn/zones/localnetwork/<bridge>` | attach the VM to the bridge |

`Sys.Modify` on the node is the broadest of these. To leave it out, upload
the image once by hand (Datacenter > Storage > `local` > Import > Download
from URL, with the URL and checksum from `images.json`), set
`image_file_id = "local:import/<file>.qcow2"`, and drop the `/nodes/...`
grant and `Sys.Modify` from the role.

On Proxmox VE 8.4, replace `VM.GuestAgent.Audit,VM.GuestAgent.FileRead`
with `VM.Monitor` (the guest agent privileges arrived in 9.0). Without a
pool, grant the first line on `/vms/<vm_id>` and set `vm_id`. These lists
are from the Proxmox and provider documentation and have not yet been tried
against a real server: if Proxmox refuses a call, its error names the
missing privilege.

## Runbook: from a fresh checkout to a running site

The whole way, as a list:

1. On Proxmox, once: allow the Import and ISO content types on the datastores,
   and make the API token ("What you need").
2. Build the release archive and note its SHA-256 (step 1).
3. Fill in `terraform.tfvars` (`node_name`, `os`, your public key) and export
   the endpoint and token (step 2).
4. `tofu init`, `tofu plan`, `tofu apply`; write `hosts.yml` from the output
   and log in once to record the host key (step 2).
5. Write `test-host.yml` (the archive, its SHA-256, the sites) and run the
   playbook (step 3).
6. Point the site's name at the VM and trust its certificate authority, or use
   public DNS and certificates (step 4).
7. Make the first administrator's setup link and open it (step 4).

By hand that is two files to fill in, an API token and a checksum to carry
over, and about a dozen commands. Once a release exists, steps 2, 4 (the
inventory) and 5 can go: the VM's cloud-init can run the role itself (flow (b)
above).

Placeholders: the node `pve1`, the Proxmox address
`pve.example.internal`, the site name `blog.hammerwright.test`. Replace
them with yours.

### 1. Build the release archive

From the repository's root:

```sh
git clone https://github.com/kovirlabs/hammerwright.git && cd hammerwright
scripts/release.sh --dry-run --presets cms
```

This builds `engine` with the `cms` preset as a static binary for x86-64 and
ARM64 (add `--targets x86_64-unknown-linux-musl` for x86-64 only; a first
release build takes about half an hour) and writes, in `dist/`, for each:

```text
hammerwright-0.0.9-alpha-cms-x86_64-unknown-linux-musl.tar.gz   (the version is Cargo.toml's)
hammerwright-0.0.9-alpha-cms-x86_64-unknown-linux-musl.tar.gz.sig
SHA256SUMS, SHA256SUMS.sig, DRY-RUN, allowed_signers.dry-run
```

`--dry-run` signs with a throwaway key (there is no release key on your
machine); the files are for this test only and must never be published.
The checksum is what the role checks:

```sh
ARCHIVE=$PWD/$(ls dist/hammerwright-*-cms-x86_64-unknown-linux-musl.tar.gz)
SHA256=$(sha256sum "$ARCHIVE" | cut -d' ' -f1)
(cd dist && sha256sum -c --ignore-missing SHA256SUMS)
```

### 2. Make the VM

```sh
cd deploy/ingotyard/tofu/proxmox
cp terraform.tfvars.example terraform.tfvars    # node, sizes, network, your public key
export PROXMOX_VE_ENDPOINT=https://pve.example.internal:8006/
export PROXMOX_VE_API_TOKEN='tofu@pve!hammerwright=<the secret>'   # better: from your password manager
tofu init
tofu plan -out vm.tfplan
tofu apply vm.tfplan
```

`apply` takes a few minutes: the image download, then the first boot with
its package installs. Leave `PROXMOX_VE_INSECURE` unset if Proxmox has a
certificate your machine trusts; set it to `true` only for a self-signed
one you can't replace.

```sh
ADDR=$(tofu output -raw address)
tofu output -raw ansible_inventory > hosts.yml
ssh -o StrictHostKeyChecking=accept-new "deploy@$ADDR" true   # record the host key
```

`deploy` is `login_user`'s default. With DHCP, the address is the one the
guest agent reports; if there is none yet, run `tofu refresh` and ask
again.

### 3. Install Hammerwright with the role

The release and the sites go in a second file beside `hosts.yml` (both are
git-ignored), so the inventory never needs editing:

```sh
cat > test-host.yml <<EOF
hammerwright_release_archive: $ARCHIVE
hammerwright_release_sha256: "$SHA256"
# A test on a private network: Caddy's own certificate authority, no ACME.
hammerwright_caddy_local_ca: true
hammerwright_sites:
  - name: blog
    domain: blog.hammerwright.test
    port: 4401
    preset: cms
EOF

cd ../..        # deploy/ingotyard, where ansible.cfg is
ansible-playbook -i tofu/proxmox/hosts.yml -e @tofu/proxmox/test-host.yml site.yml
```

Give `hammerwright_release_archive` as an absolute path: Ansible looks a
relative one up in the role's folder, not in yours. Running the playbook
again changes nothing; a new archive (and its checksum) upgrades the
engine.

### 4. Open the site and make the first administrator

On the machine with your browser, point the name at the VM and trust
Caddy's local certificate authority (passkeys need a secure page, so a
certificate warning is not enough):

```sh
echo "$ADDR blog.hammerwright.test" | sudo tee -a /etc/hosts
ssh "deploy@$ADDR" sudo cat /var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt > caddy-test-root.crt
# then import caddy-test-root.crt as a trusted authority in your browser or system
```

The role set the new site's `base_url` to `https://blog.hammerwright.test`
(its domain), so the setup link names it. Make the first administrator:

```sh
ssh "deploy@$ADDR"
sudo systemd-run --wait --pipe --collect --quiet \
  -p User=hammerwright-blog -p Group=hammerwright-blog \
  -p EnvironmentFile=/etc/hammerwright/sites/blog.env \
  -p Environment=ENGINE_SITE_ID=blog -p WorkingDirectory=/srv/hammerwright/blog \
  /usr/local/bin/engine user create --site /srv/hammerwright/blog --email you@example.org
```

The last command prints the single-use setup link (valid one hour); open
it in the browser and register a passkey. Nothing is emailed.

### 5. Remove it

```sh
cd tofu/proxmox        # from deploy/ingotyard
tofu destroy
```

This stops and deletes the VM and its disk and deletes the downloaded
image (not an image named by `image_file_id`). Remove the `/etc/hosts`
line and the trusted certificate on your machine, and
`ssh-keygen -R <address>`.

To start over with a fresh VM but the same settings:
`tofu apply -replace=proxmox_virtual_environment_vm.host`. Changing the
user data or network settings of an existing VM also needs this: cloud-init
reads its seed only on the first boot, so `apply` refuses such a change
otherwise.

## Credentials and state

- **Credentials** come only from the environment: `PROXMOX_VE_ENDPOINT`
  and `PROXMOX_VE_API_TOKEN` (the provider's own variables). No file here
  holds or asks for a secret; `terraform.tfvars` holds only names, sizes,
  addresses and public keys. Don't put the token in it.
- **State** stays local (`terraform.tfstate`, git-ignored). It holds no
  secret and not the token or endpoint, but it does describe your network:
  the node, datastore and bridge names, the VLAN, the VM's ID, MAC and
  addresses (gateway and name servers with a static address), the login
  user and its public keys, and the cloud-init user data (the same
  things). Keep it out of the repository and of public pastes. The guest
  keeps a copy of the user data under `/var/lib/cloud`.
- The seed ISO is on `seed_datastore_id` only during the first boot (or
  after a failed one); anyone who can read ISOs there can read it then.

## Checked by

`scripts/check-ingotyard-tofu.sh` (ci.yml job `ingotyard-tofu`), without
any Proxmox: `tofu fmt -check`, `tofu init -backend=false` against the lock
file, `tofu validate`, and `tests/vm.tftest.hcl` with a mocked provider,
which asserts the pinned image and checksum, the disk, sizes, network and
guest agent, the cloud-init user and network data (DHCP and a static
address on a VLAN) for all three systems, that an Ubuntu VM's stay as they
were before `os` existed, the address and inventory outputs, and the refusals.

Verified so far:

- the configuration, the lock file and the mocked tests (the check above);
- step 1: `scripts/release.sh --dry-run --presets cms` builds
  `hammerwright-0.0.9-alpha-cms-x86_64-unknown-linux-musl.tar.gz`, and the
  `SHA256SUMS` check passes;
- the user data and both network configs (DHCP, static) this
  configuration renders are valid against cloud-init 26.2's schema
  (checked by hand with `cloud-init schema`; the CI check asserts their
  content instead);
- this configuration's user data and a static address on Debian 13 and Rocky
  Linux 10: `scripts/check-ingotyard-vm.sh`, run by hand, boots the pinned
  images with them on the same virtual hardware and CPU type in QEMU, logs in
  as `login_user`, and reads cloud-init's result through the guest agent as
  the provider does;
- step 3's commands parse (`ansible-playbook --syntax-check` with a
  `hosts.yml` and `test-host.yml` of this shape); the role itself is run
  end to end by `scripts/check-ingotyard.sh` in a container of each system.

Not verified, because it needs a real Proxmox VE server: `tofu apply`
and `destroy`, the image download and import, the bootstrap through the
guest agent, the address the agent reports, and the token's privilege
list. The first run on a real server is the test of those.
