#!/bin/sh
# Spec v1.1, "zero-downtime deploys: rolling restarts and migrations that
# old and new binaries can both run against" (docs: scale-out, "Rolling
# deploys"; DECISIONS.md, "Expand and contract").
#
# During a rolling restart the previous release's nodes keep serving
# against the schema the new release migrated. This check:
#   1. lints every migration added since the base with `engine migrate
#      lint` (drops, renames, type changes and new required columns fail,
#      unless marked `-- migrate:contract`);
#   2. builds the base's binary (the merge-base with origin/main, or the
#      parent commit on main; HAMMERWRIGHT_ROLLING_BASE overrides);
#   3. sets up the example CMS site with the old binary (migrate, seed,
#      build), migrates it with the new one, and runs the old binary's
#      smoke test against the new schema: up, published and per-request
#      pages, and an edit published by the old node; then the new binary's;
#   4. seals the accounts' addresses (`engine keys move-accounts`): after it
#      the old binary can't store a plain one.
#
#     scripts/check-rolling.sh
set -eu
cd "$(dirname "$0")/.."
. scripts/lib.sh

REPO="$PWD"
PORT=24410
fail() {
  echo "check-rolling: FAIL: $*" >&2
  exit 1
}
ok() { echo "  ok: $*"; }

if [ -n "${HAMMERWRIGHT_ROLLING_BASE:-}" ]; then
  BASE="$HAMMERWRIGHT_ROLLING_BASE"
else
  git rev-parse -q --verify origin/main >/dev/null ||
    fail "no origin/main (fetch it, or set HAMMERWRIGHT_ROLLING_BASE)"
  BASE="$(git merge-base HEAD origin/main)"
  [ "$BASE" != "$(git rev-parse HEAD)" ] || BASE="$(git rev-parse HEAD^)"
fi
BASE="$(git rev-parse --short "$BASE")"
echo "== base: $BASE ($(git log -1 --format=%s "$BASE"))"

