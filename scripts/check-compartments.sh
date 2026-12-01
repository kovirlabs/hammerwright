#!/bin/sh
# The fault-injection suite (DECISIONS.md, "Compartments: the core"): each
# compartment of a site with everything switched on is broken in turn with
# a panic, a database error, a timeout, a misconfiguration and a used-up
# share of the database pool. For each one, published pages, the health
# endpoint and every other feature must keep working, the broken one must
# answer "temporarily unavailable", and it must recover on its own once
# the fault is removed. Also: a feature that cannot start leaves the rest
# running, and a stuck compartment holds its pool share and no more. And
# `sharing` (feeds, the sitemap, social cards, the redirect file: written
# at publish, not per request): broken with each fault, a publish still
# writes its pages and each of those files keeps its last good copy
# (tests/sharing.rs).
#
#   scripts/check-compartments.sh       # against wrought-test-postgres (55432)
#
# With HAMMERWRIGHT_PG_URL set (a running PostgreSQL, such as a CI service
# container) no container is started. The fault hooks are compiled in only
# with the `fault-injection` feature, in this debug (test) build; a release
# binary never has them. Takes about a minute after the build.
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
. scripts/lib.sh
exec_tmpdir
if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
  URL="$HAMMERWRIGHT_PG_URL"
else
  start_postgres
  drop_stale_test_databases
  URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought"
fi
export ENGINE_TEST_DATABASE_URL="$URL"
# The breaker, shares, shedding and guard (no database).
cargo test -q -p engine-core --features fault-injection --lib compartments
# Internationalisation: a broken catalogue and a lookup that panics fall
# back to the default language and are reported (DECISIONS.md,
# "Internationalisation").
cargo test -q -p engine-core --features fault-injection --lib i18n::tests::faults
# A stuck compartment's share of the pool.
cargo test -q -p engine-db --test shares
# Start degraded, then every compartment with every fault.
env -u ENGINE_PAYMENTS_FAKE cargo test -q -p engine-cli \
  --features app,payments,testing,fault-injection \
  --test compartments_start --test compartments --test sharing -- --nocapture
echo "check-compartments: every compartment failed alone and recovered"
