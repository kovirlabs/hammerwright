#!/bin/sh
# The Ingotyard role and cloud-init file (deploy/ingotyard; roadmap item 13;
# DECISIONS.md, "Ingotyard: an Ansible role and cloud-init for Ubuntu LTS").
# In a throwaway Ubuntu 26.04 container running systemd:
#
#   - cloud-init/user-data.yml is valid against cloud-init's schema;
#   - its ingotyard-apply script installs the pinned ansible-core and runs
#     the role on the container itself, with two sites (alpha and beta-two, a name with a `-`) and
#     a release archive laid out as scripts/release.sh makes them;
#   - both sites answer through Caddy over HTTPS (Caddy's local CA): a page
#     and the engine's admin;
#   - each site's secrets are root's (0600), and one site's user can't read
#     the other's env files or folder, while it can read its own folder;
#   - the README's command prints the first administrator's setup link;
#   - a second run reports no changes, and a wrong or missing checksum is
#     refused.
#
# The container (wrought-test-ingotyard, privileged for systemd's sandboxing)
# is removed afterwards; the image (hammerwright-ingotyard-test:26.04) is kept
# as a build cache. Nothing listens on the host. Needs Docker and network
# access (Ubuntu's and Caddy's package repositories, PyPI). Never skips
# (D015). Build the engine first:
#
#   cargo build -q -p engine-cli --features app
#   scripts/check-ingotyard.sh
#
#   HAMMERWRIGHT_ENGINE  the engine binary (target/debug/engine)
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
NAME=wrought-test-ingotyard
IMAGE=hammerwright-ingotyard-test:26.04
WORK="$ROOT/target/check-ingotyard"
ENGINE_SRC="${HAMMERWRIGHT_ENGINE:-$ROOT/target/debug/engine}"

fail_setup() {
  echo "check-ingotyard: $*" >&2
  exit 2
}
command -v docker >/dev/null 2>&1 || fail_setup "needs docker"
[ -x "$ENGINE_SRC" ] ||
  fail_setup "no engine at $ENGINE_SRC: run cargo build -p engine-cli --features app first"
case "$(uname -m)" in
  x86_64) TARGET=x86_64-unknown-linux-gnu ;;
  aarch64) TARGET=aarch64-unknown-linux-gnu ;;
  *) fail_setup "unsupported processor $(uname -m)" ;;
esac

cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
# HAMMERWRIGHT_INGOTYARD_KEEP=1 keeps the container after a failure, to look
# inside (docker exec -it wrought-test-ingotyard bash); remove it by hand.
keep_on_fail() { [ "${HAMMERWRIGHT_INGOTYARD_KEEP:-0}" = 1 ] && trap - EXIT INT TERM; }
trap cleanup EXIT INT TERM
cleanup

# A release archive laid out as scripts/release.sh makes them: one top
# folder holding `engine` (debug information stripped to keep it small).
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHIVE_NAME="hammerwright-$VERSION-app-$TARGET"
rm -rf "$WORK"
mkdir -p "$WORK/stage/$ARCHIVE_NAME"
objcopy --strip-debug "$ENGINE_SRC" "$WORK/stage/$ARCHIVE_NAME/engine"
cp LICENSE LICENSE-MIT LICENSE-APACHE "$WORK/stage/$ARCHIVE_NAME/"
tar -C "$WORK/stage" -cf - "$ARCHIVE_NAME" | gzip -1 >"$WORK/$ARCHIVE_NAME.tar.gz"
rm -rf "$WORK/stage"
SUM=$(sha256sum "$WORK/$ARCHIVE_NAME.tar.gz" | cut -d' ' -f1)

