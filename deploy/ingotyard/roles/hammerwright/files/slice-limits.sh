#!/bin/sh
# SPDX-License-Identifier: MIT OR Apache-2.0
# The limits of the sites' slice and each site's memory ceiling, for the
# memory, CPUs and host settings this machine has now ("The sites' slice and
# the host's reserve" in the deployment guide). `engine host slice --write`
# always writes its drop-ins, so this compares them before and after: the
# last line says whether a limit changed (`changed=yes|no`).
#
#   slice-limits.sh <engine binary>
set -eu
dir=/etc/systemd/system
limits() {
  for f in "$dir"/hammerwright*.d/50-reserve.conf "$dir"/hammerwright*.d/50-ceiling.conf; do
    [ ! -e "$f" ] || sha256sum "$f"
  done
}
before=$(limits)
"$1" host slice --write "$dir"
if [ "$(limits)" = "$before" ]; then echo changed=no; else echo changed=yes; fi
