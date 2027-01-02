# Ingotyard: a Hammerwright host from a fresh Ubuntu, Debian or Rocky Linux server

An Ansible role (`roles/hammerwright`) and a cloud-init file
(`cloud-init/user-data.yml`) that turn a fresh Ubuntu 26.04 LTS, Debian 13
or Rocky Linux 10 server, x86-64 or ARM64, into a Hammerwright host serving
one or many sites, laid out as
"Many sites on one host" in the deployment guide
(`docs/content/docs/deployment.md`):

- PostgreSQL (the distribution's) and Caddy (2.11.8 on every system, from a
  source checked against a pinned key or checksum, and held at that version);
- the `engine` binary from a release archive, refused unless its SHA-256
  matches the one you give;
- the units from `deploy/systemd/` and the Caddy files from `deploy/`
  (`Caddyfile.sites`, `front-door.caddy`, `hammerwright-site.caddy`), copied
  from this repository, never kept as copies inside the role;
- the sites' slice with its limits, so all sites together leave the host
  enough memory, CPU and tasks, and the supervisor that shares the sites'
  part out, with its system user and polkit rule ("Limits" below);
- per site: a system user `hammerwright-<site>`, the folder
  `/srv/hammerwright/<site>` (0750), the database and its two logins from
  `engine migrate roles`, root-only 0600 env files in
  `/etc/hammerwright/sites/`, a port drop-in for the site's socket, the
  migrate unit, a first build when the site has none, then the socket, and
  a Caddy block in `/etc/caddy/sites.d/<site>.caddy`.