# An Ubuntu LTS image that boots systemd, with what cloud-init's packages
# list adds (git, python3-venv) and cloud-init itself for the schema check.
docker build -q -t "$IMAGE" - >/dev/null <<'EOF'
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus \
      cloud-init python3 python3-venv python3-yaml git ca-certificates curl \
      openssl >/dev/null \
 && rm -rf /var/lib/apt/lists/* \
 && systemctl mask cloud-init.service cloud-init-local.service \
      cloud-config.service cloud-final.service systemd-resolved.service \
      getty.target console-getty.service >/dev/null 2>&1 || true
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF

docker run -d --name "$NAME" --privileged --cgroupns=private \
  --tmpfs /run --tmpfs /run/lock --tmpfs /tmp:exec "$IMAGE" >/dev/null
ct() { docker exec -i "$NAME" "$@"; }
i=0
until ct systemctl is-system-running --wait >/dev/null 2>&1 ||
  [ "$(ct systemctl is-system-running 2>/dev/null)" = degraded ]; do
  i=$((i + 1))
  [ "$i" -le 60 ] || fail_setup "systemd did not start in the container"
  sleep 1
done

n=0
ok() { n=$((n + 1)); echo "ok $n - $*"; }
fail() {
  echo "not ok - $*" >&2
  ct sh -c 'systemctl --no-pager --failed; journalctl --no-pager -n 30 -u "hammerwright-*"' 2>&1 | cut -c1-300 >&2 || true
  keep_on_fail
  exit 1
}

# The cloud-init file against cloud-init's schema.
docker cp deploy/ingotyard/cloud-init/user-data.yml "$NAME:/root/user-data.yml"
ct cloud-init schema --config-file /root/user-data.yml >"$WORK/schema.log" 2>&1 ||
  { cat "$WORK/schema.log" >&2; fail "user-data.yml is not valid cloud-config"; }
ok "cloud-init/user-data.yml is valid ($(ct cloud-init --version 2>&1 | tail -1))"

# The repository's deploy/ folder where ingotyard-apply would have cloned it,
# and the user data's script and its pinned ansible-core.
ct mkdir -p /opt/ingotyard/hammerwright /root/release
docker cp deploy "$NAME:/opt/ingotyard/hammerwright/deploy"
docker cp "$WORK/$ARCHIVE_NAME.tar.gz" "$NAME:/root/release/"
ct python3 -I -c '
import yaml
d = yaml.safe_load(open("/root/user-data.yml"))
for f in d["write_files"]:
    if f["path"] == "/usr/local/sbin/ingotyard-apply":
        open(f["path"], "w").write(f["content"])
'
ct chmod 0755 /usr/local/sbin/ingotyard-apply
ct mkdir -p /etc/ingotyard
ct sh -c 'cat > /etc/ingotyard/inventory.yml' <<EOF
hammerwright:
  hosts:
    localhost:
      ansible_connection: local
      ansible_python_interpreter: /usr/bin/python3
  vars:
    hammerwright_release_archive: /root/release/$ARCHIVE_NAME.tar.gz
    hammerwright_release_sha256: "$SUM"
    hammerwright_caddy_local_ca: true
    hammerwright_sites:
      - { name: alpha, domain: alpha.test, port: 4401, preset: cms }
      - { name: beta-two, domain: beta-two.test, port: 4402, preset: cms }
EOF

apply() { ct env ANSIBLE_NOCOLOR=1 ANSIBLE_FORCE_COLOR=0 /usr/local/sbin/ingotyard-apply "$@"; }
recap() { sed -n 's/^localhost *: *//p' "$1"; }

apply >"$WORK/run1.log" 2>&1 || { tail -n 40 "$WORK/run1.log" >&2; fail "the first run failed"; }
ok "the role ran: $(recap "$WORK/run1.log")"
if grep -nE 'ENGINE_SECRET_KEY|postgres://[^ ]*:[^ ]*@' "$WORK/run1.log" >&2; then
  fail "a secret is in the run's output"
fi
ok "no secret in the run's output"

# Both sites through Caddy over HTTPS, trusting only Caddy's local CA.
CA=/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt
get() {
  ct curl -sS -o /dev/null -w '%{http_code}' --max-time 20 --cacert "$CA" \
    --resolve "$1:443:127.0.0.1" "https://$1$2" 2>&1 || true
}
i=0
until ct test -s "$CA" && [ "$(get alpha.test /)" = 200 ]; do
  i=$((i + 1))
  [ "$i" -le 30 ] || fail "alpha.test / answers $(get alpha.test /)"
  sleep 1
done
for site in alpha beta-two; do
  code=$(get "$site.test" /)
  [ "$code" = 200 ] || fail "$site.test / answers $code"
  code=$(get "$site.test" /admin)
  case "$code" in 2* | 3*) ;; *) fail "$site.test /admin (the engine) answers $code" ;; esac
  ct systemctl is-active --quiet "hammerwright-site@$site.service" ||
    fail "$site's engine did not start"
  ok "$site.test answers over HTTPS through Caddy (/ 200, /admin $code from its engine)"
done
hsts=$(ct curl -sS -D - -o /dev/null --cacert "$CA" --resolve alpha.test:443:127.0.0.1 https://alpha.test/ |
  tr -d '\r' | grep -i '^strict-transport-security:' || true)
[ -n "$hsts" ] || fail "no security headers from front-door.caddy"
ok "front-door.caddy's headers are on ($hsts)"

# Each site's secrets are root's, and one site's user can't read the other's.
for site in alpha beta-two; do
  for f in "$site.env" "$site.owner.env"; do
    m=$(ct stat -c '%a %U %G' "/etc/hammerwright/sites/$f")
    [ "$m" = "600 root root" ] || fail "/etc/hammerwright/sites/$f is $m"
  done
