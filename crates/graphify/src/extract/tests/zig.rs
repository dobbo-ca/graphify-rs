//! graphify-go `internal/extract/zig_test.go`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::testdata;

/// Go `File` on each file of `testdata/extract/<proj>`, then `Resolve` (GOMAXPROCS workers).
fn extract_proj(proj: &str, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let root = testdata().join("extract").join(proj);
    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

#[test]
fn test_extract_zig() {
    let ext = extract_proj("zigproj", &["util/math.zig", "web/server.zig"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.zig",
        "server.zig",
        "add()",
        "Server",
        "Server.start()",
        "boot()",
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
    // Method scoped under its container type, with a method edge.
    assert!(
        has("Server", "method", "Server.start()"),
        "expected Server --method--> Server.start"
    );
    // Same-file call: Server.start -> boot.
    assert!(
        has("Server.start()", "calls", "boot()"),
        "expected Server.start --calls--> boot"
    );
    // Cross-file call: boot -> add (unique global definition).
    assert!(
        has("boot()", "calls", "add()"),
        "expected cross-file boot --calls--> add"
    );

    // External import edge for std (@import("std")).
    let imports = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports_from")
        .count();
    assert!(imports > 0, "no external import edges (expected std)");
}

/// What `extractZig` itself records (zig.go:20-193), before `resolve`.
#[test]
fn test_extract_zig_unresolved() {
    kinds::register_kinds();
    let run = |f: &str| {
        let path = testdata().join("extract/zigproj").join(f);
        super::extract_zig(f, &std::fs::read(path).unwrap()).expect("parse budget")
    };
    let id_of = |res: &crate::extract::Result, label: &str| {
        res.nodes
            .iter()
            .find(|n| n.label == label)
            .unwrap_or_else(|| panic!("missing node label {label:?}"))
            .id
    };
    let calls = |res: &crate::extract::Result, caller: &str| -> Vec<(String, String, String)> {
        let id = id_of(res, caller);
        res.calls
            .iter()
            .map(|c| res.call(c))
            .filter(|c| c.caller_id == id)
            .map(|c| (c.callee, c.recv, c.loc.to_string()))
            .collect()
    };

    // zig.go:36 zigFunc: a def and a contains edge per top-level fn; zig.go:55 imports.
    let math = run("util/math.zig");
    let labels: Vec<&str> = math.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["math.zig", "add()", "double()"]);
    assert_eq!(math.imps.len(), 1);
    assert_eq!(math.imps[0].spec, "std");
    // zig.go:187 zigCalls: a direct call records the identifier, no receiver.
    assert_eq!(
        calls(&math, "double()"),
        [("add".to_string(), String::new(), "L8".to_string())]
    );

    // zig.go:66 zigType: the container and its method.
    let server = run("web/server.zig");
    let labels: Vec<&str> = server.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["server.zig", "Server", "Server.start()", "boot()"]);
    assert_eq!(server.imps[0].spec, "std");
    let (server_id, start_id) = (id_of(&server, "Server"), id_of(&server, "Server.start()"));
    assert!(
        server.edges.iter().any(|e| e.relation.as_str() == "method"
            && e.source == server_id
            && e.target == start_id),
        "expected Server --method--> Server.start"
    );
    // zig.go:87 the method is registered under its bare name.
    assert!(
        server
            .defs
            .iter()
            .any(|d| d.id == start_id && d.name == "start")
    );
    // zig.go:187 the call inside the method body is attributed to the method.
    assert_eq!(
        calls(&server, "Server.start()"),
        [("boot".to_string(), String::new(), "L8".to_string())]
    );
    assert_eq!(
        calls(&server, "boot()"),
        [("add".to_string(), String::new(), "L13".to_string())]
    );
}

/// Go `unquote` (golang.go:394) is `strings.Trim(s, "`\"'")`.
#[test]
fn test_unquote() {
    assert_eq!(crate::extract::golang::unquote("\"std\""), "std");
    assert_eq!(crate::extract::golang::unquote("`a'"), "a");
    assert_eq!(crate::extract::golang::unquote("\"a\"b\""), "a\"b");
}

/// A bare Zig call names a free function, never a method (graphify-rs-0gc.56, D-098).
#[test]
fn test_zig_bare_call_skips_methods_d098() {
    kinds::register_kinds();
    let run = |src: &str| {
        let results = vec![crate::extract::file_from_bytes("a.zig", src.as_bytes())];
        let ext = resolve(&results, &["a.zig".to_string()], 1);
        let id2label: BTreeMap<String, String> = ext
            .nodes
            .iter()
            .map(|n| (n.id.to_string(), n.label.to_string()))
            .collect();
        let mut got: Vec<String> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .map(|e| format!("{}->{}", id2label[&*e.source], id2label[&*e.target]))
            .collect();
        got.sort();
        got
    };
    let method = "const S = struct {\n    pub fn run(self: S) void { _ = self; }\n};\n";
    // free run and method S.run: the bare call binds the free function
    let both = format!("{method}pub fn run() void {{}}\npub fn main() void {{\n    run();\n}}\n");
    assert_eq!(run(&both), ["main()->run()"]);
    // only the method: no edge
    let only = format!("{method}pub fn main() void {{\n    run();\n}}\n");
    assert!(run(&only).is_empty());
    // a method calling a sibling method of its own struct binds
    let sib = "const S = struct {\n    fn helper() void {}\n    pub fn run(self: S) void { _ = self; helper(); }\n};\n";
    assert_eq!(run(sib), ["S.run()->S.helper()"]);
}

#[test]
fn test_zig_import_of_a_corpus_file_ends_on_the_file_932() {
    let (nodes, edges) = super::super::tests::util::resolve_src(&[
        (
            "a.zig",
            "const b = @import(\"b.zig\");\nconst u = @import(\"util/u.zig\");\nconst me = @import(\"a.zig\");\nconst std = @import(\"std\");\npub fn go() void { b.free(); }\n",
        ),
        ("b.zig", "pub fn free() void {}\n"),
        ("util/u.zig", "const b = @import(\"../b.zig\");\n"),
    ]);
    let imports: Vec<String> = (edges.iter())
        .filter(|e| e[1] == "imports_from")
        .map(|e| format!("{} {}", e[0], e[2]))
        .collect();
    assert_eq!(
        imports,
        [
            "a.zig:a.zig :std",
            "a.zig:a.zig b.zig:b.zig",
            "a.zig:a.zig util/u.zig:u.zig",
            "util/u.zig:u.zig b.zig:b.zig",
        ]
    );
    assert!(!nodes.contains(&[String::new(), "a".to_string()]));
}

/// The `relation` edges of `files`, as `file:label file:label`.
fn zig_edges(files: &[(&str, &str)], relation: &str) -> Vec<String> {
    let (_, edges) = super::super::tests::util::resolve_src(files);
    let mut got: Vec<String> = (edges.iter())
        .filter(|e| e[1] == relation)
        .map(|e| format!("{} {}", e[0], e[2]))
        .collect();
    got.sort();
    got.dedup();
    got
}

/// #1003: two nested types of one name stay two nodes with their own methods.
#[test]
fn test_zig_nested_types_of_one_name_1003() {
    kinds::register_kinds();
    let run = |src: &str| {
        let r = crate::extract::file_from_bytes("a.zig", src.as_bytes());
        let mut got: Vec<String> = (r.edges.iter())
            .filter(|e| matches!(e.relation.as_str(), "calls" | "method" | "case_of"))
            .map(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target))
            .collect();
        got.sort();
        got
    };
    let ty = "struct { const Inner = struct { pub fn init() Inner { return .{}; } };\n\
              pub fn go() void { _ = Inner.init(); } };\n";
    assert_eq!(
        run(&format!("const A = {ty}const B = {ty}")),
        [
            "a_zig_a method a_zig_a_go",
            "a_zig_a_go calls a_zig_inner_init",
            "a_zig_b method a_zig_b_go",
            "a_zig_b_go calls a_zig_b_inner_init",
            "a_zig_b_inner method a_zig_b_inner_init",
            "a_zig_inner method a_zig_inner_init",
        ]
    );
    // A top-level type keeps the plain id, though declared last; enums, unions and error sets.
    let src = "const A = struct { const Inner = enum { x }; const U = union(enum) { u };\n\
               const E = error{Bad}; };\n\
               const B = struct { const U = union(enum) { u }; const E = error{Bad}; };\n\
               const Inner = enum { y };\n";
    assert_eq!(
        run(src),
        [
            "a_zig_a_inner case_of a_zig_a_inner_x",
            "a_zig_b_e case_of a_zig_b_e_bad",
            "a_zig_b_u case_of a_zig_b_u_u",
            "a_zig_e case_of a_zig_e_bad",
            "a_zig_inner case_of a_zig_inner_y",
            "a_zig_u case_of a_zig_u_u",
        ]
    );
}

