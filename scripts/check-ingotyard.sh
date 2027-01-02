#!/bin/sh
# The Ingotyard role and cloud-init file (deploy/ingotyard; roadmap item 13;
# DECISIONS.md, "Ingotyard: an Ansible role and cloud-init for Ubuntu LTS").
# In a throwaway container of the distribution running systemd (the same
# checks on each; Ubuntu 26.04 unless told otherwise):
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
#   - both sites run inside the sites' slice, which has the planned memory
#     limit and no swap; the supervisor runs as its own user without
#     capabilities, and may set a site's properties and nothing else;
#   - a second run reports no changes and restarts nothing, and a wrong or
#     missing checksum is refused, as is another version of the distribution;
#   - a host set up before the slice gets its limits before its running site
#     restarts, a host.toml made by hand is kept, and new settings in the
#     inventory reach the limits;
#   - this distribution's systemd accepts every unit in deploy/systemd;
#   - every engine migration is applied on the distribution's PostgreSQL;
#   - the engine refuses to publish at the storage floor (D033);
#   - on Rocky Linux: firewalld has the web ports open, Caddy is the pinned
#     release and no package's, and the SELinux rules are in the machine's
#     policy and give each file and port its label. A container has no
#     SELinux of its own, so that the sites run with it enforcing is printed
#     as skipped.
#
# The container (wrought-test-ingotyard, or that with -debian or -rocky, so
# all can run at once; privileged for systemd's sandboxing)
# is removed afterwards; the image (hammerwright-ingotyard-test:<version>) is kept
# as a build cache. Nothing listens on the host. Needs Docker and network
# access (the distribution's and Caddy's package repositories, GitHub, PyPI). Nothing
# a container can check is skipped (D015). Build the engine first:
#
#   cargo build -q -p engine-cli --features app
#   scripts/check-ingotyard.sh [ubuntu|debian|rocky]
#
#   HAMMERWRIGHT_ENGINE  the engine binary (target/debug/engine)
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
DISTRO="${1:-ubuntu}"
# OTHER: a version the role must refuse, and the file that names the version.
# FAST: what package installs are preloaded with (the image's comment below).
FAST=LD_PRELOAD=libeatmydata.so
case "$DISTRO" in
  ubuntu)
    BASE=ubuntu:26.04 NAME=wrought-test-ingotyard
    OTHER='s/26\.04/26.10/g' OTHER_FILES="/etc/os-release /etc/lsb-release" ;;
  debian)
    BASE=debian:13 NAME=wrought-test-ingotyard-debian
    OTHER='s/13/12/g' OTHER_FILES="/etc/os-release /etc/debian_version" ;;
  rocky)
    # Rocky has no libeatmydata; rpm syncs far less than dpkg.
    BASE=rockylinux/rockylinux:10 NAME=wrought-test-ingotyard-rocky FAST=
    OTHER='s/10/9/g' OTHER_FILES="/etc/os-release /etc/rocky-release" ;;
  *) echo "usage: scripts/check-ingotyard.sh [ubuntu|debian|rocky]" >&2; exit 2 ;;
esac
IMAGE="hammerwright-ingotyard-test:${BASE#*:}"
WORK="$ROOT/target/$NAME"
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
# inside (docker exec -it <container> bash); remove it by hand.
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

# An image of the distribution that boots systemd, with cloud-init itself for
# the schema check. What the user data installs comes later, from its own list.
# libeatmydata turns fsync into nothing for package installs here and in the
# runs below: dpkg syncs every step, which takes many minutes on a busy disk
# and protects nothing in a container that is thrown away. Services don't get
# it. The base images' policy-rc.d goes: it stops packages from starting and
# reloading services, which they do on a server (polkitd's reloads the
# message bus, and polkit can't start before that).
if [ "$DISTRO" = rocky ]; then
  # With the SELinux policy, which every Rocky server has, and firewalld,
  # which an installed one has and a cloud image may lack.
  docker build -q -t "$IMAGE" --build-arg BASE="$BASE" - >/dev/null <<'EOF'
