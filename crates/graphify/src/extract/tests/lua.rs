//! graphify-go `internal/extract/lua_test.go`, and the cases of the upstream graphify v0.9.107
//! `test_lua_import.py` and `test_lua_method_calls.py` whose assertion holds for graphify-go
//! v0.12.0 (see the `extract-lua` block of `parity/README.md`). The upstream sources are written
//! inline, so no fixture is copied. Upstream labels a colon method `Animal:speak()` (D-183 ports
//! it; Go labelled every method `Table.name()`). A dotted `require("config.lazy")` names no file in Go: it is an
//! external dependency node labelled `config.lazy`, never an `imports_from` edge to
//! `config.lazy.lua`.

use std::collections::{BTreeMap, BTreeSet};

use super::extract_lua;
use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::testdata;

// lua test (ihc.39): needs resolve
#[test]
fn test_extract_lua() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("luaproj");
    let files = ["util/math.lua", "web/server.lua"];

    // Go calls extractLua directly: the central File() dispatch is wired elsewhere.
    let results: Vec<_> = files
        .iter()
        .map(|f| {
            let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
            extract_lua(f, &src).unwrap_or_else(|| panic!("extract_lua({f}): over budget"))
        })
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &files, workers);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.lua",
        "server.lua",
        "add()",
        "boot()",
        "M.double()",
        "Server.start()",
        "socket", // external dependency from require
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };

    // D-183: a table field function is contained by the file; the table is no node.
    assert!(
        has("math.lua", "contains", "M.double()"),
        "expected math.lua --contains--> M.double()"
    );
    assert!(
        has("server.lua", "contains", "Server.start()"),
        "expected server.lua --contains--> Server.start()"
    );
    assert!(!labels.contains("M") && !labels.contains("Server"));
    // Same-file call: M.double -> add.
    assert!(
        has("M.double()", "calls", "add()"),
        "expected M.double --calls--> add"
    );
    // Same-file call: Server.start -> boot.
    assert!(
        has("Server.start()", "calls", "boot()"),
        "expected Server.start --calls--> boot"
    );
    // Cross-file call: boot (server.lua) -> add (unique global in math.lua).
    assert!(
        has("boot()", "calls", "add()"),
        "expected cross-file boot --calls--> add"
    );
    // require("socket") recorded as an external import.
    let has_import = ext.edges.iter().any(|e| {
        e.relation.as_str() == "imports" && id2label.get(e.target.as_str()) == Some(&"socket")
    });
    assert!(
        has_import,
        "expected an imports edge to external dependency socket"
    );
}

// ---- upstream graphify v0.9.107 `test_lua_*.py` ----

/// Go `FileFromBytes` on each `(rel, src)`, then `Resolve` (GOMAXPROCS workers).
fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

fn id2label(ext: &Extraction) -> BTreeMap<&str, &str> {
    ext.nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect()
}

/// (source label, target label) of every edge of `relation`; a missing node is "".
fn pairs(ext: &Extraction, relation: &str) -> BTreeSet<(String, String)> {
    let label = id2label(ext);
    let of = |id: &str| label.get(id).copied().unwrap_or("").to_string();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation)
        .map(|e| (of(&e.source), of(&e.target)))
        .collect()
}

fn has_edge(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> bool {
    pairs(ext, relation).contains(&(src.to_string(), tgt.to_string()))
}

/// Every `import` of `init.lua` in `srcs` is an `imports` edge to an external node of the module
/// id (D-181: upstream labels the stub by `make_id` of the name, `config.lazy` is `config_lazy`); none is an `imports_from` edge.
fn assert_external_imports(srcs: &[(&str, &str)], modules: &[&str]) {
    let ext = run(srcs);
    for m in modules {
        assert!(
            has_edge(&ext, "init.lua", "imports", m),
            "expected init.lua --imports--> {m}; got {:?}",
            pairs(&ext, "imports")
        );
    }
    assert!(
        pairs(&ext, "imports_from").is_empty(),
        "unexpected imports_from edges: {:?}",
        pairs(&ext, "imports_from")
    );
}

// test_lua_import.py: bare `require` statements (#3320).

// pins Go v0.12.0 (external node `config.lazy`, no module-path resolution); upstream 0.9.107 emits an imports edge to the `config.lazy.lua` file node -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_bare_require_emits_import_edge() {
    assert_external_imports(
        &[
            ("init.lua", "require(\"config.lazy\")\n"),
            ("config.lazy.lua", "-- lazy\n"),
        ],
        &["config_lazy"],
    );
}