done
ok "the env files are root's, mode 0600"
as() { u=$1; shift; ct runuser -u "hammerwright-$u" -- "$@" >/dev/null 2>&1; }
as alpha ls /srv/hammerwright/alpha || fail "alpha can't read its own folder"
as beta-two ls /srv/hammerwright/beta-two || fail "beta-two can't read its own folder"
for pair in "alpha beta-two" "beta-two alpha"; do
  set -- $pair
  ! as "$1" cat "/etc/hammerwright/sites/$2.env" || fail "$1 read $2.env"
  ! as "$1" cat "/etc/hammerwright/sites/$2.owner.env" || fail "$1 read $2.owner.env"
  ! as "$1" ls "/srv/hammerwright/$2" || fail "$1 listed $2's folder"
  ! as "$1" cat "/srv/hammerwright/$2/site.toml" || fail "$1 read $2's site.toml"
done
ok "neither site's user can read the other's env files or folder"

# The new sites' addresses come from their domains; a later run keeps a
# hand-made change. beta-two's database and logins take `_` for `-`.
for site in alpha beta-two; do
  ct grep -qx "base_url = \"https://$site.test\"" "/srv/hammerwright/$site/site.toml" ||
    fail "$site's base_url is not https://$site.test"
done
ct sed -i 's|^base_url = .*|base_url = "https://www.alpha.test"|' /srv/hammerwright/alpha/site.toml
dbs=$(ct runuser -u postgres -- psql -X -tAc \
  "SELECT string_agg(datname, ' ' ORDER BY datname) FROM pg_database WHERE datname IN ('alpha', 'alpha_users', 'beta_two', 'beta_two_users')")
[ "$dbs" = "alpha alpha_users beta_two beta_two_users" ] || fail "site databases: '$dbs'"
logins=$(ct runuser -u postgres -- psql -X -tAc \
  "SELECT count(*) FROM pg_roles WHERE rolname IN ('beta_two_owner', 'beta_two_app',
     'beta_two_users_owner', 'beta_two_users_app')")
[ "$logins" = 4 ] || fail "beta-two's logins: $logins of 4"
# A new site's accounts are in its users database, and only there.
for d in alpha beta_two; do
  at=$(ct runuser -u postgres -- psql -X -d "$d" -tAc "SELECT to_regclass('engine_users') IS NULL")
  at=$at$(ct runuser -u postgres -- psql -X -d "${d}_users" -tAc "SELECT to_regclass('engine_users') IS NOT NULL")
  [ "$at" = tt ] || fail "$d: the accounts are not in ${d}_users alone"
done
ok "base_url set from the domain; beta-two's databases and logins are beta_two*; accounts in the users databases"

# A second run changes nothing.
apply >"$WORK/run2.log" 2>&1 || { tail -n 40 "$WORK/run2.log" >&2; fail "the second run failed"; }
r=$(recap "$WORK/run2.log")
case "$r" in *" changed=0 "*" failed=0 "*) ;; *)
  grep -B1 -E '^changed:' "$WORK/run2.log" | head -20 >&2
  fail "the second run changed something: $r" ;;
esac
ok "a second run changes nothing: $r"

# The README's first administrator: a single-use setup link, made by hand as
# the site's user with its secrets (no account or password from the role).
link=$(ct systemd-run --wait --pipe --collect --quiet \
  -p User=hammerwright-alpha -p Group=hammerwright-alpha \
  -p EnvironmentFile=/etc/hammerwright/sites/alpha.env \
  -p Environment=ENGINE_SITE_ID=alpha -p WorkingDirectory=/srv/hammerwright/alpha \
  /usr/local/bin/engine user create --site /srv/hammerwright/alpha --email admin@alpha.test 2>&1) ||
  { echo "$link" | tail -n 5 >&2; fail "engine user create failed"; }
printf '%s' "$link" | grep -qE '/[^ ]*setup[^ ]*' || { echo "$link" | tail -n 5 >&2; fail "no setup link printed"; }
ok "the README's command prints the first administrator's setup link"
ct grep -qx 'base_url = "https://www.alpha.test"' /srv/hammerwright/alpha/site.toml ||
  fail "a later run changed alpha's hand-made base_url"

# A wrong or missing checksum is refused, before anything is unpacked.
ct cp /usr/local/bin/engine /root/engine.before
for bad in 0000000000000000000000000000000000000000000000000000000000000000 ""; do
  if apply -e "hammerwright_release_sha256=$bad" >"$WORK/bad.log" 2>&1; then
    fail "a run with checksum '$bad' succeeded"
  fi
  grep -qE 'SHA-256|hammerwright_release_sha256' "$WORK/bad.log" ||
    { tail -n 20 "$WORK/bad.log" >&2; fail "checksum '$bad' failed for another reason"; }
done
ct cmp -s /usr/local/bin/engine /root/engine.before || fail "a refused run changed the engine"
ok "a wrong or missing checksum is refused"

echo "check-ingotyard: all $n checks passed"
