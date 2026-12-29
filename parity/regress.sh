#!/bin/sh
# The performance gate (bench.yml): `build` and `update` with no change, of the last release against
# this commit, on the corpora of parity/corpora.txt. Each run takes turns; the medians compare.
# Noise, measured with one commit on both sides (3 runs on ubuntu-latest, 42 rows each): build time
# 0.98-1.03, update time 0.96-1.10, peak memory 0.97-1.05.
# Exit 1 if this commit is slower or larger than the release by more than the tolerance AND by more
# than the floor (the floor covers the phases that take some milliseconds).
# env: RUNS (5), TIME_TOL (1.15), MEM_TOL (1.10), TIME_FLOOR_MS (20), MEM_FLOOR_MB (5), CORPORA,
#      BASE_BIN, HEAD_BIN, GNU_TIME
set -e
runs=${RUNS:-5}
base_bin=${BASE_BIN:-graphify-base}
head_bin=${HEAD_BIN:-graphify}
gnu_time=${GNU_TIME:-/usr/bin/time}
corpora=${CORPORA:-$(cat "$(dirname "$0")/corpora.txt")}
w=$(mktemp -d)
mkdir "$w/home"
: >"$w/fail"

# The median of column $1 of file $2.
median() {
  awk -v c="$1" '{ print $c }' "$2" | sort -n | awk '{ a[NR] = $1 } END { print a[int((NR + 1) / 2)] }'
}

# one <side> <binary> <phase>: appends "<nanoseconds> <peak KiB>" to $w/<side>.<phase>.
one() {
  t0=$(date +%s%N)
  if ! HOME="$w/home" GRAPHIFY_OUT="$w/out-$1" GRAPHIFY_NO_TIPS=1 \
    timeout 900 "$gnu_time" -f '%M' -o "$w/rss" "$2" "$3" "$w/src" </dev/null >"$w/log" 2>&1; then
    echo "$name: $1 $3 failed:" >&2
    tail -n 5 "$w/log" >&2
    exit 1
  fi
  echo "$(($(date +%s%N) - t0)) $(tail -n 1 "$w/rss")" >>"$w/$1.$3"
}

echo "### this commit against the last release (median of $runs)"
echo
echo '| corpus | phase | release s | head s | ratio | release MB | head MB | ratio | gate |'
echo '|---|---|---|---|---|---|---|---|---|'
# A here-document, not a pipe: `exit 1` in the loop must end the script.
while read -r name url sha; do
  [ -n "$name" ] || continue
  rm -rf "$w/src" "$w"/base.* "$w"/head.*
  git init -q "$w/src"
  git -C "$w/src" fetch -q --depth 1 "$url" "$sha"
  git -C "$w/src" checkout -q FETCH_HEAD
  [ "$(git -C "$w/src" rev-parse HEAD)" = "$sha" ]
  rm -rf "$w/src/.git"
  # Read each file once, and pass the 2 s in which a fresh mtime is not trusted.
  find "$w/src" -type f -exec cat {} + >/dev/null
  sleep 2
  i=0
  while [ "$i" -lt "$runs" ]; do
    if [ $((i % 2)) -eq 0 ]; then order='base head'; else order='head base'; fi
    for side in $order; do
      if [ "$side" = base ]; then bin=$base_bin; else bin=$head_bin; fi
      rm -rf "$w/out-$side"
      one "$side" "$bin" build
      one "$side" "$bin" update
    done
    i=$((i + 1))
  done
  for phase in build update; do
    echo "$(median 1 "$w/base.$phase") $(median 2 "$w/base.$phase") $(median 1 "$w/head.$phase") $(median 2 "$w/head.$phase")" |
      awk -v n="$name" -v p="$phase" -v f="$w/fail" \
        -v tt="${TIME_TOL:-1.15}" -v mt="${MEM_TOL:-1.10}" \
        -v tf="${TIME_FLOOR_MS:-20}" -v mf="${MEM_FLOOR_MB:-5}" '{
          slow = $3 > $1 * tt && $3 - $1 > tf * 1e6
          large = $4 > $2 * mt && $4 - $2 > mf * 1024
          verdict = slow && large ? "SLOWER, LARGER" : slow ? "SLOWER" : large ? "LARGER" : "ok"
          if (slow || large) print n, p, verdict >>f
          printf "| %s | %s | %.3f | %.3f | %.2f | %.0f | %.0f | %.2f | %s |\n",
            n, p, $1 / 1e9, $3 / 1e9, $3 / $1, $2 / 1024, $4 / 1024, $4 / $2, verdict }'
  done
done <<LIST
$corpora
LIST
echo
if [ -s "$w/fail" ]; then
  echo 'FAIL: regression against the last release:'
  cat "$w/fail"
  rm -rf "$w"
  exit 1
fi
echo 'PASS'
rm -rf "$w"