// pins Go v0.12.0 (external node `config.lazy`, no module-path resolution); upstream 0.9.107 emits an imports edge to the `config.lazy.lua` file node -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_assigned_require_still_emits_import_edge() {
    assert_external_imports(
        &[
            ("init.lua", "local ok = require(\"config.lazy\")\n"),
            ("config.lazy.lua", "-- lazy\n"),
        ],
        &["config_lazy"],
    );
}

// pins Go v0.12.0 (external nodes `config.options` and `config.keymaps`, no module-path resolution); upstream 0.9.107 emits imports edges to the two file nodes -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_multiple_bare_requires_each_emit_an_import_edge() {
    assert_external_imports(
        &[
            (
                "init.lua",
                "require(\"config.options\")\nrequire(\"config.keymaps\")\n",
            ),
            ("config.options.lua", "-- options\n"),
            ("config.keymaps.lua", "-- keymaps\n"),
        ],
        &["config_options", "config_keymaps"],
    );
}

// pins Go v0.12.0 (external node `config.lazy`: the spec is never mapped to `lua/config/lazy.lua`); upstream 0.9.107 emits an imports edge to the `lua/config/lazy.lua` file node -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_bare_require_resolves_lua_directory_layout() {
    let srcs = [
        ("init.lua", "require(\"config.lazy\")\n"),
        ("lua/config/lazy.lua", "-- lazy\n"),
    ];
    assert_external_imports(&srcs, &["config_lazy"]);
    assert!(
        !has_edge(&run(&srcs), "init.lua", "imports", "lazy.lua"),
        "the require must not bind to lua/config/lazy.lua"
    );
}

// pins Go v0.12.0 (external node `config.lazy`, no module-path resolution); upstream 0.9.107 emits an imports edge to the `config.lazy.lua` file node -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_bare_require_without_parens_single_quotes() {
    assert_external_imports(
        &[
            ("init.lua", "require 'config.lazy'\n"),
            ("config.lazy.lua", "-- lazy\n"),
        ],
        &["config_lazy"],
    );
}

// Upstream: only a bare `require` is an import.
#[test]
fn test_lua_method_style_require_is_not_an_import() {
    let ext = run(&[
        ("mod.lua", "-- mod\n"),
        ("init.lua", "foo.require(\"mod\")\nbar:require(\"mod\")\n"),
    ]);
    assert!(
        pairs(&ext, "imports").is_empty() && pairs(&ext, "imports_from").is_empty(),
        "{:?}",
        ext.edges
    );
}

// pins Go v0.12.0 (external node `config.lazy`, no module-path resolution); upstream 0.9.107 emits an imports edge to the `config.lazy.lua` file node -> P3
// lua test (ihc.39): needs resolve
#[test]
fn test_lua_bare_require_without_parens_double_quotes() {
    assert_external_imports(
        &[
            ("init.lua", "require \"config.lazy\"\n"),
            ("config.lazy.lua", "-- lazy\n"),
        ],
        &["config_lazy"],
    );
}

// test_lua_method_calls.py: `self:other()` and dot calls (#3991).

// lua test (ihc.39): needs resolve
#[test]
fn test_lua_self_colon_call_resolves_to_sibling_method() {
    let ext = run(&[(
        "animal.lua",
        "local Animal = {}\n\
         function Animal:speak()\n\
         \x20   return self:describe()\n\
         end\n\
         function Animal:describe()\n\
         \x20   return self.name\n\
         end\n",
    )]);
    assert!(
        has_edge(&ext, "Animal:speak()", "calls", "Animal:describe()"),
        "got {:?}",
        pairs(&ext, "calls")
    );
}

// lua test (ihc.39): needs resolve
#[test]
fn test_lua_self_colon_call_resolves_dot_defined_sibling() {
    let ext = run(&[(
        "animal.lua",
        "local Animal = {}\n\
         function Animal.helper()\n\
         \x20   return 1\n\
         end\n\
         function Animal:run()\n\
         \x20   return self:helper()\n\
         end\n",
    )]);
    assert!(
        has_edge(&ext, "Animal:run()", "calls", "Animal.helper()"),
        "got {:?}",
        pairs(&ext, "calls")
    );
}

// lua test (ihc.39): needs resolve
#[test]
fn test_lua_self_colon_call_does_not_bind_to_unrelated_bare_function() {
    let ext = run(&[(
        "animal.lua",
        "function process()\n\
         \x20   return 1\n\
         end\n\
         local Animal = {}\n\
         function Animal:run()\n\
         \x20   return self:process()\n\
         end\n",
    )]);
    assert!(
        !has_edge(&ext, "Animal:run()", "calls", "process()"),
        "self:process() bound to the bare function process()"
    );
}

