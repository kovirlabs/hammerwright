#!/bin/sh
# One busy site can't starve its neighbours or the control room (D033;
# DECISIONS.md, "The sites' slice and the host reserve" and "The storage
# floor"). On a real systemd host, with the units as shipped: two sites,
# each its own user, database and hammerwright-site@ unit, in
# hammerwright-sites.slice, their folders on a filesystem of their own. Then
# scripts/slice/load.py, as the noisy site's user, inside the slice and under
# the memory ceiling `engine host slice` gives a site's units (D042), burns
# every CPU, takes memory until it is killed, forks until it is refused and
# fills the sites' filesystem, all at once. While it does:
#
#   - the other site answers every request: p95 and worst latency within the
#     bounds below;
#   - the slice's limits hold: its memory peak stays at memory.max, and every
#     process the kernel killed for memory, on the whole machine, was one in
#     the slice;
#   - and so does the noisy site's ceiling: the kernel killed in its unit, and
#     nothing in the neighbour's, whose engine is the same process as before;
#   - the load itself goes on to the end, whatever the kernel kills of it;
#   - the control room's state (outside the sites' filesystem) is written: a
#     lever pulled through its socket, and a synced file;
#   - the capsule (`engine control-room serve`, hammerwright-control-room as
#     shipped, outside the slice, D010/D033) answers every request within the
#     same bounds, was never restarted and lost nothing to the kernel;
#   - the engine refuses to publish past the storage floor, says so, and
#     raises the operator alert; what is published stays as it was.
#
# The PSI supervisor (D011; `engine host supervise`, its system user, unit and
# polkit rule) runs from the start. Its own phase comes last: the noisy
# site's own unit, as shipped but for its ExecStart=, burns every CPU and
# holds most of its ceiling while the quiet site has visitors. The
# supervisor must hold the noisy site back (journal, state.json and the
# site's share file), the quiet site and the capsule keep their latency
# bounds, and once the load stops the noisy site is let go again, back to
# its nominal share. Each site sees only its own share file.
#
# Last, forks with no limit but the slice's own: the host can still start
# processes, and the site answers once they are gone.
#
# The capsule listens on the checks' loopback door (D026), so the engine is
# a debug build with `fault-injection`; its unit is the shipped one less its
# WireGuard dependency (the door is all that differs: placement, weights,
# memory floor and OOM score are as shipped).
#
# Root, systemd and cgroup v2. It installs units (in /run/systemd/system),
# four users (two sites', the supervisor's hammerwright-supervisor, and the
# capsule's hammerwright-control with its sudoers drop-in), /etc/hammerwright, /srv/hammerwright (a loop mount) and
# /usr/local/bin/engine, and removes them, so it only runs on a machine made
# to be thrown away: CI, or HAMMERWRIGHT_SLICE_HOST=disposable. It refuses a
# host that has any of these already. Never skips (D015): anything missing
# is a failure. Build the engine first as yourself, then:
#
#   cargo build -q -p engine-cli --features app,fault-injection
#   sudo env "PATH=$PATH" "HAMMERWRIGHT_SLICE_HOST=$HAMMERWRIGHT_SLICE_HOST" \
#     scripts/check-slice.sh
#
# sudo may drop the caller's environment, even with -E (CI too): put any of
# these you set after `env` as well, as NAME=value.
#
#   HAMMERWRIGHT_ENGINE          the engine binary (target/debug/engine)
#   HAMMERWRIGHT_PG_URL          a PostgreSQL superuser URL (default: the
#                                wrought-test-postgres container)
#   HAMMERWRIGHT_SLICE_PORT_ROOM the capsule's loopback door (28473)
#   HAMMERWRIGHT_SLICE_SECONDS   how long the load runs (30)
#   HAMMERWRIGHT_SLICE_P95_MS    p95 of the neighbour's page under load (500)
#   HAMMERWRIGHT_SLICE_WORST_MS  its slowest request (5000)
#   HAMMERWRIGHT_SLICE_BUSY_SECONDS   the supervisor's phase: how long the
#                                noisy site is busy (60)
#   HAMMERWRIGHT_SLICE_LOOSEN_SECONDS how long it may take to be let go
#                                after (300; the default quiet period is
#                                30 s a step)
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

fail_setup() {
  echo "check-slice: $*" >&2
  exit 2
}
[ "$(id -u)" -eq 0 ] || fail_setup "run as root: sudo env \"PATH=\$PATH\" \"HAMMERWRIGHT_SLICE_HOST=\$HAMMERWRIGHT_SLICE_HOST\" $0"
[ "${CI:-}" = true ] || [ "${HAMMERWRIGHT_SLICE_HOST:-}" = disposable ] ||
  fail_setup "installs units and fills a disk: only on a throwaway machine (HAMMERWRIGHT_SLICE_HOST=disposable)"
for c in systemctl systemd-run useradd userdel setpriv psql mkfs.ext4 mount python3 curl nsenter nproc journalctl; do
  command -v "$c" >/dev/null 2>&1 || fail_setup "needs $c"
done
[ -d /run/systemd/system ] || fail_setup "systemd is not running this machine"
[ -f /sys/fs/cgroup/cgroup.controllers ] || fail_setup "needs cgroup v2"
ENGINE_SRC="${HAMMERWRIGHT_ENGINE:-$PWD/target/debug/engine}"
[ -x "$ENGINE_SRC" ] ||
  fail_setup "no engine at $ENGINE_SRC: run cargo build -p engine-cli --features app,fault-injection first (as yourself)"