ARG BASE
FROM $BASE
RUN dnf -qy --setopt=install_weak_deps=False install systemd dbus-broker \
      cloud-init python3 python3-pyyaml curl openssl diffutils findutils \
      procps-ng firewalld selinux-policy-targeted >/dev/null \
 && dnf -q clean all \
 && systemctl enable firewalld.service >/dev/null 2>&1 \
 && systemctl mask cloud-init.service cloud-init-local.service \
      cloud-init-main.service cloud-init-network.service \
      cloud-config.service cloud-final.service systemd-resolved.service \
      getty.target console-getty.service >/dev/null 2>&1
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF
else
  docker build -q -t "$IMAGE" --build-arg BASE="$BASE" - >/dev/null <<'EOF'
ARG BASE
FROM $BASE
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends libeatmydata1 >/dev/null \
 && export LD_PRELOAD=libeatmydata.so \
 && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus \
      cloud-init python3 python3-yaml ca-certificates curl openssl \
      >/dev/null \
 && rm -rf /var/lib/apt/lists/* /usr/sbin/policy-rc.d \
 && systemctl mask cloud-init.service cloud-init-local.service \
      cloud-config.service cloud-final.service systemd-resolved.service \
      getty.target console-getty.service >/dev/null 2>&1 || true
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF
fi

docker run -d --name "$NAME" --privileged --cgroupns=private \
  --tmpfs /run --tmpfs /run/lock --tmpfs /tmp:exec "$IMAGE" >/dev/null
ct() { docker exec -i "$NAME" "$@"; }
# Nothing enters the container before its systemd has started a service: a
# `docker exec` lands in the root cgroup, and while a process is there the
# kernel refuses systemd the controllers. It doesn't ask again, and the sites'
# slice would have no limits. `docker top` looks from outside.
i=0
until docker top "$NAME" 2>/dev/null | grep -q systemd-journal; do
  i=$((i + 1))
  [ "$i" -le 60 ] || fail_setup "systemd did not start in the container"
  sleep 1
done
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

# A glibc build needs the container's glibc to be as new as the one it was
# linked with (releases are static and don't).
docker cp -q "$WORK/$ARCHIVE_NAME.tar.gz" "$NAME:/root/engine.tar.gz"
ct sh -c 'tar -xzf /root/engine.tar.gz -C /root --strip-components=1 && /root/engine --version' >"$WORK/engine.log" 2>&1 ||
  { tail -n 5 "$WORK/engine.log" >&2; fail_setup "$ENGINE_SRC does not run on $BASE"; }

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
# `package_update` and `packages`, as cloud-init does them: one install of
# the whole list, which fails if the system lacks a name in it.
packages=$(ct python3 -I -c '
import yaml
print(*yaml.safe_load(open("/root/user-data.yml"))["packages"])')
case "$DISTRO" in
  rocky) install="dnf -qy install $packages" ;;
  *) install="apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq $packages" ;;
esac
ct env $FAST sh -c "$install" >"$WORK/packages.log" 2>&1 ||
  { tail -n 10 "$WORK/packages.log" >&2; fail "the user data's packages don't install on $BASE"; }
ok "the user data's packages install: $packages"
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
    hammerwright_host_settings:
      supervisor: { cpu_weight: 200 }
      sites:
        beta-two: { engine_idle_exit_seconds: 86400 }
    hammerwright_sites:
      - { name: alpha, domain: alpha.test, port: 4401, preset: cms }
      - { name: beta-two, domain: beta-two.test, port: 4402, preset: cms }
EOF

apply() { ct env $FAST ANSIBLE_NOCOLOR=1 ANSIBLE_FORCE_COLOR=0 /usr/local/sbin/ingotyard-apply "$@"; }
recap() { sed -n 's/^localhost *: *//p' "$1"; }

apply >"$WORK/run1.log" 2>&1 || { tail -n 40 "$WORK/run1.log" >&2; fail "the first run failed"; }
ok "the role ran on $BASE: $(recap "$WORK/run1.log")"
case "$DISTRO" in
  rocky) versions="$(ct rpm -q --qf '%{NAME} %{VERSION}-%{RELEASE}, ' systemd postgresql18-server)caddy $(ct /usr/local/bin/caddy version)" ;;
  *) versions=$(ct dpkg-query -W -f '${Package} ${Version}, ' systemd postgresql caddy) ;;