// lua test (ihc.39): needs resolve
#[test]
fn test_lua_colon_call_on_unknown_receiver_is_fail_closed() {
    let ext = run(&[(
        "animal.lua",
        "function process()\n\
         \x20   return 1\n\
         end\n\
         local Animal = {}\n\
         function Animal:run()\n\
         \x20   local obj = make()\n\
         \x20   return obj:process()\n\
         end\n",
    )]);
    assert!(
        !has_edge(&ext, "Animal:run()", "calls", "process()"),
        "obj:process() bound by bare name to process()"
    );
}

// lua test (ihc.39): needs resolve
#[test]
fn test_lua_dot_and_plain_calls_still_resolve() {
    let ext = run(&[(
        "mod.lua",
        "local M = {}\n\
         function M.helper()\n\
         \x20   return 1\n\
         end\n\
         function M.main()\n\
         \x20   return M.helper()\n\
         end\n",
    )]);
    assert!(
        has_edge(&ext, "M.main()", "calls", "M.helper()"),
        "got {:?}",
        pairs(&ext, "calls")
    );
}

// D-183: `function_declaration` labels and nodes, `extractors/engine.py:11785-11830` (the name
// text plus `()`), `_lua_pre_scan_field_collisions` (engine.py:2508) and the call rules at
// engine.py:13800-13905.

fn labels(ext: &Extraction) -> BTreeSet<&str> {
    ext.nodes.iter().map(|n| n.label.as_str()).collect()
}

fn id_of<'a>(ext: &'a Extraction, label: &str) -> &'a str {
    &ext.nodes.iter().find(|n| n.label == label).unwrap().id
}

#[test]
fn test_lua_colon_method_keeps_colon_label() {
    let ext = run(&[("a.lua", "function Class:foo() end\n")]);
    assert!(labels(&ext).contains("Class:foo()"), "{:?}", labels(&ext));
    assert!(has_edge(&ext, "a.lua", "contains", "Class:foo()"));
}

#[test]
fn test_lua_dot_method_keeps_dot_label() {
    let ext = run(&[("a.lua", "function Class.foo() end\n")]);
    assert!(labels(&ext).contains("Class.foo()"), "{:?}", labels(&ext));
}

#[test]
fn test_lua_nested_table_names_are_nodes() {
    let ext = run(&[("a.lua", "function tbl.k1:f3() end\nfunction a.b.c() end\n")]);
    assert!(labels(&ext).contains("tbl.k1:f3()"), "{:?}", labels(&ext));
    assert!(labels(&ext).contains("a.b.c()"), "{:?}", labels(&ext));
}

#[test]
fn test_lua_table_is_no_node_and_no_method_edge() {
    let ext = run(&[(
        "a.lua",
        "local M = {}\nfunction M:f() end\nfunction g() end\n",
    )]);
    assert_eq!(
        labels(&ext),
        BTreeSet::from(["a.lua", "M:f()", "g()"]),
        "no node for the table `M`"
    );
    assert!(pairs(&ext, "method").is_empty());
    assert!(!has_edge(&ext, "M", "contains", "M:f()"));
}

#[test]
fn test_lua_colon_and_dot_spelling_share_one_node() {
    let ext = run(&[("a.lua", "function M:f() end\nfunction M.f() end\n")]);
    let fs: Vec<_> = ext
        .nodes
        .iter()
        .filter(|n| n.label.ends_with("f()"))
        .collect();
    assert_eq!(fs.len(), 1, "{fs:?}");
    assert_eq!(fs[0].label, "M:f()", "the first declaration names the node");
}

#[test]
fn test_lua_public_field_keeps_plain_id_over_underscore_twin() {
    let ext = run(&[("a.lua", "function M._load() end\nfunction M.load() end\n")]);
    let (private, public) = (id_of(&ext, "M._load()"), id_of(&ext, "M.load()"));
    assert!(public.ends_with("m_load"), "{public}");
    assert!(
        private.starts_with(public) && private != public,
        "{private}"
    );
}

#[test]
fn test_lua_dot_call_binds_only_to_the_same_qualified_label() {
    let ext = run(&[(
        "a.lua",
        "function Class.stat() end\nfunction t1() Class.stat() end\nfunction t2() other.stat() end\nfunction t3() stat() end\n",
    )]);
    assert!(has_edge(&ext, "t1()", "calls", "Class.stat()"));
    assert!(!has_edge(&ext, "t2()", "calls", "Class.stat()"));
    assert!(!has_edge(&ext, "t3()", "calls", "Class.stat()"));
}

