#!/bin/sh
# Go output tree against Rust output tree (the graphify-parity stage). No output normalisation
# beyond the recorded divergences below (see README.md).
# usage: sh compare.sh <go-out> <rs-out>
go=$1
rs=$2
fail=0
bad() { echo "DIFF: $1"; fail=1; }
# the first 40 lines of a unified diff of two files, so the log shows the text
show() { diff -a -u "$1" "$2" | head -40; }
echo "files: go $(find "$go" -type f | wc -l), rs $(find "$rs" -type f | wc -l)"

# same <go-file> <rs-file>: cmp, minus the two recorded transcript divergences (D-081, D-082):
#   .exit    ask or query exit 4 where Go exits 0; explain or path exit 3 or 4 where Go exits 1
#   .stdout  ask stdout skipped (D-120); serve without its query_graph reply (D-120)
#            explain, serve, path stdout with the D-121 confidence output Go does not print
#            god-nodes stdout with the D-206 ` - D edges` rows
#            path stdout with the D-208 `Shortest path (N hops):` header
#            (serve text is JSON-escaped: --\u003e and \u003c-- arrows)
#   .stderr  build or update stderr with the D-119 corpus-summary lines Go does not print
same() {
  cmp -s "$1" "$2" && return 0
  # D-384: path with no route exits 0 with the answer on stdout, where Go exits 1 on stderr
  noroute='^No (directed )?path found between '
  case ${2##*/} in
  *.exit)
    [ "$(cat "$1") $(cat "$2")" = "1 0" ] && grep -Eq "$noroute" "${2%.exit}.stdout" && return 0 ;;
  *.stdout)
    [ ! -s "$1" ] && grep -Eq "$noroute" "$2" && return 0 ;;
  *.stderr)
    [ ! -s "$2" ] && grep -Eq "$noroute" "${2%.stderr}.stdout" && return 0 ;;
  esac
  case ${2##*/} in
  *.exit)
    c=$(awk -v n="${2##*/}" 'BEGIN { sub(/\.exit$/, "", n) } $1 == n { print $3 }' /parity/graphify/commands.txt)
    case "$c $(cat "$1") $(cat "$2")" in
    "ask 0 4" | "query 0 4" | "explain 1 3" | "explain 1 4" | "path 1 3" | "path 1 4") return 0 ;;
    esac ;;
  *.stdout)
    c=$(awk -v n="${2##*/}" 'BEGIN { sub(/\.stdout$/, "", n) } $1 == n { print $3 }' /parity/graphify/commands.txt)
    # D-120: ask ranking and per-term seeds differ from Go, so ask stdout is skipped; the serve
    # query_graph reply (JSON-RPC id 3 of stdin/serve.jsonl, one line) is deleted from both sides
    # D-121: strip the trailing ` [TAG]` of explain connection lines, the ` [TAG]` after `[rel]` in
    # serve get_neighbors lines (JSON-escaped text), and the `Path confidence: ` lines of path
    case $c in
    ask) return 0 ;;
    explain | serve | path)
      d=
      [ "$c" = serve ] && d='/^\{"jsonrpc":"2\.0","id":3,/d'
      # D-208: path prints `Shortest path (N hops):` and indents the chain under it
      [ "$c" = path ] && d='/^Shortest path \([0-9]+ hops\):$/d;s/^  //'
      t=$(mktemp); g=$(mktemp)
      sed -E -e "$d" "$1" > "$g"
      # D-383: explain's `ID`, `Community` and `Degree` lines and its `--all` hint, Rust only
      x=
      [ "$c" = explain ] && x='/^  (ID|Community|Degree): /d;s/ \(--all lists all [0-9]+\)//'
      sed -E -e "$d" -e "$x" -e 's/^(  (->|<-) .*) \[[A-Z]+( [0-9.]+)?\]$/\1/' \
        -e 's/((-->|<--|--\\u003e|\\u003c--) [^\\]* \[[^]\\]*\]) \[[A-Z]+( [0-9.]+)?\]/\1/g' \
        -e '/^Path confidence: /d' "$2" > "$t"
      cmp -s "$g" "$t"; r=$?; rm -f "$t" "$g"; [ $r = 0 ] && return 0 ;;
    # D-206: god-nodes text rows are `  N. label - D edges`; Go pads the label to 40 columns
    god-nodes)
      g=$(mktemp)
      sed -E 's/^(  [0-9]+\. .*[^ ]) +([0-9]+ edges)$/\1 - \2/' "$1" > "$g"
      cmp -s "$g" "$2"; r=$?
      # D-206, D-632: Rust ranks no Markdown heading and no method, so its list has rows from below
      # Go's cut. Without the rows Rust lacks whose label is one of those in Go's graph.json, the Go rows must be its first
      # ones, in order. One row per line, without the rank and the title (Rust prints none for an
      # empty list).
      rows() {
        sed -E -e '/^God nodes \(most connected\):$/d' -e 's/^  [0-9]+\. //' "$1" | awk 'NR == 1 && $0 == "[" { j = 1; next }
          !j { print; next }
          /^  }/ { print r; r = ""; next } { r = r $0 }'
      }
      # the labels of Go's headings, and of its methods (D-632: the targets of `method` links, and `Type.name()` under `contains`): JSON
      # strings, and as the text rows print them
      heads() {
        awk '/^      "id": / { id = $0; sub(/^      "id": /, "", id) }
          /^      "label": / { l = $0; sub(/^      "label": "/, "", l); sub(/",$/, "", l); label[id] = l }
          /^      "file_type": "heading"/ { print l }
          /^      "source": / { s = $0; sub(/^      "source": /, "", s) }
          /^      "target": / { t = $0; sub(/^      "target": /, "", t) }
          /^      "relation": "contains"/ { if (label[t] ~ /\(\)$/ && index(label[t], label[s] ".") == 1) print label[t] }
          /^      "relation": "method"/ { if (label[t] ~ /\(\)$/) print label[t] }' "$1" |
          sed -e p -e 's/\\u0026/\&/g; s/\\u003c/</g; s/\\u003e/>/g; s/\\\(["\\]\)/\1/g'
      }
      if [ $r != 0 ]; then
        t=$(mktemp); u=$(mktemp); h=$(mktemp)
        rows "$2" > "$t"
        c=$(awk -v n="${2##*/}" 'BEGIN { sub(/\.stdout$/, "", n) } $1 == n { print $2 }' /parity/graphify/commands.txt)
        heads "$go/corpus/$c/graph.json" > "$h"
        rows "$g" | awk -v rs="$t" -v heads="$h" '
          BEGIN { while ((getline l < rs) > 0) has[l]; while ((getline l < heads) > 0) head[l] }
          { l = $0; if (!sub(/ - [0-9]+ edges$/, "", l)) { sub(/^.*"label": "/, "", l); sub(/", *"degree": [0-9]+$/, "", l) } }
          $0 in has || !(l in head)' > "$u"
        head -n "$(wc -l < "$u")" "$t" | cmp -s - "$u"; r=$?; rm -f "$t" "$u" "$h"
      fi
      rm -f "$g"; [ $r = 0 ] && return 0 ;;
    esac ;;
  *.stderr)
    c=$(awk -v n="${2##*/}" 'BEGIN { sub(/\.stderr$/, "", n) } $1 == n { print $3 }' /parity/graphify/commands.txt)
    case $c in
    # D-046: an ambiguity list names each node id, and offers `file::Symbol` only where it works
    explain | path)
      t=$(mktemp); g=$(mktemp)
      x='s/, id [^ ,)]+\)/)/g;s#with path/to/file::Symbol or the exact node ID#with the exact node ID#'
      sed -E "$x" "$1" > "$g"
      sed -E "$x" "$2" > "$t"
      cmp -s "$g" "$t"; r=$?; rm -f "$t" "$g"; [ $r = 0 ] && return 0 ;;
    build | update)
      t=$(mktemp)
      grep -v -e '^\[graphify\] warning: [0-9]* of [0-9]* files seen (' \
        -e '^\[graphify\] [0-9]* path(s) ignored by ignore rules' \
        -e '^\[graphify\] Review \.gitignore and \.graphifyignore if source is missing\.$' "$2" > "$t"
      cmp -s "$1" "$t"; r=$?; rm -f "$t"; [ $r = 0 ] && return 0 ;;
    esac ;;
  esac
  cmp "$1" "$2"
}