esac
ok "installed: ${versions%, }"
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
  # The first request starts the engine, which on a busy disk can take
  # longer than Caddy waits (a 503). Its socket holds a request until the
  # engine serves, so one readiness request (D049) waits for the start; 90 s
  # is systemd's own default limit for a start.
  port=4401 && [ "$site" = alpha ] || port=4402
  code=$(ct curl -sS -o /dev/null -w '%{http_code}' --max-time 90 "http://127.0.0.1:$port/_engine/ready" 2>&1 || true)
  [ "$code" = 200 ] || fail "$site's engine is not ready: $code"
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
  "SELECT string_agg(datname, ' ' ORDER BY datname) FROM pg_database WHERE datname IN ('alpha', 'beta_two')")
[ "$dbs" = "alpha beta_two" ] || fail "site databases: '$dbs', not 'alpha beta_two'"
logins=$(ct runuser -u postgres -- psql -X -tAc \
  "SELECT count(*) FROM pg_roles WHERE rolname IN ('beta_two_owner', 'beta_two_app')")
[ "$logins" = 2 ] || fail "beta-two's logins: $logins of 2"
ok "base_url set from the domain; beta-two's database and logins are beta_two*"

# Every migration the engine has, on this PostgreSQL.
ct sh -c '
  set -a; . /etc/hammerwright/sites/alpha.env; . /etc/hammerwright/sites/alpha.owner.env; set +a
  cd /srv/hammerwright/alpha && /usr/local/bin/engine migrate --status' >"$WORK/migrations.log" 2>&1 ||
  { tail -n 5 "$WORK/migrations.log" >&2; fail "engine migrate --status failed"; }
! grep -w pending "$WORK/migrations.log" >&2 || fail "migrations are pending"
v=$(grep -cw applied "$WORK/migrations.log" || true)
[ "$v" -gt 0 ] || fail "engine migrate --status lists no migration"
ok "all $v of the engine's migrations are applied on PostgreSQL $(ct runuser -u postgres -- psql -X -tAc 'SHOW server_version')"

# The sites' slice: both engines in it, under the limits the engine plans for
# this machine and its host.toml.
CG=/sys/fs/cgroup/hammerwright.slice/hammerwright-sites.slice
planned() { ct /usr/local/bin/engine host slice | sed -n 's/^MemoryMax=\([0-9]*\)M$/\1/p' | sed -n "$1p"; }
# The slice's limits in force are the planned ones (the plan's first
# MemoryMax= is the slice's, the second a site's ceiling).
check_limits() {
  slice=$(planned 1) ceiling=$(planned 2)
  [ -n "$slice" ] && [ -n "$ceiling" ] || fail "engine host slice printed no plan"
  v=$(ct cat "$CG/memory.max" 2>&1) || fail "the slice has no memory limit to read: $v"
  [ "$v" = "$((slice * 1048576))" ] || fail "the slice's memory.max is $v, planned ${slice}M"
  v=$(ct cat "$CG/memory.swap.max")
  [ "$v" = 0 ] || fail "the slice's memory.swap.max is $v, not 0"
  for f in pids.max cpu.max; do
    v=$(ct cat "$CG/$f")
    case "$v" in '' | max*) fail "the slice has no limit in $f ('$v')" ;; esac
  done
  for site in "$@"; do
    u="hammerwright-site@$site.service"
    ct grep -q . "$CG/$u/cgroup.procs" || fail "$site's engine is not in the sites' slice"
    v=$(ct cat "$CG/$u/memory.max")
    [ "$v" = "$((ceiling * 1048576))" ] || fail "$site's memory.max is $v, planned ${ceiling}M"
  done
}
check_limits alpha beta-two
ok "both sites run in the sites' slice: ${slice}M and no swap together, ${ceiling}M each"
ct grep -qx 'cpu_weight = 200' /etc/hammerwright/host.toml || fail "host.toml lacks the inventory's cpu_weight"
ct sh -c 'grep -A1 -Fx "[sites.beta-two]" /etc/hammerwright/host.toml | grep -qx "engine_idle_exit_seconds = 86400"' ||
  fail "host.toml lacks the inventory's [sites.beta-two]"
ok "host.toml has the inventory's settings"