/// #1004, upstream `test_zig_member_call_binds_to_its_receivers_type` and its table. Where
/// upstream guesses the only declarer of a method, there is no edge (D-1121).
#[test]
fn test_zig_member_call_by_receiver_type_1004() {
    kinds::register_kinds();
    let types = "\nconst std = @import(\"std\");\nconst other = @import(\"other.zig\");\nconst Arena = std.heap.ArenaAllocator;\n\nconst Parser = struct {\n    pub fn init() Parser { return .{}; }\n    pub fn deinit(self: *Parser) void { _ = self; }\n    pub fn next(self: *Parser) void { _ = self; }\n};\n\nconst Lexer = struct {\n    const Self = @This();\n    pub fn init() !Self { return .{}; }\n    pub fn deinit(self: *Self) void { _ = self; }\n    pub fn reset(self: *Self) void { self.deinit(); }\n};\n";
    let cases: &[(&str, &[&str])] = &[
        ("fn caller() void { _ = Lexer.init(); }", &["Lexer.init()"]),
        (
            "fn caller() void { var l = try Lexer.init(); defer l.deinit(); }",
            &["Lexer.deinit()", "Lexer.init()"],
        ),
        (
            "fn caller() void { var l: Lexer = .init(); l.deinit(); }",
            &["Lexer.deinit()", "Lexer.init()"],
        ),
        (
            "fn caller() void { var l: Lexer = try .init(); }",
            &["Lexer.init()"],
        ),
        (
            "fn caller() void { var l = Lexer{}; l.deinit(); }",
            &["Lexer.deinit()"],
        ),
        (
            "fn caller(l: ?*Lexer) void { l.?.deinit(); }",
            &["Lexer.deinit()"],
        ),
        (
            "const L = Lexer;\nfn caller() void { _ = L.init(); }",
            &["Lexer.init()"],
        ),
        (
            "fn make() Lexer { return .{}; }\nfn caller() void { var l = make(); l.deinit(); }",
            &["Lexer.deinit()", "make()"],
        ),
        (
            "fn get() ?Lexer { return null; }\nfn caller() void { var l = get() orelse return; l.deinit(); }",
            &["get()", "Lexer.deinit()"],
        ),
        (
            "const Pair = struct { p: Parser, l: ?*Lexer };\nfn caller(x: *Pair) void { x.l.?.deinit(); }",
            &["Lexer.deinit()"],
        ),
        (
            "const Mode = enum { on, off, fn deinit(m: Mode) void { _ = m; } };\nfn caller() void { Mode.on.deinit(); }",
            &["Mode.deinit()"],
        ),
        (
            "fn caller() void { { var a = Parser{}; a.deinit(); } { var a = Lexer{}; a.deinit(); } }",
            &["Lexer.deinit()", "Parser.deinit()"],
        ),
        (
            "fn caller(x: anytype) void { { var a = Lexer{}; a.deinit(); } if (x) |a| { a.deinit(); } }",
            &["Lexer.deinit()"],
        ),
        (
            "fn caller(x: anytype) void { if (x) |a| { _ = a; } else { var a = Lexer{}; a.deinit(); } }",
            &["Lexer.deinit()"],
        ),
        (
            "fn caller(f: *const fn (l: Parser) void, l: *Lexer) void { l.deinit(); }",
            &["Lexer.deinit()"],
        ),
        (
            "fn caller() void { var a = std.heap.ArenaAllocator.init(x); a.deinit(); }",
            &[],
        ),
        (
            "fn caller() void { var a = Arena.init(x); a.deinit(); }",
            &[],
        ),
        (
            "fn caller(it: *std.mem.TokenIterator) void { it.next(); }",
            &[],
        ),
        ("fn caller() void { _ = other.Thing.init(); }", &[]),
        ("fn caller() void { other.sub.Thing.next(); }", &[]),
        (
            "const up = @import(\"../std.zig\");\nfn caller() void { var it = up.mem.split(x); it.next(); }",
            &[],
        ),
        (
            "const Own = struct { it: std.mem.TokenIterator };\nfn caller(o: *Own) void { o.it.next(); }",
            &[],
        ),
        (
            "const Own = struct { gpa: std.mem.Allocator };\nfn caller(o: *Own) void { var it = std.io.lines(o.gpa); it.next(); }",
            &[],
        ),
        ("fn caller() void { const S = struct {}; S.next(); }", &[]),
        ("fn caller(x: anytype) void { x.next(); x.deinit(); }", &[]),
        (
            "fn helper() void {}\nfn caller(x: anytype) void { x.helper(); }",
            &[],
        ),
        ("fn caller(h: *other.Handle) void { h.parser.next(); }", &[]),
        (
            "fn caller(a: std.mem.Allocator) void { const p = a.create(Parser); p.next(); }",
            &[],
        ),
        (
            "fn caller(x: anytype) void { if (x) |v| { v.next(); } else { const v = std.a; } }",
            &[],
        ),
        ("fn caller() void { const x = .{}; x.next(); }", &[]),
        (
            "fn caller(f: *const fn (Lexer) void) void { _ = Lexer.init(); }",
            &["Lexer.init()"],
        ),
    ];
    for (body, want) in cases {
        let src = format!("{types}{body}\n");
        let got: Vec<String> = zig_edges(&[("z.zig", &src)], "calls")
            .iter()
            .filter_map(|e| e.strip_prefix("z.zig:caller() z.zig:"))
            .map(str::to_string)
            .collect();
        let mut want = want.to_vec();
        want.sort();
        assert_eq!(got, want, "{body}");
    }
    // Self-referential aliases and a long chain end.
    for body in [
        "const a = a.b;\nfn caller() void { a.c.deinit(); }".to_string(),
        "const a = b;\nconst b = a;\nfn caller() void { a.deinit(); }".to_string(),
        format!(
            "fn caller(l: *Lexer) void {{ l{}.deinit(); }}",
            ".x".repeat(200)
        ),
    ] {
        let src = format!("{types}{body}\n");
        let got = zig_edges(&[("z.zig", &src)], "calls");
        assert!(
            got.iter().all(|e| !e.starts_with("z.zig:caller()")),
            "{got:?}"
        );
    }
}

