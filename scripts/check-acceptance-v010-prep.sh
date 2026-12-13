#!/bin/sh
# v0.1.0 prep acceptance (roadmap item 13; DECISIONS.md, "v0.1.0 prep
# acceptance"): every item 13 deliverable, checked in one run.
#
#   scripts/check-acceptance-v010-prep.sh            # everything this machine can run
#   scripts/check-acceptance-v010-prep.sh --in-host  # host.yml's `acceptance-v010-prep`
#
# Steps, in this order:
#  1. release: the static musl binaries (cms preset) for x86-64 and ARM64,
#     built by scripts/release.sh (dry run: throwaway key, nothing
#     published) whose readelf checks prove them static, into an empty
#     target folder; built again from a second checkout at another path
#     into another empty target folder, both
#     binaries and every archive byte-identical; mimalloc linked in both
#     (D041); the x86-64 binary within D024's anonymous-memory limit
#     (scripts/check-memory.sh PATH). Needs Docker (PostgreSQL) and a clean
#     work tree, since the second checkout is of HEAD.
#  2. slice: the sites' slice, host reserve, storage floor and per-site
#     memory ceiling as units and plans (engine-cli `deploy_units`,
#     `storage_floor`, engine-core `host::`), then the starvation check
#     (scripts/check-slice.sh; D033, D042). That check is root only and
#     only on a throwaway machine: without root and
#     HAMMERWRIGHT_SLICE_HOST=disposable it is skipped here and runs in
#     host.yml's `slice` job.
#  3. refusals: uniform refusals, the timing half alone on two CPUs
#     (scripts/check-refusals.sh).
#  4. layers: the per-layer speed budget ledger (scripts/check-layers.sh).
#  5. phone: the phone release gates, 360 and 390 px in English and
#     Arabic (RTL), slow 3G, page-size budgets, and uploads cut, resumed and
#     cancelled with images made smaller on the device
#     (scripts/check-phone.sh; needs Node and Playwright).
#  6. uploads: resumable uploads on the server (engine-cli `media_parts`,
#     engine-media `partial`).
#  7. break-glass: the host-shell code for a single administrator (D019;
#     engine-cli `role_code`).
#  8. dkim: DKIM signing (engine-mail `dkim::`, engine-cli `dkim`).
#  9. i18n: the Swahili, Hindi and Bengali catalogues and shaped social
#     cards (engine-core `i18n::`, `cards::`, `card_memory`, engine-cli
#     `i18n`).
# 10. ingotyard: the Ansible role and cloud-init in an Ubuntu container
#     (scripts/check-ingotyard.sh). The OpenTofu files for the Proxmox VE
#     test host are checked by ci.yml's `ingotyard-tofu`; applying them
#     needs KVM and the owner's Proxmox host (docs: "Proving ground").
# 11. loadgen: the proving-ground load generator, all four shapes, against
#     a local engine (bench/proving-ground/smoke.sh).
#
# --in-host: host.yml runs steps 1, 2 (tests only), 6 to 9 and 11 here; the
# job `needs:` the jobs that already run the others on the same commit, so
# they are not run twice: `slice` (2), `queries` (3), `layers` (4),
# `browser-checks` (5), `ingotyard` (10). Each is printed as covered.
#
# A test binary or filter that runs no test, or a test that prints a skip,
# fails the check (D015). Needs Docker (the wrought-test-* containers,
# started without recreating them). What only the owner can do on the
# proving ground (lxd init, hosts file and CA, payment sandbox, a phone, a
# Pi 5) is listed in docs/content/docs/proving-ground.md, not checked here.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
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
WORK=$ROOT/target/acceptance-v010-prep

echo "== test services (PostgreSQL, Mailpit)"
start_postgres
compose_up deploy/compose.mailpit.yml
drop_stale_test_databases

export ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought"
export ENGINE_TEST_SMTP_URL="smtp://127.0.0.1:${SMTP_PORT}"
export ENGINE_TEST_MAILPIT_URL="http://127.0.0.1:${MAILPIT_PORT}"
unset DATABASE_URL

