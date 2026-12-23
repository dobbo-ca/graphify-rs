//! Go calls through a typed struct field (graphify-rs-0gc.15, upstream 0.9.127
//! `extractors/go.py` `_go_struct_field_types`): `h.q.Get()` where `q *Query` binds to
//! `Query.Get()`, also when the struct is declared in a sibling file of the package.

use crate::extract::kinds;
use crate::extract::tests::util::extract_all;

fn has(edges: &[(String, String, String)], s: &str, t: &str) -> bool {
    edges
        .iter()
        .any(|(a, r, b)| a == s && r == "calls" && b == t)
}

fn resolved(srcs: &[(&str, &str)]) -> Vec<[String; 3]> {
    kinds::register_kinds();
    crate::extract::tests::util::resolve_src(srcs)
        .1
        .into_iter()
        .collect()
}

fn calls_from(edges: &[[String; 3]], from: &str) -> Vec<String> {
    edges
        .iter()
        .filter(|e| e[1] == "calls" && e[0].ends_with(from))
        .map(|e| e[2].clone())
        .collect()
}

#[test]
fn call_through_a_typed_field_binds_to_the_field_type() {
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "p/h.go",
            "package p\nimport \"example.com/m/store\"\ntype Handler struct {\n\tq *store.Query\n\tn int\n}\n",
        ),
        (
            "p/run.go",
            "package p\nfunc (h *Handler) Run() { h.q.Get(1) }\n",
        ),
        (
            "store/q.go",
            "package store\ntype Query struct{}\nfunc (q *Query) Get(id int) {}\ntype Other struct{}\nfunc (o *Other) Get(id int) {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Handler.Run()"),
        ["store/q.go:Query.Get()"],
        "{edges:?}"
    );
}

#[test]
fn field_of_another_struct_of_the_same_name_is_not_used() {
    let edges = resolved(&[
        (
            "a/h.go",
            "package a\ntype Handler struct{ q *Query }\ntype Query struct{}\nfunc (q *Query) Get() {}\n",
        ),
        (
            "b/h.go",
            "package b\ntype Handler struct{ q *Other }\ntype Other struct{}\nfunc (o *Other) Get() {}\nfunc (h *Handler) Run() { h.q.Get() }\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Handler.Run()"),
        ["b/h.go:Other.Get()"],
        "{edges:?}"
    );
}

#[test]
fn qualified_field_type_binds_only_to_that_package() {
    // `q *store.Query` is not the local `Query`; `hc *http.Client` is no corpus `api.Client`.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "p/h.go",
            "package p\nimport (\n\t\"example.com/m/store\"\n\t\"net/http\"\n)\ntype Query struct{}\nfunc (q *Query) Get(id int) {}\ntype Handler struct {\n\tq *store.Query\n\thc *http.Client\n}\nfunc (h *Handler) Run() { h.q.Get(1); h.hc.Do(nil) }\n",
        ),
        (
            "store/q.go",
            "package store\ntype Query struct{}\nfunc (q *Query) Get(id int) {}\n",
        ),
        (
            "api/c.go",
            "package api\ntype Client struct{}\nfunc (c *Client) Do(r int) {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Handler.Run()"),
        ["store/q.go:Query.Get()"],
        "{edges:?}"
    );
}

