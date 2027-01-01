# Shared by scripts/test-postgres.sh and scripts/check-queries.sh (sourced).

# Fixed ports the check scripts listen on stay below 32768: Linux hands out
# 32768-60999 (macOS 49152-65535) to outgoing connections, and one of those
# can hold a port for a minute after closing ("Address already in use").

# `docker compose up -d --wait` for one test service, with a diagnosis and
# up to two retries when it fails: on a cold start a container's health
# check can time out on a loaded machine, and a published port in the
# kernel's ephemeral range (55432, 59000, ...) can briefly be the local port
# of some connection. The failure is printed, never silent.
compose_up() {
  n=0
  # --no-recreate: never replace a running test container (the owner keeps
  # them running; a moved checkout made compose see a changed config).
  until docker compose -f "$1" up -d --wait --no-recreate; do
    n=$((n + 1))
    echo "compose_up: $1 failed to start (attempt $n):" >&2
    docker compose -f "$1" ps -a >&2 || true
    docker compose -f "$1" logs --tail 20 >&2 || true
    if [ "$n" -ge 3 ]; then
      echo "compose_up: giving up on $1" >&2
      return 1
    fi
    sleep 3
  done
}

psql_c() { docker exec -i wrought-test-postgres psql -q -v ON_ERROR_STOP=1 -U wrought "$@"; }

# Start the container and wait until the *real* server answers a query over
# TCP on the published port. `docker compose --wait` alone is not enough on
# a fresh volume: the image's initdb step runs a temporary server (Unix
# socket only) and restarts it, and anything that connects in that window
# fails ("the database system is shutting down").
start_postgres() {
  compose_up deploy/compose.postgres.yml
  i=0
  ok=0
  while [ "$ok" -lt 3 ]; do
    if docker exec -e PGPASSWORD=wrought wrought-test-postgres \
        psql -h 127.0.0.1 -U wrought -d wrought -Atc 'SELECT 1' >/dev/null 2>&1; then
      ok=$((ok + 1))
    else
      ok=0
    fi
    i=$((i + 1))
    if [ "$i" -gt 120 ]; then
      echo "wrought-test-postgres did not become ready" >&2
      docker logs --tail 30 wrought-test-postgres >&2
      exit 1
    fi
    sleep 0.25
  done
  # Throwaway data: no durability. Every test's DROP DATABASE forces an
  # immediate checkpoint; with fsync on, one took 9 s on a busy disk while
  # two test runs shared the server, and new connections timed out behind
  # it (DECISIONS.md, "Test databases on a shared server"). A reload, not a
  # restart: the container keeps running (deploy/compose.postgres.yml sets
  # the same for a new one).
  psql_c -d postgres -Atc "ALTER SYSTEM SET fsync = off" \
    -c "ALTER SYSTEM SET full_page_writes = off" \
    -c "ALTER SYSTEM SET synchronous_commit = off" \
    -c "SELECT pg_reload_conf()" >/dev/null
}

# A PostgreSQL of this run's own, with its data in memory, for the tests of
# the acceptance scripts; sets and exports ENGINE_TEST_DATABASE_URL. Dropping
# a test database forces a checkpoint, and on the shared server's disk, behind
# another job's writes, one took 83 s with fsync off (almost none of it
# PostgreSQL's own writing), while an engine gives up on a connection after
# 2 s. The settings are deploy/compose.postgres.yml's. Call
# `drop_own_postgres` from the script's EXIT trap, set before.
OWN_PG=""
own_postgres() {
  OWN_PG="wrought-test-acceptance-$$"
  docker run -d --name "$OWN_PG" --tmpfs /var/lib/postgresql/data:rw,size=4g --shm-size 256m \
    -e POSTGRES_USER=wrought -e POSTGRES_PASSWORD=wrought -e POSTGRES_DB=wrought \
    -p 127.0.0.1::5432 postgres:17 postgres -c max_connections=300 -c fsync=off \
    -c full_page_writes=off -c synchronous_commit=off >/dev/null
  # Over TCP: the image's first, temporary server listens on its socket only.
  i=0
  until docker exec -e PGPASSWORD=wrought "$OWN_PG" \
    psql -h 127.0.0.1 -U wrought -d wrought -Atc 'SELECT 1' >/dev/null 2>&1; do
    i=$((i + 1))
    if [ "$i" -gt 240 ]; then
      docker logs --tail 20 "$OWN_PG" >&2
      exit 1
    fi
    sleep 0.25
  done
  ENGINE_TEST_DATABASE_URL="postgres://wrought:wrought@$(docker port "$OWN_PG" 5432/tcp | head -1)/wrought"
  export ENGINE_TEST_DATABASE_URL
}
drop_own_postgres() {
  [ -z "$OWN_PG" ] || docker rm -f -v "$OWN_PG" >/dev/null 2>&1 || true
}