# The supervisor: its user, no capabilities, and polkit's one grant. With
# cpu_weight = 200 in the inventory, a site's weight of 200 can only have
# come from the supervisor.
SUP=hammerwright-supervisor
sup_runs() {
  ct systemctl is-active --quiet "$SUP" && ct systemctl is-enabled --quiet "$SUP" ||
    fail "the supervisor is not running and enabled"
  pid=$(ct systemctl show -P MainPID "$SUP")
  u=$(ct stat -c '%U %G' "/proc/$pid")
  [ "$u" = "$SUP $SUP" ] || fail "the supervisor runs as $u"
  ct grep -qE '^CapEff:[[:space:]]+0+$' "/proc/$pid/status" || fail "the supervisor has capabilities"
}
sup_runs
id=$(ct getent passwd "$SUP" | cut -d: -f3,7)
[ "${id%%:*}" -lt 1000 ] && case "$id" in *nologin | *false) ;; *) false ;; esac ||
  fail "$SUP is no system user without a login shell ($id)"
[ "$(ct id -Gn "$SUP")" = "$SUP" ] || fail "$SUP is in other groups: $(ct id -Gn "$SUP")"
! ct grep -rqs "$SUP" /etc/sudoers /etc/sudoers.d || fail "$SUP is in sudoers"
ok "the supervisor runs as $SUP (uid ${id%%:*}), its own group only, no capabilities, no sudo"
# It looks every 2 s, and after a refused change waits 2 s, doubling: 20 s
# is ten looks, or three refused tries.
i=0
until [ "$(ct systemctl show -P CPUWeight hammerwright-site@alpha.service)" = 200 ]; do
  i=$((i + 1))
  [ "$i" -le 20 ] || { ct journalctl --no-pager -n 10 -o cat -u "$SUP" >&2; fail "the supervisor set no CPUWeight=200 on alpha"; }
  sleep 1
done
as_sup() { ct runuser -u "$SUP" -- systemctl --no-ask-password "$@" >/dev/null 2>&1; }
as_sup set-property --runtime hammerwright-site@alpha.service CPUWeight=200 ||
  fail "polkit refuses the supervisor's user a site's property"
! as_sup stop hammerwright-site@alpha.service || fail "the supervisor's user may stop a site"
! as_sup set-property --runtime caddy.service CPUWeight=200 || fail "the supervisor's user may change caddy.service"
ok "the supervisor set a site's CPUWeight; its user may not stop a site or change another unit"
if ct sh -c "cat $CG/memory.pressure" 2>/dev/null | grep -q '^some avg10='; then
  ok "the supervisor has pressure readings (PSI) of the slice"
else
  echo "skip - pressure readings: this kernel gives the container no memory.pressure (PSI off)"
fi

# Rocky Linux: the firewall, Caddy's hold, and SELinux as far as a container
# shows it.
if [ "$DISTRO" = rocky ]; then
  for when in "" --permanent; do
    v=$(ct firewall-cmd $when --list-services)
    for s in http https http3; do
      case " $v " in *" $s "*) ;; *) fail "firewalld ${when:-now} lacks $s: $v" ;; esac
    done
  done
  ok "firewalld is running with http, https and http3 open, now and after a restart"
  case "$(ct /usr/local/bin/caddy version)" in v2.11.8*) ;; *) fail "Caddy is not 2.11.8" ;; esac
  ! ct rpm -qf /usr/local/bin/caddy >/dev/null 2>&1 || fail "a package owns Caddy, so an update can move it"
  ! ct rpm -q caddy >/dev/null 2>&1 || fail "a caddy package is installed"
  ok "Caddy is the pinned 2.11.8 and no package's"
  label() {
    v=$(ct matchpathcon -n "$1")
    [ "$v" = "system_u:object_r:$2:s0" ] || fail "SELinux's label for $1 is $v, not $2"
  }
  label /usr/local/bin/engine bin_t
  label /usr/local/bin/caddy httpd_exec_t
  label /etc/caddy/Caddyfile httpd_config_t
  label /var/lib/caddy/.local httpd_var_lib_t
  label /srv/hammerwright/alpha/public/index.html httpd_sys_content_t
  ct semanage port -l -n | grep -E '^http_port_t +tcp ' >"$WORK/ports.txt"
  for port in 4401 4402; do
    grep -qw "$port" "$WORK/ports.txt" || fail "SELinux has no http_port_t label for port $port"
  done
  ct semanage boolean -l -n >"$WORK/booleans.txt"
  grep -qE '^httpd_can_network_relay +\(on +, +on\)' "$WORK/booleans.txt" ||
    fail "SELinux's httpd_can_network_relay is off"
  grep -qE '^httpd_can_network_connect +\(off +, +off\)' "$WORK/booleans.txt" ||
    fail "SELinux lets Caddy connect anywhere"
  ct grep -qx 'SELINUX=enforcing' /etc/selinux/config || fail "/etc/selinux/config no longer says enforcing"
  ! ct semanage export | grep '^permissive -a' >&2 || fail "a domain was made permissive"
  ok "the SELinux rules are in the policy: labels, the sites' ports, one boolean; the configured mode is still enforcing"
  echo "skip - SELinux enforcing: a container has none of its own, so nothing here ran under these rules (scripts/check-ingotyard-vm.sh rocky does)"
