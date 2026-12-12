#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
# A site's secrets and database logins, made on the host the first time and
# never replaced ("Many sites on one host" in the deployment guide):
#
#   /etc/hammerwright/sites/<site>.env        ENGINE_DATABASE_URL (<site>_app),
#                                             ENGINE_SECRET_KEY
#   /etc/hammerwright/sites/<site>.owner.env  ENGINE_DATABASE_OWNER_URL (<site>_owner)
#
# both root's, mode 0600, and the database with its two logins from
# `engine migrate roles`. Nothing secret is printed, put on a command line
# or logged: the passwords reach psql on its standard input. The last line
# says whether anything was made (`changed=yes|no`).
#
# A site whose database exists without its files is refused: a new site key
# would lock its sealed credentials away, so restore the files instead.
#
#   site-secrets.sh <site> <engine binary>
set -eu
umask 077
site=$1
engine=$2
dir=/etc/hammerwright/sites
env=$dir/$site.env
owner=$dir/$site.owner.env

pg() { runuser -u postgres -- psql -X -q -v ON_ERROR_STOP=1 "$@"; }
roles=$(pg -tAc "SELECT count(*) FROM pg_roles WHERE rolname IN ('${site}_owner', '${site}_app')")
db=$(pg -tAc "SELECT count(*) FROM pg_database WHERE datname = '$site'")
changed=no

if [ ! -e "$env" ] || [ ! -e "$owner" ]; then
  if [ "$roles" != 0 ] || [ "$db" != 0 ]; then
    echo "site $site: its database or logins exist but $env or $owner is missing; restore them from a backup (a new site key would lose the site's sealed credentials)" >&2
    exit 3
  fi
  if [ -e "$env" ] || [ -e "$owner" ]; then
    echo "site $site: only one of $env and $owner exists; restore the other from a backup" >&2
    exit 3
  fi
  # Letters and digits only, so they need no quoting in a URL or SQL.
  rnd() { head -c "$1" /dev/urandom | base64 -w0 | tr -d '+/='; }
  app_pw=$(rnd 36)
  owner_pw=$(rnd 36)
  key=$(rnd 48)
  printf 'ENGINE_DATABASE_URL=postgres://%s_app:%s@127.0.0.1/%s\nENGINE_SECRET_KEY=%s\n' \
    "$site" "$app_pw" "$site" "$key" >"$env.new"
  printf 'ENGINE_DATABASE_OWNER_URL=postgres://%s_owner:%s@127.0.0.1/%s\n' \
    "$site" "$owner_pw" "$site" >"$owner.new"
  chmod 0600 "$env.new" "$owner.new"
  mv "$owner.new" "$owner"
  mv "$env.new" "$env"
  changed=yes
fi

if [ "$roles" = 0 ] && [ "$db" = 0 ]; then
  pw() { sed -n "s|^$1=postgres://[^:]*:\([^@]*\)@.*|\1|p" "$2"; }
  app_pw=$(pw ENGINE_DATABASE_URL "$env")
  owner_pw=$(pw ENGINE_DATABASE_OWNER_URL "$owner")
  [ -n "$app_pw" ] && [ -n "$owner_pw" ] || { echo "site $site: no password in its env files" >&2; exit 3; }
  {
    "$engine" migrate roles --name "$site"
    printf 'ALTER ROLE "%s_app" PASSWORD '"'"'%s'"'"';\n' "$site" "$app_pw"
    printf 'ALTER ROLE "%s_owner" PASSWORD '"'"'%s'"'"';\n' "$site" "$owner_pw"
  } | pg >/dev/null
  changed=yes
elif [ "$roles" != 2 ] || [ "$db" != 1 ]; then
  echo "site $site: its database and logins are only partly made ($roles of 2 logins, $db database); drop them and run again" >&2
  exit 3
fi
echo "changed=$changed"
