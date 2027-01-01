#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
# Adds the SELinux rules in HAMMERWRIGHT_SELINUX_RULES to this machine's
# policy, one a line as `semanage export` prints them, and labels the
# folders given. Only missing
# rules are added, all in one policy build. It never changes the mode
# (enforcing stays enforcing), and the rules are kept on a machine where
# SELinux is off, ready for when it is on. Without a policy installed (some
# container images) there is nothing to do. The last line says whether
# anything changed (`changed=yes|no`).
#
#   selinux-rules.sh <path>...
set -eu
if [ ! -e /etc/selinux/config ]; then
  echo changed=no
  exit 0
fi
new=$(mktemp)
have=$(mktemp)
trap 'rm -f "$new" "$have"' EXIT
semanage export >"$have"
printf '%s\n' "$HAMMERWRIGHT_SELINUX_RULES" | grep . | grep -vFx -f "$have" >"$new" || [ $? = 1 ]
changed=no
if [ -s "$new" ]; then
  semanage import -f "$new"
  changed=yes
fi
# Also files an operator moved in, which keep the label of where they were.
if selinuxenabled; then
  relabelled=$(restorecon -R -v "$@")
  [ -z "$relabelled" ] || changed=yes
fi
echo "changed=$changed"