fi

# A second run changes nothing and restarts nothing.
invocations() {
  ct systemctl show -p Id -p InvocationID hammerwright-site@alpha.service hammerwright-site@beta-two.service \
    hammerwright-site@alpha.socket hammerwright-site@beta-two.socket "$SUP.service" caddy.service
}
invocations >"$WORK/before.txt"
apply >"$WORK/run2.log" 2>&1 || { tail -n 40 "$WORK/run2.log" >&2; fail "the second run failed"; }
r=$(recap "$WORK/run2.log")
case "$r" in *" changed=0 "*" failed=0 "*) ;; *)
  grep -B1 -E '^changed:' "$WORK/run2.log" | head -20 >&2
  fail "the second run changed something: $r" ;;
esac
invocations >"$WORK/after.txt"
diff "$WORK/before.txt" "$WORK/after.txt" >&2 || fail "the second run restarted a unit"
ok "a second run changes nothing and restarts nothing: $r"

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

# Another version of the distribution is refused.
for f in $OTHER_FILES; do
  ct sh -c "[ ! -e $f ] || { cat $f >/root/\$(basename $f).before; sed '$OTHER' /root/\$(basename $f).before >$f; }"
done
if apply >"$WORK/other.log" 2>&1; then fail "the role ran on another version"; fi
grep -q 'is not supported' "$WORK/other.log" ||
  { tail -n 20 "$WORK/other.log" >&2; fail "another version failed for another reason"; }
for f in $OTHER_FILES; do
  ct sh -c "[ ! -e $f ] || cat /root/\$(basename $f).before >$f"
done
ok "another version is refused: $(grep -oE '(Ubuntu|Debian|Rocky) [0-9.]+ +on [a-z0-9_]+ is not supported' "$WORK/other.log" | head -1)"

# Every shipped unit, also those the role does not install, read by this
# distribution's systemd: no setting it doesn't know or can't parse. (Units
# they need that are not on this machine are not counted.)
ct sh -c '
  mkdir /root/units && cp /opt/ingotyard/hammerwright/deploy/systemd/hammerwright-* /root/units/
  cd /root/units && for u in *.service *.socket *.timer *.slice; do
    systemd-analyze verify --man=no "./$u" 2>&1 || true
  done' >"$WORK/units.log"
if grep -iE 'unknown|failed to parse|invalid|ignoring|deprecated|not supported' "$WORK/units.log" | sort -u | head -20 | grep . >&2; then
  fail "systemd does not accept a unit in deploy/systemd"
fi
ok "$(ct systemctl --version | head -1) accepts every unit in deploy/systemd"

# A host set up before the role had the slice: no slice unit, limits or
# supervisor, a site running without a limit, and a host.toml made by hand.
# A drop-in writes down the slice's limit at the moment alpha's engine starts.
ct systemctl disable --now --quiet "$SUP"
ct systemctl stop hammerwright-site@alpha.service hammerwright-site@beta-two.service hammerwright-sites.slice
ct sh -c '
  cd /etc/systemd/system
  rm -rf hammerwright-sites.slice hammerwright-supervisor.service hammerwright*.d/50-reserve.conf \
    hammerwright*.d/50-ceiling.conf /etc/polkit-1/rules.d/50-hammerwright-supervisor.rules \
    /run/hammerwright-supervisor /var/lib/hammerwright/started /var/lib/hammerwright/supervisor-started
  userdel hammerwright-supervisor
  printf "[auth]\npasswords = \"forbid\"\n" >/etc/hammerwright/host.toml
  mkdir -p hammerwright-site@alpha.service.d
  printf "[Service]\nExecStartPre=+/bin/sh -c \"cat %s/memory.max >/root/limit-at-start\"\n" "$1" \
    >hammerwright-site@alpha.service.d/90-check.conf
  systemctl daemon-reload
  systemctl start hammerwright-site@alpha.service' sh "$CG"
