#!/bin/sh
# Phone-first check of the control room (D005): the cms-site example with
# a throwaway database, an administrator signed in, and every admin page
# at 360 and 390 CSS px, left to right and right to left, screenshotted
# (target/phone-work/shots/) and checked for tap targets under 44 px,
# sideways scrolling, and pages over 100 KB compressed or 30 KB of
# JavaScript (reported, not failed). Uses check-a11y.sh's Playwright
# (HAMMERWRIGHT_A11Y_TOOLS; run `HAMMERWRIGHT_A11Y_INSTALL_ONLY=1
# scripts/check-a11y.sh` once to install it).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
TOOLS=${HAMMERWRIGHT_A11Y_TOOLS:-$ROOT/target/a11y-tools}
WORK=$ROOT/target/phone-work
PORT=${HAMMERWRIGHT_PHONE_PORT:-29320}
export CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}
. scripts/lib.sh
[ -f "$TOOLS/node_modules/playwright/package.json" ] || {
  echo "check-phone: Playwright is not installed in $TOOLS (see check-a11y.sh)" >&2
  exit 2
}
require_free_port "$PORT"
cargo build -q -p engine-cli --features app
E=$ROOT/target/debug/engine
cp scripts/a11y/phone-check.mjs scripts/a11y/passkey.mjs "$TOOLS/"
rm -rf "$WORK"
mkdir -p "$WORK"
SERVER=""
cleanup() {
  stop_pid "$SERVER"
  drop_check_dbs
}
trap cleanup EXIT
trap 'exit 130' INT TERM
check_pg_ready
site=$WORK/cms-site
mkdir -p "$site"
(cd examples/cms-site && tar --exclude=./public --exclude=./data --exclude='./.public*' -cf - .) | (cd "$site" && tar -xf -)
check_db phone
ENGINE_DATABASE_URL=$CHECK_DB_URL
export ENGINE_DATABASE_URL
"$E" migrate --site "$site" >/dev/null
for f in "$site"/media-samples/*.jpg; do
  "$E" media add --site "$site" "$f" --alt "Sample picture" >/dev/null
done
"$E" content seed --site "$site" >/dev/null
"$E" build --site "$site" >/dev/null
# The administrator signs in with a passkey (scripts/a11y/passkey.mjs), which
# needs a host name: the server's public address is localhost.
ENGINE_PUBLIC_URL="http://localhost:$PORT"
export ENGINE_PUBLIC_URL
SETUP=$("$E" user create --site "$site" --email phone@example.org --name "Phone Check" |
  sed -n 's|.*\(/account/setup/?token=[^[:space:]]*\).*|\1|p' | head -1)
[ -n "$SETUP" ] || { echo "check-phone: no setup link for the administrator" >&2; exit 1; }
# Dead jobs, so the jobs screen has rows for select mode and the
# everything-matching confirmation page has kinds to list.
JOBS_SQL="INSERT INTO engine_jobs (kind, payload, status, attempts, max_attempts, last_error, finished_at)
  SELECT 'mail.send', '{}', 'dead', 5, 5, 'smtp: connection refused', now() FROM generate_series(1, 3)"
if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
  psql "$CHECK_DB_URL" -q -v ON_ERROR_STOP=1 -c "$JOBS_SQL" >/dev/null </dev/null
else
  psql_c -d "${CHECK_DB_URL##*/}" -c "$JOBS_SQL" >/dev/null </dev/null
fi
"$E" serve --site "$site" --port "$PORT" --no-workers >"$site/serve.log" 2>&1 &
SERVER=$!
i=0
until curl -fs -o /dev/null "http://127.0.0.1:$PORT/"; do
  i=$((i + 1))
  [ "$i" -le 100 ] || { tail -n 20 "$site/serve.log"; exit 1; }
  sleep 0.2
done
printf '/admin/\n/admin/jobs/?status=all&select=1\n/admin/users/new/\n/account/login/\n' > "$site/paths.txt"
# The confirmation page "Delete all but running" shows first (it changes nothing).
echo '/admin/jobs/?status=all&select=1 >> button[value="delete-all"]' >> "$site/paths.txt"
node "$TOOLS/phone-check.mjs" --base "http://localhost:$PORT" --out "$WORK/shots" \
  --login phone@example.org --setup-link "http://localhost:$PORT$SETUP" --paths "$site/paths.txt" \
  --crawl /admin/ --max "${HAMMERWRIGHT_PHONE_MAX:-60}"
