#!/bin/sh
# The load generator against a real site, all four shapes in about five
# minutes: proof that the scenarios still match the engine, not a benchmark
# (it runs a debug engine on a busy machine).
#
#   bench/proving-ground/smoke.sh [ramp|spike|soak|wake]...
#
# Builds the engine (app preset), copies examples/cms-site to
# target/loadgen-smoke with sign-up, a contact form, a live region and two
# editors added, serves it on 127.0.0.1:28400 with a PostgreSQL container of
# its own (wrought-test-loadgen-pg, 127.0.0.1:28432, so that the wake run
# may put it to sleep) and the shared Mailpit, runs run.py per shape, and
# checks the results. Results stay in target/loadgen-smoke/results; every
# process and container it started is gone afterwards.
set -eu
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
WORK=$ROOT/target/loadgen-smoke
S=$WORK/site
PORT=28400
PG_PORT=28432
PG=wrought-test-loadgen-pg
. scripts/lib.sh

SERVER=""
cleanup() {
  stop_pid "$SERVER"
  # A host with a busy disk can refuse or stall; an unremoved container
  # would hold the port for the next run.
  n=0
  while [ "$n" -lt 20 ] && [ -n "$(docker ps -aq -f "name=^$PG\$")" ]; do
    n=$((n + 1))
    timeout 30 docker rm -f -v "$PG" >/dev/null 2>&1 || sleep 1
  done
}
trap cleanup EXIT
trap 'exit 130' INT TERM
require_free_port $PORT
require_free_port $PG_PORT

echo "== engine (app preset), PostgreSQL, Mailpit"
cargo build -q -p engine-cli --features app
E=$ROOT/target/debug/engine
compose_up deploy/compose.mailpit.yml
docker rm -f -v "$PG" >/dev/null 2>&1 || true
docker run -d --name "$PG" --restart no -e POSTGRES_USER=wrought -e POSTGRES_PASSWORD=wrought \
  -p "127.0.0.1:$PG_PORT:5432" -v /var/lib/postgresql/data postgres:17 >/dev/null
n=0
until docker exec -e PGPASSWORD=wrought "$PG" psql -h 127.0.0.1 -U wrought -Atc 'SELECT 1' >/dev/null 2>&1; do
  n=$((n + 1))
  [ "$n" -le 240 ] || { docker logs --tail 20 "$PG" >&2; exit 1; }
  sleep 0.25
done

rm -rf "$WORK"
mkdir -p "$S/forms"
(cd examples/cms-site && tar --exclude=./public --exclude=./data --exclude='./.*' -cf - .) | (cd "$S" && tar -xf -)
sed -i 's/^\[auth\]$/[auth]\nregistration = "open"\nmax_registrations_per_address = 20/' "$S/site.toml"
cat >>"$S/site.toml" <<'EOT'

[mail]
from = "CMS Site <hello@cms.test>"

[[routes]]
path = "/contact/"
template = "contact.html"
mode = "request"
title = "Contact"
EOT
cat >"$S/forms/contact.toml" <<'EOT'
title = "Contact"
success = "Thank you."

[spam]
max_per_hour = 1000

[receipt]
to_field = "email"

[[fields]]
name = "email"
type = "email"
required = true

[[fields]]
name = "message"
type = "textarea"
required = true
min_length = 10
EOT
cat >"$S/templates/contact.html" <<'EOT'
{% extends "base.html" %}
{% block main %}
<h1>{{ page.title }}</h1>
{{ component("form", name="contact") }}
{% endblock %}
EOT
cat >"$WORK/region.html" <<'EOT'
{% set count %}<p>{{ listing.items | length }} articles on this page</p>{% endset %}
{{ component("live_region", id="latest", tags=["c:article"], body=count, label="Latest articles") }}
EOT
sed -i '/^<h1>/r '"$WORK/region.html" "$S/templates/articles.html"
# 2 s, below the 5 s between the control room's job counts: those count as
# use today, so a longer time never runs out (README.md, "Run shapes").
cat >"$WORK/host.toml" <<EOT
[sites.loadgen]
db_sleep_seconds = 2
db_wake_command = ["$ROOT/deploy/hammerwright-db-hook", "wake", "docker:$PG"]
db_sleep_command = ["$ROOT/deploy/hammerwright-db-hook", "sleep", "docker:$PG"]
EOT

export ENGINE_DATABASE_URL="postgres://wrought:wrought@127.0.0.1:$PG_PORT/wrought"
export ENGINE_SECRET_KEY="smoke-test key, not a secret, 0123456789abcdef"
export ENGINE_SMTP_URL="smtp://127.0.0.1:${HAMMERWRIGHT_SMTP_PORT:-51025}"
export ENGINE_PUBLIC_URL="http://127.0.0.1:$PORT"
export ENGINE_SITE_ID=loadgen
unset DATABASE_URL
"$E" migrate --site "$S" >/dev/null
"$E" media add --site "$S" "$S/media-samples/harbour-at-dusk.jpg" --alt "A harbour at dusk" >/dev/null
"$E" media add --site "$S" "$S/media-samples/forge-yard.jpg" --alt "A forge yard at sunset" >/dev/null
"$E" content seed --site "$S" >/dev/null
"$E" build --site "$S" >/dev/null
ID=$(date +%s)
for e in 1 2; do
  "$E" user create --site "$S" --email "ed$e-$ID@editors.test" --name "Editor $e" --role editor >/dev/null
