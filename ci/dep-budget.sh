#!/bin/sh
# Fails when a Cargo lockfile gains a crate. A PR that removes one lowers the number here; a PR
# that must add one raises it, so the addition shows in review.
set -eu
fail=0
check() {
  n=$(grep -c '^name = ' "$1")
  echo "$1: $n crates (budget $2)"
  [ "$n" -le "$2" ] || fail=1
}
check Cargo.lock 39
check fuzz/Cargo.lock 12
exit $fail