#[test]
fn bare_field_type_is_a_type_of_the_package_of_the_struct() {
    let edges = resolved(&[
        (
            "a/w.go",
            "package a\ntype Store struct{}\nfunc (s *Store) Put() {}\ntype Writer struct{ s Store }\nfunc (w *Writer) Write() { w.s.Put() }\n",
        ),
        (
            "b/s.go",
            "package b\ntype Store struct{}\nfunc (s *Store) Put() {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Writer.Write()"),
        ["a/w.go:Store.Put()"],
        "{edges:?}"
    );
}
#[test]
fn import_path_scope_is_the_package_of_that_path() {
    let svc = "package svc\nimport (\n\t\"net/http\"\n\t\"log\"\n)\ntype Svc struct{ hc *http.Client; lg *log.Logger }\nfunc (s *Svc) Fetch() { s.hc.Do(nil); s.lg.Printf(\"x\") }\n";
    // (a) types of the root package are no `http.Client` or `log.Logger`.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "root.go",
            "package m\ntype Client struct{}\nfunc (c *Client) Do(r int) {}\ntype Logger struct{}\nfunc (l *Logger) Printf(f string) {}\n",
        ),
        ("svc/svc.go", svc),
    ]);
    assert!(calls_from(&edges, ":Svc.Fetch()").is_empty(), "{edges:?}");
    // (b) nor is a top-level directory named like the last element of the path.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "http/c.go",
            "package http\ntype Client struct{}\nfunc (c *Client) Do(r int) {}\n",
        ),
        ("svc/svc.go", svc),
    ]);
    assert!(calls_from(&edges, ":Svc.Fetch()").is_empty(), "{edges:?}");
    // (c) a go.mod in a subdirectory: the path is relative to that directory.
    let edges = resolved(&[
        ("backend/go.mod", "example.com/m"),
        (
            "backend/p/h.go",
            "package p\nimport \"example.com/m/store\"\ntype Handler struct{ q *store.Query }\nfunc (h *Handler) Run() { h.q.Get() }\n",
        ),
        (
            "backend/store/q.go",
            "package store\ntype Query struct{}\nfunc (q *Query) Get() {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Handler.Run()"),
        ["backend/store/q.go:Query.Get()"],
        "{edges:?}"
    );
}

#[test]
fn bare_field_type_does_not_bind_to_a_type_of_another_package() {
    // `Store` of package a is an interface (D-253); b's struct is no candidate.
    let edges = resolved(&[
        (
            "a/w.go",
            "package a\ntype Store interface{ Put() }\ntype Writer struct{ s Store }\nfunc (w *Writer) Write() { w.s.Put() }\n",
        ),
        (
            "b/s.go",
            "package b\ntype Store struct{}\nfunc (s *Store) Put() {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Writer.Write()"),
        ["a/w.go:Store.Put()"],
        "{edges:?}"
    );
}

#[test]
fn bare_field_type_does_not_bind_to_a_type_of_the_external_test_package() {
    // D: `Query` of `p_test` (q_test.go) is no `Query` of `p`; the call keeps base's edge.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "p/h.go",
            "package p\ntype Handler struct{ q *Query }\nfunc (h *Handler) Run() { h.q.Get() }\n",
        ),
        (
            "p/q.go",
            "package p\ntype Base struct{}\nfunc (b *Base) Get() {}\ntype Query struct{ Base }\n",
        ),
        (
            "p/q_test.go",
            "package p_test\ntype Query struct{}\nfunc (q *Query) Get() {}\n",
        ),
    ]);
    assert!(
        calls_from(&edges, ":Handler.Run()")
            .iter()
            .all(|t| !t.contains("q_test.go")),
        "{edges:?}"
    );
    // E: the interface of the package, not the struct of `a_test`.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "a/w.go",
            "package a\ntype Store interface{ Put() }\ntype Writer struct{ s Store }\nfunc (w *Writer) Write() { w.s.Put() }\n",
        ),
        (
            "a/w_test.go",
            "package a_test\ntype Store struct{}\nfunc (s *Store) Put() {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Writer.Write()"),
        ["a/w.go:Store.Put()"],
        "{edges:?}"
    );
}

#[test]
fn field_call_never_binds_to_a_type_of_a_test_package() {
    let qq = "package p_test\ntype Query struct{}\nfunc (q *Query) Get() {}\n";
    // M: a qualified field type; an importer never sees test-file types.
    for q in [
        "package p\ntype Base struct{}\nfunc (b *Base) Get() {}\ntype Query struct{ Base }\n",
        "package p\ntype Query interface{ Get() }\n",
    ] {
        let edges = resolved(&[
            ("go.mod", "example.com/m"),
            (
                "c/c.go",
                "package c\nimport \"example.com/m/p\"\ntype Svc struct{ q *p.Query }\nfunc (s *Svc) Do() { s.q.Get() }\n",
            ),
            ("p/q.go", q),
            ("p/qq_test.go", qq),
        ]);
        assert!(
            calls_from(&edges, ":Svc.Do()")
                .iter()
                .all(|t| !t.contains("_test.go")),
            "{edges:?}"
        );
    }
    // N: the caller is an internal test file (package p): `p_test` is still another package.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        ("p/h.go", "package p\ntype Handler struct{ q *Query }\n"),
        (
            "p/q.go",
            "package p\ntype Base struct{}\nfunc (b *Base) Get() {}\ntype Query struct{ Base }\n",
        ),
        (
            "p/h_test.go",
            "package p\nfunc (h *Handler) testRun() { h.q.Get() }\n",
        ),
        ("p/qq_test.go", qq),
    ]);
    assert!(
        calls_from(&edges, ":Handler.testRun()")
            .iter()
            .all(|t| !t.contains("qq_test.go")),
        "{edges:?}"
    );
    // An internal test type of the package still binds from an internal test file.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        ("p/h.go", "package p\ntype Handler struct{ f Fake }\n"),
        (
            "p/fake_test.go",
            "package p\ntype Fake struct{}\nfunc (f *Fake) Get() {}\nfunc (h *Handler) testRun() { h.f.Get() }\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Handler.testRun()"),
        ["p/fake_test.go:Fake.Get()"],
        "{edges:?}"
    );
}

