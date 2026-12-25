#!/usr/bin/env python3
"""Where the node and edge difference between two graphs of one corpus comes from (#371).

usage: breakdown.py <name> <source dir> <go graph.json> <rust graph.json> \
           [<go ns> <go KiB> <rust ns> <rust KiB>]

Prints markdown: nodes by language and by kind, edges by relation, checks for duplicate and junk
nodes, and the cost of a build per node and per edge when the times are given. With --shared it
prints the files that only one side has a node for, one path a line, so that bench.sh can time the
shared files alone.
"""
import json
import os
import re
import sys
from collections import Counter, defaultdict

OWNER = {"contains": "", "method": "", "defines": "field", "case_of": "enum member"}


class Graph:
    def __init__(self, path):
        with open(path, encoding="utf-8") as f:
            g = json.load(f)
        self.nodes = g["nodes"] or []
        self.edges = g.get("links") or g.get("edges") or []
        self.ids = {n["id"] for n in self.nodes}
        self.files = {n["source_file"] for n in self.nodes if n.get("source_file")}
        self.owner = {}
        self.owner_id = {}
        for e in self.edges:
            if e["relation"] in OWNER:
                self.owner[e["target"]] = e["relation"]
                self.owner_id[e["target"]] = e["source"]

    def kind(self, n):
        if not n.get("source_file"):
            return "stub (no source file)"
        if n.get("file_type") != "code":
            return str(n.get("file_type"))
        # A file whose name is not unique has some of its path in its label.
        if n["label"].endswith(os.path.basename(n["source_file"])):
            return "file"
        if n["label"].endswith("()"):
            return "function or method"
        return OWNER.get(self.owner.get(n["id"]), "") or "other declaration"


def language(n):
    f = n.get("source_file")
    return (os.path.splitext(f)[1].lower() or os.path.basename(f)) if f else "(no source file)"


def last_name(label):
    return re.split(r"[.:/#]+", label.removesuffix("()"))[-1].strip()


def cell(text):
    """`text` on one line, with no column separator."""
    return " ".join(text.split()).replace("|", "\\|")


def table(head, rows, top):
    """The rows with the largest difference (last column), and the sum of the others."""
    print(f"| {' | '.join(head)} |\n|{'---|' * len(head)}")
    rows.sort(key=lambda r: (-abs(r[-1]), r[0]))
    rest = rows[top:]
    if rest:
        sums = [sum(c) for c in list(zip(*rest))[1:]]
        rows = rows[:top] + [(f"{len(rest)} others", *sums)]
    for r in rows:
        print(f"| {' | '.join(cell(str(c)) for c in r)} |")
    print()


def counts(go, rs, key_go, key_rs):
    a, b = Counter(map(key_go, go)), Counter(map(key_rs, rs))
    return [(k, a[k], b[k], b[k] - a[k]) for k in a | b]


def checks(g, src):
    """Counts of duplicate and junk candidates, and examples of each."""
    found = defaultdict(list)
    lines, places = {}, set()
    of_file = {n["id"] for n in g.nodes if g.kind(n) == "file"}
    in_class, out_of_class = defaultdict(list), defaultdict(list)
    linked = {e["source"] for e in g.edges} | {e["target"] for e in g.edges}
    for n in g.nodes:
        label, f, at = n["label"], n.get("source_file"), n.get("source_location")
        where = f"`{label[:50]}` {f or ''}:{at or ''}"
        if n["id"] not in linked:
            found["node with no edge"].append(where)
        if re.fullmatch(r"(.*[.:])?__\w+__", label) and not (f or "").endswith((".py", ".pyi")):
            found["`__name__` outside Python"].append(where)
        if not f:
            continue
        if (f, at, label) in places:
            found["same file, line and label"].append(where)
        places.add((f, at, label))
        if re.fullmatch(r"\w+(\.|::)\S.*\(\)", label) and re.search(r"\.(h|c|m)\w*$", f):
            side = out_of_class if g.owner_id.get(n["id"]) in of_file else in_class
            side[re.sub(r"\s+", "", label.replace("::", "."))].append(where)
        if f not in lines:
            try:
                with open(os.path.join(src, f), encoding="utf-8", errors="replace") as fd:
                    lines[f] = fd.read().split("\n")
            except OSError:
                lines[f] = None
        if lines[f] is None:
            found["source file does not exist"].append(where)
        elif n.get("file_type") == "code" and g.owner.get(n["id"]) and at:
            i = int(re.match(r"L(\d+)", at)[1]) - 1
            if last_name(label).replace(" ", "") not in "".join(lines[f][i : i + 6]).replace(" ", ""):
                found["name is not at its source line"].append(where)
    for label, definitions in out_of_class.items():
        pairs = min(len(definitions), len(in_class[label]))
        found["C/C++ method in its class and defined outside"] += definitions[:pairs]
    found["edge given twice"] = [None] * (
        len(g.edges) - len({(e["source"], e["target"], e["relation"]) for e in g.edges})
    )
    found["edge to no node"] = [
        f"`{e['source']}` -> `{e['target']}`"
        for e in g.edges
        if e["source"] not in g.ids or e["target"] not in g.ids
    ]
    return found


