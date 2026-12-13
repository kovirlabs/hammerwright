#!/bin/sh
# The HTTPS front door (deploy/Caddyfile.tls with front-door.caddy and
# hammerwright-site.caddy) as shipped: TLS versions and cipher suites, HTTP/2
# and HTTP/3, HSTS and the security headers, that the engine's own
# stricter headers (sign-in, admin, the visual editor's frame) survive,
# the closed world's uniform 404s and reflex list, and that an upload in
# parts gets through and goes on after a cut connection.
#
# Starts `engine serve` on the cms example (a throwaway database on
# wrought-test-postgres, dropped afterwards) and Caddy
# in a `wrought-test-front-door` container (removed afterwards) on the
# host network, bound to 127.0.0.1 on high ports. A test-only global.d
# file switches Caddy to its internal certificate authority (no ACME, no
# public calls); its keys live in the container's tmpfs and go with it.
# Probes with the host's openssl and curl.
#
#   scripts/check-front-door.sh
#
# Ports: 29443 HTTPS and HTTP/3 (HAMMERWRIGHT_TLS_PORT), 29480 HTTP
# (HAMMERWRIGHT_TLS_HTTP_PORT), 29440 the engine (HAMMERWRIGHT_TLS_ENGINE_PORT).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
WORK=$ROOT/target/front-door-work
TLS_PORT=${HAMMERWRIGHT_TLS_PORT:-29443}
HTTP_PORT=${HAMMERWRIGHT_TLS_HTTP_PORT:-29480}
EPORT=${HAMMERWRIGHT_TLS_ENGINE_PORT:-29440}
CADDY_IMAGE=caddy:2.11.8-alpine
NAME=wrought-test-front-door
. scripts/lib.sh
command -v openssl >/dev/null || { echo "needs openssl" >&2; exit 2; }

echo "== building the engine (cms preset)"
cargo build -q -p engine-cli --features cms
E=$ROOT/target/debug/engine
S=$WORK/site
rm -rf "$WORK"
mkdir -p "$S"
(cd examples/cms-site && tar --exclude=./public --exclude=./data --exclude='./.public*' -cf - .) | (cd "$S" && tar -xf -)
check_pg_ready
SERVER=""
cleanup() {
  stop_pid "$SERVER"
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  drop_check_dbs
}
trap cleanup EXIT
trap 'exit 130' INT TERM
check_db front_door
ENGINE_DATABASE_URL=$CHECK_DB_URL
export ENGINE_DATABASE_URL
"$E" migrate --site "$S" >/dev/null
"$E" content seed --site "$S" >/dev/null
"$E" build --site "$S" >/dev/null

# An editor, for the upload through the front door.
PW="an editor password, long enough"
printf '%s\n' "$PW" | "$E" user create --site "$S" --email ed@example.org --role editor \
  --password-stdin >/dev/null
"$E" user passwords --site "$S" on --accept-risk >/dev/null

# Test-only global options: internal CA, no trust store changes, high
# ports, loopback only.
mkdir -p "$WORK/global.d"
cat >"$WORK/global.d/test.caddy" <<EOF
local_certs
skip_install_trust
http_port $HTTP_PORT
https_port $TLS_PORT
default_bind 127.0.0.1
EOF

"$E" serve --site "$S" --port "$EPORT" --no-workers >"$WORK/serve.log" 2>&1 &
SERVER=$!
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" --network host --read-only --tmpfs /data --tmpfs /config \
  -e HAMMERWRIGHT_DOMAIN=localhost -e ENGINE_UPSTREAM="127.0.0.1:$EPORT" -e OUTPUT=public \
  -v "$ROOT/deploy/Caddyfile.tls:/etc/caddy/Caddyfile:ro" \
  -v "$ROOT/deploy/front-door.caddy:/etc/caddy/front-door.caddy:ro" \
  -v "$ROOT/deploy/hammerwright-site.caddy:/etc/caddy/hammerwright-site.caddy:ro" \
  -v "$WORK/global.d:/etc/caddy/global.d:ro" \
  -v "$S:/srv/site:ro" \
  "$CADDY_IMAGE" >/dev/null