**Where it lives.** Ingotyard is its own component (MIT OR Apache-2.0,
`hammerwright.manifest.toml`) with its own repository. This folder is kept
in the Hammerwright repository for now, beside the units and Caddy files it
copies, and moves to the Ingotyard repository later (DECISIONS.md,
"Ingotyard: an Ansible role and cloud-init for Ubuntu LTS"). Everything in
`deploy/ingotyard/` is licensed MIT OR Apache-2.0 (`LICENSE-MIT`,
`LICENSE-APACHE` at the repository's root), unlike the engine.

## Supported systems

| System | Versions | PostgreSQL | Caddy 2.11.8 from | Values |
|---|---|---|---|---|
| Ubuntu LTS | 26.04 only | 18 | Caddy's signed repository, held | `roles/hammerwright/vars/Ubuntu-26.04.yml` |
| Debian | 13, every point release (13.x) | 17 | Caddy's signed repository, held | `roles/hammerwright/vars/Debian-13.yml` |
| Rocky Linux | 10, every minor release (10.x) | 18 | its release file, by SHA-256 | `roles/hammerwright/vars/Rocky-10.yml` |

The role refuses any other system or version before it changes anything.
The steps below are the same on every system; what differs between them is
in the values file only.

### Debian 13

- **Image:** a Debian 13 "generic" or "genericcloud" cloud image, or an
  installed server with SSH and Python 3. Both processors use the same steps.
- **With cloud-init:** give `cloud-init/user-data.yml` as it is, with the
  inventory filled in; nothing needs changing for Debian.
- **With Ansible from your machine:** log in as the image's user (`debian`
  on Debian's cloud images), for example `ansible_user: debian` in the
  inventory. Debian's cloud images give it passwordless sudo. A server
  installed by hand with a root password has no `sudo`: install it first
  (`apt install sudo`, then `adduser <you> sudo`) and use `-K`.
- **Engine:** use a release archive. Its binary is static and needs no C
  library. A binary you built yourself for glibc runs only where glibc is
  at least as new as on the build machine, and Debian 13 has 2.41, older
  than Ubuntu 26.04's.

### Rocky Linux 10

- **Image:** a Rocky Linux 10 "GenericCloud" image, or an installed server
  with SSH. Rocky Linux 10 needs an x86-64-v3 processor (about 2013 or
  later) or ARM64.
- **With cloud-init:** the same `cloud-init/user-data.yml`, with the
  inventory filled in.
- **With Ansible from your machine:** log in as the image's user (`rocky` on
  Rocky's cloud images), for example `ansible_user: rocky`.
- **PostgreSQL:** Rocky's own `postgresql18-server`. The role makes the
  first database cluster, with UTF-8 and password logins on 127.0.0.1. An
  existing cluster in `/var/lib/pgsql/data` is left as it is.
- **Caddy:** `/usr/local/bin/caddy` from the release file. No package owns
  it, so `dnf upgrade` can't move it; a new version comes with the role.
- **SELinux** stays as it is, enforcing on a Rocky server: the role never
  changes the mode. It adds these rules and labels the files:

  | What | Label |
  |---|---|
  | `/usr/local/bin/caddy` | `httpd_exec_t`: Caddy runs confined, as web servers do |
  | `/etc/caddy`, `/var/lib/caddy` | `httpd_config_t`, `httpd_var_lib_t` |
  | `/srv/hammerwright` | `httpd_sys_content_t`: Caddy may read it, not write |
  | each site's port | `http_port_t` |
  | boolean `httpd_can_network_relay` | on: Caddy may connect to web ports (the sites, the certificate authority), not to any port |

  The engine has no policy of its own: it runs as `unconfined_service_t`,
  and its systemd unit's sandbox is what confines it. A site's port label
  stays when you take the site out of the inventory
  (`semanage port -d -p tcp <port>` removes it).
- **firewalld:** when it is running, the role opens `http`, `https` and
  `http3` (TCP 80 and 443, UDP 443) in the default zone. It does not install
  or start it. If the public interface is in another zone, open them there.
- **Pressure readings are off in Rocky's kernel** unless it boots with
  `psi=1`. Until then the supervisor gives the sites equal shares but holds
  none back when another is short; each site's ceiling and the slice's
  limits hold all the same. The role
  doesn't change how the machine boots. To turn them on:
  `sudo grubby --update-kernel=ALL --args=psi=1`, then restart the machine.

## Secrets

Each site's two database passwords and its site key (`ENGINE_SECRET_KEY`)
are made on the server, the first time the site is set up, by
`roles/hammerwright/files/site-secrets.sh`. They are written only to
`/etc/hammerwright/sites/<site>.env` and `<site>.owner.env` (root's, 0600),
never printed, logged (`no_log`) or put on a command line, and never
replaced by a later run. Back those files up: a site's sealed credentials
can't be read without its key. A site whose database exists without its env
files is refused rather than given new secrets; restore the files.

Nothing secret goes in the inventory or the cloud-init file. Other settings
a site needs (SMTP, buckets, payment keys) go in its `.env` by hand
(`sudoedit /etc/hammerwright/sites/<site>.env`); the role never touches the
file again. Restart the site's engine afterwards
(`systemctl restart hammerwright-site@<site>.service`).

## Limits

All sites run in `hammerwright-sites.slice`. At every run the role computes
its limits, and one site's memory ceiling, from the machine's memory and
CPUs (`engine host slice --write`) and applies them before any site starts
or restarts. **After giving the machine more or less memory, run the role
again**; `engine doctor` warns until then.

`hammerwright_host_settings` in the inventory sets
`/etc/hammerwright/host.toml`, by section and key as in
`deploy/systemd/host.toml.example`:

```yaml
hammerwright_host_settings:
  reserve: { memory: "2G", cpu: 0.5 }     # kept for the host, not the sites
  auth: { passwords: forbid }
  sites:
    blog: { engine_idle_exit_seconds: 300 }
```

- **PostgreSQL** runs outside the slice, so its memory comes out of the
  reserve (an eighth of the machine, at least 512 MiB): with large
  databases, set `reserve.memory` higher.
- **A `host.toml` you made by hand is kept**, and the limits follow it. The
  role refuses to run when the inventory has settings as well: move yours
  there and remove the file.
- **A changed setting restarts** the supervisor and the engines that are
  running, since they read the file when they start. Changed limits alone
  apply to running sites without a restart.
- **The supervisor** (`hammerwright-supervisor.service`) runs as its own
  system user, with no sudo and no capabilities; the polkit rule lets it set
  properties of the sites' units and nothing else.

A host set up by an earlier version of the role gets all this at its next
run; each running engine is restarted once, after the limits are in place.

## With Ansible from your machine

Use ansible-core 2.21 (the version pinned in `cloud-init/user-data.yml`):

```sh
cd deploy/ingotyard
cp inventory.example.yml inventory.yml     # the host, the release and the sites
ansible-playbook -i inventory.yml site.yml       # add -K if sudo asks for a password
```

The playbook runs as root through `become`, so the login it uses on the
server needs passwordless sudo, or run it with `-K`
(`--ask-become-pass`) to type the sudo password.

`hammerwright_release_archive` is an `https://` URL or a path on your
machine (a relative path is taken from the folder you run
`ansible-playbook` in; `http://` and other addresses are refused); take `hammerwright_release_sha256` from the release's `SHA256SUMS`
after checking its signature (`docs/content/docs/releases.md`). Use the
`aarch64-unknown-linux-musl` archive on ARM64; the role refuses an archive
named for the other processor. Each site needs a `name` (1 to 19 of `a-z`,
`0-9`, `_`, `-`), a `domain` and a `port` (its socket on 127.0.0.1, one per
site). `preset: cms` (or `app`) makes a new site with `engine new` when the
folder has no `site.toml`; without it, copy your site into
`/srv/hammerwright/<site>` (owned by `hammerwright-<site>`) and run again:
until then the site's migrations, socket and Caddy block wait.

Running the playbook again changes nothing unless the inventory or the
release did. A new release (a new archive and checksum) installs the new
engine, runs every site's migrations and restarts the engines that are
running.

Caddy gets each domain's certificate itself (ACME): open TCP 80 and 443 and
UDP 443, and point the names at the server first. For a test or a private
network, `hammerwright_caddy_local_ca: true` uses Caddy's own certificate
authority instead (its root is
`/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt`).

## A test VM on Proxmox VE (OpenTofu)

`tofu/proxmox/` makes a VM on a Proxmox VE server for this role, with
Debian 13 (the default), Rocky Linux 10 or Ubuntu 26.04 (a login user with your SSH key, the guest agent, your sizes and
network) and prints an inventory for `site.yml`. Its README is a runbook
with every step from a locally built release archive to the first administrator's setup
link: [`tofu/proxmox/README.md`](tofu/proxmox/README.md).

## With cloud-init on a new server

Fill in `/etc/ingotyard/inventory.yml` in `cloud-init/user-data.yml` (the
release, its checksum and the sites) and `INGOTYARD_REF` (the Hammerwright
release whose role to use), and give the file as the server's user data. On
the first boot it installs `ca-certificates` and `git` (and `python3-venv` on
Ubuntu and Debian), ansible-core 2.21.2 in `/opt/ingotyard/venv`, fetches this repository at `INGOTYARD_REF` and runs
the role on the server itself (`/usr/local/sbin/ingotyard-apply`), as the
unit `ingotyard-apply`: `journalctl -u ingotyard-apply` shows how it went, and
`cloud-init status` reports an error if it failed. The file
holds no secrets and must never be given any: on most clouds every process
on the server can read its user data. To change the sites later, edit
`/etc/ingotyard/inventory.yml` on the server and run
`sudo /usr/local/sbin/ingotyard-apply` again.

## The first administrator

The role makes no account and sets no password (D008). Make the first
administrator's single-use setup link (valid one hour) on the server, as
the site's user with its secrets, then open it in a browser to register a
passkey:

```sh
sudo systemd-run --wait --pipe --collect --quiet \
  -p User=hammerwright-blog -p Group=hammerwright-blog \
  -p EnvironmentFile=/etc/hammerwright/sites/blog.env \
  -p Environment=ENGINE_SITE_ID=blog -p WorkingDirectory=/srv/hammerwright/blog \
  /usr/local/bin/engine user create --site /srv/hammerwright/blog --email you@example.org
```

A site the role made from a `preset` gets `base_url = "https://<domain>"`
in its `site.toml` on that first run, so the link and passkeys name its
address; later runs never change it (edit it by hand if the address
changes). For a site whose files you put there yourself, set `base_url`
before making the link. The link is printed once; nothing is emailed.

A site name may hold `-`; its database and logins use `_` there
(`my-blog` gets the database `my_blog` and the logins `my_blog_owner` and
`my_blog_app`), so two names that differ only there are refused.

## Checked by

`scripts/check-ingotyard.sh [ubuntu|debian|rocky]` (host CI, job `ingotyard`,
once for each): in a throwaway Ubuntu 26.04, Debian 13 or Rocky Linux 10
container running systemd, it validates the cloud-init file against cloud-init's schema, runs
the user data's `ingotyard-apply` with two sites, and checks that:

- both sites answer through Caddy over HTTPS, and one site's user can't read
  the other's env files or folder;
- the setup-link command above prints a link;
- a second run changes nothing and restarts nothing;
- a wrong or missing checksum is refused, and so is another version of the
  distribution;
- both sites run in the sites' slice, which has the planned memory limit and
  no swap; the supervisor runs as its own user and sets a site's properties,
  and that user can't stop a site or change another unit;
- a host without the slice gets its limits before its running site restarts,
  a `host.toml` made by hand is kept, and a reserve changed in the inventory
  changes the limits in force;
- every engine migration is applied on that system's PostgreSQL;
- that system's systemd accepts every unit in `deploy/systemd/`, and
  publishing is refused at the storage floor;
- on Rocky Linux, a running firewalld has the web ports open, no package
  owns Caddy, and the SELinux rules above are in the machine's policy.

`scripts/check-ingotyard-tofu.sh` (CI job `ingotyard-tofu`) checks the
Proxmox VE configuration with a mocked provider, for all three systems.

`scripts/check-ingotyard-vm.sh [debian|rocky]` is **run by hand, not by CI**:
it needs `/dev/kvm` to finish in minutes, which the CI runner isn't known to
have. Without it QEMU emulates the processor, and the check says so and
waits up to two hours. Run it before a release and after changing the
cloud-init file, the role or a pinned image. It boots the cloud image pinned
in `tofu/proxmox/images.json` in QEMU, with the cloud-init file on a NoCloud
seed and only the release archive and the role's source replaced by local
ones, and checks that:

- cloud-init runs the role to the end without an error or a warning;
- the site answers through Caddy from outside the guest, before and after the
  guest restarts, and the setup-link command above prints a link;
- after the restart the site runs in the sites' slice with its limits, the
  supervisor runs and its polkit rule works, and none of their units has failed;
- on Rocky Linux, SELinux is enforcing, Caddy runs confined (`httpd_t`) and
  `ausearch -m AVC` finds no denial since the first boot;
- with `tofu` installed, a second guest takes the user data and a static
  address from `tofu/proxmox/`, and its guest agent hands over cloud-init's
  result, as `tofu apply` needs.

### Not tested

Not claimed:

- a first boot of Ubuntu's cloud image with the cloud-init file, and
  anything on a real Proxmox VE server;
- `firewalld` beside SELinux on a Rocky server: Rocky's cloud image has no
  firewalld, and the container that has it has no SELinux;
- ARM64: the check runs on x86-64. Caddy's repository and its release have
  the pinned version for ARM64;
- the supervisor acting on pressure on Rocky's own kernel, which needs
  `psi=1`: the first-boot check runs without it, as Rocky ships;
- memory limits on small hardware: the check reads that the slice's limits
  are set, not how a machine with little memory behaves at them
  (`scripts/check-slice.sh` runs sites into them, on Ubuntu);
- public certificates (ACME): the check uses Caddy's own certificate
  authority;
- the storage floor on a disk partition or quota: the check uses a small
  filesystem in memory.

### Not yet

- Installed by the role: the control-room capsule and a connection pooler.
- OpenTofu for cloud accounts.