def main(argv):
    if argv[0] == "--shared":
        go, rs = Graph(argv[1]), Graph(argv[2])
        print("\n".join(sorted(go.files ^ rs.files)))
        return
    name, src = argv[:2]
    go, rs = Graph(argv[2]), Graph(argv[3])
    print(f"\n#### {name}: {len(go.nodes)} -> {len(rs.nodes)} nodes, {len(go.edges)} -> {len(rs.edges)} edges\n")

    head = ["language", "go files", "rust files", "go nodes", "rust nodes", "in files go has no node for", "more"]
    fa, fb = (Counter(language({"source_file": f}) for f in g.files) for g in (go, rs))
    new = Counter(language(n) for n in rs.nodes if n.get("source_file") and n["source_file"] not in go.files)
    table(head, [(k, fa[k], fb[k], a, b, new[k], d) for k, a, b, d in counts(go.nodes, rs.nodes, language, language)], 10)

    only_go, only_rs = (
        Counter(g.kind(n) for n in g.nodes if n["id"] not in o.ids) for g, o in ((go, rs), (rs, go))
    )
    rows = counts(go.nodes, rs.nodes, go.kind, rs.kind)
    table(
        ["node kind", "go", "rust", "id only in go", "id only in rust", "more"],
        [(k, a, b, only_go[k], only_rs[k], d) for k, a, b, d in rows],
        10,
    )

    def relation(e):
        return e["relation"]

    table(["edge relation", "go", "rust", "more"], counts(go.edges, rs.edges, relation, relation), 10)

    a, b = checks(go, src), checks(rs, src)
    print("| check for duplicates and junk | go | rust | examples in rust |\n|---|---|---|---|")
    for k in sorted(a.keys() | b.keys()):
        # A few from across the list, not neighbours from one file.
        examples = [x for x in b[k][:: max(1, len(b[k]) // 4)][:4] if x]
        text = cell("; ".join(examples))
        print(f"| {k} | {len(a[k])} | {len(b[k])} | {text} |")
    common = Counter(last_name(n["label"]) for n in rs.nodes if n["id"] not in go.ids).most_common(15)
    names = ", ".join(f"`{k}` {v}" for k, v in common)
    print(f"\nMost frequent names that only rust has: {cell(names)}\n")

    if len(argv) == 8 and "-" not in argv[4:]:
        gt, gm, rt, rm = map(float, argv[4:])
        print("| build | go | rust | rust/go |\n|---|---|---|---|")
        for what, x, y in (("node", len(go.nodes), len(rs.nodes)), ("edge", len(go.edges), len(rs.edges))):
            if not x or not y:
                continue
            p, q = gt / 1e3 / x, rt / 1e3 / y
            print(f"| µs per {what} | {p:.1f} | {q:.1f} | {q / p:.2f} |")
            p, q = gm / x, rm / y
            print(f"| peak KiB per {what} | {p:.2f} | {q:.2f} | {q / p:.2f} |")


main(sys.argv[1:])