NOISY=slice-noisy
QUIET=slice-quiet
SITES="$NOISY $QUIET"
PORT_NOISY="${HAMMERWRIGHT_SLICE_PORT_NOISY:-28471}"
PORT_QUIET="${HAMMERWRIGHT_SLICE_PORT_QUIET:-28472}"
PORT_ROOM="${HAMMERWRIGHT_SLICE_PORT_ROOM:-28473}"
ROOM_UNIT=hammerwright-control-room.service
ROOM_USER=hammerwright-control
ROOM_STATE=/var/lib/hammerwright/control-room
ROOM_CG=/sys/fs/cgroup/system.slice/$ROOM_UNIT
SECONDS_LOAD="${HAMMERWRIGHT_SLICE_SECONDS:-30}"
P95="${HAMMERWRIGHT_SLICE_P95_MS:-500}"
WORST="${HAMMERWRIGHT_SLICE_WORST_MS:-5000}"
BUSY_SECONDS="${HAMMERWRIGHT_SLICE_BUSY_SECONDS:-60}"
LOOSEN_SECONDS="${HAMMERWRIGHT_SLICE_LOOSEN_SECONDS:-300}"
SUP_UNIT=hammerwright-supervisor.service
SUP_RUN=/run/hammerwright-supervisor
SUP_USER=hammerwright-supervisor
POLKIT_RULE=/etc/polkit-1/rules.d/50-hammerwright-supervisor.rules
ENGINE=/usr/local/bin/engine
UNITS=/run/systemd/system
SLICE=hammerwright-sites.slice
CG="/sys/fs/cgroup/hammerwright.slice/$SLICE"
STATE=/var/lib/hammerwright/sites
WORK=/var/lib/hammerwright-slice
[ -d /etc/polkit-1/rules.d ] || fail_setup "needs polkit (polkitd): the supervisor changes sites through it"
for p in "$ENGINE" /etc/sudoers.d/hammerwright-control /etc/hammerwright /srv/hammerwright /var/lib/hammerwright "$WORK" \
  "$POLKIT_RULE" "$SUP_RUN" \
  /etc/systemd/system/hammerwright* "$UNITS"/hammerwright*; do
  [ ! -e "$p" ] || fail_setup "$p exists: this host has Hammerwright, or a run left it"
done
for s in $SITES; do
  id "hammerwright-$s" >/dev/null 2>&1 && fail_setup "user hammerwright-$s exists; not ours to remove"
done
require_free_port "$PORT_NOISY"
id "$ROOM_USER" >/dev/null 2>&1 && fail_setup "user $ROOM_USER exists; not ours to remove"
id "$SUP_USER" >/dev/null 2>&1 && fail_setup "user $SUP_USER exists; not ours to remove"
require_free_port "$PORT_QUIET"
require_free_port "$PORT_ROOM"

[ -n "${HAMMERWRIGHT_PG_URL:-}" ] || start_postgres
PG_SERVER="$(check_pg_server)"
PG_ADMIN="${HAMMERWRIGHT_PG_URL:-$PG_SERVER/wrought}"
pg() { psql "$1" -q -v ON_ERROR_STOP=1 -Atc "$2" </dev/null; }

USERS=""
DBS=""
ROOM_MADE=""
SUP_MADE=""
cleanup() {
  systemctl stop hammerwright-load.service hammerwright-forks.service 2>/dev/null || true
  for s in $SITES; do
    systemctl stop "hammerwright-site@$s.socket" "hammerwright-site@$s.service" 2>/dev/null || true
  done
  systemctl stop "$ROOM_UNIT" "$SUP_UNIT" 2>/dev/null || true
  systemctl stop "$SLICE" 2>/dev/null || true
  rm -rf "$UNITS"/hammerwright-* /run/systemd/system.control/hammerwright-* "$SUP_RUN"
  rm -f "$POLKIT_RULE"
  rm -f /etc/sudoers.d/hammerwright-control
  systemctl daemon-reload
  systemctl reset-failed 'hammerwright-*' 2>/dev/null || true
  if mountpoint -q /srv/hammerwright; then umount /srv/hammerwright; fi
  rm -rf "$WORK" /etc/hammerwright /var/lib/hammerwright "$ENGINE"
  rmdir /srv/hammerwright 2>/dev/null || true
  # `engine migrate roles` makes <name> and <name>_users.
  for d in $DBS $(for d in $DBS; do echo "${d}_users"; done); do
    pg "$PG_ADMIN" "DROP DATABASE IF EXISTS \"$d\" WITH (FORCE)" >/dev/null 2>&1 || true
    pg "$PG_ADMIN" "DROP ROLE IF EXISTS \"${d}_app\"" >/dev/null 2>&1 || true
    pg "$PG_ADMIN" "DROP ROLE IF EXISTS \"${d}_owner\"" >/dev/null 2>&1 || true
  done
  for u in $USERS; do userdel "$u" >/dev/null 2>&1 || true; done
  [ -z "$ROOM_MADE" ] || userdel "$ROOM_USER" >/dev/null 2>&1 || true
  [ -z "$SUP_MADE" ] || userdel "$SUP_USER" >/dev/null 2>&1 || true
}
# What the load did and how it ended, before cleanup removes it. The units'
# stderr (a Python traceback) and the shell's end are only in the journal.
evidence() {
  echo "== evidence" >&2
  logs "$QUIET" || true
  for f in load.log forks.log build.txt doctor.txt room.txt; do
    [ ! -f "$WORK/$f" ] || { echo "-- $f" && tail -n 40 "$WORK/$f"; } >&2
  done
  for u in hammerwright-load.service hammerwright-forks.service "$ROOM_UNIT"; do
    echo "-- journal of $u" >&2
    journalctl -q --no-pager -n 60 -u "$u" >&2 || true
  done
  echo "-- the kernel's last memory kills" >&2
  journalctl -q --no-pager -k -g "Killed process" -n 20 >&2 || true
}
# Also when a command aborts the script (set -e), so nothing is lost then.
finish() {
  status=$?
  [ "$status" -eq 0 ] || [ ! -e "$WORK/load.log" ] || evidence
  cleanup
}
trap finish EXIT
trap 'exit 130' INT TERM

