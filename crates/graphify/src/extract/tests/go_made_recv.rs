//! #867: upstream 0.9.133 `test_go_composite_literal_calls.py`, `test_go_factory_receiver_calls.py`,
//! `test_go_embedded_method_promotion.py` and the composite-literal cases of
//! `test_go_method_value_indirect_calls.py`.

use crate::extract::tests::util::resolve_src;
use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// (caller, target) of the edges `relation` that end on a method.
fn methods(srcs: &[(&str, &str)], relation: &str) -> Vec<(String, String)> {
    let edges = resolve_src(srcs).1;
    let label = |s: &str| s.rsplit(':').next().unwrap_or("").to_string();
    (edges.iter())
        .filter(|e| e[1] == relation && label(&e[2]).contains('.'))
        .map(|e| (label(&e[0]), label(&e[2])))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn a_call_on_a_composite_literal_binds_to_its_type() {
    let got = methods(
        &[
            ("go.mod", "example.com/demo"),
            (
                "svc/svc.go",
                "package svc\ntype Svc struct{}\nfunc (Svc) Run() {}\nfunc (*Svc) PtrRun() {}\n",
            ),
            (
                "local.go",
                "package main\ntype Local struct{}\nfunc (Local) Ping() {}\nfunc (*Local) PtrPing() {}\ntype Box[T any] struct{}\nfunc (Box[T]) Open() {}\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/demo/svc\"\nfunc cross() { svc.Svc{}.Run() }\nfunc crossPtr() { (&svc.Svc{}).PtrRun() }\nfunc local() { Local{}.Ping() }\nfunc localPtr() { (&Local{}).PtrPing() }\nfunc generic() { Box[int]{}.Open() }\nfunc missing() { svc.Svc{}.Missing() }\nfunc unimported() { unknown.Svc{}.Run() }\nfunc shadowed() { type Local struct{}; Local{}.Ping() }\nfunc param[Local any]() { Local{}.Ping() }\n",
            ),
        ],
        "calls",
    );
    let want = [
        pair("cross()", "Svc.Run()"),
        pair("crossPtr()", "Svc.PtrRun()"),
        pair("generic()", "Box.Open()"),
        pair("local()", "Local.Ping()"),
        pair("localPtr()", "Local.PtrPing()"),
    ];
    assert_eq!(got, want);
}

const PKG: [(&str, &str); 2] = [
    ("go.mod", "example.com/app"),
    (
        "pkg/base.go",
        "package pkg\ntype Base struct{}\nfunc New() *Base { return nil }\nfunc Open() (*Base, error) { return nil, nil }\nfunc Id[T any](t T) T { return t }\nfunc (b *Base) Ping() {}\n",
    ),
];

#[test]
fn a_call_on_what_a_function_returns_binds_to_its_type() {
    let got = |file: &str, src: &str| {
        let mut srcs = PKG.to_vec();
        srcs.push((file, src));
        methods(&srcs, "calls")
    };
    let hit = [pair("f()", "Base.Ping()")];
    for body in [
        "b := pkg.New(); b.Ping()",
        "var b = pkg.New(); b.Ping()",
        "b, err := pkg.Open(); _ = err; b.Ping()",
        "var b, err = pkg.Open(); _ = err; b.Ping()",
        "if b, err := pkg.Open(); err == nil { b.Ping() }",
        "pkg.New().Ping()",
        "(pkg.New()).Ping()",
    ] {
        let main = format!("package main\nimport \"example.com/app/pkg\"\nfunc f() {{ {body} }}\n");
        assert_eq!(got("main.go", &main), hit, "{body}");
        let sibling = format!("package pkg\nfunc f() {{ {} }}\n", body.replace("pkg.", ""));
        assert_eq!(got("pkg/use.go", &sibling), hit, "{body}");
    }
    let var = "package main\nimport \"example.com/app/pkg\"\nvar b, _ = pkg.Open()\nfunc f() { b.Ping() }\n";
    assert_eq!(got("main.go", var), hit);
    for body in [
        "b := ext.New(); b.Ping()",
        "b := pkg.Id(1); b.Ping()",
        "a, b := pkg.Open(); _ = a; b.Ping()",
        "b := pkg.New(); { b := other(); b.Ping() }",
        "pkg := other(); b := pkg.New(); b.Ping()",
        "if b := pkg.New(); b != nil {}; b.Ping()",
        "ext.New().Ping()",
        "pkg.New().Missing()",
        "for _, b := range pkg.New() { b.Ping() }",
    ] {
        let main = format!(
            "package main\nimport \"example.com/app/pkg\"\nimport \"example.com/ext\"\nfunc f() {{ {body} }}\n"
        );
        assert_eq!(got("main.go", &main), [], "{body}");
    }
}

const BASE: &str = "package svc\n\ntype Base struct{}\n\nfunc (b *Base) Log(msg string) {}\n";

/// What `Run` calls, with `types` beside [`BASE`] in the package.
fn run(base: &str, types: &str, call: &str) -> Vec<String> {
    let base = format!("{BASE}{base}");
    let s = format!(
        "package svc\n\nimport (\n\t\"bufio\"\n\t\"sync\"\n\t\"example.com/demo/util\"\n)\n\n{types}\n\nfunc (s *S) Run() {{ {call} }}\n"
    );
    let srcs = [
        ("go.mod", "example.com/demo"),
        (
            "util/counter.go",
            "package util\n\ntype Counter struct{ n int }\n\nfunc (c *Counter) Inc() { c.n++ }\n",
        ),
        ("svc/base.go", &*base),
        ("svc/s.go", &*s),
    ];
    let got = methods(&srcs, "calls").into_iter();
    got.filter(|e| e.0 == "S.Run()").map(|e| e.1).collect()
}

#[test]
fn a_method_of_an_embedded_type_is_promoted() {
    let log = "s.Log(\"x\")";
    let mid = "\ntype Mid struct{ Base }\n";
    for (base, types, call, want) in [
        ("", "type S struct{ Base }", log, "Base.Log()"),
        ("", "type S struct{ *Base }", log, "Base.Log()"),
        (
            "",
            "type S struct{ util.Counter }",
            "s.Inc()",
            "Counter.Inc()",
        ),
        (mid, "type S struct{ Mid }", log, "Base.Log()"),
        (
            "",
            "type S struct{ Base }\n\nfunc (s *S) Log(msg string) {}",
            log,
            "S.Log()",
        ),
        (
            "\ntype Mid struct{ Base }\n\nfunc (m Mid) Log(msg string) {}\n",
            "type S struct{ Mid }",
            log,
            "Mid.Log()",
        ),
        // Valid code that calls it can only mean Base.Log, whatever sync.Mutex has.
        (
            "",
            "type S struct {\n\tsync.Mutex\n\tBase\n}",
            log,
            "Base.Log()",
        ),
        // Through a field, a typed local, a literal and what a function returns.
        (
            "",
            "type T struct{ Base }\ntype S struct{ t T }",
            "s.t.Log(\"x\")",
            "Base.Log()",
        ),
        (
            "",
            "type T struct{ Base }\ntype S struct{}",
            "var t T; t.Log(\"x\")",
            "Base.Log()",
        ),
        (
            "",
            "type T struct{ Base }\ntype S struct{}",
            "T{}.Log(\"x\")",
            "Base.Log()",
        ),
        (
            "",
            "type T struct{ Base }\nfunc n() T { return T{} }\ntype S struct{}",
            "n().Log(\"x\")",
            "Base.Log()",
        ),
    ] {
        assert_eq!(run(base, types, call), [want], "{types} {call}");
    }
    let got = methods(
        &[
            (
                "svc/io.go",
                "package svc\n\ntype Reader interface{ Read() }\ntype Writer interface{ Write() }\ntype ReadWriter interface {\n\tReader\n\tWriter\n}\n",
            ),
            (
                "svc/s.go",
                "package svc\n\nfunc Run(rw ReadWriter) { rw.Read() }\n",
            ),
        ],
        "calls",
    );
    assert_eq!(got, [pair("Run()", "Reader.Read()")]);
}

#[test]
fn an_ambiguous_or_hidden_promotion_has_no_edge() {
    let mid = "\ntype Mid struct{ Base }\n";
    for (base, types) in [
        (
            "",
            "type Other struct{}\n\nfunc (Other) Log(msg string) {}\n\ntype S struct {\n\tBase\n\tOther\n}",
        ),
        (
            "",
            "type L1 struct{ Base }\ntype L2 struct{ Base }\ntype S struct {\n\tL1\n\tL2\n}",
        ),
        ("", "type S struct {\n\tBase\n\tLog func(string)\n}"),
        (
            "",
            "var f = func() {\n\ttype S struct{ n int }\n}\n\ntype S struct {\n\tBase\n\tLog func(string)\n}",
        ),
        (
            "",
            "type Log func(string)\n\ntype S struct {\n\tBase\n\tLog\n}",
        ),
        (
            "",
            "type Log func(string)\n\ntype S struct {\n\tBase\n\t*Log\n}",
        ),
        (
            "",
            "type Log[T any] func(T)\n\ntype S struct {\n\tBase\n\tLog[string]\n}",
        ),
        (
            "",
            "type Mid struct {\n\tInner\n\tLog func(string)\n}\ntype Inner struct{ Base }\ntype S struct{ Mid }",
        ),
        // A type outside the corpus nearer than the match.
        (mid, "type S struct {\n\t*bufio.Writer\n\tMid\n}"),
        ("", "type S struct{ *T }\ntype T struct{ *S }"),
    ] {
        assert_eq!(
            run(base, types, "s.Log(\"x\")"),
            Vec::<String>::new(),
            "{types}"
        );
    }
    // A build-tag pair declares the type twice.
    let got = methods(
        &[
            ("svc/base.go", BASE),
            ("svc/a.go", "package svc\ntype S struct{ Base }\n"),
            (
                "svc/b.go",
                "package svc\ntype S struct{ Log func(string) }\n",
            ),
            (
                "svc/s.go",
                "package svc\nfunc (s *S) Run() { s.Log(\"x\") }\n",
            ),
        ],
        "calls",
    );
    assert_eq!(got, []);
}

const SERVER: &str = "package api\n\ntype Server struct{}\n\nfunc (s *Server) Health(name string) string { return name }\n";

/// (caller, target) of the `indirect_call` edges of `api/routes.go`.
fn stored(src: &str) -> Vec<(String, String)> {
    let src = format!("package api\n\nimport \"example.com/m/routing\"\n\n{src}");
    methods(
        &[
            ("go.mod", "example.com/m"),
            (
                "routing/routing.go",
                "package routing\n\ntype Handler func(string) string\n\nfunc Wrap(h Handler) Handler { return h }\n",
            ),
            ("api/server.go", SERVER),
            ("api/routes.go", &src),
        ],
        "indirect_call",
    )
}

#[test]
fn a_method_value_in_a_composite_literal_is_an_indirect_call() {
    for literal in [
        "[]routing.Handler{s.Health}",
        "[2]routing.Handler{1: s.Health}",
        "map[string]routing.Handler{\"health\": s.Health}",
        "struct{ H routing.Handler }{H: s.Health}",
        "struct{ H routing.Handler }{s.Health}",
        "[]struct{ H routing.Handler }{{H: (/* callback */ s.Health)}}",
        "map[string][]routing.Handler{\"nested\": {s.Health}}",
        "[]routing.Handler{(&Server{}).Health}",
    ] {
        let src = format!("func Routes(s *Server) any {{\n\treturn {literal}\n}}\n");
        let want = [pair("Routes()", "Server.Health()")];
        assert_eq!(stored(&src), want, "{literal}");
    }
    let table = "var s = &Server{}\nvar routes = []routing.Handler{s.Health}\n";
    assert_eq!(stored(table), [pair("routes.go", "Server.Health()")]);
}

#[test]
fn a_literal_key_a_field_and_a_function_are_no_method_values() {
    for src in [
        "func Keys(s *Server) any { return map[any]routing.Handler{s.Health: nil} }\n",
        "func Both(s *Server) {\n\t_ = []routing.Handler{s.Health}\n\trouting.Wrap(s.Health)\n\ts.Health(\"ok\")\n}\n",
        "func Call(s *Server) any { return []string{s.Health(\"ok\")} }\n",
        "type Other struct{}\nfunc (Other) Health(name string) string { return name }\ntype Ambiguous struct { Server; Other }\ntype Hidden struct { Server; Health routing.Handler }\nvar s = &Server{}\nfunc Table(a *Ambiguous, h *Hidden, u *Unknown) []any {\n\tvar s struct{ Health routing.Handler }\n\treturn []any{a.Health, h.Health, u.Health, s.Health, routing.Wrap}\n}\n",
    ] {
        assert_eq!(stored(src), [], "{src}");
    }
}

#[test]
fn a_stored_method_value_has_its_own_line_and_context() {
    crate::extract::kinds::register_kinds();
    let src = format!(
        "{SERVER}\nfunc Routes(s *Server) any {{\n\treturn map[string]any{{\n\t\t\"a\": s.Health,\n\t}}\n}}\n"
    );
    let results = [file_from_bytes("api/s.go", src.as_bytes())];
    let ext = resolve(&results, &["api/s.go".to_string()], 1);
    let e = (ext.edges.iter())
        .find(|e| e.relation == Relation::INDIRECT_CALL)
        .unwrap();
    let got = [
        e.source_location.to_string(),
        e.context.to_string(),
        e.confidence.to_string(),
    ];
    assert_eq!(got, ["L9", "collection", "INFERRED"]);
}