B=https://localhost:$TLS_PORT
i=0
until curl -fsk -o /dev/null "$B/" 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -le 150 ] || { docker logs --tail 40 "$NAME"; tail -20 "$WORK/serve.log"; exit 1; }
  sleep 0.2
done

n=0
ok() { n=$((n + 1)); echo "ok $n - $*"; }
fail() { echo "not ok - $*" >&2; docker logs --tail 20 "$NAME" >&2; exit 1; }

# One handshake; prints openssl's output. Extra arguments go to s_client.
hs() { openssl s_client -connect "127.0.0.1:$TLS_PORT" -servername localhost "$@" </dev/null 2>&1 || true; }
proto() { printf '%s\n' "$1" | sed -n 's/^ *Protocol *: *//p' | head -1; }
cipher() { printf '%s\n' "$1" | sed -n 's/^ *Cipher *: *//p' | head -1; }
# A handshake the server refused: the client sent its hello and got an
# alert back (not a client-side refusal such as "no ciphers available").
refused() {
  printf '%s' "$1" | grep -qE 'alert (handshake failure|protocol version)|tlsv1 alert|sslv3 alert' &&
    ! printf '%s' "$1" | grep -qE 'New, TLSv|Cipher is [A-Z]'
}

out=$(hs)
[ "$(proto "$out")" = TLSv1.3 ] || fail "default handshake is $(proto "$out")"
ok "a modern client gets TLS 1.3 ($(cipher "$out"))"
for c in TLS_AES_128_GCM_SHA256 TLS_AES_256_GCM_SHA384 TLS_CHACHA20_POLY1305_SHA256; do
  out=$(hs -tls1_3 -ciphersuites "$c")
  [ "$(cipher "$out")" = "$c" ] || fail "TLS 1.3 $c: $(cipher "$out")"
done
ok "TLS 1.3 with AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305"

cert=$(hs | openssl x509 -noout -text 2>/dev/null || true)
printf '%s' "$cert" | grep -q 'id-ecPublicKey' && printf '%s' "$cert" | grep -q 'P-256' ||
  fail "certificate is not ECDSA P-256"
ok "the certificate is ECDSA P-256"

for c in ECDHE-ECDSA-AES128-GCM-SHA256 ECDHE-ECDSA-AES256-GCM-SHA384 ECDHE-ECDSA-CHACHA20-POLY1305; do
  out=$(hs -tls1_2 -cipher "$c")
  [ "$(proto "$out")" = TLSv1.2 ] && [ "$(cipher "$out")" = "$c" ] || fail "TLS 1.2 $c refused: $out"
done
ok "TLS 1.2 with ECDHE and AEAD suites only is accepted"

for c in ECDHE-ECDSA-AES128-SHA ECDHE-ECDSA-AES256-SHA ECDHE-ECDSA-AES128-SHA256 \
  ECDHE-ECDSA-AES256-SHA384 AES128-GCM-SHA256 AES256-GCM-SHA384 AES128-SHA AES256-SHA; do
  out=$(hs -tls1_2 -cipher "$c:@SECLEVEL=0")
  refused "$out" || fail "TLS 1.2 $c was not refused: $(printf '%s' "$out" | tail -5)"
done
ok "TLS 1.2 CBC, SHA-1 and RSA key exchange suites are refused"

for v in -tls1 -tls1_1; do
  out=$(hs "$v" -cipher 'DEFAULT:@SECLEVEL=0')
  printf '%s' "$out" | grep -q 'no protocols available' && fail "the client cannot offer $v here"
  refused "$out" || fail "$v was not refused: $(printf '%s' "$out" | tail -5)"
done
ok "TLS 1.0 and 1.1 are refused"

