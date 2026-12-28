#!/bin/sh
# Run the whole test suite, including the tests that need PostgreSQL, an
# SMTP sink and an S3-compatible bucket, against the local
# `wrought-test-postgres`, `wrought-test-mailpit` and `wrought-test-minio`
# containers (deploy/compose.postgres.yml, deploy/compose.mailpit.yml,
# deploy/compose.minio.yml), and the single sign-on test against
# `wrought-test-oidc` (deploy/compose.oidc.yml; HAMMERWRIGHT_NO_OIDC=1 skips it).
#
#   scripts/test-postgres.sh                 # all crates, all features
#   scripts/test-postgres.sh -p engine-publish   # that crate only
#
# With HAMMERWRIGHT_PG_URL set (a PostgreSQL that is already running, such as a
# CI `services: postgres` container), no container is started: the suite
# runs against that server, and the mail, bucket and sign-in tests that
# need the other services are skipped.
#
#   HAMMERWRIGHT_PG_URL=postgres://wrought:wrought@127.0.0.1:5432/wrought \
#     scripts/test-postgres.sh
#
# Each database test creates and drops its own `wrought_test_<pid>_*`
# database (and roles), each bucket test its own `wrought-test-*` bucket.
# Each test binary first drops the leftovers of test processes that are
# gone; those of a run that is still going are left alone, so two runs
# can share the server (crates/engine-db/src/testing.rs explains the
# names and the connection budget; ENGINE_TEST_DB_CONCURRENCY caps the
# databases per test binary). Stop the containers
# afterwards with:
#   docker compose -f deploy/compose.postgres.yml down
#   docker compose -f deploy/compose.mailpit.yml down
#   docker compose -f deploy/compose.minio.yml down -v
#   docker compose -f deploy/compose.oidc.yml down -v
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
SMTP_PORT="${HAMMERWRIGHT_SMTP_PORT:-51025}"
MAILPIT_PORT="${HAMMERWRIGHT_MAILPIT_PORT:-58025}"
. scripts/lib.sh
exec_tmpdir

# The whole workspace, unless the arguments name packages: cargo runs every
# crate when it gets both. What follows `--` is for the test binaries.
SCOPE=--workspace
for arg in "$@"; do
  case "$arg" in
    --) break ;;
    -p* | --package | --package=*) SCOPE="" ;;
  esac
done

if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
  # DATABASE_URL is not needed (queries are checked by the catalogue test).
  exec env -u DATABASE_URL ENGINE_TEST_DATABASE_URL="$HAMMERWRIGHT_PG_URL" \
    cargo test ${SCOPE:+"$SCOPE"} --all-features "$@"
fi

start_postgres
compose_up deploy/compose.mailpit.yml
start_oidc
start_minio

# shellcheck disable=SC2046
env -u DATABASE_URL \
  ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought" \
  ENGINE_TEST_SMTP_URL="smtp://127.0.0.1:${SMTP_PORT}" \
  ENGINE_TEST_MAILPIT_URL="http://127.0.0.1:${MAILPIT_PORT}" \
  $(minio_env) \
  cargo test ${SCOPE:+"$SCOPE"} --all-features "$@"
