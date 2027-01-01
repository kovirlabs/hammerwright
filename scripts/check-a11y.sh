#!/bin/sh
# Accessibility check of everything Hammerwright renders: TagCheck (`engine
# check`, the Tag stack's checker) over the built HTML, and axe-core as a
# second opinion over the pages served by `engine serve`, in light and
# dark colour schemes (and at a phone width; WCAG 2.2 A and AA).
#
#   scripts/check-a11y.sh                # every site below, plus the admin
#   scripts/check-a11y.sh docs static-blog   # only these sites
#
# Sites: the example sites, the docs (with the component gallery) and the
# admin of the cms example, signed in. Database sites get a throwaway
# database each on wrought-test-postgres (started if needed), or on the
# server HAMMERWRIGHT_PG_URL names (scripts/lib.sh, `check_db`), all dropped at
# the end. To
# check another site (a starter theme), add a line to SITES:
#
#   <name> <folder> <kind>
#
# where kind is `static` (build and check), `db` (database: migrate,
# seed, build, check) or `db+admin` (also sign in and crawl /admin/, and
# /dashboard/ when the site has one). A folder `new:<preset>:<theme>` is
# made with `engine new --preset <preset> --theme <theme>` (the starter
# themes); `gen:<preset>` with `engine new --preset <preset>` and then the
# site generators (`engine generate type|route|form`, one item of the
# generated type).
#
# Needs Node.js 20+, npx and network access the first time: Playwright,
# @axe-core/playwright (pinned below) and Playwright's headless Chromium are
# installed into target/a11y-tools (override with HAMMERWRIGHT_A11Y_TOOLS);
# TagCheck runs through `engine check` (npx @kovirlabs/tagcheck@0.1.3).
# To check some sites at the same time as others, name them as arguments and
# give each run its own HAMMERWRIGHT_A11Y_WORK (a folder under target/, emptied
# first, with a short name: a site's control socket is in it, and a socket's
# path has at most 107 bytes) and ports.
# Ports 29310.. on 127.0.0.1 (HAMMERWRIGHT_A11Y_PORT). Exit code 1 when either
# checker reports a problem. HAMMERWRIGHT_A11Y_INSTALL_ONLY=1 installs the tools
# and stops.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)

SITES="
docs docs static
static-blog examples/static-blog static
cms-site examples/cms-site db+admin
small-app examples/small-app db
theme-static-docs new:static:docs static
theme-static-business new:static:business static
theme-cms-docs new:cms:docs db
theme-cms-business new:cms:business db
theme-cms-dashboard new:cms:dashboard db+admin
theme-app-docs new:app:docs db
theme-app-business new:app:business db
theme-app-dashboard new:app:dashboard db
generated gen:app db
"
PLAYWRIGHT_VERSION=1.61.1
AXE_PLAYWRIGHT_VERSION=4.14.1

TOOLS=${HAMMERWRIGHT_A11Y_TOOLS:-$ROOT/target/a11y-tools}
WORK=${HAMMERWRIGHT_A11Y_WORK:-$ROOT/target/a11y-work}
PORT=${HAMMERWRIGHT_A11Y_PORT:-29310}
CPORT=${HAMMERWRIGHT_A11Y_CONTROL_PORT:-29311}
export CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}
. scripts/lib.sh

# fault-injection: the control room's loopback door for its pages (D026)
# exists only in debug builds with it; the sites' pages are the same.
echo "== building the engine (app preset, fault-injection, debug)"
cargo build -q -p engine-cli --features app,oauth,fault-injection
E=$ROOT/target/debug/engine

if [ ! -f "$TOOLS/node_modules/@axe-core/playwright/package.json" ] ||
   ! grep -q "\"version\": \"$PLAYWRIGHT_VERSION\"" "$TOOLS/node_modules/playwright/package.json" 2>/dev/null; then
  echo "== installing playwright@$PLAYWRIGHT_VERSION and @axe-core/playwright@$AXE_PLAYWRIGHT_VERSION into $TOOLS"
  mkdir -p "$TOOLS"
  [ -f "$TOOLS/package.json" ] || echo '{"private": true}' > "$TOOLS/package.json"
  npm install --prefix "$TOOLS" --no-audit --no-fund --save-exact \
    "playwright@$PLAYWRIGHT_VERSION" "@axe-core/playwright@$AXE_PLAYWRIGHT_VERSION" >/dev/null
