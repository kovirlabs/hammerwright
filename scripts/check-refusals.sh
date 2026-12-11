#!/bin/sh
# Uniform refusals, the timing half: an account page answers in the same
# time whether or not the address has an account (DECISIONS.md, "Uniform
# refusals on account pages"; crates/engine-cli/tests/refusals.rs). On its
# own, not in the test suite: the suite runs tests side by side, which
# would drown the differences or fake them. The test and the engine it
# starts are pinned to two CPUs where `taskset` exists.
#
#   scripts/check-refusals.sh      # wrought-test-postgres and -mailpit
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
SMTP_PORT="${HAMMERWRIGHT_SMTP_PORT:-51025}"
MAILPIT_PORT="${HAMMERWRIGHT_MAILPIT_PORT:-58025}"
. scripts/lib.sh
start_postgres
compose_up deploy/compose.mailpit.yml

cargo test -q -p engine-cli --all-features --test refusals --no-run
PIN=""
if command -v taskset >/dev/null 2>&1; then
  # The last two CPUs this process may use: the first ones take most
  # interrupts.
  cpus=$(python3 -c 'import os; print(",".join(map(str, sorted(os.sched_getaffinity(0))[-2:])))')
  PIN="taskset -c $cpus"
fi
# shellcheck disable=SC2086
env -u DATABASE_URL \
  ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought" \
  ENGINE_TEST_SMTP_URL="smtp://127.0.0.1:${SMTP_PORT}" \
  ENGINE_TEST_MAILPIT_URL="http://127.0.0.1:${MAILPIT_PORT}" \
  $PIN cargo test -q -p engine-cli --all-features --test refusals -- \
  --ignored --exact --nocapture refusals_take_the_same_time