# D-178: corpus `upstream` is out of the byte gate (its manifest.json holds keys with escapes, which
# Go cuts at the first one); graphdiff with its allow.toml rules is the gate for it (README.md,
# "graphdiff"). Its transcripts (commands.txt column 2) and corpus/upstream are not compared here.
skip=$(awk '$2 == "upstream" { printf "%s ", $1 }' /parity/graphify/commands.txt)
# D-179: transcripts that print a colliding .md file label, now parent-folder qualified: explain
# README.md (008), serve (026, its query and neighbours), and diff of two ggo graphs (057, 058)
skip="$skip 008 026 057 058 "
# D-196: .md page labels are file names and curl keeps more .md pages: ggo-testdata god-nodes
# (033) and the curl build, update and validate counts (046, 047, 050)
skip="$skip 033 046 047 050 "
# D-320: `hook install` names four hooks and `hook status` lists four
skip="$skip 063 064 "

# transcripts: every one the Rust side wrote
for f in "$rs"/t/*; do
  [ -e "$f" ] || continue
  n=${f##*/}; n=${n%%.*}
  case " $skip" in *" $n "*) continue ;; esac
  same "$go/t/${f##*/}" "$f" || { bad "t/${f##*/}"; show "$go/t/${f##*/}" "$f"; }