fi
(cd "$TOOLS" && npx --no-install playwright install --only-shell chromium >/dev/null)
cp scripts/a11y/axe-check.mjs scripts/a11y/passkey.mjs "$TOOLS/"
# Only the tools (for scripts/check-editor.sh and check-caching.sh in CI).
if [ "${HAMMERWRIGHT_A11Y_INSTALL_ONLY:-}" = 1 ]; then
  echo "== Playwright and Chromium are installed in $TOOLS"
  exit 0
fi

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
if echo "$SITES" | awk '{print $3}' | grep -q '^db'; then check_pg_ready; fi

# The control room for one site (D010): the capsule, a host process of
# its own with its own store, reached on its loopback door (fault-injection
# debug builds only, D026) at localhost:$CPORT, passkeys bound to
# localhost. Its pages signed out (sign-in, a setup link, a break-glass
# link); then signed in as an operator who registered a passkey through
# the setup link (Chromium's virtual authenticator), and again through a
# break-glass link: home, the site's panel, a lever's preview (passkey
# re-check or confirmation code), a refused apply, a restoring lever's
# answer and the host scans' cards. The panel must be the panel
# (compartment rows).
control_room() {
  state="$2/control-room"
  C="http://localhost:$CPORT"
  "$E" control-room --state "$state" init --origin "$C" --endpoint localhost:51820 \
    --interface lo --address 127.0.0.1/24 --port "$CPORT" >/dev/null || return 1
  "$E" control-room --state "$state" site add "$1" "$2" >/dev/null || return 1
  OSETUP=$("$E" control-room --state "$state" operator add a11y | grep -o "$C/setup/[^[:space:]]*" | head -1)
  [ -n "$OSETUP" ] || { echo "no setup link for the operator" >&2; return 1; }
  "$E" control-room --state "$state" serve >"$2/control-room.log" 2>&1 &
  ROOM=$!
  wait_for "$C/health" || { cat "$2/control-room.log"; return 1; }
  printf '/\n%s\n/break-glass/x\n' "${OSETUP#"$C"}" > "$2/room-out.txt"
  node "$TOOLS/axe-check.mjs" --base "$C" --paths "$2/room-out.txt" \
    --save "$2/admin-html/control-room/out" || return 1
  printf '/\n/site/%s/\n/scans/\n' "$1" > "$2/room-paths.txt"
  printf '%s\n' \
    "/lever/ /site/$1/ site=$1&lever=mode&mode=files-only&go=preview 200" \
    "/lever/ /site/$1/ site=$1&lever=block&net=192.0.2.0/24&go=preview 200" \
    "/lever/ /site/$1/ site=$1&lever=mode&mode=files-only&go=apply 403" \
    "/lever/ /site/$1/ site=$1&lever=mode&mode=normal&go=apply 200" \
    "/scans/ /scans/ go=run 200" \
    > "$2/room-posts.txt"
  node "$TOOLS/axe-check.mjs" --base "$C" --paths "$2/room-paths.txt" --posts "$2/room-posts.txt" \
    --control-setup "$OSETUP" --control-panel "/site/$1/" \
    --save "$2/admin-html/control-room/operator" || return 1
  LINK=$("$E" control-room --state "$state" break-glass 2>/dev/null | grep -o "$C/break-glass/[^[:space:]]*" | head -1)
  [ -n "$LINK" ] || { echo "no break-glass link" >&2; return 1; }
  node "$TOOLS/axe-check.mjs" --base "$C" --paths "$2/room-paths.txt" --posts "$2/room-posts.txt" \
    --control-link "$LINK" --control-panel "/site/$1/" \
    --save "$2/admin-html/control-room/break-glass" || return 1
  grep -q "ALERT: .*break-glass link was used" "$2/control-room.log" ||
    { echo "no alert for the break-glass sign-in" >&2; return 1; }
}

wait_for() {
  i=0
  until curl -fs -o /dev/null "$1" 2>/dev/null; do
    i=$((i + 1))
    if [ "$i" -gt 100 ]; then echo "server at $1 did not start" >&2; return 1; fi
    sleep 0.2
  done
}

fail() { echo "$1" >> "$WORK/failed.txt"; echo "!! $1"; }

