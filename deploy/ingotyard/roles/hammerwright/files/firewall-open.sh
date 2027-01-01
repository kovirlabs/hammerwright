#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
# Opens the given firewalld services in the default zone, now and after a
# restart. Does nothing when firewalld isn't installed or running. The last
# line says whether anything was opened (`changed=yes|no`).
#
#   firewall-open.sh <service>...
set -eu
changed=no
if command -v firewall-cmd >/dev/null && firewall-cmd --quiet --state 2>/dev/null; then
  for service in "$@"; do
    for when in "" --permanent; do
      # $when is empty or one option.
      # shellcheck disable=SC2086
      if ! firewall-cmd --quiet $when --query-service="$service"; then
        firewall-cmd --quiet $when --add-service="$service"
        changed=yes
      fi
    done
  done
fi
echo "changed=$changed"