/// Upstream `test_zig_file_that_is_a_struct_resolves_self_calls`.
#[test]
fn test_zig_file_struct_self_calls_1004() {
    kinds::register_kinds();
    let src = "const Self = @This();\nlexer: Lexer,\n\
        const Lexer = struct { pub fn flush(self: *Lexer) void { _ = self; } };\n\
        pub fn flush(self: *Self) void { _ = self; }\n\
        pub fn a(self: *Self) void { self.flush(); }\n\
        pub fn b(self: *Self) void { self.lexer.flush(); }\n";
    assert_eq!(
        zig_edges(&[("Queue.zig", src)], "calls"),
        [
            "Queue.zig:a() Queue.zig:flush()",
            "Queue.zig:b() Queue.zig:Lexer.flush()",
        ]
    );
}

/// #1004: the type decides, not a file of the receiver's name; a file is a struct too.
#[test]
fn test_zig_receiver_named_like_a_file_1004() {
    kinds::register_kinds();
    let lexer = "const Self = @This();\npub fn next(self: *Self) void { self.peek(); }\n\
                 pub fn peek(self: *Self) void { _ = self; }\n";
    let own = zig_edges(&[("lexer.zig", lexer)], "calls");
    assert_eq!(own, ["lexer.zig:next() lexer.zig:peek()"]);
    let other = "const Other = @import(\"other.zig\").Other;\n\
        pub fn a(lexer: *Other) void { lexer.next(); }\n\
        pub fn b(x: anytype) void { x.lexer.next(); }\n";
    let got = zig_edges(&[("lexer.zig", lexer), ("b.zig", other)], "calls");
    assert_eq!(got, ["lexer.zig:next() lexer.zig:peek()"]);
    // An imported type still binds across files, by its name.
    let user = "const Lexer = @import(\"lexer.zig\").Lexer;\n\
                pub fn a(l: *Lexer) void { l.go(); }\n";
    let decl = "pub const Lexer = struct { pub fn go(self: *Lexer) void { _ = self; } };\n";
    let got = zig_edges(&[("lexer.zig", decl), ("u.zig", user)], "calls");
    assert_eq!(got, ["u.zig:a() lexer.zig:Lexer.go()"]);
}