# Start the MinIO container (S3 tests) and wait until it answers.
start_minio() {
  compose_up deploy/compose.minio.yml
}

# The variables the S3 tests read, for the container's public test
# credentials (deploy/compose.minio.yml).
minio_env() {
  echo "ENGINE_TEST_S3_ENDPOINT=http://127.0.0.1:${HAMMERWRIGHT_MINIO_PORT:-59000}"
  echo "ENGINE_TEST_S3_ACCESS_KEY_ID=wrought-test"
  echo "ENGINE_TEST_S3_SECRET_ACCESS_KEY=wrought-test-secret"
}

# Whether the MinIO container answers.
minio_up() {
  curl -fs -o /dev/null "http://127.0.0.1:${HAMMERWRIGHT_MINIO_PORT:-59000}/minio/health/live" 2>/dev/null
}

# Start the local OpenID Connect provider (Dex, deploy/compose.oidc.yml)
# for the `oidc` end-to-end test and export ENGINE_TEST_OIDC_ISSUER. Set
# HAMMERWRIGHT_NO_OIDC=1 to skip it (the test is then skipped too).
start_oidc() {
  if [ "${HAMMERWRIGHT_NO_OIDC:-}" = "1" ]; then
    return 0
  fi
  compose_up deploy/compose.oidc.yml
  ENGINE_TEST_OIDC_ISSUER="http://127.0.0.1:59110/dex"
  export ENGINE_TEST_OIDC_ISSUER
}

# Stop a background process a check started (an engine) and wait until it
# is gone: SIGTERM, then SIGKILL after 10 s. A script must not exit while
# its engine still holds a port or a database file the next one uses.
stop_pid() {
  [ -n "${1:-}" ] || return 0
  kill "$1" 2>/dev/null || return 0
  n=0
  while kill -0 "$1" 2>/dev/null; do
    n=$((n + 1))
    if [ "$n" -gt 100 ]; then
      echo "stop_pid: $1 did not exit on SIGTERM; killing it" >&2
      kill -9 "$1" 2>/dev/null || true
      break
    fi
    sleep 0.1
  done
  wait "$1" 2>/dev/null || true
}

# Fail, naming the process, if something already listens on 127.0.0.1:$1
# (a server an earlier run left behind would otherwise answer for ours).
require_free_port() {
  if ! python3 -c 'import socket,sys; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("127.0.0.1", int(sys.argv[1])))' "$1" 2>/dev/null; then
    echo "port $1 is already in use:" >&2
    (ss -ltnp "sport = :$1" 2>/dev/null || true) >&2
    return 1
  fi
}

