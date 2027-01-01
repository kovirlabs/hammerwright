#!/bin/sh
# v0.1.3 acceptance (roadmap item 16, spec v1.3; DECISIONS.md, "v0.1.3
# acceptance"): every v1.3 deliverable, checked in one run. A failing step
# does not stop the run: every failure is listed at the end.
#
#   scripts/check-acceptance-v013.sh            # everything this machine can run
#   scripts/check-acceptance-v013.sh --in-host  # host.yml's `acceptance-v013`
#
# Steps:
#  sign-in       OpenID Connect against a real provider and SAML (one
#                provider, a federation), the passkey a privileged account
#                still owes after either (D056), and the choice of one role
#                (D039; engine-cli `oidc`, `saml`, `saml_federation`,
#                engine-auth).
#  provisioning  SCIM, and roles from groups (engine-cli and engine-auth
#                `scim`).
#  sessions      second factors and session limits per role, and the fresh
#                check before credentials change (engine-cli
#                `session_rules`, `credential_recheck`, engine-auth
#                `session_policy`).
#  scoped        roles limited to sections and languages, on every content
#                path and workflow step (engine-cli `scoped_roles`).
#  oauth         the authorisation server: PKCE, consent, registration,
#                revocation (engine-cli `oauth`, engine-api `oauth::`).
#  split         the accounts in a users database of their own, and moving
#                an existing site's there (engine-cli `split_site`,
#                `users_database`, engine-db `split`).
#  sealed        sealed account fields and changing the keys (engine-cli
#                `keys`, engine-auth `user_keys`, `sealed_accounts`).
#  audit         the audit export as JSON Lines, CEF and signed pushes
#                (engine-cli `audit_export`, engine-lifecycle `export`).
#  retention     retention rules, legal holds and the archive (engine-cli
#                and engine-content `archive`, engine-forms `retention`).
#  privacy       export and erasure, consent records, declared regions
#                (engine-cli `privacy`, `privacy_web`, `consents_web`,
#                engine-forms `consents`, engine-core `residency::`).
#  journey       one person across the features, from SCIM to erasure, and
#                neither database has their name or address afterwards
#                (engine-cli `person_journey`).
#  questionnaire every question of docs "Security overview" has an answer
#                and its links resolve (scripts/check-questionnaire.py).
#  then, side by side: an encrypted backup restored
#  (scripts/check-restore.sh) and a v0.1.2 site with data upgraded, with the
#  old binary on the new schema (scripts/check-rolling.sh); then the software
#  bill of materials (scripts/release.sh, a dry run), the admin in a browser
#  and on a phone (scripts/check-a11y.sh, scripts/check-phone.sh), and two
#  sites under two system users (scripts/check-containment.sh, root only).
#
# The tests are built first, all at once, then the steps run side by side,
# each on databases of its own: HAMMERWRIGHT_ACCEPTANCE_LANES at once
# (default: half the processors, at most 4).
#
# --in-host: the job `needs:` the jobs that run the scripts after
# `questionnaire` on the same commit, so they are not run twice: `restore`,
# `rolling`, `memory-budget-musl` (its binary comes from the same dry run of
# release.sh), `browser-checks`, `containment`. Each is printed as covered.
#
# A step that runs no test, a named test that is gone, or a test that
# prints a skip fails the check (D015). Needs Docker: a PostgreSQL of its
# own for the steps, removed at the end, and the wrought-test-* containers,
# started without recreating them.
set -eu
cd "$(dirname "$0")/.."