/// Upstream `test_zig_same_named_nested_types_stay_apart`.
#[test]
fn test_zig_calls_through_the_owner_of_a_nested_type_1003() {
    kinds::register_kinds();
    let inner = "const Inner = struct { pub fn init() Inner { return .{}; } };\n";
    let src = format!(
        "const A = struct {{ {inner} }};\nconst B = struct {{ {inner} }};\n{inner}\
         fn both() void {{ _ = A.Inner.init(); _ = B.Inner.init(); }}\n"
    );
    let r = crate::extract::file_from_bytes("z.zig", src.as_bytes());
    let got: Vec<&str> = (r.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| &*e.target)
        .collect();
    assert_eq!(got, ["z_zig_a_inner_init", "z_zig_b_inner_init"]);
}

/// Review of #1031: an imported type binds in its file, not to a namesake.
#[test]
fn test_zig_imported_type_binds_in_its_file_only_1004() {
    kinds::register_kinds();
    let http = "pub const Client = struct { pub fn send(self: *Client) void { _ = self; } };\n";
    let app = "const http = @import(\"http.zig\");\n\
        const zap = @import(\"zap\");\n\
        const Client = struct { inner: http.Client,\n\
        pub fn send(self: *Client) void { _ = self; }\n\
        pub fn run(self: *Client) void { self.inner.send(); } };\n\
        fn h(r: zap.Request) void { r.send(); }\n";
    let request =
        "pub const Request = struct { pub fn send(self: *Request) void { _ = self; } };\n";
    let files = [
        ("http.zig", http),
        ("app.zig", app),
        ("request.zig", request),
    ];
    assert_eq!(
        zig_edges(&files, "calls"),
        ["app.zig:Client.run() http.zig:Client.send()"]
    );
}