# Throwaway databases for the check scripts (check-caching, check-editor,
# check-a11y, check-front-door). The server is HAMMERWRIGHT_PG_URL when set (a
# running PostgreSQL such as a CI `services: postgres` container, reached
# with the `psql` client), otherwise the wrought-test-postgres container,
# started here. `check_db <tag>` creates `hammerwright_check_<tag>_<pid>` and
# sets CHECK_DB_URL to its URL (not in a `$(...)` subshell, so the script
# remembers it); `drop_check_dbs` (call it from the script's cleanup) drops
# every database this script created.
CHECK_DBS=""
# Stdin is /dev/null: `docker exec -i` would otherwise eat the input of a
# `while read` loop the caller is in (check-a11y.sh's list of sites).
check_pg_sql() {
  if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
    psql "$HAMMERWRIGHT_PG_URL" -q -v ON_ERROR_STOP=1 -c "$1" >/dev/null </dev/null
  else
    psql_c -d wrought -c "$1" >/dev/null </dev/null
  fi
}
check_pg_server() {
  if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
    echo "${HAMMERWRIGHT_PG_URL%/*}"
  else
    echo "postgres://wrought:wrought@127.0.0.1:${HAMMERWRIGHT_PG_PORT:-55432}"
  fi
}
check_pg_ready() {
  [ -n "${HAMMERWRIGHT_PG_URL:-}" ] || start_postgres
}
check_db() {
  db="hammerwright_check_$(echo "$1" | tr -c 'a-z0-9\n' '_')_$$"
  CHECK_DBS="$CHECK_DBS $db"
  check_pg_sql "CREATE DATABASE $db"
  CHECK_DB_URL="$(check_pg_server)/$db"
}
drop_check_dbs() {
  for db in $CHECK_DBS; do
    check_pg_sql "DROP DATABASE IF EXISTS $db WITH (FORCE)" || true
  done
  CHECK_DBS=""
}

# rustdoc builds each doctest into the system's temporary folder and runs
# it from there; where /tmp is mounted `noexec` (this development machine)
# every doctest fails, and the merged doctests of edition 2024 say only
# "doctest failed" (DECISIONS.md, "Test client and factories", doctests).
# When TMPDIR (or /tmp) cannot run programs, point TMPDIR at one that can,
# outside the workspace: a crate generated there (engine-cli's
# generated_app_crate_compiles_and_runs) would be taken for a member of this
# workspace. $XDG_RUNTIME_DIR (a tmpfs as well); else a new folder under
# /tmp, when only TMPDIR was the problem; else the user's cache folder;
# target/tmp only as the last resort.
exec_tmpdir() {
  t="${TMPDIR:-/tmp}"
  if can_exec_in "$t"; then
    return 0
  fi
  under_tmp=""
  if [ "$t" != /tmp ] && can_exec_in /tmp; then
    under_tmp=$(mktemp -d /tmp/hammerwright-tmp.XXXXXX 2>/dev/null) || under_tmp=""
  fi
  for d in "${XDG_RUNTIME_DIR:+$XDG_RUNTIME_DIR/hammerwright-tmp}" "$under_tmp" \
    "${XDG_CACHE_HOME:-${HOME:-/nonexistent}/.cache}/hammerwright-tmp" "$(pwd)/target/tmp"; do
    [ -n "$d" ] || continue
    mkdir -p "$d" 2>/dev/null || continue
    if can_exec_in "$d"; then
      echo "note: $t cannot run programs (noexec); TMPDIR=$d for the doctests" >&2
      TMPDIR=$d
      export TMPDIR
      return 0
    fi
  done
  echo "warning: no temporary folder that can run programs: doctests will fail" >&2
}
can_exec_in() {
  probe="$1/hammerwright-exec-probe-$$"
  printf '#!/bin/sh\nexit 0\n' >"$probe" 2>/dev/null || return 1
  chmod +x "$probe"
  if "$probe" 2>/dev/null; then
    rm -f "$probe"
    return 0
  fi
  rm -f "$probe"
  return 1
}