STEPS="journey scoped privacy split sealed sign-in oauth retention provisioning sessions audit questionnaire"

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
# run_bin <crate> <label> <n> <binary> <argument>...: a test binary of the
# build below, as cargo runs it: in its crate's folder.
run_bin() {
  crate=$1
  what=$2
  n=$3
  bin=$4
  shift 4
  if [ -z "$bin" ]; then
    fail "$what" "no such test binary"
    return
  fi
  run "$what" "$n" env -C "crates/$crate" CARGO_PKG_NAME="$crate" "$PWD/$bin" --nocapture "$@"
}
# built <crate> <source>: where the build put the test binary of it
built() {
  sed -n "s|^ *Executable .*$2 (\(.*/$1/.*\))\$|\1|p" "$DIR/build.log" | head -1
}
# test_bin <crate> <test binary> [<test name>...]: all of it, or exactly
# the tests named.
test_bin() {
  crate=$1
  name=$2
  shift 2
  if [ $# -eq 0 ]; then
    run_bin "$crate" "$crate/$name" "" "$(built "$crate" "tests/$name.rs")"
  else
    run_bin "$crate" "$crate/$name" $# "$(built "$crate" "tests/$name.rs")" --exact "$@"
  fi
}
# test_lib <crate> <filter>: unit tests whose path contains the filter
test_lib() {
  run_bin "$1" "$1:$2" "" "$(built "$1" "src/lib.rs")" "$2"
}

step_sign_in() {
  test_bin engine-cli oidc
  test_bin engine-cli saml
  test_bin engine-cli saml_federation
  test_bin engine-auth oidc
  test_bin engine-auth saml_federation
  test_lib engine-auth saml::
  test_bin engine-auth role_changes one_role_per_account \
    a_privileged_choice_needs_a_passkey_at_every_sign_in \
    the_last_administrator_chooses_after_a_setup_link \
    a_passkey_added_in_the_session_chooses_no_privileged_role \
    deleting_a_role_offers_no_role_never_held
}
step_provisioning() {
  test_bin engine-cli scim
  test_bin engine-auth scim
}
step_sessions() {
  test_bin engine-cli session_rules
  test_bin engine-cli credential_recheck
  test_bin engine-auth session_policy
}
step_scoped() {
  test_bin engine-cli scoped_roles
}
step_oauth() {
  test_bin engine-cli oauth
  test_lib engine-api oauth::
}
step_split() {
  test_bin engine-cli split_site
  test_bin engine-cli users_database
  test_bin engine-db split
}
step_sealed() {
  test_bin engine-cli keys
  test_bin engine-auth user_keys
  test_bin engine-auth sealed_accounts
}
step_audit() {
  test_bin engine-cli audit_export
  test_bin engine-lifecycle export
  test_lib engine-lifecycle export::
}
step_retention() {
  test_bin engine-cli retention
  test_bin engine-cli archive
  test_bin engine-content archive
  test_bin engine-content holds
  test_bin engine-forms retention
}
step_privacy() {
  test_bin engine-cli privacy
  test_bin engine-cli privacy_web
  test_bin engine-cli consents_web
  test_bin engine-forms consents
  test_lib engine-core residency::
}
step_journey() {
  test_bin engine-cli person_journey
}
step_questionnaire() {
  if target/debug/engine build --site docs --output "$DIR/docs" >"$LOG" 2>&1 &&
    python3 scripts/check-questionnaire.py --self-test "$DIR/docs" >"$LOG" 2>&1; then
    tail -n 1 "$LOG"
  else
    tail -n 20 "$LOG"
    fail questionnaire "failed"
  fi
}

if [ "${1:-}" = --step ]; then
  STEP=$2
  DIR=$3
  LOG="$DIR/$STEP.log"
  "step_$(echo "$STEP" | tr - _)" >"$DIR/$STEP.out" 2>&1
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
SMTP_PORT="${HAMMERWRIGHT_SMTP_PORT:-51025}"
MAILPIT_PORT="${HAMMERWRIGHT_MAILPIT_PORT:-58025}"
. scripts/lib.sh
exec_tmpdir

# The steps' own PostgreSQL, with its data in memory. Dropping a test
# database forces a checkpoint, and on the shared server's disk one took up
# to 9.5 s behind another job's writes, with fsync off: almost none of it
# PostgreSQL's own writing. An engine gives up on a connection after 2 s. The
# settings are deploy/compose.postgres.yml's.
PG="wrought-test-acceptance-$$"
DIR=""
cleanup() {
  docker rm -f -v "$PG" >/dev/null 2>&1 || true
  [ -z "$DIR" ] || rm -rf "$DIR"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
echo "== test services (PostgreSQL in memory, Mailpit, Dex)"
docker run -d --name "$PG" --tmpfs /var/lib/postgresql/data:rw,size=4g --shm-size 256m \
  -e POSTGRES_USER=wrought -e POSTGRES_PASSWORD=wrought -e POSTGRES_DB=wrought \
  -p 127.0.0.1::5432 postgres:17 postgres -c max_connections=300 -c fsync=off \
  -c full_page_writes=off -c synchronous_commit=off >/dev/null
# Over TCP: the image's first, temporary server listens on its socket only.
i=0
until docker exec -e PGPASSWORD=wrought "$PG" \
  psql -h 127.0.0.1 -U wrought -d wrought -Atc 'SELECT 1' >/dev/null 2>&1; do
  i=$((i + 1))
  [ "$i" -le 240 ] || { docker logs --tail 20 "$PG" >&2; exit 1; }
  sleep 0.25
done
ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@$(docker port "$PG" 5432/tcp | head -1)/wrought"
export ENGINE_TEST_DATABASE_URL
compose_up deploy/compose.mailpit.yml
start_oidc
export ENGINE_TEST_SMTP_URL="smtp://127.0.0.1:${SMTP_PORT}"
export ENGINE_TEST_MAILPIT_URL="http://127.0.0.1:${MAILPIT_PORT}"
unset DATABASE_URL

mkdir -p target
DIR=$(mktemp -d target/acceptance-v013-XXXXXX)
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

# One build for every step, so no step waits for another's cargo. Without a
# test binary there is nothing to run: a build that fails stops the check.
# Debug information is left out: 60 binaries of it stall the disk.
echo "== building the tests"
if ! CARGO_TERM_COLOR=never CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}" \
  cargo test --workspace --all-features --no-run >"$DIR/build.log" 2>&1; then
  grep -E -A6 "^error" "$DIR/build.log" | head -40 >&2
  echo "acceptance v0.1.3: FAILED: the tests do not build" >&2
  exit 1
fi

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

# The scripts build the engine with other features: after the tests.
if [ "$IN_HOST" = 1 ]; then
  elsewhere backup restore "this job needs it"
  elsewhere upgrade rolling "this job needs it"
  elsewhere sbom memory-budget-musl "this job needs it"
  elsewhere pages browser-checks "this job needs it"
  elsewhere two-users containment "this job needs it"
else
  script backup scripts/check-restore.sh &
  backup=$!
  script upgrade scripts/check-rolling.sh &
  wait "$backup" $! || true
  script sbom scripts/release.sh --dry-run --skip-editor-check --presets cms \
    --targets "$(uname -m)-unknown-linux-musl" --out "$DIR/release"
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
  echo "acceptance v0.1.3: FAILED:" >&2
  sed 's/^/  - /' "$DIR/failed" >&2
  exit 1
fi
echo "acceptance v0.1.3: ok"