/// Review of #1031: `self: anytype`, a conditional import, and the std library's own files.
#[test]
fn test_zig_receivers_that_keep_their_edge_1004() {
    kinds::register_kinds();
    let buf = "const Buf = struct { pub fn len(self: *const Buf) usize { _ = self; return 0; }\n\
        pub fn span(self: anytype) void { _ = self.len(); } };\n";
    assert_eq!(
        zig_edges(&[("a.zig", buf)], "calls"),
        ["a.zig:Buf.span() a.zig:Buf.len()"]
    );
    let tracy = "pub fn trace() void {}\n";
    for value in [
        "if (on) @import(\"tracy.zig\") else @import(\"stub.zig\")",
        "switch (os) { .linux => @import(\"tracy.zig\"), else => struct {} }",
    ] {
        let main = format!("const tracy = {value};\npub fn f() void {{ tracy.trace(); }}\n");
        assert_eq!(
            zig_edges(&[("tracy.zig", tracy), ("main.zig", &main)], "calls"),
            ["main.zig:f() tracy.zig:trace()"],
            "{value}"
        );
    }
    let main = "const builtin = @import(\"builtin.zig\");\npub fn f() void { builtin.setup(); }\n";
    let builtin = "pub fn setup() void {}\n";
    assert_eq!(
        zig_edges(&[("builtin.zig", builtin), ("main.zig", main)], "calls"),
        ["main.zig:f() builtin.zig:setup()"]
    );
    let user = "const std = @import(\"../std.zig\");\nconst mem = std.mem;\n\
        pub fn f() void { mem.eql(); }\n";
    assert_eq!(
        zig_edges(
            &[
                ("lib/mem.zig", "pub fn eql() void {}\n"),
                ("lib/a/b.zig", user)
            ],
            "calls"
        ),
        ["lib/a/b.zig:f() lib/mem.zig:eql()"]
    );
}

/// Review of #1031: a case and the nested type it is named after stay two nodes.
#[test]
fn test_zig_case_named_like_its_nested_type_1003() {
    kinds::register_kinds();
    let first = "const A = struct { const Resize = struct { pub fn init() void {} }; };\n";
    let field = "resize: Resize,";
    let ty = "const Resize = struct { pub fn apply() void {} };";
    for members in [[field, ty], [ty, field]] {
        let src = format!(
            "{first}const Cmd = union(enum) {{ {} {} }};\n",
            members[0], members[1]
        );
        let r = crate::extract::file_from_bytes("a.zig", src.as_bytes());
        let id = |label: &str| {
            r.nodes
                .iter()
                .find(|n| n.label == label)
                .unwrap_or_else(|| panic!("{label}: {src}"))
                .id
        };
        assert_ne!(id("resize"), id("Resize"));
        assert!(
            r.edges
                .iter()
                .any(|e| e.relation.as_str() == "case_of" && e.target == id("resize"))
        );
        let apply = id("Resize.apply()");
        let owner = r.edges.iter().find(|e| e.target == apply).unwrap().source;
        assert_ne!(owner, id("resize"), "{src}");
    }
}

