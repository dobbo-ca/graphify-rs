#!/bin/sh
# Times the same workloads in Go (`oracle -bench`) and Rust (`bench`, crates/gostd/examples/bench.rs)
# and prints a markdown table. Both print "<workload> <total ns>" lines, or "<workload> skipped".
# Not a gate: the exit status is 0 even where Rust is slower than 1.10x Go.
# Then graphify-go against graphify on the seven corpora of the P4 gate (#371): wall time and peak
# RSS of a `build` and of an `update` with no change. Not a gate either. The two tools do not build
# the same graph, so breakdown.py then shows where the nodes differ and what one node costs, and a
# corpus with files that only one tool has nodes for is timed again without them ("shared").
# usage: sh parity/bench.sh [inputs] [corpus]   (defaults: the bench stage of ci/Dockerfile)
# env: RUNS (3), CORPORA ("name url sha" lines), GRAPHIFY_GO, GRAPHIFY_RS, GNU_TIME
set -e
in=${1:-/inputs}
corpus=${2:-/corpus.txt}
t=$(mktemp -d)
oracle -bench "$in" "$corpus" >"$t/go"
bench "$in" "$corpus" >"$t/rs"
echo '| workload | go | rust | rust/go | target 1.10x |'
echo '|---|---|---|---|---|'
awk 'NR == FNR { go[$1] = $2; order[++n] = $1; next } { rs[$1] = $2 }
END {
  for (i = 1; i <= n; i++) {
    w = order[i]; g = go[w]; r = rs[w]
    if (g ~ /^[0-9]+$/ && r ~ /^[0-9]+$/ && g > 0) {
      x = r / g
      printf "| %s | %.1f ms | %.1f ms | %.2f | %s |\n", w, g / 1e6, r / 1e6, x, (x <= 1.10) ? "ok" : "slow"
    } else {
      printf "| %s | %s | %s | - | - |\n", w, g, r
    }
  }
}' "$t/go" "$t/rs"
rm -rf "$t"