FAILS=0
ok() { echo "ok: $*"; }
bad() {
  echo "FAIL: $*" >&2
  FAILS=$((FAILS + 1))
}
# expect <what> <command...>
expect() {
  what=$1
  shift
  if "$@"; then ok "$what"; else bad "$what"; fi
}
logs() { journalctl -q --no-pager -n 40 -u "hammerwright-site@$1.service" >&2; }
# A unit that has ended already is a failure, not the end of the script.
stop_unit() { systemctl stop "$1" || bad "$1 was not there to stop: it had ended"; }
as() {
  u="hammerwright-$1"
  shift
  setpriv --reuid="$u" --regid="$u" --init-groups -- "$@"
}
value() { awk -v k="$2" '$1 == k { print $2 }' "$1"; }

# Enough memory that the load's 2000 small processes fit under one site's
# ceiling, so that forks are refused at the task limit and not killed.
echo "== the slice: 4 GiB and 2000 tasks of this machine for the sites"
install -d -m 0755 "$WORK" /etc/hammerwright
install -d -m 0700 /etc/hammerwright/sites
install -m 0755 "$ENGINE_SRC" "$ENGINE"
install -m 0755 scripts/slice/load.py scripts/slice/load.sh scripts/slice/probe.py \
  scripts/slice/traffic.py "$WORK/"
total_mib=$(($(awk '/^MemTotal:/ { print $2 }' /proc/meminfo) / 1024))
pid_max=$(cat /proc/sys/kernel/pid_max)
threads_max=$(cat /proc/sys/kernel/threads-max)
tasks=$((pid_max < threads_max ? pid_max : threads_max))
echo "   the machine has $total_mib MiB of memory and $(($(awk '/^SwapTotal:/ { print $2 }' /proc/meminfo) / 1024)) MiB of swap"
[ "$total_mib" -gt 5120 ] || fail_setup "needs more than 5 GiB of memory"
cat >/etc/hammerwright/host.toml <<TOML
[reserve]
memory = "$((total_mib - 4096))M"
tasks = $((tasks - 2000))
storage = "256M"
TOML
cp deploy/systemd/hammerwright-site@.service deploy/systemd/hammerwright-site@.socket \
  "deploy/systemd/$SLICE" "$UNITS/"
systemctl daemon-reload
# Running before its drop-in is there, as on a host being upgraded.
systemctl start "$SLICE"
before="$(cat "$CG/memory.max")"
"$ENGINE" host slice --write "$UNITS"
systemctl daemon-reload
expect "daemon-reload applies the drop-in to the running slice ($before -> $(cat "$CG/memory.max"))" \
  [ "$(cat "$CG/memory.max")" -le $((4097 * 1048576)) ]
swap_max="$(cat "$CG/memory.swap.max" 2>/dev/null || echo missing)"
expect "the sites get none of the host's swap (memory.swap.max $swap_max)" [ "$swap_max" = 0 ]
# One site's ceiling, as the engine computed it for this machine: the load
# gets the same properties, whatever they are.
CEILING_CONF="$UNITS/hammerwright-site@.service.d/50-ceiling.conf"
CEILING="$(sed -n 's/^\(Memory[A-Za-z]*=[0-9A-Z]*\)$/-p \1/p' "$CEILING_CONF" | tr '\n' ' ')"
ceiling_mib="$(sed -n 's/^MemoryMax=\([0-9]*\)M$/\1/p' "$CEILING_CONF")"
[ -n "$ceiling_mib" ] || fail_setup "no MemoryMax= in $CEILING_CONF"
ceiling=$((ceiling_mib * 1048576))
expect "one site's ceiling is below the slice's limit ($ceiling_mib MiB)" \
  [ "$ceiling" -lt "$(cat "$CG/memory.max")" ]

echo "== two sites on a filesystem of their own (1 GiB)"
truncate -s 1G "$WORK/sites.img"
mkfs.ext4 -q -m 0 "$WORK/sites.img"
install -d -m 0755 /srv/hammerwright
mount -o loop "$WORK/sites.img" /srv/hammerwright
for s in $SITES; do
  u="hammerwright-$s"
  useradd --system --user-group --no-create-home --shell /usr/sbin/nologin "$u"
  USERS="$USERS $u"
  db="hw_$(echo "$s" | tr - _)_$$"
  DBS="$DBS $db"
  "$ENGINE" migrate roles --name "$db" | psql "$PG_ADMIN" -q -v ON_ERROR_STOP=1 >/dev/null
  pw_o="$(head -c 18 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  pw_a="$(head -c 18 /dev/urandom | od -An -tx1 | tr -d ' \n')"
  pg "$PG_ADMIN" "ALTER ROLE \"${db}_owner\" PASSWORD '$pw_o'"
  pg "$PG_ADMIN" "ALTER ROLE \"${db}_app\" PASSWORD '$pw_a'"
  srv="${PG_SERVER#*://}"
  srv="${srv#*@}"
  port=$PORT_NOISY
  [ "$s" = "$NOISY" ] || port=$PORT_QUIET
  env="/etc/hammerwright/sites/$s.env"
  install -m 0600 /dev/null "$env"
  {
    echo "ENGINE_DATABASE_URL=postgres://${db}_app:$pw_a@$srv/$db"
    echo "ENGINE_SECRET_KEY=$(head -c 36 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    echo "ENGINE_PUBLIC_URL=http://localhost:$port"
  } >"$env"
  dir="/srv/hammerwright/$s"
  cp -R examples/small-app "$dir"
  rm -rf "$dir/public" "$dir/.engine"
  (
    set -a
    . "$env"
    ENGINE_DATABASE_OWNER_URL="postgres://${db}_owner:$pw_o@$srv/$db"
    set +a
    "$ENGINE" migrate --site "$dir" >/dev/null
    "$ENGINE" content seed --site "$dir" >/dev/null
    "$ENGINE" build --site "$dir" >/dev/null
  )
  chown -R "$u:$u" "$dir"
  chmod 0750 "$dir"
  install -d "$UNITS/hammerwright-site@$s.socket.d"
  printf '[Socket]\nListenStream=\nListenStream=127.0.0.1:%s\n' "$port" \
    >"$UNITS/hammerwright-site@$s.socket.d/port.conf"