done

# graphify-out per corpus
ex="--exclude=.graphify_cache.json --exclude=.graphify_stat.json --exclude=.graphify_root --exclude=nonutf8"
# D-1320: `build` and `update` write graph.html, which Go does not
ex="$ex --exclude=graph.html"
# D-116: graph.json `multigraph` is true when links are parallel, where Go always writes false
mg='^  "multigraph": '
# D-241: graph.json nodes carry `community_name`, which Go does not write
cn='^      "community_name": '
# D-178: corpus upstream is not compared (see skip above). D-179: nor are the output trees of
# curl, ggo, gositter and redis, whose colliding .md basenames take a parent-folder label in
# graph.json and GRAPH_REPORT.md; graphdiff and its D-179 rules gate those graphs. Their
# transcripts are still compared.
# shellcheck disable=SC2086
diff -r -I "$mg" -I "$cn" $ex --exclude=upstream --exclude=curl --exclude=ggo --exclude=gositter --exclude=redis --exclude=ggo-testdata "$go/corpus" "$rs/corpus" || bad corpus
# D-008: graph.json only
# D-421: the Rust headings are `document` nodes with `attributes.node_kind` (graphdiff gates that);
# both sides lose what differs for it, so the raw bytes of the non-UTF-8 name are still compared
heading() {
  sed -e '/^      "attributes": {$/,/^      }$/d' -e '/^      "community_name": /d' \
    -e 's/"file_type": "heading"/"file_type": "document"/' -e 's/^\(      "norm_label": .*\),$/\1/' "$1"
}
g=corpus/nonutf8/graph.json
t=$(mktemp); u=$(mktemp)
heading "$go/$g" > "$t"
heading "$rs/$g" > "$u"
diff -a -I "$mg" "$t" "$u" >/dev/null || { bad "$g"; show "$t" "$u"; }
rm -f "$t" "$u"

# git config of `hook install`. D-320, D-321: the hook files and the `hook` transcripts differ from
# Go's on purpose and are not compared (063, 064 in the skip list above)
diff "$go/hook/gitattributes" "$rs/hook/gitattributes" || bad hook/gitattributes
# D-661: the merge driver falls back to PATH when the pinned binary is gone; compare what it runs
t=$(mktemp)
sed -E 's/^(merge\.graphify\.driver )g=("[^"]*"); .*; "\$g" (merge-driver .*)$/\1\2 \3/' "$rs/hook/gitconfig.txt" > "$t"
diff "$go/hook/gitconfig.txt" "$t" || bad hook/gitconfig.txt
rm -f "$t"

# /work copies the Rust side made (the merge-driver result). D-179: all are made from the ggo
# graph.json, whose colliding .md file labels differ from Go's, so none is compared byte for byte
# (graphdiff gates the ggo graph they come from), and the loop that diffed them is removed.

[ "$fail" = 0 ] && echo "graphify-parity: no differences"
exit "$fail"