done

# $@: variables for the server.
serve() {
  env "$@" "$E" serve --site "$S" --port "$PORT" >>"$WORK/serve.log" 2>&1 &
  SERVER=$!
  n=0
  until curl -fs -o /dev/null "http://127.0.0.1:$PORT/_engine/health"; do
    n=$((n + 1))
    [ "$n" -le 100 ] || { tail -n 20 "$WORK/serve.log" >&2; exit 1; }
    sleep 0.2
  done
}

cat >"$WORK/targets.json" <<EOT
{
  "mailpit": "http://127.0.0.1:${HAMMERWRIGHT_MAILPIT_PORT:-58025}",
  "sites": [{
    "name": "cms", "base": "http://127.0.0.1:$PORT", "paths": ["/", "/articles/"],
    "search": {"path": "/search/", "words": ["iron", "harbour", "forge"]},
    "members": {"paths": ["/account/", "/account/profile/"]},
    "form": {"page": "/contact/", "fields": {"email": "pg-{id}@senders.test", "message": "A message from {id}."}},
    "live": {"page": "/articles/", "tags": ["c:article"]},
    "editors": {"accounts": ["ed1-$ID@editors.test", "ed2-$ID@editors.test"],
                "type": "article", "field": "summary", "public": "/articles/"},
    "limits": {"sign_ups": [20, 3600], "forms": [1000, 3600]},
    "wake": {"published": "/", "page": "/search/?q=iron"}
  }]
}
EOT
run() {
  echo "== $1"
  python3 bench/proving-ground/run.py --targets "$WORK/targets.json" --out "$WORK/results" \
    --think 0.2-1 --shape "$@"
}

# Three sign-ins per run: the engine allows a network ten in 15 minutes.
[ $# -gt 0 ] || set -- ramp spike soak wake
for shape in "$@"; do
  stop_pid "$SERVER"
  if [ "$shape" = wake ]; then serve ENGINE_HOST_CONFIG="$WORK/host.toml"; else serve; fi
  case $shape in
    ramp) run ramp --visitors 20 --ramp-factor 2 --max-visitors 80 --step 15s --containers 2 --sign-ins 3 ;;
    spike) run spike --visitors 20 --spike-factor 4 --step 15s --sign-ins 3 ;;
    soak) run soak --visitors 40 --duration 50s --containers 2 --interval 2 --sign-ins 3 ;;
    wake)
      run wake --idle 20s --cycles 2
      [ "$(grep -c 'put to sleep$\|put to sleep;' "$WORK/serve.log")" -ge 2 ] ||
        { echo "the database did not sleep before each look" >&2; tail -n 8 "$WORK/serve.log" >&2; exit 1; }
      ;;
    *) echo "unknown shape: $shape" >&2; exit 2 ;;
  esac
done

echo "== checks"
python3 - "$WORK/results" <<'EOT'
import json, sys
from pathlib import Path
bad = []
for f in sorted(Path(sys.argv[1]).glob("2*.json")):
    r = json.loads(f.read_text())
    if not r["complete"]:
        bad.append(f"{r['shape']}: incomplete")
    for p in r["phases"]:
        # Up to 1% (the ramp's own rule) is a busy machine, not a script that
        # no longer fits the engine; the table above names the causes.
        for k, s in p["scenarios"].items():
            if s["error_rate"] > 0.01 and s["errors"] > 1:
                bad.append(f"{r['shape']} {p['name']} {k}: {s['causes']}")
    if r["shape"] == "wake":
        if any(w["first_ms"] is None or w["published_ms"] is None for w in r["wakes"]) or len(r["wakes"]) != 2:
            bad.append("wake: no answer")
        continue
    # The run's total counts its settling time too (the spike's one sign-up
    # may fall in it); older results have only the phases' counts.
    done = r.get("counts")
    if done is None:
        done = {}
        for p in r["phases"]:
            for k, s in p["scenarios"].items():
                for c, n in s["counts"].items():
                    done[c] = done.get(c, 0) + n
    for c in ("searches", "sign_ups", "sign_ins", "sent", "streams", "events", "edits", "published"):
        # Arrivals fall in a ramp's settling time, which is not counted.
        if not done.get(c) and not (r["shape"] != "spike" and c in ("sign_ups", "sign_ins", "streams")):
            bad.append(f"{r['shape']}: no {c}")
print("\n".join(bad) or "every scenario played, errors within 1%")
sys.exit(bool(bad))
EOT
left=$(docker ps -a --format '{{.Names}}' | grep '^wrought-bench-loadgen' || true)
[ -z "$left" ] || { echo "containers left behind: $left" >&2; exit 1; }
echo "smoke: ok"