[ "$(ct cat /root/limit-at-start)" = max ] || fail "the host made to look old has a limit already"
started=$(ct systemctl show -P InvocationID hammerwright-site@alpha.service)
if apply >"$WORK/byhand.log" 2>&1; then fail "a run replaced a host.toml made by hand"; fi
grep -q 'was not written by this role' "$WORK/byhand.log" ||
  { tail -n 20 "$WORK/byhand.log" >&2; fail "settings beside a hand-made host.toml failed for another reason"; }
ok "inventory settings beside a host.toml made by hand are refused"
apply -e '{"hammerwright_host_settings": {}}' >"$WORK/run3.log" 2>&1 ||
  { tail -n 40 "$WORK/run3.log" >&2; fail "the run on an older host failed"; }
check_limits alpha
[ "$(ct systemctl show -P InvocationID hammerwright-site@alpha.service)" != "$started" ] ||
  fail "alpha's running engine was not restarted into its new unit"
v=$(ct cat /root/limit-at-start)
[ "$v" = "$((slice * 1048576))" ] || fail "alpha restarted before the limits were in place (memory.max $v)"
ct grep -qx 'passwords = "forbid"' /etc/hammerwright/host.toml || fail "a run changed the hand-made host.toml"
sup_runs
ok "an older host gets its limits (${slice}M) before its site restarts, and keeps its own host.toml"

# New settings in the inventory reach the limits: 3 GiB kept for the host.
ct rm /etc/hammerwright/host.toml
apply -e '{"hammerwright_host_settings": {"reserve": {"memory": "3G"}}}' >"$WORK/run4.log" 2>&1 ||
  { tail -n 40 "$WORK/run4.log" >&2; fail "the run with a new reserve failed"; }
check_limits alpha
total=$(ct sed -n 's/^MemTotal: *\([0-9]*\) kB$/\1/p' /proc/meminfo)
off=$((total / 1024 - 3072 - slice))
[ "$off" -ge -1 ] && [ "$off" -le 1 ] || fail "the sites have ${slice}M of $((total / 1024))M with 3G reserved"
ok "a reserve changed in the inventory changes the limits in force: ${slice}M"

# The storage floor: alpha's folder on a small filesystem of its own, filled
# to below the floor (a quarter of it, as it is so small).
ct systemctl stop hammerwright-site@alpha.socket hammerwright-site@alpha.service
ct sh -c '
  set -e
  d=/srv/hammerwright/alpha
  mount -t tmpfs -o size=128M,mode=0750 tmpfs /mnt
  cp -a $d/. /mnt/
  mount --move /mnt $d 2>/dev/null || { mount --bind /mnt $d; }
  chown hammerwright-alpha:hammerwright-alpha $d'
build() {
  ct systemd-run --wait --pipe --collect --quiet \
    -p User=hammerwright-alpha -p EnvironmentFile=/etc/hammerwright/sites/alpha.env \
    -p Environment=ENGINE_SITE_ID=alpha -p WorkingDirectory=/srv/hammerwright/alpha \
    /usr/local/bin/engine build --site /srv/hammerwright/alpha --output "/srv/hammerwright/alpha/$1"
}
build before >"$WORK/floor.log" 2>&1 ||
  { tail -n 5 "$WORK/floor.log" >&2; fail "a build above the storage floor failed"; }
ct sh -c 'free=$(df --output=avail -B1M /srv/hammerwright/alpha | tail -1)
  fallocate -l "$((free - 8))M" /srv/hammerwright/alpha/filler'
if build after >"$WORK/floor.log" 2>&1; then fail "a site published past the storage floor"; fi
grep -q 'storage floor reached' "$WORK/floor.log" ||
  { tail -n 5 "$WORK/floor.log" >&2; fail "the build at the storage floor failed for another reason"; }
ok "publishing is refused at the storage floor, and works above it"

echo "check-ingotyard: all $n checks passed on $BASE"