check_site() {
  name=$1 src=$2 kind=$3
  echo "== $name ($src, $kind)"
  site=$WORK/$name
  case $src in
    new:*)
      preset=$(echo "$src" | cut -d: -f2)
      theme=$(echo "$src" | cut -d: -f3)
      "$E" new "$site" --preset "$preset" --theme "$theme" >/dev/null
      ;;
    gen:*)
      "$E" new "$site" --preset "${src#gen:}" >/dev/null
      "$E" generate type event --site "$site" 'starts:date!' 'format:select:talk|workshop' \
        summary:markdown link:url seats:integer online:boolean >/dev/null
      "$E" generate route /about/team/ --title "Our team" --site "$site" >/dev/null
      "$E" generate form rsvp 'email:email!' guests:number --site "$site" >/dev/null
      ;;
    *)
      mkdir -p "$site"
      # A copy, so nothing is written into the repository.
      (cd "$src" && tar --exclude=./public --exclude=./data --exclude='./.public*' -cf - .) | (cd "$site" && tar -xf -)
      ;;
  esac
  # A comments form held for moderation (in the copy only), so the admin
  # crawl reaches the moderation queue (/admin/moderation/, g3).
  if [ "$kind" = db+admin ] && ! ls "$site"/forms/*.toml >/dev/null 2>&1; then
    mkdir -p "$site/forms"
    printf '%s\n' 'title = "Comment"' 'moderation = "all"' '' '[[fields]]' 'name = "comment"' \
      'label = "Your comment"' 'type = "textarea"' 'required = true' > "$site/forms/comment.toml"
  fi
  case $kind in
    db*)
      check_db "a11y_$name"
      ENGINE_DATABASE_URL=$CHECK_DB_URL
      export ENGINE_DATABASE_URL
      if [ "$name" = cms-site ]; then editorial_config "$site"; fi
      "$E" migrate --site "$site" >/dev/null
      if [ -d "$site/media-samples" ]; then
        for f in "$site"/media-samples/*.jpg; do
          "$E" media add --site "$site" "$f" --alt "Sample picture" >/dev/null
        done
      fi
      if [ -d "$site/seed" ]; then "$E" content seed --site "$site" >/dev/null; fi
      if [ "$name" = cms-site ]; then editorial_seed "$site" "$WORK/editorial"; fi
      if [ "${src#gen:}" != "$src" ]; then
        "$E" content create event --site "$site" --set "title=Forge night" \
          --set starts=2026-12-04 --set format=talk --set "summary=Bring *iron*." \
          --set link=https://example.org/forge --set seats=40 --set online=false \
          --publish >/dev/null
      fi
      ;;
    *) unset ENGINE_DATABASE_URL ;;
  esac
  # The admin crawl signs in with a passkey (Chromium's virtual
  # authenticator, scripts/a11y/passkey.mjs): passkeys need a host name, not
  # 127.0.0.1, so the server's public address is localhost on this port.
  if [ "$kind" = db+admin ]; then
    ENGINE_PUBLIC_URL="http://localhost:$PORT"
    export ENGINE_PUBLIC_URL
  else
    unset ENGINE_PUBLIC_URL
  fi
  "$E" build --site "$site" >/dev/null
  out=$site/public
  "$E" check --site "$site" --dir "$out" || fail "$name: TagCheck"

  # Pages to give axe: every HTML file of the build.
  (cd "$out" && find . -name '*.html' ! -name '404.html' | sed -e 's|^\.||' -e 's|index\.html$||' | sort) > "$site/paths.txt"

  if [ "$kind" = static ]; then
    "$E" serve --site "$site" --dir "$out" --port "$PORT" >"$site/serve.log" 2>&1 &
  else
    # small-app and the app themes: their built files only. Their request
    # pages use the Accounts, Forms and App UI components, which the docs
    # gallery covers.
    if [ "$name" = small-app ] || [ "${src#new:app:}" != "$src" ] || [ "$src" = gen:app ]; then
      "$E" serve --site "$site" --dir "$out" --port "$PORT" >"$site/serve.log" 2>&1 &
    else
      "$E" serve --site "$site" --port "$PORT" --no-workers >"$site/serve.log" 2>&1 &
    fi
  fi
  SERVER=$!
  wait_for "http://127.0.0.1:$PORT/" || { cat "$site/serve.log"; fail "$name: serve"; return; }
  node "$TOOLS/axe-check.mjs" --base "http://127.0.0.1:$PORT" --paths "$site/paths.txt" --max 200 ||
    fail "$name: axe"

  if [ "$kind" = db+admin ]; then
    echo "== $name admin (signed in)"
    # Three accounts, as on a real site (R14, D039): the administrator (the first
    # account, the super-admin) for the back end, and an editor for the
    # content, which privileged roles cannot open. No password: `user
    # create` prints a setup link, which each account's first signed-in run
    # below opens to add a passkey; it saves the passkey in
    # $site/a11y.passkey or $site/a11y-editor.passkey for the later runs.
    setup_link() { sed -n 's|.*\(/account/setup/?token=[^[:space:]]*\).*|\1|p' | head -1; }
    SETUP=$("$E" user create --site "$site" --email a11y@example.org --name "A11y Check" | setup_link)
    [ -n "$SETUP" ] || fail "$name: no setup link for the administrator"
    SETUP="http://localhost:$PORT$SETUP"
    ESETUP=$("$E" user create --site "$site" --email a11y-editor@example.org --name "A11y Editor" --role editor |
      setup_link)
    [ -n "$ESETUP" ] || fail "$name: no setup link for the editor"
    ESETUP="http://localhost:$PORT$ESETUP"
    if [ "$name" = cms-site ]; then connect_app; fi
    # A developer (D039): builds only; the crawl follows its own nav, which
    # never shows jobs, webhooks, redirects, submissions or accounts.
    DSETUP=$("$E" user create --site "$site" --email a11y-dev@example.org --name "A11y Developer" --role developer |
      setup_link)
    [ -n "$DSETUP" ] || fail "$name: no setup link for the developer"
    DSETUP="http://localhost:$PORT$DSETUP"
    rm -f "$site/a11y.passkey" "$site/a11y-editor.passkey" "$site/a11y-dev.passkey"
    printf '/admin/\n/admin/models/\n/account/passkeys/\n' > "$site/dev-paths.txt"
    if ls "$site"/forms/*.toml >/dev/null 2>&1; then printf '/admin/forms/\n/admin/forms/new/\n' >> "$site/dev-paths.txt"; fi
    printf '/admin/\n/account/login/\n/account/reset/\n/account/passkeys/\n/account/sessions/\n/account/privacy/\n/account/backup/\n/admin/security/roles/editor/\n/admin/roles/editor/\n/admin/security/roles/admin/\n/search/?q=iron\n' > "$site/admin-paths.txt"
    # The site's own readings, read-only (D032): the administrator's, at
    # every width the crawl uses (the phone run is one column).
    echo /admin/readings/ >> "$site/admin-paths.txt"
    printf '/admin/\n/account/passkeys/\n' > "$site/editor-paths.txt"
    # The visual editor, with a block open (rich text, token choices).
    if grep -q 'type = "blocks"' "$site"/types/*.toml 2>/dev/null; then
      printf '/admin/editor/article/1/?block=1\n/admin/editor/article/1/?block=2\n' >> "$site/editor-paths.txt"
    fi
    if grep -q '^path = "/dashboard/"' "$site/site.toml"; then echo /dashboard/ >> "$site/admin-paths.txt"; fi
    # The Site maintenance page (D039) and its confirmation pages: a heavy
    # action, and retrying the dead jobs of a kind (none here: the page that
    # says so).
    printf '%s\n' /admin/maintenance/ /admin/maintenance/repair/ '/admin/maintenance/retry-dead/?kind=mail.send' \
      >> "$site/admin-paths.txt"
    # The moderation queue (g3), on every site with forms.
    if ls "$site"/forms/*.toml >/dev/null 2>&1; then echo /admin/moderation/ >> "$site/admin-paths.txt"; fi
    # The contrib set's pages (DECISIONS.md, "Contrib set and SEO"): the
    # redirects manager, imports, a list filtered from its URL, editing in
    # place, an item's permissions; and the answers to posts (a bulk
    # action's result and its delete confirmation, an import's dry run),
    # which change nothing here.
    # (Redirects and who may work on an item are the administrator's;
    # content, its imports and its bulk actions the editor's.)
    if grep -q '^type = "article"' "$site/site.toml"; then
      printf '/admin/redirects/\n/admin/redirects/new/\n/admin/redirects/import/\n/admin/content/article/1/permissions/\n' >> "$site/admin-paths.txt"
      printf '/admin/content/article/import/\n/admin/content/article/?status=published&q=a\n/admin/content/article/1/field/summary/\n' >> "$site/editor-paths.txt"
      printf '%s\n' \
        '/admin/redirects/import/ /admin/redirects/import/ multipart:dry_run=1&text=from,to%0A/a/,/b/%0A/c/,javascript:x' \
        > "$site/admin-posts.txt"
      printf '%s\n' \
        '/admin/content/article/bulk/ /admin/content/article/ action=publish&ids=1&ids=2&ids=999999' \
        '/admin/content/article/bulk/ /admin/content/article/ action=delete&ids=1' \
        '/admin/content/article/import/ /admin/content/article/import/ multipart:dry_run=1&text=title,body%0AOne,Two%0A,No+title' \
        > "$site/editor-posts.txt"
      POSTS="--posts $site/admin-posts.txt"
      EPOSTS="--posts $site/editor-posts.txt"
    else
      POSTS=""
      EPOSTS=""
    fi
    # The jobs screen's confirmation page for everything matching (a POST;
    # the first one changes nothing), with dead jobs to list.
    if [ "$name" = cms-site ]; then
      JOBS_SQL="INSERT INTO engine_jobs (kind, payload, status, attempts, max_attempts, last_error, finished_at)
        SELECT 'mail.send', '{}', 'dead', 5, 5, 'smtp: connection refused', now() FROM generate_series(1, 2);
        $SHARE_SQL;
        $RETENTION_SQL;
        $PROVISIONING_SQL"
      # Retention, legal holds and the archive, and the SCIM and group
      # sections of /admin/security/.
      printf '%s\n' /admin/security/ /admin/holds/ /admin/privacy/ /admin/privacy/1000001/ /admin/consents/ '/admin/consents/?purpose=offers&state=withdrawn' /admin/consents/1000001/ /admin/consents/1000003/ /admin/forms/visit/ /admin/forms/visit/submissions/1/ \
        '/admin/forms/visit/ >> form[action$="/retention/"] button' >> "$site/admin-paths.txt"
      printf '%s\n' '/admin/content/article/?status=archived' \
        '/admin/content/article/?status=archived >> tbody th a' \
        /admin/content/article/1/kept-drafts/ /admin/content/article/1/kept-drafts/1000000001/ \
        >> "$site/editor-paths.txt"
      echo /admin/sharing/ >> "$site/admin-paths.txt"
      cat "$WORK/editorial/admin-paths.txt" >> "$site/admin-paths.txt"
      cat "$WORK/editorial/editor-paths.txt" >> "$site/editor-paths.txt"
      check_sql "$JOBS_SQL" >/dev/null
      printf '%s\n' '/admin/jobs/?status=dead&select=1 >> button[value="retry-all"]' \
        '/admin/jobs/?status=all&select=1 >> button[value="delete-all"]' >> "$site/admin-paths.txt"
      # A role change waiting for a second credential (D039): the list and
      # the single administrator's confirmation page, with the host-shell
      # code's command. Written straight to the table, so nothing changes
      # the developer's role.
      ROLE_SQL="INSERT INTO engine_role_requests (user_id, roles, requested_by, created_at, expires_at)
        SELECT d.id, ARRAY['admin'], a.id, now(), now() + interval '1 day'
        FROM engine_users d, engine_users a
        WHERE d.email = 'a11y-dev@example.org' AND a.email = 'a11y@example.org'
        RETURNING user_id"
      DEV_ID=$(check_sql "$ROLE_SQL")
      [ -n "$DEV_ID" ] || fail "$name: no waiting role change"
      printf '/admin/role-requests/\n/admin/role-requests/%s/confirm/\n' "$DEV_ID" >> "$site/admin-paths.txt"
    fi
    # shellcheck disable=SC2086
    node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/admin-paths.txt" \
      --login a11y@example.org --passkey "$site/a11y.passkey" --setup-link "$SETUP" \
      --crawl /admin/ --max 80 --save "$site/admin-html" $POSTS || fail "$name: axe (admin)"
    # shellcheck disable=SC2086
    node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/editor-paths.txt" \
      --login a11y-editor@example.org --passkey "$site/a11y-editor.passkey" --setup-link "$ESETUP" \
      --crawl /admin/ --max 80 --save "$site/admin-html" $EPOSTS || fail "$name: axe (editor)"
    node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/dev-paths.txt" \
      --login a11y-dev@example.org --passkey "$site/a11y-dev.passkey" --setup-link "$DSETUP" \
      --crawl /admin/ --max 40 --save "$site/admin-html" || fail "$name: axe (developer)"
    # The step a provider sign-in still owes on a privileged account (D056).
    echo /account/passkey-step/ > "$site/half-paths.txt"
    node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/half-paths.txt" \
      --session "$(half_session a11y@example.org)" || fail "$name: axe (passkey step)"
    # The same page when the role asks for a second factor and there is none.
    "$E" user create --site "$site" --email a11y-enrol@example.org --role contributor >/dev/null
    node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/half-paths.txt" \
      --session "$(enrol_session a11y-enrol@example.org)" || fail "$name: axe (second factor)"
    control_room "$name" "$site" || fail "$name: axe (control room)"
    stop_pid "$ROOM"
    ROOM=""
    # The admin's pages are rendered per request: TagCheck their HTML too.
    "$E" check --dir "$site/admin-html" || fail "$name: TagCheck (admin)"
    # The admin in each of the engine's other languages (machine-drafted
    # catalogues), Arabic right to left. The switcher's link sets the
    # language for the rest of the run. Each page is also checked at a
    # 360 px phone width (longer words, Devanagari and Bengali line
    # heights in the phone's own fonts); screenshots in shots-360/.
    for lang in es fr pt zh-Hans sw hi bn ar; do
      echo "== $name admin in $lang"
      printf '%s\n' "/_engine/lang/?set=$lang&next=/admin/" "/admin/?l=$lang" \
        "/account/profile/?l=$lang" "/admin/users/?l=$lang" > "$site/admin-$lang-paths.txt"
      printf '%s\n' "/_engine/lang/?set=$lang&next=/admin/" "/admin/?l=$lang" \
        "/admin/content/article/?l=$lang" "/admin/content/article/1/?l=$lang" \
        "/admin/content/article/1/revisions/?l=$lang" > "$site/editor-$lang-paths.txt"
      node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/admin-$lang-paths.txt" \
        --login a11y@example.org --passkey "$site/a11y.passkey" --expect-lang "$lang" \
        --save "$site/admin-html-$lang" --shots "$site/shots-360" || fail "$name: axe (admin in $lang)"
      node "$TOOLS/axe-check.mjs" --base "http://localhost:$PORT" --paths "$site/editor-$lang-paths.txt" \
        --login a11y-editor@example.org --passkey "$site/a11y-editor.passkey" --expect-lang "$lang" \
        --save "$site/admin-html-$lang" --shots "$site/shots-360" || fail "$name: axe (editor in $lang)"
      "$E" check --dir "$site/admin-html-$lang" || fail "$name: TagCheck (admin in $lang)"
    done
  fi
  kill "$SERVER" 2>/dev/null || true
  wait "$SERVER" 2>/dev/null || true
  SERVER=""
}

ONLY="$*"
echo "$SITES" > "$WORK/sites.txt"
CHECKED=0
while read -r name src kind; do
  [ -n "$name" ] || continue
  if [ -n "$ONLY" ] && ! echo " $ONLY " | grep -q " $name "; then continue; fi
  check_site "$name" "$src" "$kind"
  CHECKED=$((CHECKED + 1))
done < "$WORK/sites.txt"
# Every listed site was checked (a command that reads stdin inside the loop
# would end it early, silently).
if [ -z "$ONLY" ] && [ "$CHECKED" -ne "$(grep -c . "$WORK/sites.txt")" ]; then
  fail "only $CHECKED of $(grep -c . "$WORK/sites.txt") sites were checked"
fi

if [ -s "$WORK/failed.txt" ]; then
  echo "== accessibility problems found:"
  sed 's/^/   /' "$WORK/failed.txt"
  exit 1
fi
echo "== no accessibility problems found by TagCheck or axe-core"