# For the accessibility and phone checks of the cms-site: author 1 is a
# local copy of a library's (D055), with a field overridden here and changed
# in the library since, one library to subscribe to and one that failed.
# shellcheck disable=SC2034 # used by the scripts that source this
SHARE_SQL="UPDATE engine_share_site SET organisation = 'Acme', offering = true, bundle_at = now();
  INSERT INTO engine_share_offers (item_type, slug) VALUES ('author', ''), ('article', 'a-long-slug-that-has-to-wrap-on-a-phone');
  INSERT INTO engine_share_libraries (cell, name, offered_key, public_key, organisation, subscribed_at, imported_at, error, notes) VALUES
    ('01900000-0000-7000-8000-000000000001', 'main-library', 'aa', 'aa', 'Acme', now(), now(), 'article/x: the title is too long',
     '[\"article/y: this site has no such type\"]'),
    ('01900000-0000-7000-8000-000000000002', 'other-library', 'bb', NULL, NULL, NULL, NULL, NULL, '[]');
  INSERT INTO engine_share_items (library, item_type, slug, item_id, fields, overrides, conflicts)
  SELECT '01900000-0000-7000-8000-000000000001', 'author', slug, id, '{\"name\": \"The name in the library\", \"bio\": null}', '{name}', '{name}'
  FROM content_author WHERE id = 1"