# target/ is missing on a cold cache (no cargo build has run yet).
mkdir -p "$REPO/target"
WORK="$(mktemp -d "$REPO/target/check-rolling.XXXXXX")"
PID=""
cleanup() {
  stop_pid "$PID"
  drop_check_dbs
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
require_free_port $PORT

echo "== building the new engine (app preset)"
cargo build -q -p engine-cli --features app
NEW="$REPO/target/debug/engine"

echo "== migrations added since $BASE"
added="$(git diff --name-only --diff-filter=A "$BASE" HEAD -- 'crates/*/migrations/*.sql')"
changed="$(git diff --name-only --diff-filter=MDR "$BASE" HEAD -- 'crates/*/migrations/*.sql')"
[ -z "$changed" ] || fail "applied migrations must not change or go: $changed"
if [ -n "$added" ]; then
  # shellcheck disable=SC2086
  "$NEW" migrate lint $added || fail "a migration takes away what the old binary uses"
else
  ok "none"
fi

echo "== building the base's engine ($BASE)"
mkdir -p "$WORK/old"
git archive "$BASE" | tar -x -C "$WORK/old"
CARGO_TARGET_DIR="$REPO/target/rolling" \
  cargo build -q --manifest-path "$WORK/old/Cargo.toml" -p engine-cli --features app
OLD="$REPO/target/rolling/debug/engine"

check_pg_ready
check_db rolling
export ENGINE_DATABASE_URL="$CHECK_DB_URL"
export ENGINE_DATABASE_MAX_CONNECTIONS=4
export ENGINE_SECRET_KEY="rolling check site key, not a secret, 0123456789abcdef"
SITE="$WORK/site"
cp -r "$WORK/old/examples/cms-site" "$SITE"

echo "== the site on the old release"
"$OLD" migrate --site "$SITE" >/dev/null
"$OLD" content seed --site "$SITE" >/dev/null
"$OLD" build --site "$SITE" >/dev/null 2>&1
person() { "$1" user create --site "$SITE" --email "$2" --role editor >"$WORK/person.txt" 2>&1; }
person "$OLD" before@example.org || fail "the old binary: $(tail -n 3 "$WORK/person.txt")"
ok "migrated, seeded and built by $BASE, with an account"

echo "== the new release migrates (expand)"
"$NEW" migrate --site "$SITE"

get() { curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT$1"; }
smoke() {
  name="$1"
  bin="$2"
  "$bin" serve --site "$SITE" --port $PORT >"$WORK/$name.log" 2>&1 &
  PID=$!
  i=0
  # Up when a page rendered per request answers (published files answer
  # earlier, while the engine starts); a base from before /_engine/ready
  # has no readiness check of its own.
  until [ "$(get "/search/?q=iron")" = 200 ]; do
    i=$((i + 1))
    [ "$i" -le 150 ] || fail "the $name binary never became ready: $(tail -n 5 "$WORK/$name.log")"
    kill -0 "$PID" 2>/dev/null || fail "the $name binary exited: $(tail -n 10 "$WORK/$name.log")"
    sleep 0.2
  done
  for p in / /articles/ /topics/ /colophon/ "/search/?q=iron"; do
    code="$(get "$p")"
    [ "$code" = 200 ] || fail "the $name binary answers $p with $code against the new schema: $(curl -s "http://127.0.0.1:$PORT$p" | head -c 300) $(tail -n 5 "$WORK/$name.log")"
  done
  title="Edited by the $name binary"
  "$bin" content set article 1 --publish --site "$SITE" --set "title=$title" >/dev/null ||
    fail "the $name binary cannot edit against the new schema"
  i=0
  until cat "$SITE/public/index.html" "$SITE/public/articles/index.html" 2>/dev/null |
    grep -q "$title"; do
    i=$((i + 1))
    [ "$i" -le 150 ] || fail "the $name binary did not publish an edit: $(tail -n 5 "$WORK/$name.log")"
    sleep 0.2
  done
  stop_pid "$PID"
  PID=""
  ok "the $name binary serves, edits and publishes against the new schema"
}
smoke old "$OLD"
person "$OLD" during@example.org ||
  fail "the old binary can't make an account on the new schema: $(tail -n 3 "$WORK/person.txt")"
smoke new "$NEW"

echo "== the accounts' addresses are sealed, once no old node is left"
"$NEW" keys move-accounts --site "$SITE" >"$WORK/move.txt" 2>&1 ||
  fail "engine keys move-accounts: $(tail -n 5 "$WORK/move.txt")"
if person "$OLD" after@example.org; then
  fail "the old binary stored a plain address after the switch"
fi
person "$NEW" after@example.org || fail "the new binary: $(tail -n 3 "$WORK/person.txt")"
"$NEW" keys status --site "$SITE" >"$WORK/keys.txt" 2>&1 || true
grep -q "engine_users.email: 3 sealed, 0 plain" "$WORK/keys.txt" ||
  fail "the accounts after the move: $(cat "$WORK/keys.txt")"
ok "an old node's accounts moved, and it can't add a plain one any more"

echo "== the upgraded site's accounts move to a users database"
ONE="$ENGINE_DATABASE_URL"
check_db rolling_users
export ENGINE_DATABASE_URL="$ONE"
export ENGINE_DATABASE_USERS_URL="$CHECK_DB_URL"
"$NEW" db split --site "$SITE" >"$WORK/split.txt" 2>&1 ||
  fail "engine db split: $(tail -n 5 "$WORK/split.txt")"
grep -q "The accounts are in the users database" "$WORK/split.txt" ||
  fail "engine db split said: $(tail -n 5 "$WORK/split.txt")"
smoke new-split "$NEW"
# From the first base that knows a users database on, the old release must
# run against the new schema with two as well.
if git grep -q USERS_URL_ENV "$BASE" -- crates/engine-db/src/config.rs; then
  smoke old-split "$OLD"
else
  ok "the base knows one database only: nothing older to run with two"
fi
echo "check-rolling: all checks passed"
