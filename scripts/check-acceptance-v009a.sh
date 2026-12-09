#!/bin/sh
# v0.0.9a acceptance (roadmap item 11; DECISIONS.md, "v0.0.9a acceptance"):
# the v0.9 features walked end to end on PostgreSQL and Mailpit, nothing
# skipped (D015).
#
#   scripts/check-acceptance-v009a.sh
#
# Runs, in this order, each test binary on its own:
#  1. engine-cli `acceptance_v009a`: the stock `engine` binary serving one
#     site with an admin origin behind the door and a user-content origin.
#     The first administrator's setup link, passkey and confirmed backup
#     (D008); the admin only on its origin, only through the door; a
#     privileged role change that waits for a second super-admin (R15); a
#     new-browser notification; a visitor's upload released from quarantine
#     and handed out only from the user-content origin by a signed link;
#  2. engine-mail `inbound`: received mail through the signed webhook,
#     stored and routed to a job handler;
#  3. engine-auth `backup`, `role_changes`, `orgs`, `org_rows`, engine-db
#     `containment`, `roles`: the backup, role and organisation rules and
#     row-level security on the request role;
#  4. engine-cli `organisations` (an organisation through the account
#     pages), `payments` and `two_sites` (payments against the fake provider,
#     two sites, two gateways), `admin_origin` and `containment` (two sites
#     refuse each other's credentials).
#
# A test binary that runs no test, or a test that skips (no database or
# Mailpit), fails the check. Needs docker (wrought-test-postgres and
# wrought-test-mailpit, started without recreating them).
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
SMTP_PORT="${HAMMERWRIGHT_SMTP_PORT:-51025}"
MAILPIT_PORT="${HAMMERWRIGHT_MAILPIT_PORT:-58025}"
. scripts/lib.sh
exec_tmpdir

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
# run <crate> <test binary> <expected test name>...
run() {
  crate=$1 bin=$2
  shift 2
  echo "== $crate $bin"
  if ! cargo test -q -p "$crate" --all-features --test "$bin" -- --nocapture \
      >"$LOG" 2>&1; then
    grep -E "panicked|^error|FAILED" "$LOG" | head -20 >&2
    failed="$failed $crate/$bin"
    return
  fi
  # Tests return early without a database or Mailpit; with both set, a
  # skip message or a binary that ran nothing is a failure (D015).
  if ! grep -Eq "test result: ok\. [1-9][0-9]* passed" "$LOG"; then
    echo "$crate/$bin ran no test" >&2
    failed="$failed $crate/$bin"
  elif grep -Eq "^skipping " "$LOG"; then
    grep -E "^skipping " "$LOG" | head -5 >&2
    failed="$failed $crate/$bin(skipped)"
  fi
  grep -E "test result" "$LOG"
}

run engine-cli acceptance_v009a
run engine-mail inbound
run engine-auth backup
run engine-auth role_changes
run engine-auth orgs
run engine-auth org_rows
run engine-db containment
run engine-db roles
run engine-cli organisations
run engine-cli payments
run engine-cli two_sites
run engine-cli admin_origin
run engine-cli containment

if [ -n "$failed" ]; then
  echo "acceptance v0.0.9a: FAILED:$failed" >&2
  exit 1
fi
echo "acceptance v0.0.9a: ok"
