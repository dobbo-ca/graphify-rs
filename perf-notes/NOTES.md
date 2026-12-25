# Working notes for #371, #763 and #764 (not for merge)

The bench runner has 4 cores, so total CPU counts. A machine with more cores hides it. To see the
gap on a small input:

1. Apply `four-workers.patch`, build with `--profile dist`, and copy the binary beside the scripts.
   `GW=4` then sets the worker count. Use `GOMAXPROCS=4` for graphify-go.
2. Put a slice of a corpus in `c/<name>` beside the scripts. Used here, at the commits in
   `parity/bench.sh`: 400 files of opencv `modules/{core,imgproc,calib3d}`, and 596 files of
   typescript (`tsc/internal` Go, `tsc/testdata/baselines` js, the bundled `lib.*.d.ts`).
3. `python3 prof.py <binary> <name> <runs> [function]` prints self and inclusive CPU shares, and
   `python3 tree.py <binary> <name> <runs> <function> <min percent>` a call tree (macOS `sample`).

At 252d6cd4, 4 workers, median of 3:

| slice | go wall / CPU / RSS | rust wall / CPU / RSS |
|---|---|---|
| opencv | 0.20 s / 0.70 s / 98 MB | 0.62 s / 2.08 s / 149 MB |
| typescript | 0.21 s / 0.65 s / 134 MB | 0.76 s / 1.64 s / 179 MB |

CPU shares, opencv: `extract_cpp` 62% (the parser alone 25%), cache encode 8.7% (deflate 6.6%),
`resolve_all` 7.6%, SipHash 4.7%, betweenness 3.4%. Inside `extract_cpp`: parse 40%, `cpp_calls`
about 15%, `cpp_record_types` about 11%, `type_context::note` 9.4%, `cpp_blank` 3.7%, and
`Node::parent` climbs about 8%.

CPU shares, typescript: extraction 42% (the parser 19.5%), `write_outputs` 19.6%, resolve 15%,
hashing about 15% (SipHash 10.5%), `write_json` 9.1%, cache encode 8.7%, report 5.7%.

Fixes not started, largest expected gain first:

1. `cpp.rs`: each function body is walked about six times. Use `walk_kinds` with masks in
   `cpp_shadows`, `cpp_record_types` and `cpp_alias_facts`, and keep a stack of the enclosing blocks
   in place of the `parent()` climbs in `cpp_block_bytes` and `cpp_scope`.
2. `cpp_alias_facts` and `merge_view_calls`: `contains` on a `Vec` for each fact is quadratic in a
   file. Use a `HashSet`.
3. `type_context::note`: a `String` and a SipHash for each name, up to four field lookups for each
   function node.
4. A faster hasher for the hot maps (#763). Consider hash flooding: the keys come from the corpus.
5. The deflate level of the cache. Look at the level graphify-go uses first.
6. Memory (#764): the output phase (graph, JSON, report) is the peak on the Go corpora.
