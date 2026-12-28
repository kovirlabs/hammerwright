#!/bin/sh
# v0.1.2 acceptance (roadmap item 15, spec v1.2; DECISIONS.md, "v0.1.2
# acceptance"): every v1.2 deliverable, checked in one run. A failing step
# does not stop the run: every failure is listed at the end.
#
#   scripts/check-acceptance-v012.sh            # everything this machine can run
#   scripts/check-acceptance-v012.sh --in-host  # host.yml's `acceptance-v012`
#
# Steps:
#  approvals     multi-step workflows per type and section: two roles,
#                quorum, reassignment, due dates (engine-cli `admin`,
#                engine-admin `workflow::`).
#  releases      previewed whole, published all or nothing, once, at a set
#                time (engine-cli `releases`, engine-admin `releases::`).
#  campaign      scripts/check-campaign.sh: the spec's twenty pages in two
#                languages approved by two roles, previewed, published at a
#                set time and rolled back; embargo and scheduled unpublish;
#                and the scenario that crosses the features: edits staged
#                over live pages through a two-role workflow and the quality
#                checks, with only the live version public until their time.
#  staged        drafts over live pages (D053): engine-content `store`,
#                engine-cli `releases`.
#  translation   status, fallbacks, XLIFF out and in (engine-cli `i18n`,
#                engine-content `xliff::`).
#  assets        the asset library: details, rights, usage, focal points,
#                renditions, folders, search, bulk upload (engine-media,
#                engine-cli `admin` and `media_parts`).
#  sharing       content shared between sites, with overrides, and what a
#                site must refuse (D055; engine-cli `shared_content`,
#                `containment`).
#  environments  bundles between sites, by command and in the admin
#                (engine-cli `environments`, engine-admin).
#  quality       the checks and their gate, redirects included
#                (engine-content `quality::`, engine-cli `releases`).
#  then, one at a time: the editorial pages in a browser and on a phone
#  (scripts/check-a11y.sh, scripts/check-phone.sh), and two sites under two
#  system users (scripts/check-containment.sh, root only).
#
# The tests are built first, then the steps run side by side, each on
# databases of its own: HAMMERWRIGHT_ACCEPTANCE_LANES at once (default: half
# the processors, at most 4).
#
# --in-host: the job `needs:` the jobs that run the browser and containment
# scripts on the same commit, so they are not run twice: `browser-checks`,
# `containment`. Each is printed as covered.
#
# A step that runs no test, a named test that is gone, or a test that
# prints a skip fails the check (D015). Needs Docker (the wrought-test-*
# containers, started without recreating them).
set -eu
cd "$(dirname "$0")/.."

STEPS="approvals releases campaign staged translation assets sharing environments quality"

# ----- one step, in a process of its own (`--step`, from the run below) -----