done
echo "== the PSI supervisor: its user, shipped unit and polkit rule, before the sites start"
# As on a host: its static system user first (twice: safe to repeat).
SUP_MADE=yes
"$ENGINE" host supervisor-user >/dev/null || fail_setup "engine host supervisor-user failed"
expect "making the supervisor's user again changes nothing" "$ENGINE" host supervisor-user
sup_uid="$(id -u "$SUP_USER")"
expect "the supervisor's user is a system user ($sup_uid) without a login shell" \
  sh -c '[ "$1" -lt 1000 ] && getent passwd "$2" | grep -qE ":/(usr/)?s?bin/nologin$"' _ "$sup_uid" "$SUP_USER"
expect "and in no group but its own ($(id -nG "$SUP_USER"))" [ "$(id -nG "$SUP_USER")" = "$SUP_USER" ]
install -m 0644 deploy/polkit/50-hammerwright-supervisor.rules "$POLKIT_RULE"
cp "deploy/systemd/$SUP_UNIT" "$UNITS/"
systemctl daemon-reload
systemctl start "$SUP_UNIT" || { journalctl -q --no-pager -n 40 -u "$SUP_UNIT" >&2; fail_setup "the supervisor did not start"; }
# A folder for each site before it starts, for its unit to bind.
for s in $SITES; do
  i=0
  until [ -d "$SUP_RUN/sites/$s" ] || [ "$i" -ge 20 ]; do
    i=$((i + 1))
    sleep 0.5
  done
  [ -d "$SUP_RUN/sites/$s" ] || { journalctl -q --no-pager -n 40 -u "$SUP_UNIT" >&2; fail_setup "the supervisor made no share folder for $s"; }
done
# The supervisor changes sites only through the system bus and the polkit
# rule. Probe that path first, with the unit's own sandbox and static user,
# so a host where it cannot work fails here with the reason rather than as
# a supervisor that never acts.
# The [Service] lines of the shipped unit that shape the process.
sup_props() {
  sed -n '/^\[Service\]/,/^\[/p' "deploy/systemd/$SUP_UNIT" |
    grep -E '^[A-Za-z]+=' |
    grep -vE '^(Type|ExecStart|Restart|RestartSec|RuntimeDirectory[A-Za-z]*)='
}
# Asks systemd for a site unit's name over the bus, as the supervisor would.
bus_probe() {
  probe_n=$((${probe_n:-0} + 1))
  set -- $(printf -- '-p %s ' "$@")
  systemd-run --wait --pipe --collect --quiet --unit "hammerwright-busprobe-$probe_n" "$@" \
    "$(command -v systemctl)" show -P Id "hammerwright-site@$QUIET.service" </dev/null 2>&1
}
props="$(sup_props)"
if out="$(bus_probe $props)" && [ "$out" = "hammerwright-site@$QUIET.service" ]; then
  ok "the supervisor's unit reaches systemd over the system bus"
else
  echo "   the probe said: $out" >&2
  echo "   -- which line of the unit cuts it off (each one left out in turn):" >&2
  for drop in $props; do
    keep="$(printf '%s\n' $props | grep -vxF "$drop")"
    r="$(bus_probe $keep | tail -n 1)"
    echo "   without $drop: $r" >&2
  done
  echo "   its user alone: $(bus_probe User=$SUP_USER Group=$SUP_USER | tail -n 1)" >&2
  echo "   the sandbox as nobody: $(bus_probe $(printf '%s\n' $props | grep -vE '^(User|Group)=') User=nobody | tail -n 1)" >&2
  echo "   -- the host" >&2
  echo "   $(grep -E '^(passwd|group):' /etc/nsswitch.conf | tr '\n' ' ')" >&2
  echo "   the supervisor's user: $(getent passwd "$SUP_USER" || echo 'not resolved')" >&2
  echo "   bus: dbus-broker $(systemctl is-active dbus-broker 2>&1), dbus $(systemctl is-active dbus 2>&1), $(dbus-daemon --version 2>/dev/null | head -n 1); $(systemctl --version | head -n 1)" >&2
  journalctl -q --no-pager -n 30 -u dbus -u dbus-broker -u polkit --since "-5min" >&2 || true
  fail_setup "the supervisor's unit cannot reach systemd over the system bus (see above): it could never change a site"