# For the same two checks, on a site `editorial_config` set up: submissions
# older than the rule that waits (its confirmation page has a count), holds
# with long names on a submission and on article 1, and a draft of article 1
# that its hold kept.
# shellcheck disable=SC2034
RETENTION_SQL="INSERT INTO engine_form_submissions (form, data, created_at)
    SELECT 'visit', '{\"email\": \"someone.with.a.long.name@example.org\"}', now() - interval '60 days' FROM generate_series(1, 2);
  INSERT INTO engine_consents (id, subject, purpose, state, wording, lang, form, user_id, recorded_by, at) VALUES
    (1000001, 'someone.with.a.long.name@example.org', 'newsletter', 'given', 'Send me the newsletter. I can unsubscribe at any time.', 'en', 'newsletter', 1, NULL, now() - interval '2 days'),
    (1000002, 'someone.with.a.long.name@example.org', 'offers', 'given', 'Send me offers, at most once a month.', 'en', 'visit', 1, NULL, now() - interval '2 days'),
    (1000003, 'someone.with.a.long.name@example.org', 'offers', 'withdrawn', NULL, NULL, 'visit', 1, 'checks@example.org', now()),
    (1000004, 'post:0123456789abcdef', 'a-purpose-with-quite-a-long-name-here', 'not_given', 'Call me about it.', 'en', 'visit', NULL, NULL, now());
  INSERT INTO engine_legal_holds (name, reason, kind, target_type, target_id, set_by) VALUES
    ('Case 2026/0117-HARBOUR', 'A claim about the visit in May', 'submission', 'visit', 1, 'checks@example.org'),
    ('Case 2026/0118-FORGE', 'A dispute about the text', 'item', 'article', 1, 'checks@example.org');
  INSERT INTO engine_held_drafts (item_type, item_id, version, base_version, slug, fields, author, created_at, updated_at)
    SELECT 'article', id, 1000000001, version, slug, '{\"title\": \"A title that was replaced\"}', 'checks@example.org', now(), now()
    FROM content_article WHERE id = 1;
  INSERT INTO engine_privacy_requests (id, kind, status, account_id, report, finished_at, expires_at) VALUES
    (1000001, 'check', 'done', 1000001, '{\"lines\": [
      {\"table\": \"engine_users\", \"what\": \"The account\", \"action\": \"delete\", \"rows\": 1, \"held\": 0, \"why\": \"\"},
      {\"table\": \"engine_form_submissions\", \"what\": \"Form submissions\", \"action\": \"delete\", \"rows\": 12, \"held\": 2, \"why\": \"\"},
      {\"table\": \"engine_orders\", \"what\": \"Orders\", \"action\": \"unlink\", \"rows\": 3, \"held\": 0, \"why\": \"Kept: payment records are needed for accounting, tax and refunds. They no longer name the account.\"},
      {\"table\": \"engine_audit\", \"what\": \"Audit log: what this person did\", \"action\": \"keep\", \"rows\": 48, \"held\": 0, \"why\": \"Kept: the audit log cannot be changed.\"}],
      \"stops\": [], \"unregistered\": [\"app_a_table_with_quite_a_long_name\"]}', now(), now() + interval '1 day')"
# The tables of /admin/security/'s SCIM and group sections: a client's token
# in use and a revoked one, and groups that give a role.
# shellcheck disable=SC2034
PROVISIONING_SQL="INSERT INTO engine_scim_tokens (name, token_hash, prefix, last_used_at, revoked_at) VALUES
    ('The directory of the head office', sha256('check-1'), 'scim_check1', now(), NULL),
    ('An old directory', sha256('check-2'), 'scim_check2', NULL, now());
  INSERT INTO engine_group_roles (source, group_name, role, priority) VALUES
    ('scim', 'Newsroom editors of the northern harbour', 'editor', 10),
    ('scim', 'Volunteers', 'contributor', 20)"

# One or more SQL statements on the throwaway database of `check_db`; prints
# the rows, unaligned.
check_sql() {
  if [ -n "${HAMMERWRIGHT_PG_URL:-}" ]; then
    psql "$CHECK_DB_URL" -qtA -v ON_ERROR_STOP=1 -c "$1" </dev/null
  else
    psql_c -q -d "${CHECK_DB_URL##*/}" -tA -c "$1" </dev/null
  fi
}

# For the same two checks: a half-signed-in session of the account with
# this address, which still owes its passkey after a provider sign-in
# (/account/passkey-step/; no provider runs here). Prints its cookie's token.
half_session() {
  token=$(head -c 32 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=\n')
  check_sql "INSERT INTO engine_sessions (token_hash, user_id, csrf_token, stage, expires_at)
    SELECT sha256('$token'), id, 'half', 'passkey', now() + interval '1 hour'
    FROM engine_users WHERE email = '$1'" >/dev/null
  echo "$token"
}

# For the same two checks: a session of the contributor with this address,
# whose role now asks for a second factor it doesn't have
# (/account/passkey-step/ adds the first one). Prints its cookie's token.
enrol_session() {
  check_sql "UPDATE engine_roles SET second_factor = true WHERE name = 'contributor'" >/dev/null
  half_session "$1"
}

# For the same two checks, once their accounts exist: every account has let
# that app in, so /account/apps/ has something to list.
connect_app() {
  check_sql "INSERT INTO engine_oauth_grants (id, app_id, user_id, scopes, resource, code_hash,
        code_expires_at, redirect_uri, challenge, created_at, expires_at)
      SELECT 1000 + id, 1001, id, '[\"read\"]', '', sha256(id::text::bytea), now(),
        'https://another-long-host-name.notes.example.org/signed-in', '', now(),
        now() + interval '30 days' FROM engine_users;
    INSERT INTO engine_oauth_tokens (grant_id, kind, token_hash, scopes, created_at, expires_at)
      SELECT id, 'refresh', code_hash, scopes, now(), expires_at FROM engine_oauth_grants
        WHERE app_id = 1001" >/dev/null
}

# For the same two checks: what the editorial pages (v0.1.2) need to have
# something to show. `editorial_config SITE`, before `migrate`: articles in
# a second language, written right to left.
editorial_config() {
  sed -i 's/^\[database\]$/[i18n]\nlocales = ["en", "ar"]\n\n[database]/' "$1/site.toml"
  sed -i 's/^label = "Article"$/label = "Article"\ntranslatable = true/' "$1/types/article.toml"
  printf '\n[api.oauth]\nenabled = true\n' >> "$1/site.toml"
  # /admin/security/ shows its SCIM and group sections only with a source.
  printf '\n[auth.scim]\nenabled = true\n' >> "$1/site.toml"
  # A form file whose retention rule waits to be confirmed.
  mkdir -p "$1/forms"
  printf 'title = "Visit"\nretention_days = 30\n[[fields]]\nname = "email"\n' > "$1/forms/visit.toml"
  "$E" types sync --site "$1" >/dev/null
}

# `editorial_seed SITE FILES`, after `content seed` and before `build`:
# - article 1 was edited after release 2 published it (its rollback asks),
#   has an Arabic translation that is out of date and a day it goes offline;
# - article 3 is published with a draft staged over it, and is in the draft
#   release 1 with the draft article 4;
# - $REVIEW_ID is a draft at the last step of its workflow, with a broken
#   link and a skipped heading for the quality checks;
# - FILES holds an XLIFF file with a new and a stale translation, and two
#   bundles that differ from the site: content.zip and config.zip.
# Then writes the pages to open into FILES/admin-paths.txt and
# FILES/editor-paths.txt, each under an account that may (D039).
editorial_seed() {
  mkdir -p "$2"
  "$E" flags on --site "$1" a-flag-only-the-bundle-has >/dev/null
  "$E" env export --site "$1" --config --out "$2/config.zip" >/dev/null
  "$E" flags delete --site "$1" a-flag-only-the-bundle-has >/dev/null
  "$E" env export --site "$1" --content article --out "$2/content.zip" >/dev/null
  "$E" content set article 1 --site "$1" --set "summary=Edited after its release." --publish >/dev/null
  "$E" content set article 3 --site "$1" --set "title=A drawbored mortise and tenon, revised" >/dev/null
  "$E" content create article --site "$1" --set "title=A draft with quality warnings" \
    --set "body=## Heading

#### Skips a level

[A broken link](/articles/there-is-no-such-article-anywhere-on-this-site/)" >/dev/null
  REVIEW_ID=$(check_sql "SELECT max(id) FROM content_article")
  check_sql "INSERT INTO content_article (slug, status, title, summary, body, published_at,
        locale, translation_group, source_version)
      SELECT 'tashih-alfara', 'published', 'تسوية قاعدة الفأرة', 'ملخص', 'نص المقال', now(), 'ar', id, 1
      FROM content_article WHERE id = 1;
    INSERT INTO engine_workflow_def (id, item_type, name) VALUES (1000, 'article', 'Article review');
    INSERT INTO engine_workflow_step (def_id, position, name, role, quorum, due_hours) VALUES
      (1000, 1, 'Copy edit', 'editor', 1, 24), (1000, 2, 'Publish', 'editor', 1, 72);
    -- A step nobody can complete (contributors do not publish): the warning.
    INSERT INTO engine_workflow_def (id, item_type, section, name) VALUES (1001, 'article', 'path:zz-', 'Stuck review');
    INSERT INTO engine_workflow_step (def_id, position, name, role, quorum, due_hours) VALUES
      (1001, 1, 'Publish', 'contributor', 1, 24);
    INSERT INTO engine_workflow (item_type, item_id, def_id, step, due_at, title)
      VALUES ('article', $REVIEW_ID, 1000, 2, now() - interval '1 hour', 'A draft with quality warnings');
    INSERT INTO engine_workflow_comment (item_type, item_id, body)
      VALUES ('article', $REVIEW_ID, 'Is the link right? https://example.org/a/very/long/address/that/has/to/wrap/on/a/phone/');
    INSERT INTO engine_item_unpublish (item_type, item_id, unpublish_at)
      VALUES ('article', 1, now() + interval '30 days');
    INSERT INTO engine_releases (id, name) VALUES (1, 'Spring campaign');
    INSERT INTO engine_releases (id, name, state, publish_at, published_at)
      VALUES (2, 'Winter campaign', 'published', now(), now());
    SELECT setval('engine_releases_id_seq', 2);
    INSERT INTO engine_release_items (release_id, item_type, item_id, draft_version, live_version, staged)
      SELECT 1, 'article', item_id, version, base_version, true FROM engine_staged_drafts
        WHERE item_type = 'article' AND item_id = 3
      UNION ALL SELECT 1, 'article', id, version, NULL, false FROM content_article WHERE id = 4;
    INSERT INTO engine_release_items (release_id, item_type, item_id, draft_version, published_version, open)
      SELECT 2, 'article', id, version - 1, version - 1, false FROM content_article WHERE id = 1;
    -- An app that asks for access: its page, and the editor's consent page.
    INSERT INTO engine_oauth_apps (id, client_id, name, secret_hash, redirect_uris, scopes)
      VALUES (1000, 'app_check', 'Field notes for the workshop', 'x',
        '[\"https://a-long-host-name.notes.example.org/signed-in\"]', '[\"write\"]');
    -- One that registered itself (see connect_app).
    INSERT INTO engine_oauth_apps (id, client_id, name, redirect_uris, scopes, self_registered,
        consented_at)
      VALUES (1001, 'app_self', 'An app with a long name that registered itself',
        '[\"https://another-long-host-name.notes.example.org/signed-in\"]', '[\"read\"]', true, now())" >/dev/null
  # One item in the archive.
  "$E" content create --site "$1" article --slug old-harbour-news \
    --set 'title=Old news from the harbour, kept in the archive' --set body=Text >/dev/null
  "$E" content archive --site "$1" article old-harbour-news >/dev/null
  cat > "$2/article-ar.xlf" <<'XLF'
<?xml version="1.0" encoding="UTF-8"?>
<xliff xmlns="urn:oasis:names:tc:xliff:document:2.0" version="2.0" srcLang="en" trgLang="ar">
 <file id="article.1.v1" original="article/1">
  <unit id="summary"><segment><source>Lapping a sole flat on sandpaper and glass.</source><target>تسوية القاعدة على ورق الصنفرة والزجاج.</target></segment></unit>
 </file>
 <file id="article.2.v1" original="article/2">
  <unit id="title"><segment><source>Why wrought iron lasts</source><target>لماذا يدوم الحديد المطاوع</target></segment></unit>
  <unit id="body"><segment><source>Text.</source><target>نص المقال باللغة العربية.</target></segment></unit>
 </file>
</xliff>
XLF
  printf '%s\n' /admin/workflows/ /admin/releases/ /admin/releases/1/ '/admin/releases/1/?checks=1' \
    /admin/releases/2/ '/admin/releases/2/ >> button[value="rollback"]' /admin/environments/ \
    "/admin/environments/ >> upload:$2/config.zip >> main form[enctype] button" \
    /admin/apps/ /admin/apps/1000/ /admin/apps/1001/ > "$2/admin-paths.txt"
  printf '%s\n' /admin/review/ /admin/releases/ /admin/releases/1/ '/admin/releases/1/?checks=1' \
    /admin/schedule/article/1/ "/admin/content/article/$REVIEW_ID/" /admin/content/article/3/ \
    /admin/content/article/3/staged/ /admin/content/article/1/translations/ \
    /admin/translations/ '/admin/translations/?lang=ar' /admin/translations/import/ \
    "/admin/translations/import/ >> upload:$2/article-ar.xlf >> main form[enctype] button" \
    /admin/environments/ \
    "/admin/environments/ >> upload:$2/content.zip >> main form[enctype] button" \
    /admin/media/ '/admin/media/?q=a&rights=open&select=1' /admin/media/1/ /admin/media/folders/ \
    /admin/sharing/author/1/ /admin/content/author/1/ \
    '/_engine/oauth/authorize?response_type=code&client_id=app_check&scope=read+write:article&code_challenge_method=S256&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM' \
    '/_engine/oauth/authorize?response_type=code&client_id=app_self&scope=read&code_challenge_method=S256&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM' \
    /account/apps/ /account/profile/ \
    > "$2/editor-paths.txt"
}
