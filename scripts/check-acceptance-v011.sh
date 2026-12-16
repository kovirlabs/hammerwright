#!/bin/sh
# v0.1.1 acceptance (roadmap item 14; DECISIONS.md, "v0.1.1 acceptance"):
# every item 14 deliverable, checked in one run. A failing step does not
# stop the run: every failure is listed at the end.
#
#   scripts/check-acceptance-v011.sh            # everything this machine can run
#   scripts/check-acceptance-v011.sh --in-host  # host.yml's `acceptance-v011`
#
# Steps, in this order:
#  1. capsule: the control room as its own host process (D010): its unit
#     tests (engine-cli `control::`), the site half (engine-cli `control`),
#     then the timed acceptance under a flood with the database stopped
#     (scripts/check-control-room.sh).
#  2. maintenance: the site maintenance actions and their storage refusals
#     (engine-cli `maintenance`, `maintenance_storage`, engine-admin
#     `maintenance::`, engine-cli `storage::`).
#  3. supervisor and slice: the PSI supervisor's decisions (engine-core
#     `supervisor::`, engine-cli `hostcmd::`), then the starvation check
#     with the supervisor's shipped unit and polkit rule
#     (scripts/check-slice.sh; root on a throwaway machine only, D033).
#  4. nodes: several engine nodes on one database (engine-cli `scale_out`,
#     `db_failover`), then an engine node and then the primary database
#     killed under load (scripts/check-nodes.sh, D050).
#  5. restore: scheduled backups and point-in-time restore (engine-cli
#     `backup::`, scripts/check-restore.sh).
#  6. edge: the edge binary's tests, then scripts/check-edge.sh: the flood
#     against a stand-in node, two doors sharing counts, and the edge in
#     front of two real engine nodes, routing on /_engine/ready and probing
#     /_engine/alive (D049).
#  7. features: every feature combination compiles without warnings
#     (scripts/check-features.sh).
#
# --in-host: host.yml runs steps 1 to 6's tests and step 6's script here;
# the job `needs:` the jobs that run the other scripts on the same commit,
# so they are not run twice: `control-room` (1), `slice` (3), `nodes` (4),
# `restore` (5). Step 7 is ci.yml's `features` job. Each is printed as
# covered.
#
# A test binary or filter that runs no test, or a test that prints a skip,
# fails the check (D015). Needs Docker (the wrought-test-* containers,
# started without recreating them).
set -eu
cd "$(dirname "$0")/.."
IN_HOST=0
case "${1:-}" in
  --in-host) IN_HOST=1 ;;
  "") ;;
  *) echo "usage: $0 [--in-host]" >&2; exit 2 ;;
esac
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
SMTP_PORT="${HAMMERWRIGHT_SMTP_PORT:-51025}"
MAILPIT_PORT="${HAMMERWRIGHT_MAILPIT_PORT:-58025}"
. scripts/lib.sh
exec_tmpdir

echo "== test services (PostgreSQL, Mailpit)"
start_postgres
compose_up deploy/compose.mailpit.yml
export ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought"
export ENGINE_TEST_SMTP_URL="smtp://127.0.0.1:${SMTP_PORT}"
export ENGINE_TEST_MAILPIT_URL="http://127.0.0.1:${MAILPIT_PORT}"
unset DATABASE_URL