#[test]
fn qualifier_that_is_no_import_name_leaves_the_field_type_unknown() {
    // W: `api` is the package clause of `foo-api`, not the tail of its path, so it names
    // no import; the module `api` has a root package of that name.
    let root = "package api\ntype Client struct{}\nfunc (c *Client) Do() {}\n";
    let w = |import: &str| {
        format!(
            "package svc\nimport \"{import}\"\ntype Svc struct{{ c *api.Client }}\nfunc (s *Svc) Run() {{ s.c.Do() }}\n"
        )
    };
    let edges = resolved(&[
        ("go.mod", "api"),
        ("client.go", root),
        ("svc/s.go", &w("github.com/acme/foo-api")),
    ]);
    assert!(calls_from(&edges, ":Svc.Run()").is_empty(), "{edges:?}");
    // W2: the same with a corpus package of that name under another tail.
    let edges = resolved(&[
        ("go.mod", "api"),
        ("client.go", root),
        ("pkg/fooapi/c.go", root),
        ("svc/s.go", &w("api/pkg/fooapi")),
    ]);
    assert!(
        calls_from(&edges, ":Svc.Run()")
            .iter()
            .all(|t| t != "client.go:Client.Do()"),
        "{edges:?}"
    );
}

#[test]
fn bare_field_type_of_a_file_with_a_dot_import_keeps_the_receiver_text() {
    // A3: `Query` may come from the dot import; the field type is unknown, so the call binds
    // as before, by the name of the receiver.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "svc/s.go",
            "package svc\nimport . \"example.com/m/store\"\ntype Svc struct{ q *Query }\nfunc (s *Svc) Run() { s.q.Get() }\n",
        ),
        (
            "store/q.go",
            "package store\ntype Query struct{}\nfunc (q *Query) Get() {}\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":Svc.Run()"),
        ["store/q.go:Query.Get()"],
        "{edges:?}"
    );
}

fn calls_of(edges: &[(String, String, String)], s: &str) -> Vec<String> {
    edges
        .iter()
        .filter(|(a, r, _)| a == s && r == "calls")
        .map(|(_, _, t)| t.clone())
        .collect()
}

#[test]
fn a_name_that_shadows_the_receiver_is_not_the_receiver() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "p/a.go",
        "package p\ntype Logger struct{}\nfunc (l *Logger) Log() {}\ntype Other struct{}\nfunc (o *Other) Log() {}\ntype Server struct{ q *Logger }\ntype Peer struct{ q *Other }\nfunc (s *Server) Run(peers []*Peer) {\n\tfor _, s := range peers {\n\t\ts.q.Log()\n\t}\n\tf := func(s *Peer) { s.q.Log() }\n\t_ = f\n}\n",
    )]);
    assert!(calls_of(&edges, "Server.Run()").is_empty(), "{edges:?}");
}

#[test]
fn an_unknown_field_type_keeps_the_receiver_text() {
    kinds::register_kinds();
    // `n.self` is no self call of Node.
    let edges = extract_all(&[(
        "p/a.go",
        "package p\ntype Node struct{ self interface{ Get() } }\nfunc (n *Node) Get() {}\nfunc (n *Node) Walk() { n.self.Get() }\n",
    )]);
    assert!(calls_of(&edges, "Node.Walk()").is_empty(), "{edges:?}");
}