runs=${RUNS:-3}
go_bin=${GRAPHIFY_GO:-graphify-go}
rs_bin=${GRAPHIFY_RS:-graphify}
gnu_time=${GNU_TIME:-/usr/bin/time}
# The corpora and commits of graphify-go docs/benchmark-upstream-v0.9.88.md.
corpora=${CORPORA:-"
graphify https://github.com/Graphify-Labs/graphify 6478eb71237c86ee5fb6a35c702835e987ca445d
redis https://github.com/redis/redis 940a4d72fc7caaed6f853b65b39920ff3fb9ac1f
curl https://github.com/curl/curl 2874cc647b0b46686c1b5b36bb927a5cb70d13fc
opencv https://github.com/opencv/opencv 73a26a423163d0284a41e997717b00933978b256
typescript https://github.com/microsoft/TypeScript c0ca4744c917430282a7de06c3e8f22d2cb87353
kubernetes https://github.com/kubernetes/kubernetes ab4fb775cf6e34ac1b1c8101ab53ac4b4444b54c
vscode https://github.com/microsoft/vscode 636f81174f3e112484c93b6a1ce611e21131d707
"}
here=$(dirname "$0")
w=$(mktemp -d)
mkdir "$w/home"

# The median of column $1 of file $2.
median() {
  awk -v c="$1" '{ print $c }' "$2" | sort -n | awk '{ a[NR] = $1 } END { print a[int((NR + 1) / 2)] }'
}

# one <side> <binary> <phase>: appends "<nanoseconds> <peak KiB>" to $w/<side>.<phase>. The clock
# is date's: the 10 ms steps of GNU time's %e are too coarse for the small corpora.
one() {
  t0=$(date +%s%N)
  if HOME="$w/home" GRAPHIFY_OUT="$w/out-$1" GRAPHIFY_NO_TIPS=1 \
    timeout 900 "$gnu_time" -f '%M' -o "$w/rss" "$2" "$3" "$w/src" </dev/null >"$w/log" 2>&1; then
    echo "$(($(date +%s%N) - t0)) $(tail -n 1 "$w/rss")" >>"$w/$1.$3"
  else
    echo "$name: $1 $3 failed:" >&2
    tail -n 5 "$w/log" >&2
    : >"$w/$1.failed"
  fi
}

echo
echo "### graphify against graphify-go v0.12.0 (median of $runs; the P4 gate is below 1.00 wall, at most 1.00 RSS)"
echo
echo '| corpus | phase | go s | rust s | rust/go | go MB | rust MB | rust/go |'
echo '|---|---|---|---|---|---|---|---|'
: >"$w/sizes"
: >"$w/breakdown"

# measure <row name>: times both sides on $w/src and prints a row for each phase.
measure() {
  rm -rf "$w"/out-* "$w"/go.* "$w"/rs.*
  i=0
  while [ "$i" -lt "$runs" ]; do
    # The sides take turns to go first.
    if [ $((i % 2)) -eq 0 ]; then order='go rs'; else order='rs go'; fi
    for side in $order; do
      if [ "$side" = go ]; then bin=$go_bin; else bin=$rs_bin; fi
      rm -rf "$w/out-$side"
      one "$side" "$bin" build
      one "$side" "$bin" update
    done
    i=$((i + 1))
  done
  for phase in build update; do
    # "<nanoseconds> <KiB>" of each side, or "- -" for a side with a failed run.
    for side in go rs; do
      if [ -e "$w/$side.failed" ]; then
        echo '- -' >"$w/$side.med.$phase"
      else
        echo "$(median 1 "$w/$side.$phase") $(median 2 "$w/$side.$phase")" >"$w/$side.med.$phase"
      fi
    done
    echo "$(cat "$w/go.med.$phase") $(cat "$w/rs.med.$phase")" | awk -v n="$1" -v p="$phase" '
      function s(ns) { return ns == "-" ? "failed" : sprintf("%.3f", ns / 1e9) }
      function mb(kib) { return kib == "-" ? "-" : sprintf("%.0f", kib / 1024) }
      function ratio(a, b) { return (a == "-" || b == "-") ? "-" : sprintf("%.2f", b / a) }
      { printf "| %s | %s | %s | %s | %s | %s | %s | %s |\n",
          n, p, s($1), s($3), ratio($1, $3), mb($2), mb($4), ratio($2, $4) }'
  done
  # The graphs must be of like size for the times to compare.
  for side in go rs; do
    g="$w/out-$side/graph.json"
    if [ -f "$g" ]; then
      echo "| $1 | $side | $(jq -r '"\(.nodes | length) | \((.links // .edges) | length)"' "$g") |" >>"$w/sizes"
    fi
  done
}

echo "$corpora" | while read -r name url sha; do
  [ -n "$name" ] || continue
  rm -rf "$w/src"
  if ! { git init -q "$w/src" && git -C "$w/src" fetch -q --depth 1 "$url" "$sha" &&
    git -C "$w/src" checkout -q FETCH_HEAD &&
    [ "$(git -C "$w/src" rev-parse HEAD)" = "$sha" ]; }; then
    echo "| $name | fetch failed | - | - | - | - | - | - |"
    continue
  fi
  rm -rf "$w/src/.git"
  # Read each file once, so that the first run does not pay for the disk alone.
  find "$w/src" -type f -exec cat {} + >/dev/null
  # Both tools distrust a file read under 2 s after its mtime: the first updates take the full path.
  sleep 2
  measure "$name"
  if [ -f "$w/out-go/graph.json" ] && [ -f "$w/out-rs/graph.json" ]; then
    # shellcheck disable=SC2046 # two words each: the time and the memory
    python3 "$here/breakdown.py" "$name" "$w/src" "$w/out-go/graph.json" "$w/out-rs/graph.json" \
      $(cat "$w/go.med.build" "$w/rs.med.build") >>"$w/breakdown" ||
      echo "breakdown of $name failed" >>"$w/breakdown"
    python3 "$here/breakdown.py" --shared "$w/out-go/graph.json" "$w/out-rs/graph.json" >"$w/one-side" ||
      : >"$w/one-side"
    removed=0
    while read -r f; do
      if [ -f "$w/src/$f" ]; then
        rm "$w/src/$f"
        removed=$((removed + 1))
      fi
    done <"$w/one-side"
    if [ "$removed" -gt 0 ]; then measure "$name shared (-$removed files)"; fi
  fi
done
echo
echo '| corpus | side | nodes | edges |'
echo '|---|---|---|---|'
cat "$w/sizes"
cat "$w/breakdown"
rm -rf "$w"