mkdir -p target
LOG=$(mktemp target/acceptance-v011-XXXXXX)
trap 'rm -f "$LOG"' EXIT
failed=""
covered=""
fail() { # step message
  echo "FAIL $1: $2" >&2
  failed="$failed
  - $1: $2"
}
# A step another job runs on the same commit (--in-host), or one this
# machine can't run: printed, never silently left out.
elsewhere() { # step job why
  echo "-- $1: $3; runs in job \`$2\`"
  covered="$covered $1->$2"
}
show_failure() {
  if grep -Eq "panicked|^error|FAILED" "$LOG"; then
    grep -E "panicked|^error|FAILED" "$LOG" | head -20 >&2
  else
    tail -n 5 "$LOG" >&2
  fi
}
counted() { # name: the log must show at least one test passed and no skip
  if ! grep -Eq "test result: ok\. [1-9][0-9]* passed" "$LOG"; then
    fail "$1" "ran no test"
  elif grep -Eq "^skipping " "$LOG"; then
    grep -E "^skipping " "$LOG" | head -5 >&2
    fail "$1" "skipped"
  else
    grep -E "test result" "$LOG" | grep -v " 0 passed" || true
  fi
}
# test_bin <crate> <test binary>
test_bin() {
  echo "== $1 --test $2"
  if cargo test -q -p "$1" --all-features --test "$2" -- --nocapture >"$LOG" 2>&1; then
    counted "$1/$2"
  else
    show_failure
    fail "$1/$2" "failed"
  fi
}
# test_lib <crate> <filter>: unit tests whose path starts with the filter
test_lib() {
  echo "== $1 --lib $2"
  if cargo test -q -p "$1" --all-features --lib -- --nocapture "$2" >"$LOG" 2>&1; then
    counted "$1:$2"
  else
    show_failure
    fail "$1:$2" "failed"
  fi
}
# script <step> <command...>: a check script, its output shortened
script() {
  step=$1
  shift
  echo "== $step: $*"
  if "$@" >"$LOG" 2>&1; then
    tail -n 3 "$LOG"
  else
    tail -n 30 "$LOG" >&2
    fail "$step" "$1 failed"
  fi
}

# 1. The capsule.
test_lib engine-cli control::
test_bin engine-cli control
if [ "$IN_HOST" = 1 ]; then
  elsewhere capsule control-room "this job needs it"
else
  script capsule scripts/check-control-room.sh
fi

# 2. Site maintenance.
test_bin engine-cli maintenance
test_bin engine-cli maintenance_storage
test_lib engine-admin maintenance::
test_lib engine-cli storage::

# 3. The PSI supervisor and the slice.
test_lib engine-core supervisor::
test_lib engine-cli hostcmd::
if [ "$IN_HOST" = 1 ]; then
  elsewhere slice slice "this job needs it"
elif [ "$(id -u)" -eq 0 ] && [ "${HAMMERWRIGHT_SLICE_HOST:-}" = disposable ]; then
  cargo build -q -p engine-cli --features app,fault-injection
  script slice scripts/check-slice.sh
else
  elsewhere slice slice "the starvation check needs root on a throwaway machine (HAMMERWRIGHT_SLICE_HOST=disposable)"
fi

# 4. Several nodes; an engine node, then the primary database, killed.
test_bin engine-cli scale_out
test_bin engine-cli db_failover
if [ "$IN_HOST" = 1 ]; then
  elsewhere nodes nodes "this job needs it"
else
  script nodes scripts/check-nodes.sh
fi

# 5. Backups and point-in-time restore.
test_lib engine-cli backup::
if [ "$IN_HOST" = 1 ]; then
  elsewhere restore restore "this job needs it"
else
  script restore scripts/check-restore.sh
fi

# 6. The edge, with real engine nodes behind it.
echo "== engine-edge (all tests)"
if cargo test -q -p engine-edge >"$LOG" 2>&1; then
  counted engine-edge
else
  show_failure
  fail engine-edge "failed"
fi
script edge scripts/check-edge.sh

# 7. Feature combinations.
if [ "$IN_HOST" = 1 ]; then
  elsewhere features "ci.yml features" "ci runs it on every commit"
else
  script features scripts/check-features.sh
fi

[ -z "$covered" ] || echo "covered by other jobs:$covered"
if [ -n "$failed" ]; then
  echo "acceptance v0.1.1: FAILED:$failed" >&2
  exit 1
fi
echo "acceptance v0.1.1: ok"