#[test]
fn two_declarations_of_the_owner_leave_the_field_unknown() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "p/c_linux.go",
            "package p\ntype conn struct{ fd *linuxFD }\ntype linuxFD struct{}\nfunc (f *linuxFD) Close() {}\n",
        ),
        (
            "p/c_windows.go",
            "package p\ntype conn struct{ fd *winFD }\ntype winFD struct{}\nfunc (f *winFD) Close() {}\nfunc (c *conn) Shut() { c.fd.Close() }\n",
        ),
    ]);
    assert!(calls_of(&edges, "conn.Shut()").is_empty(), "{edges:?}");
}

#[test]
fn type_parameter_and_generic_field_types() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "p/a.go",
        "package p\ntype T struct{}\nfunc (t *T) Ping() {}\ntype Store[K any] struct{}\nfunc (s *Store[K]) Get() {}\ntype Box[T any] struct {\n\tv T\n\tm *Store[int]\n}\nfunc (b *Box[T]) Use() { b.v.Ping(); b.m.Get() }\n",
    )]);
    // v is of the type parameter T, not the type T; m is a Store.
    assert_eq!(
        calls_of(&edges, "Box.Use()"),
        vec!["Store.Get()".to_string()],
        "{edges:?}"
    );
}

/// #344: a method with its own type parameters (Go 1.27) does not stop extraction of the rest of
/// the file. Like upstream 0.9.126, the method itself gets no node.
#[test]
fn generic_method_keeps_the_rest_of_the_file() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "p/a.go",
        "package p\n\ntype S struct{}\n\nfunc (s *S) Get[T any](x T) T { return x }\n\ntype After struct{}\n\nfunc Later() {}\n",
    )]);
    let mut got: Vec<&str> = edges
        .iter()
        .filter(|(s, r, _)| s == "a.go" && r == "contains")
        .map(|(_, _, t)| t.as_str())
        .collect();
    got.sort();
    assert_eq!(got, ["After", "Later()", "S"], "{edges:?}");
}

#[test]
fn call_through_an_interface_field_binds_to_the_interface_method() {
    // #554: the interface is in a sibling file or in another package; the same name in a third
    // package is no candidate.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        ("p/i.go", "package p\ntype Iface interface{ Ping() }\n"),
        (
            "p/s.go",
            "package p\nimport (\n\t\"example.com/m/lib\"\n\t\"io\"\n)\ntype S struct {\n\tf Iface\n\td lib.Doc\n\tr io.Reader\n}\nfunc (s *S) Run() { s.f.Ping() }\nfunc (s *S) Page() { s.d.Page(1) }\nfunc (s *S) Read() { s.r.Read(nil) }\n",
        ),
        (
            "lib/l.go",
            "package lib\ntype Doc interface{ Page(n int) }\n",
        ),
        (
            "z/z.go",
            "package z\ntype Iface interface{ Ping() }\ntype Reader interface{ Read(b []byte) }\n",
        ),
    ]);
    assert_eq!(calls_from(&edges, ":S.Run()"), ["p/i.go:Iface.Ping()"]);
    assert_eq!(calls_from(&edges, ":S.Page()"), ["lib/l.go:Doc.Page()"]);
    // `io.Reader` is no type of the corpus.
    assert!(calls_from(&edges, ":S.Read()").is_empty(), "{edges:?}");
}

#[test]
fn interface_field_beside_a_struct_of_the_same_folded_name_keeps_the_struct_method() {
    // #554: `Service` and `service` fold to one id. The edge to the concrete method stays, so
    // `callers`, `chain` and `affected` reach the repository through it.
    let edges = resolved(&[
        ("go.mod", "example.com/m"),
        (
            "svc/svc.go",
            "package svc\ntype Service interface{ Create(n string) error }\ntype service struct{ repo Repository }\nfunc (s service) Create(n string) error { return s.repo.Insert(n) }\ntype Repository interface{ Insert(n string) error }\ntype repository struct{}\nfunc (r repository) Insert(n string) error { return nil }\n",
        ),
        (
            "api/api.go",
            "package api\nimport \"example.com/m/svc\"\ntype resource struct{ service svc.Service }\nfunc (r resource) create() error { return r.service.Create(\"x\") }\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, ":resource.create()"),
        ["svc/svc.go:service.Create()"]
    );
    assert_eq!(
        calls_from(&edges, ":service.Create()"),
        ["svc/svc.go:repository.Insert()"]
    );
}