fail() { # what message
  echo "FAIL $STEP: $1: $2"
  echo "$STEP: $1: $2" >>"$DIR/failed"
}
show_failure() {
  if grep -Eq "panicked|^error|FAILED" "$LOG"; then
    grep -E -A2 "panicked|^error|FAILED" "$LOG" | head -30
  else
    tail -n 5 "$LOG"
  fi
}
# counted <what> <n or empty>: the log must show no skip and n tests passed
# (at least one when empty).
counted() {
  passed=$(sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' "$LOG" |
    awk '{ n += $1 } END { print n + 0 }')
  if grep -Eq "^skipping " "$LOG"; then
    grep -E "^skipping " "$LOG" | head -5
    fail "$1" "skipped"
  elif [ "$passed" -eq 0 ]; then
    fail "$1" "ran no test"
  elif [ -n "$2" ] && [ "$passed" -ne "$2" ]; then
    fail "$1" "ran $passed of its $2 named tests"
  else
    echo "ok $1: $passed passed"
  fi
}
run() { # what n command...
  what=$1
  n=$2
  shift 2
  if "$@" >"$LOG" 2>&1; then
    counted "$what" "$n"
  else
    show_failure
    fail "$what" "failed"
  fi
}
# test_bin <crate> <test binary> [<test name>...]: all of it, or exactly
# the tests named.
test_bin() {
  crate=$1
  bin=$2
  shift 2
  if [ $# -eq 0 ]; then
    run "$crate/$bin" "" cargo test -q -p "$crate" --all-features --test "$bin" -- --nocapture
  else
    run "$crate/$bin" $# cargo test -q -p "$crate" --all-features --test "$bin" -- \
      --nocapture --exact "$@"
  fi
}
# test_lib <crate> <filter>: unit tests whose path contains the filter
test_lib() {
  run "$1:$2" "" cargo test -q -p "$1" --all-features --lib -- --nocapture "$2"
}

step_approvals() {
  test_bin engine-cli admin two_step_workflow_with_quorum_reassignment_and_overdue
  test_lib engine-admin workflow::
}
step_releases() {
  test_bin engine-cli releases releases_preview_publish_all_or_nothing_and_fire_once
  test_lib engine-admin releases::
}
step_campaign() {
  run scripts/check-campaign.sh "" scripts/check-campaign.sh
}
step_staged() {
  test_bin engine-content store a_draft_staged_over_a_published_item \
    a_save_stages_over_a_published_item publishing_a_save_is_checked
  test_bin engine-cli releases release_of_new_and_live_pages_with_staged_drafts
}
step_translation() {
  test_bin engine-cli i18n
  test_lib engine-content xliff::
}
step_assets() {
  test_bin engine-media library
  for m in folders library search usage; do
    test_lib engine-media "$m::"
  done
  test_bin engine-cli admin media_rights_focal_point_and_usage \
    media_folders_search_bulk_and_renditions
  test_bin engine-cli media_parts
}
step_sharing() {
  test_bin engine-cli shared_content
  test_bin engine-cli containment
  test_lib engine-cli control::capsule::share::
}
step_environments() {
  test_bin engine-cli environments
  test_lib engine-admin environments::
  test_lib engine-admin bundle_zip::
}
step_quality() {
  test_lib engine-content quality::
  test_bin engine-cli releases release_with_a_dead_internal_link_is_refused_then_published
}

if [ "${1:-}" = --step ]; then
  STEP=$2
  DIR=$3
  LOG="$DIR/$STEP.log"
  "step_$STEP" >"$DIR/$STEP.out" 2>&1
  : >"$DIR/$STEP.done"
  echo "-- $STEP: finished"
  exit 0
fi

# ----- the run -----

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
# check-campaign.sh: this server, already running.
export HAMMERWRIGHT_PG_URL="$ENGINE_TEST_DATABASE_URL"
unset DATABASE_URL

mkdir -p target
DIR=$(mktemp -d target/acceptance-v012-XXXXXX)
trap 'rm -rf "$DIR"' EXIT
: >"$DIR/failed"
covered=""
elsewhere() { # step job why
  echo "-- $1: $3; runs in job \`$2\`"
  covered="$covered $1->$2"
}
script() { # step command...
  STEP=$1
  LOG="$DIR/$1.log"
  shift
  echo "== $STEP: $*"
  if "$@" >"$LOG" 2>&1; then
    tail -n 3 "$LOG"
  else
    tail -n 30 "$LOG"
    fail "$1" "failed"
  fi
}

# Built one crate at a time, as the steps ask for them (the features of
# several at once would be another build). Without a test binary there is
# nothing to run: a build that fails stops the check.
echo "== building the tests"
for c in engine-content engine-media engine-admin engine-cli; do
  case "$c" in
    engine-content) set -- --lib --test store ;;
    engine-media) set -- --lib --test library ;;
    engine-admin) set -- --lib ;;
    engine-cli) set -- --lib --test admin --test campaign --test containment \
      --test environments --test i18n --test media_parts --test releases \
      --test shared_content ;;
  esac
  if ! cargo test -q -p "$c" --all-features --no-run "$@" >"$DIR/build.log" 2>&1; then
    grep -E -A6 "^error" "$DIR/build.log" | head -40 >&2
    echo "acceptance v0.1.2: FAILED: $c's tests do not build" >&2
    exit 1
  fi
done

# The build leaves gigabytes for the kernel to write back, and every fsync
# of an engine under test would wait behind them (measured: 4.5 GB, and
# engines stuck in the journal's commit for over a minute, past the tests'
# time limits). Write them out first.
sync -f target

lanes=$(($(nproc) / 2))
[ "$lanes" -le 4 ] || lanes=4
[ "$lanes" -ge 1 ] || lanes=1
lanes="${HAMMERWRIGHT_ACCEPTANCE_LANES:-$lanes}"
echo "== the steps, $lanes at once"
printf '%s\n' $STEPS | xargs -P "$lanes" -I '{}' sh "$0" --step '{}' "$DIR" || true
for STEP in $STEPS; do
  echo "== $STEP"
  cat "$DIR/$STEP.out" 2>/dev/null || true
  [ -e "$DIR/$STEP.done" ] || fail "$STEP" "did not finish"
done

# The browser checks build the engine with other features: after the tests.
if [ "$IN_HOST" = 1 ]; then
  elsewhere pages browser-checks "this job needs it"
  elsewhere two-users containment "this job needs it"
else
  script pages scripts/check-a11y.sh
  script phone scripts/check-phone.sh
  if [ "$(id -u)" -eq 0 ]; then
    cargo build -q -p engine-cli --features app
    script two-users scripts/check-containment.sh
  else
    elsewhere two-users containment "it needs root"
  fi
fi

[ -z "$covered" ] || echo "covered by other jobs:$covered"
if [ -s "$DIR/failed" ]; then
  echo "acceptance v0.1.2: FAILED:" >&2
  sed 's/^/  - /' "$DIR/failed" >&2
  exit 1
fi
echo "acceptance v0.1.2: ok"