# HTTP: version, redirect, headers.
h() { curl -sk -o /dev/null -D - "$@" | tr -d '\r'; }
hv() { printf '%s\n' "$1" | awk -v n="$2" '!f && tolower($0) ~ "^"n": " { sub(/^[^:]*: /, ""); print; f = 1 }'; }
[ "$(curl -sk -o /dev/null -w '%{http_version}' "$B/")" = 2 ] || fail "no HTTP/2"
ok "HTTP/2 over TLS"
page=$(h "$B/")
alt=$(hv "$page" alt-svc)
printf '%s' "$alt" | grep -q "h3=\":$TLS_PORT\"" || fail "no HTTP/3 in Alt-Svc ($alt)"
docker logs "$NAME" 2>&1 | grep -q 'enabling HTTP/3 listener' || fail "no HTTP/3 listener in Caddy's log"
ok "HTTP/3 listens and is announced ($alt)"
r=$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' "http://localhost:$HTTP_PORT/articles/")
# (Caddy's redirect names the standard port; this test moved it, so only
# the status, scheme, host and path are checked.)
case $r in "308 https://localhost"*/articles/) ;; *) fail "http:// redirect: $r" ;; esac
ok "http:// redirects to https:// ($r)"

hsts=$(hv "$page" strict-transport-security)
[ "$hsts" = "max-age=31536000" ] || fail "HSTS is \"$hsts\""
ok "HSTS for a year, no includeSubDomains, no preload"
for pair in "x-content-type-options=nosniff" "referrer-policy=strict-origin-when-cross-origin" \
  "x-frame-options=SAMEORIGIN" "content-security-policy=frame-ancestors 'self'" \
  "permissions-policy=camera=(), microphone=(), geolocation=(), browsing-topics=()" \
  "cache-control=no-cache"; do
  k=${pair%%=*}; v=${pair#*=}
  [ "$(hv "$page" "$k")" = "$v" ] || fail "published page: $k is \"$(hv "$page" "$k")\", not \"$v\""
done
[ -z "$(hv "$page" server)" ] || fail "Server header sent"
ok "security headers on a published page"

# The engine's own headers win: the sign-in page keeps its strict policy.
login=$(h "$B/account/login/")
csp=$(hv "$login" content-security-policy)
printf '%s' "$csp" | grep -q "frame-ancestors 'none'" || fail "sign-in CSP replaced: $csp"
[ "$(printf '%s\n' "$login" | grep -ci '^content-security-policy:')" = 1 ] || fail "two CSP headers on sign-in"
[ "$(hv "$login" x-frame-options)" = DENY ] || fail "sign-in X-Frame-Options: $(hv "$login" x-frame-options)"
[ "$(hv "$login" referrer-policy)" = same-origin ] || fail "sign-in Referrer-Policy: $(hv "$login" referrer-policy)"
[ "$(hv "$login" cache-control)" = "private, no-store, no-transform" ] || fail "sign-in Cache-Control: $(hv "$login" cache-control)"
[ "$(hv "$login" strict-transport-security)" = "max-age=31536000" ] || fail "no HSTS on engine pages"
ok "the engine's stricter headers on its own pages are kept (CSP, frame, referrer)"
# Pages with a form token are not compressed, whoever asks; others are.
enc() { hv "$(curl -sk -o /dev/null -D - -H 'Accept-Encoding: zstd, gzip, br' "$@")" content-encoding; }
for p in /account/login/ "/account/login/?next=/x/" /account/reset/ /admin/; do
  [ -z "$(enc "$B$p")" ] || fail "$p is compressed ($(enc "$B$p"))"
done
[ -n "$(enc "$B/search/?q=plane")" ] || fail "the search page is not compressed"
[ -n "$(enc "$B/articles/")" ] || fail "a published page is not compressed"
ok "account and admin pages are not compressed; search and published pages are"
# The closed world (DECISIONS.md, "Closed-world routing"). A probe for a
# hidden file gets the same 404 as any other miss (this machine is never
# marked, so it can ask), and hidden files stay hidden.
body() { curl -sk -w '\n%{http_code}' "$@"; }
miss=$(body "$B/no-such-page-at-all/")
code=$(printf '%s' "$miss" | tail -n 1)
[ "$code" = 404 ] || fail "a miss is $code"
for p in /.env /.git/config; do
  [ "$(body "$B$p")" = "$miss" ] || fail "$p does not look like any other miss"
done
code=$(curl -sk -o /dev/null -w '%{http_code}' "$B/.engine-manifest.json")
[ "$code" != 200 ] || fail "the publish manifest is served"
ok "probes for hidden files look like any other miss; hidden files stay hidden"
# An upload in parts (docs, "Uploads that continue") over HTTP/2: chunks of
# any size pass, and what arrived before a lost connection is kept.
J=$WORK/jar
field() { sed -n 's/.*name="_csrf" value="\([^"]*\)".*/\1/p' | head -1; }
T=$(curl -sk -c "$J" "$B/account/login/" | field)
curl -sk -o /dev/null -b "$J" -c "$J" --data-urlencode "_csrf=$T" --data-urlencode "email=ed@example.org" \
  --data-urlencode "password=$PW" --data-urlencode "next=/admin/" "$B/account/login/"
T=$(curl -sk -b "$J" "$B/admin/media/" | field)
[ -n "$T" ] || fail "the editor could not sign in"
up() { curl -sk -b "$J" -D - -o /dev/null -H "X-CSRF-Token: $T" -H 'Tus-Resumable: 1.0.0' "$@" | tr -d '\r'; }
SIZE=8000000
{ printf '%%PDF-1.4\n'; head -c "$SIZE" /dev/urandom; } | head -c "$SIZE" >"$WORK/big.pdf"
AT=$(hv "$(up -X POST -H "Upload-Length: $SIZE" -H 'Upload-Metadata: filename YmlnLnBkZg==' \
  "$B/admin/api/media/uploads/")" location)
[ -n "$AT" ] || fail "no upload was started"
OCTETS='Content-Type: application/offset+octet-stream'
at() { hv "$(up -I "$B$AT")" upload-offset; }
# Cut off by the client after a second, at 2 MB a second.
up -X PATCH -H "$OCTETS" -H 'Upload-Offset: 0' --data-binary "@$WORK/big.pdf" --limit-rate 2M --max-time 1 "$B$AT" >/dev/null || true
i=0
O=$(at)
while [ "${O:-0}" -eq 0 ] && [ "$i" -lt 50 ]; do sleep 0.1; i=$((i + 1)); O=$(at); done
sleep 0.5
O=$(at)
[ "${O:-0}" -gt 0 ] && [ "$O" -lt "$SIZE" ] || fail "after a cut the upload is at '${O:-}'"
tail -c +$((O + 1)) "$WORK/big.pdf" >"$WORK/rest"
R=$(up -X PATCH -H "$OCTETS" -H "Upload-Offset: $O" --data-binary "@$WORK/rest" "$B$AT")
[ "$(hv "$R" upload-offset)" = "$SIZE" ] || fail "the rest did not go through: $R"
URL=$(curl -sk -b "$J" -H "X-CSRF-Token: $T" -X POST "$B${AT}finish/" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
curl -sk "$B$URL" | cmp -s - "$WORK/big.pdf" || fail "the finished upload ($URL) differs from the file"
ok "an upload goes on after a cut connection (at $O of $SIZE bytes), in chunks of megabytes"
# A marked client: its misses are refused by Caddy alone (the engine is
# stopped, so anything that reached it would be a 502), with the same 404
# page; published files are still served to it. The engine clears the
# list when it stops, so the marker is written after.
saved=$n
stop_pid "$SERVER"
SERVER=""
n=$saved
mkdir -p "$S/.engine/reflex"
: >"$S/.engine/reflex/127.0.0.1"
for p in /no-such-page-at-all/ /.env /wp-login.php; do
  [ "$(body "$B$p")" = "$miss" ] || fail "a marked client's $p is not the plain 404 from Caddy: $(body "$B$p" | tail -1)"
done
[ "$(curl -sk -o /dev/null -w '%{http_code}' "$B/")" = 200 ] || fail "a marked client lost the published home page"
rm -f "$S/.engine/reflex/127.0.0.1"
[ "$(curl -sk -o /dev/null -w '%{http_code}' "$B/no-such-page-at-all/")" = 502 ] ||
  fail "an unmarked client's miss did not go to the engine"
ok "a marked client's misses get the site's 404 from Caddy alone; published pages still load"
echo "== the HTTPS front door is configured as shipped ($n checks)"