fi
if command -v pkcheck >/dev/null 2>&1; then
  sup_pid="$(systemctl show -P MainPID "$SUP_UNIT")"
  pk() {
    pkcheck --action-id org.freedesktop.systemd1.manage-units --process "$sup_pid" \
      --detail unit "$1" --detail verb "$2" >/dev/null 2>&1
  }
  pk_refused() { ! pk "$@"; }
  expect "polkit lets the supervisor set a site's properties" pk "hammerwright-site@$QUIET.service" set-property
  expect "but not start or stop it" pk_refused "hammerwright-site@$QUIET.service" start
  expect "nor set another unit's" pk_refused "$ROOM_UNIT" set-property
fi
sup_started="$(systemctl show -P InvocationID "$SUP_UNIT")"
for s in $SITES; do
  port=$PORT_NOISY
  [ "$s" = "$NOISY" ] || port=$PORT_QUIET
  systemctl start "hammerwright-site@$s.socket"
  curl -fsS --retry 30 --retry-delay 1 --retry-all-errors -o /dev/null \
    "http://127.0.0.1:$port/_engine/health" || { logs "$s"; fail_setup "$s did not start"; }
  [ -d "$CG" ] && find "$CG" -name cgroup.procs -path "*hammerwright-site@$s.service*" | grep -q . ||
    fail_setup "$s does not run in $SLICE"
  unit="$CG/hammerwright-site@$s.service"
  now="$(cat "$unit/memory.max") $(cat "$unit/memory.swap.max" 2>/dev/null || echo missing)"
  expect "$s has the ceiling and no swap ($now)" [ "$now" = "$ceiling 0" ]
  expect "$s is killed as a whole, never in part" [ "$(cat "$unit/memory.oom.group")" = 1 ]
done
# A new one for every start of the unit, whoever started it.
invocation() { systemctl show -P InvocationID "hammerwright-site@$1.service"; }
started_noisy="$(invocation "$NOISY")"
started_quiet="$(invocation "$QUIET")"

echo "== the capsule: the control room's own unit, outside the slice"
# As on a host (deploy/systemd/hammerwright-control-room.service): init, the
# sites by name, install (its user, the sites' groups, sudoers), then the unit.
ROOM_MADE=yes
"$ENGINE" control-room --state "$ROOM_STATE" init --origin "http://localhost:$PORT_ROOM" \
  --endpoint localhost:51820 --interface lo --address 127.0.0.1/24 --port "$PORT_ROOM" >/dev/null
for s in $SITES; do
  "$ENGINE" control-room --state "$ROOM_STATE" site add "$s" "/srv/hammerwright/$s" >/dev/null
done
"$ENGINE" control-room --state "$ROOM_STATE" install >/dev/null
sed '/wg-quick/d' deploy/systemd/$ROOM_UNIT >"$UNITS/$ROOM_UNIT"
expect "the capsule's unit is the shipped one but for its WireGuard dependency" \
  sh -c '! diff deploy/systemd/$1 "$2/$1" | grep "^[<>]" | grep -v wg-quick >&2' _ "$ROOM_UNIT" "$UNITS"
systemctl daemon-reload
systemctl start "$ROOM_UNIT" || { journalctl -q --no-pager -n 40 -u "$ROOM_UNIT" >&2; fail_setup "the capsule did not start"; }
ROOM_PAGE="http://127.0.0.1:$PORT_ROOM/"
curl -fsS --retry 30 --retry-delay 1 --retry-all-errors -o /dev/null "${ROOM_PAGE}health" ||
  { journalctl -q --no-pager -n 40 -u "$ROOM_UNIT" >&2; fail_setup "the capsule's door did not open"; }
journalctl -q --no-pager -u "$ROOM_UNIT" | grep -q "LOOPBACK DOOR" ||
  fail_setup "the capsule is not on the checks' loopback door: build with --features app,fault-injection"
room_pid="$(systemctl show -P MainPID "$ROOM_UNIT")"
room_cg="$(cut -d: -f3 "/proc/$room_pid/cgroup")"
expect "the capsule runs outside the sites' slice ($room_cg)" \
  [ "$room_cg" = "/system.slice/$ROOM_UNIT" ]
expect "as its own user" [ "$(stat -c %U "/proc/$room_pid")" = "$ROOM_USER" ]
expect "the capsule has its memory floor and weights (memory.low $(cat "$ROOM_CG/memory.low"))" \
  [ "$(cat "$ROOM_CG/memory.low")" = $((64 * 1048576)) -a "$(cat "$ROOM_CG/cpu.weight")" = 1000 ]
expect "the kernel never picks it for memory" [ "$(cat "/proc/$room_pid/oom_score_adj")" = -1000 ]
room_started="$(systemctl show -P InvocationID "$ROOM_UNIT")"
expect "the control room's files are outside the sites' filesystem" test -f "$STATE/$QUIET/control.key"
PAGE="http://127.0.0.1:$PORT_QUIET/updates/"
(
  set -a
  . "/etc/hammerwright/sites/$QUIET.env"
  set +a
  "$ENGINE" doctor --site "/srv/hammerwright/$QUIET"
) >"$WORK/doctor.txt"
expect "engine doctor: the slice has the planned limits" \
  sh -c '! sed -n "/^Sites. slice/,/^$/p" "$1" | grep WARNING >&2' _ "$WORK/doctor.txt"
for s in $SITES; do
  expect "engine doctor: shows the ceiling of $s" \
    grep -q "one site  *hammerwright-site@$s.service: at most $ceiling_mib MiB\$" "$WORK/doctor.txt"
done
expect "engine doctor: the sites have their own filesystem" \
  grep -q "held by  *the sites have a filesystem of their own" "$WORK/doctor.txt"
echo "   without load: $(python3 "$WORK/probe.py" "$PAGE" 3 "$P95" "$WORST")"
echo "   the capsule without load: $(python3 "$WORK/probe.py" "$ROOM_PAGE" 3 "$P95" "$WORST")"