#[test]
fn test_lua_dotted_chain_call_binds_to_full_name() {
    let ext = run(&[("a.lua", "function a.b.c() end\nfunction t() a.b.c() end\n")]);
    assert!(has_edge(&ext, "t()", "calls", "a.b.c()"));
}

#[test]
fn test_lua_colon_call_never_binds_to_a_qualified_method() {
    let ext = run(&[(
        "a.lua",
        "function Class:foo() end\nfunction t() Class:foo() end\n",
    )]);
    assert!(!has_edge(&ext, "t()", "calls", "Class:foo()"));
}

#[test]
fn test_lua_self_call_in_dotted_chain_method_uses_its_table() {
    let ext = run(&[(
        "a.lua",
        "function tbl.k1:run() self:go() end\nfunction tbl.k1:go() end\nfunction tbl:go() end\n",
    )]);
    assert!(has_edge(&ext, "tbl.k1:run()", "calls", "tbl.k1:go()"));
    assert!(!has_edge(&ext, "tbl.k1:run()", "calls", "tbl:go()"));
}

#[test]
fn test_lua_self_call_in_a_bare_function_binds_nothing() {
    let ext = run(&[("a.lua", "function go() end\nfunction t() self:go() end\n")]);
    assert!(!has_edge(&ext, "t()", "calls", "go()"));
}

/// Every distinct inline Lua source of the tests above (and the `lua self` case of
/// `test_resolve_receiver_calls` in `tests/resolve.rs`), verbatim, with the first `rel` it is
/// used under.
const SMOKE_SRCS: &[(&str, &str)] = &[
    ("init.lua", "require(\"config.lazy\")\n"),
    ("config.lazy.lua", "-- lazy\n"),
    ("init.lua", "local ok = require(\"config.lazy\")\n"),
    (
        "init.lua",
        "require(\"config.options\")\nrequire(\"config.keymaps\")\n",
    ),
    ("config.options.lua", "-- options\n"),
    ("config.keymaps.lua", "-- keymaps\n"),
    ("init.lua", "require 'config.lazy'\n"),
    ("mod.lua", "-- mod\n"),
    ("init.lua", "foo.require(\"mod\")\nbar:require(\"mod\")\n"),
    ("init.lua", "require \"config.lazy\"\n"),
    (
        "animal.lua",
        "local Animal = {}\n\
         function Animal:speak()\n\
         \x20   return self:describe()\n\
         end\n\
         function Animal:describe()\n\
         \x20   return self.name\n\
         end\n",
    ),
    (
        "animal.lua",
        "local Animal = {}\n\
         function Animal.helper()\n\
         \x20   return 1\n\
         end\n\
         function Animal:run()\n\
         \x20   return self:helper()\n\
         end\n",
    ),
    (
        "animal.lua",
        "function process()\n\
         \x20   return 1\n\
         end\n\
         local Animal = {}\n\
         function Animal:run()\n\
         \x20   return self:process()\n\
         end\n",
    ),
    (
        "animal.lua",
        "function process()\n\
         \x20   return 1\n\
         end\n\
         local Animal = {}\n\
         function Animal:run()\n\
         \x20   local obj = make()\n\
         \x20   return obj:process()\n\
         end\n",
    ),
    (
        "mod.lua",
        "local M = {}\n\
         function M.helper()\n\
         \x20   return 1\n\
         end\n\
         function M.main()\n\
         \x20   return M.helper()\n\
         end\n",
    ),
    (
        "a.lua",
        "local A = {}\nlocal B = {}\nfunction A:step() end\nfunction B:step() end\nfunction A:run() self:step() end\n",
    ),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs `extract_lua`, without `resolve`, on the `luaproj` files and every inline Lua source of
/// the resolve-dependent tests. `None` is Go's parse-budget recover.
#[test]
fn smoke_extract_lua_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("luaproj");
    for f in ["util/math.lua", "web/server.lua"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            extract_lua(f, &src).is_some(),
            "luaproj/{f}: parse over budget"
        );
    }
    for (i, (rel, src)) in SMOKE_SRCS.iter().enumerate() {
        assert!(
            extract_lua(rel, src.as_bytes()).is_some(),
            "inline source #{i} ({rel}): parse over budget"
        );
    }
}