LOG=$(mktemp "${TMPDIR:-/tmp}/hammerwright-acceptance-XXXXXX")
trap 'rm -f "$LOG"' EXIT
failed=""
covered=""
fail() { # step message
  echo "$1: $2" >&2
  failed="$failed $1"
}
# A step another host.yml job runs on the same commit (--in-host), or one
# this machine can't run: printed, never silently left out.
elsewhere() { # step job why
  echo "-- $1: $3; runs in host.yml job \`$2\`"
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
# test <crate> <test binary>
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

# 1. Static, reproducible musl binaries with mimalloc, within D024.
release_step() {
  echo "== release: musl x86-64 and ARM64, twice"
  if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    fail release "the work tree has changes; the second build is of HEAD, so commit first"
    return
  fi
  T="x86_64-unknown-linux-musl aarch64-unknown-linux-musl"
  rm -rf "$WORK"
  mkdir -p "$WORK"
  git clone -q --no-hardlinks "$ROOT" "$WORK/second"
  git -C "$WORK/second" checkout -q --detach "$(git rev-parse HEAD)"
  # Both into empty target folders: objects left in target/ by other
  # builds (the C dependencies, other CFLAGS) are not a release build.
  if ! CARGO_TARGET_DIR="$WORK/target-a" scripts/release.sh --dry-run --skip-editor-check --presets cms \
      --targets "$T" --out "$WORK/out-a" >"$LOG" 2>&1; then
    tail -n 30 "$LOG" >&2
    fail release "first build failed"
    return
  fi
  grep -E "static:" "$LOG"
  if ! (cd "$WORK/second" && CARGO_TARGET_DIR="$WORK/target-b" \
      scripts/release.sh --dry-run --skip-editor-check --presets cms \
        --targets "$T" --out "$WORK/out-b") >"$LOG" 2>&1; then
    tail -n 30 "$LOG" >&2
    fail release "second build failed"
    return
  fi
  for t in $T; do
    a=$WORK/target-a/$t/release/engine b=$WORK/target-b/$t/release/engine
    if cmp -s "$a" "$b"; then
      echo "   $t: identical ($(sha256sum "$a" | cut -c1-16))"
    else
      fail release "$t: the two binaries differ"
    fi
    # mimalloc's own messages are in the binary only when it is linked.
    grep -aq "mimalloc: " "$a" || fail release "$t: mimalloc is not linked"
  done
  if ! cmp -s "$WORK/out-a/SHA256SUMS" "$WORK/out-b/SHA256SUMS"; then
    fail release "the release archives differ"
  fi
  script release-memory scripts/check-memory.sh "$WORK/target-a/x86_64-unknown-linux-musl/release/engine"
  rm -rf "$WORK/second" "$WORK/target-a" "$WORK/target-b"
}
release_step

# 2. The sites' slice, host reserve, storage floor, ceiling; starvation.
test_bin engine-cli deploy_units
test_bin engine-cli storage_floor
test_lib engine-core host::
if [ "$IN_HOST" = 1 ]; then
  elsewhere slice slice "the starvation check needs root"
elif [ "$(id -u)" -eq 0 ] && [ "${HAMMERWRIGHT_SLICE_HOST:-}" = disposable ]; then
  cargo build -q -p engine-cli --features app,fault-injection
  script slice scripts/check-slice.sh
else
  elsewhere slice slice "the starvation check needs root on a throwaway machine (HAMMERWRIGHT_SLICE_HOST=disposable)"
fi

# 3-5. Refusals with timing, the layer ledger, the phone gates.
if [ "$IN_HOST" = 1 ]; then
  elsewhere refusals queries "this job needs it"
  elsewhere layers layers "this job needs it"
  elsewhere phone browser-checks "this job needs it"
else
  script refusals scripts/check-refusals.sh
  script layers scripts/check-layers.sh
  script phone scripts/check-phone.sh
fi

# 6-9. Uploads, the host-shell code, DKIM, catalogues and card shaping.
test_bin engine-cli media_parts
test_bin engine-media partial
test_bin engine-cli role_code
test_lib engine-mail dkim::
test_bin engine-cli dkim
test_lib engine-core i18n::
test_lib engine-core cards::
test_bin engine-core card_memory
test_bin engine-cli i18n

# 10. Ingotyard.
if [ "$IN_HOST" = 1 ]; then
  elsewhere ingotyard ingotyard "this job needs it"
else
  cargo build -q -p engine-cli --features app
  script ingotyard scripts/check-ingotyard.sh
fi

# 11. The proving ground's load generator against a local engine.
script loadgen bench/proving-ground/smoke.sh

[ -z "$covered" ] || echo "covered by other host.yml jobs:$covered"
if [ -n "$failed" ]; then
  echo "acceptance v0.1.0 prep: FAILED:$failed" >&2
  exit 1
fi
echo "acceptance v0.1.0 prep: ok"
