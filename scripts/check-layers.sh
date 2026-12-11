#!/bin/sh
# Layer budget: what each layer of the request path costs in microseconds
# (client address, rate limit, compartment, session, access, CSRF,
# organisation scope, rendering, headers...), warm, on PostgreSQL, release
# build, pinned to one CPU. Fails when a layer's median over the runs is
# above its limit in bench/layer-budget.toml, when a whole signed-in
# request takes longer than its layers explain (a layer nobody listed), or
# when the ledger and the harness (crates/engine-cli/tests/layers.rs) list
# different layers. DECISIONS.md, "Per-layer speed budget".
#
#   scripts/check-layers.sh       # uses wrought-test-postgres (55432)
#
# Takes about a minute after the build. Needs Docker (PostgreSQL) and
# taskset (util-linux).
#   HAMMERWRIGHT_LAYERS_CPU            CPU to pin (the last one allowed)
#   HAMMERWRIGHT_LAYERS_RUNS           measured runs (5)
#   HAMMERWRIGHT_LAYERS_SCALE          every limit times this (1), for a slower runner
#   HAMMERWRIGHT_LAYERS_LIMIT_<NAME>   one limit in microseconds: _SESSION,
#                                    _RATE_LIMIT, _PAGE_REQUEST, _PAGE_GAP...
set -eu
cd "$(dirname "$0")/.."
PORT="${HAMMERWRIGHT_PG_PORT:-55432}"
. scripts/lib.sh
command -v taskset >/dev/null 2>&1 || { echo "check-layers: needs taskset" >&2; exit 2; }
start_postgres

cargo test --release -q -p engine-cli --all-features --test layers --no-run
# The last CPU this process may use: the first ones take most interrupts.
CPU="${HAMMERWRIGHT_LAYERS_CPU:-$(python3 -c 'import os; print(max(os.sched_getaffinity(0)))')}"
echo "check-layers: pinned to CPU $CPU"
env -u DATABASE_URL -u ENGINE_DATABASE_URL \
  ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:${PORT}/wrought" \
  taskset -c "$CPU" cargo test --release -q -p engine-cli --all-features --test layers -- \
  --include-ignored --nocapture --test-threads 1