#[test]
fn test_lua_declarations_in_blocks_and_call_arguments() {
    kinds::register_kinds();
    let src = b"describe('A', function()\n  before_each(function()\n    function Mixin1:included() end\n  end)\nend)\nif x then\n  function B.f() end\nend\nfunction Animal:outer()\n  function Animal:nested() end\n  local function inner() end\nend\n";
    let r = extract_lua("a.lua", src).unwrap();
    let labels: BTreeSet<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains("Mixin1:included()"), "{labels:?}");
    assert!(labels.contains("B.f()"), "{labels:?}");
    assert!(labels.contains("Animal:outer()"), "{labels:?}");
    assert!(!labels.contains("Animal:nested()"), "{labels:?}");
    assert!(!labels.contains("inner()"), "{labels:?}");
}

// #788: `require` names the file, from the directory of the importer or a parent of it.
#[test]
fn test_lua_require_resolves_to_the_file() {
    let ext = run(&[
        (
            "app/main.lua",
            "local a = require(\"pkg.b\")\nrequire \"c\"\n",
        ),
        ("pkg/b.lua", "-- b\n"),
        ("app/c/init.luau", "-- c\n"),
    ]);
    for file in ["b.lua", "init.luau"] {
        assert!(
            has_edge(&ext, "main.lua", "imports", file),
            "{file}: {:?}",
            pairs(&ext, "imports")
        );
    }
}

// #788: a `require` in a function makes no edge in `.luau`, as in `.lua`.
#[test]
fn test_luau_require_in_a_function_makes_no_edge() {
    let ext = run(&[
        (
            "a.luau",
            "local function f() require(\"b\") require(\"x\") end\n",
        ),
        ("b.luau", "-- b\n"),
    ]);
    assert!(
        pairs(&ext, "imports").is_empty(),
        "{:?}",
        pairs(&ext, "imports")
    );
}

// #788: the time for a long `require` chain grows with its length, not with its cube.
#[test]
fn test_lua_long_require_chain_is_quick() {
    let src = format!(
        "local x = require(\"a\"){}\n",
        " .. require(\"a\")".repeat(3000)
    );
    let start = std::time::Instant::now();
    let ext = run(&[("m.lua", &src), ("a.lua", "-- a\n")]);
    assert!(has_edge(&ext, "m.lua", "imports", "a.lua"));
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

// #788: a `require` is no evidence for a call, and `x.require` in a `local` is an import.
#[test]
fn test_lua_require_gives_no_call_evidence() {
    let ext = run(&[
        (
            "x/main.lua",
            "local a = require(\"lib.a\")\nlocal function go()\n  log()\nend\n",
        ),
        ("lib/a.lua", "local function log() end\n"),
        ("x/b.lua", "function log() end\n"),
        ("x/c.lua", "local m = lazy.require(\"lib.a\")\n"),
    ]);
    let calls: Vec<_> = (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(calls, ["x_b_lua_log"], "{:?}", ext.edges);
    assert!(has_edge(&ext, "c.lua", "imports", "a.lua"));
}

// #788: a relative or computed name finds no file, as upstream.
#[test]
fn test_lua_require_of_a_relative_or_computed_name_finds_no_file() {
    let ext = run(&[
        (
            "app/main.lua",
            "local b = require(\"../b\")\nrequire(p .. \".config\")\n",
        ),
        ("app/b.lua", "-- b\n"),
        ("app/config.lua", "-- config\n"),
    ]);
    for file in ["b.lua", "config.lua"] {
        assert!(
            !has_edge(&ext, "main.lua", "imports", file),
            "{file}: {:?}",
            pairs(&ext, "imports")
        );
    }
}

// #926: a `local function` of another file and a function named as a builtin are no targets.
#[test]
fn test_lua_local_function_or_builtin_of_another_file_is_no_target() {
    let calls = |main: &str| {
        let ext = run(&[
            (
                "a.lua",
                "local function print(m) end\nlocal function helper(m) print(m) end\nlocal later\nfunction later() end\nfunction next(x) end\nfunction global_one() end\nreturn helper\n",
            ),
            ("b.lua", main),
        ]);
        let calls = ext.edges.iter().filter(|e| e.relation.as_str() == "calls");
        let mut out: Vec<_> = (calls.filter(|e| e.source.as_str().starts_with("b")))
            .map(|e| e.target.to_string())
            .collect();
        out.sort();
        out
    };
    let body = "function go(t) print(t); next(t); later(); global_one(); helper(t) end\n";
    assert_eq!(calls(body), ["a_lua_global_one"]);
    let required = format!("local helper = require(\"a\")\n{body}");
    assert_eq!(
        calls(&required),
        [
            "a_lua_global_one",
            "a_lua_helper",
            "a_lua_later",
            "a_lua_next"
        ]
    );
}