echo "== the noisy site takes all it can for $SECONDS_LOAD s"
kills_host="$(value /proc/vmstat oom_kill)"
kills_slice="$(value "$CG/memory.events" oom_kill)"
page_before="$(curl -fsS "$PAGE" | sha256sum)"
# One unit may take half the slice's tasks: systemd gives every service a
# limit of its own (DefaultTasksMax=); the last step has none. The load has a
# site's memory ceiling, but not its OOMPolicy=kill: that would end it at the
# first kill, and it has to go on. load.sh and load.py start again whatever
# the kernel kills of it.
# shellcheck disable=SC2086 # several arguments
systemd-run -q --collect --unit=hammerwright-load --slice="$SLICE" $CEILING \
  --uid="hammerwright-$NOISY" --gid="hammerwright-$NOISY" \
  -p OOMPolicy=continue -p TasksMax=1000 -p StandardOutput="file:$WORK/load.log" \
  sh "$WORK/load.sh" "/srv/hammerwright/$NOISY"
sleep 2
probe_status=0
python3 "$WORK/probe.py" "$PAGE" "$SECONDS_LOAD" "$P95" "$WORST" >"$WORK/probe.txt" 2>&1 &
probe=$!
room_status=0
python3 "$WORK/probe.py" "$ROOM_PAGE" "$SECONDS_LOAD" "$P95" "$WORST" >"$WORK/room.txt" 2>&1 &
room_probe=$!
# What the load had reported by the last third of the window: each part must
# report more before the end.
count() { grep -c "^$1:" "$WORK/load.log" || true; }
(
  sleep $((SECONDS_LOAD - SECONDS_LOAD / 3))
  for what in memory forks disk; do count "$what" >"$WORK/late.$what"; done
) &
late=$!
# The sites' filesystem fills up.
i=0
until grep -q "^disk: refused" "$WORK/load.log"; do
  i=$((i + 1))
  [ "$i" -le "$SECONDS_LOAD" ] || break
  sleep 1
done
free="$(df --output=avail -k /srv/hammerwright | tail -n 1)"
expect "the sites' filesystem is full ($free KiB left)" [ "$free" -lt 65536 ]
expect "the control room's state takes a synced 1 MiB" \
  as "$QUIET" timeout 10 dd if=/dev/zero of="$STATE/$QUIET/probe" bs=1M count=1 conv=fsync status=none
expect "a lever is pulled through the control socket" \
  as "$QUIET" timeout 10 "$ENGINE" control block 203.0.113.0/24 --site "/srv/hammerwright/$QUIET"
expect "and its state is on the host's disk" \
  grep -q "203.0.113.0/24" "$STATE/$QUIET/control.json"
wait "$probe" || probe_status=$?
wait "$room_probe" || room_status=$?
# Both at once, at the end of the window, before the checks below take time.
load_active=0
systemctl is-active -q hammerwright-load.service || load_active=$?
wait "$late" || true
for what in memory forks disk; do count "$what" >"$WORK/end.$what"; done
echo "   under load: $(cat "$WORK/probe.txt")"
expect "the neighbour answered every request (p95 <= $P95 ms, worst <= $WORST ms)" \
  [ "$probe_status" -eq 0 ]
echo "   the capsule under load: $(cat "$WORK/room.txt")"
expect "the capsule answered every request (p95 <= $P95 ms, worst <= $WORST ms)" \
  [ "$room_status" -eq 0 ]
expect "its page is the one published before" \
  [ "$(curl -fsS "$PAGE" | sha256sum)" = "$page_before" ]
echo "   started again by then: the whole load $(count load) times, one of its workers $(count worker) times"
expect "the load ran to the end" [ "$load_active" -eq 0 ]
for part in memory forks disk; do
  was="$(cat "$WORK/late.$part" 2>/dev/null || echo missing)"
  now="$(cat "$WORK/end.$part")"
  expect "and its $part part still worked in the last $((SECONDS_LOAD / 3)) s ($was -> $now reports)" \
    [ "$now" -gt "$was" ]
  expect "the load's $part was refused or killed" grep -q "^$part:" "$WORK/load.log"
done
# Read while the unit is there: its cgroup goes with it.
LOAD="$CG/hammerwright-load.service"
if [ -d "$LOAD" ]; then
  load_max="$(cat "$LOAD/memory.max" 2>/dev/null || echo missing)"
  load_kills="$(value "$LOAD/memory.events" oom_kill 2>/dev/null || true)"
  load_peak="$(cat "$LOAD/memory.peak" 2>/dev/null || true)"
  # For reading a failure; no check depends on these two lines.
  echo "   the load's own memory.events: $(tr '\n' ' ' 2>/dev/null <"$LOAD/memory.events" || true)"
  echo "   the slice's own memory.events.local: $(tr '\n' ' ' <"$CG/memory.events.local" || true)"
  expect "the load had a site's ceiling ($load_max)" [ "$load_max" = "$ceiling" ]
  if [ -n "$load_peak" ]; then
    expect "it was stopped there: $((load_peak / 1048576)) of $ceiling_mib MiB at most" \
      [ "$load_peak" -le $((ceiling + ceiling / 100)) ]
  else
    bad "the load's memory peak can't be read (no memory.peak)"
  fi
  expect "the kernel killed for memory inside the noisy site's unit (${load_kills:-0})" \
    [ "${load_kills:-0}" -gt 0 ]
else
  bad "the load's cgroup is gone (its unit ended): its ceiling, memory peak and kills were not measured"