/// Review of #1031: nesting and repeated names cost no quadratic time (minutes before).
#[test]
fn test_zig_hostile_nesting_ends_1004() {
    kinds::register_kinds();
    let deep = format!(
        "fn f() void {{ {}{}{} }}\n",
        "{".repeat(5000),
        "@This().g();".repeat(1000),
        "}".repeat(5000)
    );
    let wide = format!("fn f() void {{ {} }}\n", "{var a=b;a.c();}".repeat(40_000));
    let inits = format!(
        "fn f() void {{ {}{}{} }}\n",
        "{".repeat(3000),
        "var l: T = .init();".repeat(2000),
        "}".repeat(3000)
    );
    for src in [deep, wide, inits] {
        crate::extract::file_from_bytes("a.zig", src.as_bytes());
    }
}

/// Re-check of #1031: `self`/`this` from an untyped value is the holding type.
#[test]
fn test_zig_untyped_self_keeps_its_edge_1004() {
    kinds::register_kinds();
    for body in [
        "const self = try a.create(Self); self.reset();",
        "const self = @fieldParentPtr(Self, \"n\", p); self.reset();",
        "const self = @as(*Self, @ptrCast(@alignCast(p))); self.reset();",
        "const this = p.get(); this.reset();",
    ] {
        let src = format!(
            "const std = @import(\"std\");\nconst Server = struct {{ const Self = @This();\n\
             pub fn create(a: std.mem.Allocator, p: anytype) void {{ {body} }}\n\
             pub fn reset(self: *Self) void {{ _ = self; }} }};\n"
        );
        assert_eq!(
            zig_edges(&[("a.zig", &src)], "calls"),
            ["a.zig:Server.create() a.zig:Server.reset()"],
            "{body}"
        );
    }
    let span = "const B = struct { fn len(s: B) void { _ = s; }\n\
        fn span(this: anytype) void { this.len(); } };\n";
    assert_eq!(
        zig_edges(&[("a.zig", span)], "calls"),
        ["a.zig:B.span() a.zig:B.len()"]
    );
}

/// Re-check of #1031: a nested type of another file never binds to a namesake.
#[test]
fn test_zig_imported_nested_type_path_has_no_edge_1004() {
    kinds::register_kinds();
    let write = "struct { pub fn write(self: *@This()) void { _ = self; } };";
    let both = format!(
        "pub const Writer = {write}\npub const Response = struct {{ pub const Writer = {write} }};\n"
    );
    let two = format!(
        "pub const A = struct {{ pub const Writer = {write} }};\npub const B = struct {{ pub const Writer = {write} }};\n"
    );
    for (decls, user) in [
        (
            &both,
            "const h = @import(\"h.zig\");\nfn f(w: *h.Response.Writer) void { w.write(); }\n",
        ),
        (
            &both,
            "const R = @import(\"h.zig\").Response;\nfn f(w: *R.Writer) void { w.write(); }\n",
        ),
        (
            &two,
            "const h = @import(\"h.zig\");\nfn f(w: *h.B.Writer) void { w.write(); }\n",
        ),
        (
            &two,
            "const h = @import(\"h.zig\");\nfn f(w: *h.Writer) void { w.write(); }\n",
        ),
    ] {
        let got = zig_edges(&[("h.zig", decls), ("u.zig", user)], "calls");
        assert!(got.is_empty(), "{user}: {got:?}");
    }
}

/// Each child was found by a scan from the first one.
#[test]
fn many_comments_stay_fast() {
    let src = format!(
        "const A = struct {{\n{}a: u8,\n}};\n",
        "// c\n".repeat(40_000)
    );
    let r = crate::extract::tests::util::extract_fast("a.zig", &src);
    assert!(r.nodes.iter().any(|n| n.label == "A"));
}

/// Each `if` that is called on read the text of up to 256 builtin calls in it, to see if one is an
/// `@import`.
#[test]
fn deep_ifs_that_are_called_on_stay_fast() {
    let src = format!(
        "fn f(a: bool) void {{\n  {}b // {}\n{};\n}}\n",
        "(if (a) @a(@a(@a(@a(@a(@a(@a(@a(".repeat(1_000),
        "é".repeat(100_000),
        ")))))))) else b).f()".repeat(1_000)
    );
    let r = crate::extract::tests::util::extract_fast("a.zig", &src);
    assert!(r.nodes.iter().any(|n| n.label == "f()"));
}
