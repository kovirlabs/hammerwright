# Ingotyard: a Hammerwright host from a fresh Ubuntu LTS server

An Ansible role (`roles/hammerwright`) and a cloud-init file
(`cloud-init/user-data.yml`) that turn a fresh Ubuntu 26.04 LTS server, x86-64
or ARM64, into a Hammerwright host serving one or many sites, laid out as
"Many sites on one host" in the deployment guide
(`docs/content/docs/deployment.md`):

- PostgreSQL (Ubuntu's) and Caddy (2.11.8, from Caddy's signed repository,
  held at that version);
- the `engine` binary from a release archive, refused unless its SHA-256
  matches the one you give;
- the units from `deploy/systemd/` and the Caddy files from `deploy/`
  (`Caddyfile.sites`, `front-door.caddy`, `hammerwright-site.caddy`), copied
  from this repository, never kept as copies inside the role;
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

## Secrets

Each site's four database passwords (a login pair for its own database and
one for its accounts') and its site key (`ENGINE_SECRET_KEY`)
are made on the server, the first time the site is set up, by
`roles/hammerwright/files/site-secrets.sh`. They are written only to
`/etc/hammerwright/sites/<site>.env` and `<site>.owner.env` (root's, 0600),
never printed, logged (`no_log`) or put on a command line, and never
replaced by a later run. Back those files up: a site's sealed credentials
can't be read without its key. A site whose database exists without its env
files is refused rather than given new secrets; restore the files. A site made
before sites had a users database keeps one database; "Move accounts to a
users database" in the documentation moves it over.

Nothing secret goes in the inventory or the cloud-init file. Other settings
a site needs (SMTP, buckets, payment keys) go in its `.env` by hand
(`sudoedit /etc/hammerwright/sites/<site>.env`); the role never touches the
file again. Restart the site's engine afterwards
(`systemctl restart hammerwright-site@<site>.service`).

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
`aarch64-unknown-linux-gnu` archive on ARM64; the role refuses an archive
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

`tofu/proxmox/` makes an Ubuntu 26.04 VM on a Proxmox VE server for this
role (a login user with your SSH key, the guest agent, your sizes and
network) and prints an inventory for `site.yml`. Its README is a runbook
from a locally built release archive to the first administrator's setup
link: [`tofu/proxmox/README.md`](tofu/proxmox/README.md).

## With cloud-init on a new server

Fill in `/etc/ingotyard/inventory.yml` in `cloud-init/user-data.yml` (the
release, its checksum and the sites) and `INGOTYARD_REF` (the Hammerwright
release whose role to use), and give the file as the server's user data. On
the first boot it installs `git` and `python3-venv`, ansible-core 2.21.2 in
`/opt/ingotyard/venv`, fetches this repository at `INGOTYARD_REF` and runs
the role on the server itself (`/usr/local/sbin/ingotyard-apply`). The file
holds no secrets and must never be given any: on most clouds every process
on the server can read its user data. To change the sites later, edit
`/etc/ingotyard/inventory.yml` on the server and run
`sudo ingotyard-apply` again.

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
(`my-blog` gets the databases `my_blog` and `my_blog_users`, each with an
`_owner` and an `_app` login), so two names that differ only there are refused.

## Checked by

`scripts/check-ingotyard.sh` (host CI, job `ingotyard`): in a throwaway
Ubuntu 26.04 container running systemd, it validates the cloud-init file
against cloud-init's schema, runs the user data's `ingotyard-apply` with two
sites, and checks that both answer through Caddy over HTTPS, that one
site's user can't read the other's env files or folder, that the setup-link
command above prints a link, that a second run changes nothing and that a
wrong or missing checksum is refused.

`scripts/check-ingotyard-tofu.sh` (CI job `ingotyard-tofu`) checks the
Proxmox VE configuration with a mocked provider.

Not yet: Debian and Rocky Linux (v0.1.4; each needs only a file in
`roles/hammerwright/vars/`), OpenTofu for cloud accounts, the sites' slice
and its memory ceiling, and the control-room capsule.
