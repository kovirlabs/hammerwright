#!/bin/sh
# The editorial campaign check (spec v1.2, releases): a twenty-page
# campaign in two languages, approved by two roles through a two-step
# workflow, previewed whole, published at a set time and rolled back in one
# action, with the published output (pages, feed, sitemap) checked at each
# stage; and embargoes (nothing reaches the pages, feed, sitemap, search or
# webhooks early) with scheduled unpublish; and a release of edits staged
# over live pages, from the two-role workflow and its quality checks to the
# rollback, with only the live version public until its time. Runs
# crates/engine-cli/tests/campaign.rs against a real PostgreSQL; it fails,
# never skips, when there is none.
#
#   scripts/check-campaign.sh      # against wrought-test-postgres (55432)
#
# With HAMMERWRIGHT_PG_URL set (a running PostgreSQL, such as a CI service
# container) no container is started.
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
  URL="$HAMMERWRIGHT_PG_URL"
else
  . scripts/lib.sh
  start_postgres
  URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought"
fi
ENGINE_TEST_DATABASE_URL="$URL" HAMMERWRIGHT_REQUIRE_DB=1 \
  cargo test -q -p engine-cli --all-features --test campaign -- --nocapture --test-threads 1
