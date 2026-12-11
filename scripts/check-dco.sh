#!/bin/sh
# Check that every commit in a range carries a Developer Certificate of
# Origin sign-off (CONTRIBUTING.md, "Licensing of contributions"): a
# `Signed-off-by: Name <email>` trailer whose email is the commit author's.
# Merge commits are skipped. CI runs it for pull requests from forks (the
# `dco` job in .github/workflows/ci.yml).
#
#   scripts/check-dco.sh <base> <head>     # e.g. origin/main HEAD
set -eu

[ $# -eq 2 ] || { echo "usage: $0 <base> <head>" >&2; exit 2; }
base=$1 head=$2

fail=0 count=0
for c in $(git rev-list --no-merges "$base..$head"); do
  count=$((count + 1))
  email=$(git log -1 --format='%ae' "$c" | tr 'A-Z' 'a-z')
  if git log -1 --format='%(trailers:key=Signed-off-by,valueonly)' "$c" \
      | tr 'A-Z' 'a-z' | grep -qF "<$email>"; then
    continue
  fi
  echo "check-dco: $(git log -1 --format='%h %s' "$c"): no 'Signed-off-by:' line for its author <$email>" >&2
  fail=1
done

if [ "$fail" = 1 ]; then
  echo "check-dco: sign off each commit (git commit -s; for a branch: git rebase --signoff $base) and push again" >&2
  exit 1
fi
echo "check-dco: ok ($count commits signed off)"