fi
stop_unit hammerwright-load.service

echo "== the filesystem is still full"
(
  set -a
  . "/etc/hammerwright/sites/$QUIET.env"
  set +a
  as "$QUIET" "$ENGINE" build --site "/srv/hammerwright/$QUIET" --output "/srv/hammerwright/$QUIET/again"
) >"$WORK/build.txt" 2>&1 && bad "a site published past the storage floor"
expect "publishing is refused at the storage floor" grep -q "storage floor reached" "$WORK/build.txt"
db_quiet="${DBS##* }"
expect "operators have the storage alert" \
  [ "$(pg "${PG_ADMIN%/*}/$db_quiet" "SELECT count(*) FROM engine_alerts WHERE kind = 'storage_full'")" -ge 1 ]

echo "== forks with no limit but the slice's"
# shellcheck disable=SC2086 # several arguments
systemd-run -q --collect --unit=hammerwright-forks --slice="$SLICE" $CEILING \
  --uid="hammerwright-$NOISY" --gid="hammerwright-$NOISY" \
  -p OOMPolicy=continue -p TasksMax=infinity -p StandardOutput="file:$WORK/forks.log" \
  python3 "$WORK/load.py" forks
i=0
until grep -q "^forks: refused" "$WORK/forks.log" || [ "$i" -ge 30 ]; do
  i=$((i + 1))
  sleep 1
done
now="$(cat "$CG/pids.current")"
max="$(cat "$CG/pids.max")"
expect "the slice refused them at its limit ($now of $max tasks)" \
  [ "$now" -le "$max" -a "$now" -ge $((max - 100)) ]
expect "the capsule answers with the slice out of tasks" \
  curl -fsS --max-time 10 -o /dev/null "$ROOM_PAGE"
expect "the host still starts processes and writes the state" \
  as "$QUIET" timeout 10 dd if=/dev/zero of="$STATE/$QUIET/probe" bs=1M count=1 conv=fsync status=none
stop_unit hammerwright-forks.service
expect "the neighbour answers afterwards" curl -fsS --max-time 10 -o /dev/null "$PAGE"

echo "== the slice's limits held"
# For reading a failure; no check depends on these two lines.
echo "   memory.events: $(tr '\n' ' ' <"$CG/memory.events" || true)"
echo "   memory.swap.peak: $(cat "$CG/memory.swap.peak" 2>/dev/null || echo "not on this kernel")"
peak="$(cat "$CG/memory.peak")"
limit="$(cat "$CG/memory.max")"
# The kernel lets a few pages it can't refuse go over: 1%.
expect "memory: $((peak / 1048576)) of $((limit / 1048576)) MiB at most" \
  [ "$peak" -le $((limit + limit / 100)) ]
kills_host=$(($(value /proc/vmstat oom_kill) - kills_host))
kills_slice=$(($(value "$CG/memory.events" oom_kill) - kills_slice))
expect "the kernel killed for memory inside the slice ($kills_slice)" [ "$kills_slice" -gt 0 ]
expect "and nowhere else ($kills_host on the whole machine)" [ "$kills_host" -eq "$kills_slice" ]
for s in $SITES; do
  expect "$s was never restarted" \
    [ "$(systemctl show -P NRestarts "hammerwright-site@$s.service")" = 0 ]
  started=$started_noisy
  [ "$s" = "$NOISY" ] || started=$started_quiet
  expect "$s has run since before the load" [ "$(invocation "$s")" = "$started" ]
  kills="$(value "$CG/hammerwright-site@$s.service/memory.events" oom_kill || true)"
  expect "the kernel killed nothing in the unit of $s's engine (${kills:-unknown})" \
    [ "${kills:-unknown}" = 0 ]
done
expect "the capsule was never restarted" [ "$(systemctl show -P NRestarts "$ROOM_UNIT")" = 0 ]
expect "and has run since before the load" \
  [ "$(systemctl show -P InvocationID "$ROOM_UNIT")" = "$room_started" ]
room_kills="$(value "$ROOM_CG/memory.events" oom_kill || true)"
expect "the kernel killed nothing in the capsule (${room_kills:-unknown})" [ "${room_kills:-unknown}" = 0 ]

echo "== the supervisor holds a busy site back while its neighbour has visitors, then lets go"
SHARE_NOISY="$SUP_RUN/sites/$NOISY/share.json"
SHARE_QUIET="$SUP_RUN/sites/$QUIET/share.json"
level() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["level"])' "$1" 2>/dev/null || echo none; }
expect "the supervisor publishes each running site's share" [ -f "$SHARE_NOISY" -a -f "$SHARE_QUIET" ]
expect "both at their nominal share before ($(level "$SHARE_NOISY"), $(level "$SHARE_QUIET"))" \
  [ "$(level "$SHARE_NOISY")" = 0 -a "$(level "$SHARE_QUIET")" = 0 ]
quiet_pid="$(systemctl show -P MainPID "hammerwright-site@$QUIET.service")"
expect "a site reads its own share, bound read-only" \
  nsenter -t "$quiet_pid" -m cat /run/hammerwright-share/share.json
# Entered as root, which reads even a mode-0 folder: what must be missing is
# the content, not the permission.
expect "and not its neighbour's or the supervisor's state" \
  nsenter -t "$quiet_pid" -m sh -c '! test -e /run/hammerwright-supervisor/sites -o -e /run/hammerwright-supervisor/state.json'
expect "the share folders exist for the edge to read ($(ls "$SUP_RUN/sites" | tr '\n' ' '))" \
  [ -d "$SUP_RUN/sites/$NOISY" -a -d "$SUP_RUN/sites/$QUIET" ]
# The noisy site's own unit, as shipped (its ceiling, OOMPolicy=kill, the
# nominal share), but for what it runs: busy, then idle while it stays up.
hold_mib=$((ceiling_mib * 4 / 5))
systemctl stop "hammerwright-site@$NOISY.socket" "hammerwright-site@$NOISY.service"
install -d "$UNITS/hammerwright-site@$NOISY.service.d"
printf '[Service]\nExecStart=\nExecStart=/usr/bin/python3 %s/load.py busy %s %s\nStandardOutput=file:%s/busy.log\n' \
  "$WORK" "$BUSY_SECONDS" "$hold_mib" "$WORK" >"$UNITS/hammerwright-site@$NOISY.service.d/90-busy.conf"
systemctl daemon-reload
since="$(date '+%Y-%m-%d %H:%M:%S')"
systemctl start "hammerwright-site@$NOISY.service"
busy_started="$(invocation "$NOISY")"
clients="$(nproc)"
python3 "$WORK/traffic.py" "$PAGE" "$BUSY_SECONDS" "$clients" >"$WORK/traffic.txt" 2>&1 &
traffic=$!
probe_status=0
python3 "$WORK/probe.py" "$PAGE" "$BUSY_SECONDS" "$P95" "$WORST" >"$WORK/probe.txt" 2>&1 &
probe=$!
room_status=0
python3 "$WORK/probe.py" "$ROOM_PAGE" "$BUSY_SECONDS" "$P95" "$WORST" >"$WORK/room.txt" 2>&1 &
room_probe=$!
held=none
i=0
while [ "$i" -lt "$BUSY_SECONDS" ]; do
  l="$(level "$SHARE_NOISY")"
  case "$l" in [1-9]) held=$l ;; esac
  i=$((i + 1))
  sleep 1
done
wait "$probe" || probe_status=$?
wait "$room_probe" || room_status=$?
wait "$traffic" || true
echo "   the neighbour's visitors ($clients at once): $(cat "$WORK/traffic.txt")"
echo "   the neighbour under the busy site: $(cat "$WORK/probe.txt")"
echo "   the capsule: $(cat "$WORK/room.txt")"
echo "   the supervisor said: $(journalctl -q --no-pager -o cat -u "$SUP_UNIT" --since "$since" | grep -c "hammerwright-site@$NOISY") line(s) on $NOISY"
journalctl -q --no-pager -o cat -u "$SUP_UNIT" --since "$since" | tail -n 8 | sed 's/^/   | /'
expect "the busy site was held back (level $held)" [ "$held" != none ]
expect "the journal says why" sh -c 'journalctl -q --no-pager -o cat -u "$1" --since "$2" | grep "hammerwright-site@$3.service" | grep -q "tightened"' \
  _ "$SUP_UNIT" "$since" "$NOISY"
expect "no change was refused (polkit and the supervisor's user)" \
  sh -c '! journalctl -q --no-pager -o cat -u "$1" --since "$2" | grep "not changed" >&2' _ "$SUP_UNIT" "$since"
expect "the neighbour was never held back" \
  sh -c '! journalctl -q --no-pager -o cat -u "$1" --since "$2" | grep "hammerwright-site@$3.service" | grep -q tightened' \
  _ "$SUP_UNIT" "$since" "$QUIET"
expect "the neighbour answered every request (p95 <= $P95 ms, worst <= $WORST ms)" [ "$probe_status" -eq 0 ]
expect "the capsule answered every request (p95 <= $P95 ms, worst <= $WORST ms)" [ "$room_status" -eq 0 ]
expect "the busy site's load ran to its end" grep -q "^busy: ended" "$WORK/busy.log"
i=0
until [ "$(level "$SHARE_NOISY")" = 0 ] || [ "$i" -ge "$LOOSEN_SECONDS" ]; do
  i=$((i + 1))
  sleep 1
done
expect "once quiet, it was let go to its nominal share within $LOOSEN_SECONDS s ($i s)" \
  [ "$(level "$SHARE_NOISY")" = 0 ]
expect "the journal says so" sh -c 'journalctl -q --no-pager -o cat -u "$1" --since "$2" | grep "hammerwright-site@$3.service" | grep -q "loosened"' \
  _ "$SUP_UNIT" "$since" "$NOISY"
noisy_cg="$CG/hammerwright-site@$NOISY.service"
expect "no memory.high and the nominal CPU weight again ($(cat "$noisy_cg/memory.high") $(cat "$noisy_cg/cpu.weight"))" \
  [ "$(cat "$noisy_cg/memory.high")" = max -a "$(cat "$noisy_cg/cpu.weight")" = 100 ]
expect "the busy site ran as one unit throughout (never restarted, nothing killed)" \
  [ "$(invocation "$NOISY")" = "$busy_started" -a "$(value "$noisy_cg/memory.events" oom_kill)" = 0 ]
expect "the neighbour has run since before the load" [ "$(invocation "$QUIET")" = "$started_quiet" ]
expect "the capsule too" [ "$(systemctl show -P InvocationID "$ROOM_UNIT")" = "$room_started" ]
expect "the supervisor too" [ "$(systemctl show -P InvocationID "$SUP_UNIT")" = "$sup_started" ]
stop_unit "hammerwright-site@$NOISY.service"
rm -rf "$UNITS/hammerwright-site@$NOISY.service.d/90-busy.conf"
systemctl daemon-reload

if [ "$FAILS" -ne 0 ]; then
  echo "check-slice: $FAILS check(s) failed" >&2
  exit 1
fi
echo "check-slice: one site took all it could; its neighbour, the control room and the capsule carried on"
