#!/bin/sh
# Check that the engine compiles, without warnings, in every feature
# combination the spec's dependency chain allows (the presets plus each
# feature with only what it needs), that the default build has no database
# code, and that no build links SQLite (removed in 0.8; PostgreSQL is the
# only database).
#
#   scripts/check-features.sh               # cargo check each combination
#   scripts/check-features.sh build         # cargo build instead
#   scripts/check-features.sh --fail-fast   # stop at the first failure
#
# By default every combination and check runs even after one fails; the
# failures are listed together at the end and the exit status is 1, so one
# CI run shows all of them.
set -eu
cd "$(dirname "$0")/.."
FAIL_FAST=
if [ "${1:-}" = "--fail-fast" ]; then
  FAIL_FAST=1
  shift
fi
CMD="${1:-check}"
FAILED=""
# Record a failure (one line of $FAILED); with --fail-fast, stop here.
fail() {
  echo "error: $1" >&2
  FAILED="${FAILED}  - $1
"
  if [ -n "$FAIL_FAST" ]; then
    exit 1
  fi
}
# `content`, `auth`, `forms` and `media` switch on `db-postgres` (the
# database layer) themselves; `jobs`, `mail` and `payments` (auth + jobs)
# too.
for f in \
  "" \
  "db-postgres" \
  "content" \
  "publish" \
  "auth" \
  "auth,roles" \
  "admin" \
  "admin,workflow" \
  "admin,visual-editor" \
  "admin,workflow,visual-editor" \
  "forms" \
  "media" \
  "media,forms" \
  "search" \
  "search,auth" \
  "api" \
  "api,roles" \
  "admin,media,api,search" \
  "jobs" \
  "mail" \
  "forms,jobs,mail" \
  "auth,mail" \
  "auth,forms" \
  "oidc" \
  "oidc,roles" \
  "admin,oidc" \
  "app,oidc" \
  "admin,forms,media,jobs" \
  "s3" \
  "publish,s3" \
  "media,s3" \
  "content,media,s3" \
  "payments" \
  "payments,content" \
  "payments,admin" \
  "realtime" \
  "publish,realtime" \
  "jobs,realtime" \
  "cms" \
  "cms,forms" \
  "cms,realtime" \
  "app" \
  "app,payments" \
  "testing" \
  "jobs,testing" \
  "jobs,mail,testing" \
  "forms,testing" \
  "auth,testing" \
  "realtime,testing" \
  "content,testing" \
  "publish,testing" \
  "app,testing" \
  "jobs,testing,fault-injection" \
  "app,payments,testing,fault-injection"; do
  echo "== features: ${f:-<default>}"
  if [ -z "$f" ]; then
    RUSTFLAGS="-D warnings" cargo "$CMD" -q -p engine-cli || fail "cargo $CMD, features: <default>"
  else
    RUSTFLAGS="-D warnings" cargo "$CMD" -q -p engine-cli --features "$f" || fail "cargo $CMD, features: $f"
  fi
done
if ! tree=$(cargo tree -p engine-cli -e normal); then
  fail "cargo tree of the default build"
elif echo "$tree" | grep -q -E "sqlx|engine-db|image|reqwest|engine-s3"; then
  fail "the default build depends on database, media or bucket code"
fi
if ! tree=$(cargo tree --workspace --all-features -e normal,build); then
  fail "cargo tree of the all-features build"
elif echo "$tree" | grep -q -i "sqlite"; then
  fail "a build links SQLite; PostgreSQL is the only database (DECISIONS.md, v0.8)"
fi
# With `visual-editor` off nothing of the editor is in the binary.
if ! cargo build -q -p engine-cli --features "db-postgres,admin"; then
  fail "cargo build, features: db-postgres,admin (the no-editor check)"
elif grep -q -a "hammerwright-editor\|editor-dist\|@tiptap" target/debug/engine; then
  fail "an admin build without visual-editor contains the editor"
fi
if [ -n "$FAILED" ]; then
  echo >&2
  echo "Failed:" >&2
  printf '%s' "$FAILED" >&2
  exit 1
fi
echo "Default build: no sqlx, no image, no HTTP client code. No SQLite anywhere. All combinations compile."
echo "An admin build without visual-editor contains none of the editor."
