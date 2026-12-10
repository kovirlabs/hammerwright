#!/bin/sh
# load.sh FOLDER: runs `load.py all FOLDER` and starts it again whenever it
# ends. The main process of the load's unit in scripts/check-slice.sh: at the
# memory ceiling the kernel may kill load.py itself, and a unit ends with its
# main process. This shell is the smallest process in the unit, so the
# kernel's last choice; it has no kill priority of its own (D042).
#
# When load.py is killed its processes go too, but until the last is gone they
# can hold every task the unit may have. A refused fork ends a shell, so this
# one then replaces itself (exec needs no task) and tries again.
#
# Nothing here may fork except load.py: no $(...), no sleep.

# The shell's own "Cannot fork", once per try, goes nowhere; what load.py
# says (a traceback) goes to the stderr this was started with, kept as fd 3.
[ -e "/proc/$$/fd/3" ] || exec 3>&2 2>/dev/null
trap 'exec sh "$0" "$@"' EXIT
while :; do
  status=0
  # In the background only so that the fork comes before the redirection: a
  # refusal is then reported to the shell's stderr and not to fd 3.
  python3 "${0%/*}/load.py" all "$1" 2>&3 3>&- &
  wait "$!" || status=$?
  echo "load: ended ($status), starting it again"
done
