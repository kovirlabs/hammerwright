#!/bin/sh
# Phone-first release gate (D005, D034): the cms-site example with a
# throwaway database, every admin page at 360 and 390 CSS px, in English
# and in Arabic (right to left), as an administrator, as an editor and
# signed out. Fails on a tap target under 44 px, sideways scrolling, a
# page over its size budget (100 KB transferred, 30 KB of JavaScript on a
# first visit) and a key page over its time limit on slow 3G with a slow
# CPU. Limits and details: scripts/a11y/phone-check.mjs. Then the media
# page's uploads on such a phone, with the connection cut on the way
# (scripts/a11y/upload-e2e.mjs). Then the control room's capsule (D010) on
# its loopback door (D026, hence the fault-injection build): its sign-in,
# a break-glass link's confirmation page, and as an operator its home, the
# site's panel and the host scans, with the same limits; the room is in
# English only, so right to left is its pages with dir="rtl" set.
# Screenshots and report.json: target/phone-work/shots/ (the room's in
# target/phone-work/room-shots/).
# Uses check-a11y.sh's Playwright (HAMMERWRIGHT_A11Y_TOOLS; run
# `HAMMERWRIGHT_A11Y_INSTALL_ONLY=1 scripts/check-a11y.sh` once to install
# it). HAMMERWRIGHT_PHONE_MAX: pages crawled per account (60);
# HAMMERWRIGHT_PHONE_SLOW_RUNS: slow loads per key page (3, the median counts);
# HAMMERWRIGHT_PHONE_ONLY=uploads or room: only the uploads, or only the
# control room.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
TOOLS=${HAMMERWRIGHT_A11Y_TOOLS:-$ROOT/target/a11y-tools}
WORK=$ROOT/target/phone-work
PORT=${HAMMERWRIGHT_PHONE_PORT:-29320}
CPORT=${HAMMERWRIGHT_PHONE_ROOM_PORT:-29321}
export CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}
. scripts/lib.sh
[ -f "$TOOLS/node_modules/playwright/package.json" ] || {
  echo "check-phone: Playwright is not installed in $TOOLS (see check-a11y.sh)" >&2
  exit 2
}
require_free_port "$PORT"
require_free_port "$CPORT"
cargo build -q -p engine-cli --features app,fault-injection
E=$ROOT/target/debug/engine
cp scripts/a11y/phone-check.mjs scripts/a11y/upload-e2e.mjs scripts/a11y/passkey.mjs "$TOOLS/"
rm -rf "$WORK"
mkdir -p "$WORK"
SERVER=""
ROOM=""
cleanup() {
  stop_pid "$ROOM"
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
editorial_config "$site"
mkdir -p "$site/forms"
printf 'title = "Visit"\nretention_days = 30\n[[fields]]\nname = "email"\n' > "$site/forms/visit.toml"
"$E" migrate --site "$site" >/dev/null
for f in "$site"/media-samples/*.jpg; do
  "$E" media add --site "$site" "$f" --alt "Sample picture" >/dev/null
done
"$E" content seed --site "$site" >/dev/null
editorial_seed "$site" "$WORK/editorial"
"$E" content create --site "$site" article --slug old-harbour-news --set 'title=Old news from the harbour, kept in the archive' --set body=Text >/dev/null
"$E" content archive --site "$site" article old-harbour-news >/dev/null
"$E" build --site "$site" >/dev/null
# The administrator signs in with a passkey (scripts/a11y/passkey.mjs), which
# needs a host name: the server's public address is localhost.
ENGINE_PUBLIC_URL="http://localhost:$PORT"
export ENGINE_PUBLIC_URL
setup_path() { sed -n 's|.*\(/account/setup/?token=[^[:space:]]*\).*|\1|p' | head -1; }
SETUP=$("$E" user create --site "$site" --email phone@example.org --name "Phone Check" | setup_path)
[ -n "$SETUP" ] || { echo "check-phone: no setup link for the administrator" >&2; exit 1; }
# Administrators have no content rights (R14): an editor opens those pages.
ESETUP=$("$E" user create --site "$site" --email phone-editor@example.org --name "Phone Editor" --role editor | setup_path)
[ -n "$ESETUP" ] || { echo "check-phone: no setup link for the editor" >&2; exit 1; }
USETUP=$("$E" user create --site "$site" --email phone-upload@example.org --name "Phone Upload" --role editor | setup_path)
[ -n "$USETUP" ] || { echo "check-phone: no setup link for the uploading editor" >&2; exit 1; }
# Dead jobs, so the jobs screen has rows for select mode and the
# everything-matching confirmation page has kinds to list.
JOBS_SQL="INSERT INTO engine_jobs (kind, payload, status, attempts, max_attempts, last_error, finished_at)
  SELECT 'mail.send', '{}', 'dead', 5, 5, 'smtp: connection refused', now() FROM generate_series(1, 3)"
# A role change the administrator has waiting: its confirmation page shows a
# command with two addresses, which must wrap on a phone.
JOBS_SQL="$JOBS_SQL;
  INSERT INTO engine_role_requests (user_id, roles, requested_by, created_at, expires_at)
  SELECT e.id, '{developer}', a.id, now(), now() + interval '1 day' FROM engine_users e, engine_users a
  WHERE e.email = 'phone-editor@example.org' AND a.email = 'phone@example.org'"
# A draft staged over article 2's live page (its notice, its own form), made
# from an older version, so the warning and its checkbox show too.
JOBS_SQL="$JOBS_SQL;
  INSERT INTO engine_staged_drafts (item_type, item_id, base_version, slug, fields, author)
  SELECT 'article', id, version - 1, slug, '{}', 'phone-editor@example.org' FROM content_article WHERE id = 2;
  $SHARE_SQL"
# Retention and legal holds: a form file whose rule waits (its confirmation
# page has a count), and holds with long names on a submission and an item.
JOBS_SQL="$JOBS_SQL;
  INSERT INTO engine_form_submissions (form, data, created_at)
  SELECT 'visit', '{\"email\": \"someone.with.a.long.name@example.org\"}', now() - interval '60 days' FROM generate_series(1, 2);
  INSERT INTO engine_legal_holds (name, reason, kind, target_type, target_id, set_by)
  VALUES ('Case 2026/0117-HARBOUR', 'A claim about the visit in May', 'submission', 'visit', 1, 'phone@example.org'),
         ('Case 2026/0118-FORGE', 'A dispute about the text', 'item', 'article', 1, 'phone@example.org')"
# A draft the hold on article 1 kept (the list of them, and the draft).
JOBS_SQL="$JOBS_SQL;
  INSERT INTO engine_held_drafts (item_type, item_id, version, base_version, slug, fields, author, created_at, updated_at)
  SELECT 'article', id, 1000000001, version, slug, '{\"title\": \"A title that was replaced\"}', 'phone-editor@example.org', now(), now()
  FROM content_article WHERE id = 1"
check_sql "$JOBS_SQL" >/dev/null
"$E" serve --site "$site" --port "$PORT" --no-workers >"$site/serve.log" 2>&1 &
SERVER=$!
i=0
until curl -fs -o /dev/null "http://127.0.0.1:$PORT/"; do
  i=$((i + 1))
  [ "$i" -le 100 ] || { tail -n 20 "$site/serve.log"; exit 1; }
  sleep 0.2
done
echo /account/login/ > "$WORK/public-paths.txt"
# The confirmation page "Delete all but running" shows first (it changes nothing).
# The Site maintenance page (D039) lists the dead mail jobs by kind; its
# confirmation pages: a heavy action and "retry all dead jobs of a kind".
printf '%s\n' /admin/ /admin/role-requests/2/confirm/ '/admin/jobs/?status=all&select=1' /admin/users/new/ /account/passkeys/ /account/backup/ \
  '/admin/jobs/?status=all&select=1 >> button[value="delete-all"]' \
  /admin/holds/ /admin/forms/visit/ /admin/forms/visit/submissions/1/ \
  '/admin/forms/visit/ >> form[action$="/retention/"] button' \
  /admin/sharing/ /admin/maintenance/ /admin/maintenance/repair/ '/admin/maintenance/retry-dead/?kind=mail.send' > "$WORK/admin-paths.txt"
cat "$WORK/editorial/admin-paths.txt" >> "$WORK/admin-paths.txt"
# Article 1 has blocks: the edit form, and the visual editor with one open.
printf '%s\n' /admin/ /admin/content/article/ /admin/content/article/1/ /admin/content/article/import/ \
  /admin/content/article/2/ /admin/content/article/2/staged/ \
  '/admin/content/article/?status=archived' '/admin/content/article/?status=archived >> tbody th a' \
  /admin/content/article/1/kept-drafts/ /admin/content/article/1/kept-drafts/1000000001/ \
  '/admin/editor/article/1/?block=1' '/admin/editor/article/1/?block=2' /account/passkeys/ > "$WORK/editor-paths.txt"
cat "$WORK/editorial/editor-paths.txt" >> "$WORK/editor-paths.txt"
ONLY=${HAMMERWRIGHT_PHONE_ONLY:-}
if [ -z "$ONLY" ]; then
  node "$TOOLS/phone-check.mjs" --base "http://localhost:$PORT" --out "$WORK/shots" \
    --public-paths "$WORK/public-paths.txt" \
    --admin phone@example.org --admin-link "http://localhost:$PORT$SETUP" --admin-paths "$WORK/admin-paths.txt" \
    --editor phone-editor@example.org --editor-link "http://localhost:$PORT$ESETUP" --editor-paths "$WORK/editor-paths.txt" \
    --crawl /admin/ --max "${HAMMERWRIGHT_PHONE_MAX:-60}" --slow-runs "${HAMMERWRIGHT_PHONE_SLOW_RUNS:-3}"
fi
[ -n "$ONLY" ] && [ "$ONLY" != uploads ] ||
  node "$TOOLS/upload-e2e.mjs" --base "http://localhost:$PORT" --out "$WORK/shots" \
  --editor phone-upload@example.org --editor-link "http://localhost:$PORT$USETUP"

if [ -z "$ONLY" ] || [ "$ONLY" = room ]; then
  # The capsule for this site: its own state folder, the site by name.
  C="http://localhost:$CPORT"
  state="$WORK/control-room"
  "$E" control-room --state "$state" init --origin "$C" --endpoint localhost:51820 \
    --interface lo --address 127.0.0.1/24 --port "$CPORT" >/dev/null
  "$E" control-room --state "$state" site add cms "$site" >/dev/null
  OSETUP=$("$E" control-room --state "$state" operator add phone | grep -o "$C/setup/[^[:space:]]*" | head -1)
  [ -n "$OSETUP" ] || { echo "check-phone: no setup link for the operator" >&2; exit 1; }
  LINK=$("$E" control-room --state "$state" break-glass 2>/dev/null | grep -o "$C/break-glass/[^[:space:]]*" | head -1)
  [ -n "$LINK" ] || { echo "check-phone: no break-glass link" >&2; exit 1; }
  "$E" control-room --state "$state" serve >"$WORK/control-room.log" 2>&1 &
  ROOM=$!
  i=0
  until curl -fs -o /dev/null "http://127.0.0.1:$CPORT/health"; do
    i=$((i + 1))
    [ "$i" -le 100 ] || { tail -n 20 "$WORK/control-room.log"; exit 1; }
    sleep 0.2
  done
  # The break-glass page only asks; it is used by its button (not here).
  printf '/\n%s\n' "${LINK#"$C"}" > "$WORK/room-public-paths.txt"
  printf '/\n/site/cms/\n/scans/\n' > "$WORK/room-operator-paths.txt"
  node "$TOOLS/phone-check.mjs" --room --base "$C" --out "$WORK/room-shots" \
    --public-paths "$WORK/room-public-paths.txt" \
    --operator-link "$OSETUP" --operator-paths "$WORK/room-operator-paths.txt" \
    --room-site cms --slow-runs "${HAMMERWRIGHT_PHONE_SLOW_RUNS:-3}"
fi
