//! Go interface method declarations are method nodes owned by their interface
//! (#307, upstream 0.9.127 `extractors/go.py`: `StoreIface -> .fetchRows()`), and a
//! call through an interface-typed receiver binds to that interface method.

use crate::extract::kinds;
use crate::extract::tests::util::extract_all;

type E = (String, String, String);

fn edge(s: &str, r: &str, t: &str) -> E {
    (s.into(), r.into(), t.into())
}

#[test]
fn interface_method_is_a_node_owned_by_the_interface() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "p/a.go",
        "package p\ntype Row struct{}\ntype StoreIface interface {\n\tfetchRows() []Row\n\tPut(k string) error\n}\n",
    )]);
    assert!(
        edges.contains(&edge("StoreIface", "contains", "StoreIface.fetchRows()")),
        "{edges:?}"
    );
    assert!(
        edges.contains(&edge("StoreIface", "contains", "StoreIface.Put()")),
        "{edges:?}"
    );
    // The signature still references its types.
    assert!(
        edges.contains(&edge("StoreIface.fetchRows()", "references", "Row")),
        "{edges:?}"
    );
}

#[test]
fn call_through_an_interface_receiver_binds_to_the_interface_method() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "p/a.go",
            "package p\ntype Store interface{ Put(k string) error }\nfunc use(s Store) { s.Put(\"x\") }\n",
        ),
        (
            "p/b.go",
            "package p\ntype Client struct{}\nfunc (c *Client) Put(k string) error { return nil }\n",
        ),
    ]);
    assert!(
        edges.contains(&edge("use()", "calls", "Store.Put()")),
        "{edges:?}"
    );
    assert!(
        !edges.contains(&edge("use()", "calls", "Client.Put()")),
        "{edges:?}"
    );
}

#[test]
fn untyped_receiver_named_like_the_interface_file_is_no_interface_call() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "svc/store.go",
            "package svc\ntype Store interface{ Put(k string) error }\n",
        ),
        (
            "svc/mem.go",
            "package svc\ntype Mem struct{}\nfunc (m *Mem) Put(k string) error { return nil }\nfunc NewMem() *Mem { return nil }\n",
        ),
        (
            "svc/use.go",
            "package svc\nfunc a() { store := NewMem(); store.Put(\"a\") }\nfunc b() { svc := NewMem(); svc.Put(\"b\") }\n",
        ),
    ]);
    // `store` is only a path segment of store.go, no type: no interface edge.
    assert!(
        !edges.contains(&edge("a()", "calls", "Store.Put()")),
        "{edges:?}"
    );
    // `svc` still binds the concrete method, as before.
    assert!(
        edges.contains(&edge("b()", "calls", "Mem.Put()")),
        "{edges:?}"
    );
    assert!(
        !edges.contains(&edge("b()", "calls", "Store.Put()")),
        "{edges:?}"
    );
}

#[test]
fn interface_method_steps_aside_for_a_function_of_the_same_id() {
    kinds::register_kinds();
    let r = crate::extract::file_from_bytes(
        "p/a.go",
        b"package p\ntype Store interface{ Put(k string) error }\nfunc Store_Put() {}\n",
    );
    let labels: Vec<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains(&"Store_Put()"), "{labels:?}");
    assert!(labels.contains(&"Store.Put()"), "{labels:?}");
}

#[test]
fn qualified_struct_receiver_does_not_bind_to_the_callers_own_interface() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        (
            "postgres/store.go",
            "package postgres\ntype Store struct{}\nfunc (s *Store) Get(id string) (string, error) { return \"\", nil }\n",
        ),
        (
            "service/service.go",
            "package service\nimport \"x/postgres\"\ntype Store interface{ Get(id string) (string, error) }\nfunc Warm(pg *postgres.Store) { pg.Get(\"warm\") }\n",
        ),
    ]);
    let calls: Vec<&[String; 3]> = edges
        .iter()
        .filter(|e| e[0] == "service/service.go:Warm()" && e[1] == "calls")
        .collect();
    assert_eq!(
        calls,
        [&[
            "service/service.go:Warm()".to_string(),
            "calls".to_string(),
            "postgres/store.go:Store.Get()".to_string()
        ]],
        "{edges:?}"
    );
}

#[test]
fn untyped_variable_named_like_an_interface_is_no_interface_call() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "mem/mem.go",
            "package mem\ntype Mem struct{}\nfunc (m *Mem) Put(k string) error { return nil }\nfunc Open() *Mem { return nil }\n",
        ),
        (
            "svc/svc.go",
            "package svc\nimport \"x/mem\"\ntype store interface{ Put(k string) error }\nfunc a() { store := mem.Open(); store.Put(\"a\") }\n",
        ),
    ]);
    assert!(
        !edges.contains(&edge("a()", "calls", "store.Put()")),
        "{edges:?}"
    );
}

#[test]
fn package_qualified_interface_receiver_binds_to_that_packages_interface() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "x"),
        (
            "p/p.go",
            "package p\ntype Store interface{ Put(k string) error }\n",
        ),
        (
            "q/q.go",
            "package q\nimport \"x/p\"\ntype Store interface{ Put(k string) error }\nfunc onlyP(ps p.Store) { ps.Put(\"x\") }\n",
        ),
    ]);
    let calls: Vec<&[String; 3]> = edges
        .iter()
        .filter(|e| e[0] == "q/q.go:onlyP()" && e[1] == "calls")
        .collect();
    assert_eq!(
        calls,
        [&[
            "q/q.go:onlyP()".to_string(),
            "calls".to_string(),
            "p/p.go:Store.Put()".to_string()
        ]],
        "{edges:?}"
    );
}

#[test]
fn local_constructor_of_a_qualified_type_keeps_its_package() {
    // `m := open()` where `open() *mem.Mem`: m is a `mem.Mem`, no `Mem` of this package.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "mem/mem.go",
            "package mem\ntype Mem struct{}\nfunc (m *Mem) Put(k string) error { return nil }\n",
        ),
        (
            "svc/svc.go",
            "package svc\nimport \"example.com/x/mem\"\ntype Mem interface{ Put(k string) error }\nfunc open() *mem.Mem { return &mem.Mem{} }\nfunc a() { m := open(); m.Put(\"a\") }\n",
        ),
    ]);
    let calls: Vec<&[String; 3]> = edges
        .iter()
        .filter(|e| e[0] == "svc/svc.go:a()" && e[1] == "calls" && e[2].ends_with("Put()"))
        .collect();
    assert_eq!(
        calls,
        [&[
            "svc/svc.go:a()".to_string(),
            "calls".to_string(),
            "mem/mem.go:Mem.Put()".to_string()
        ]],
        "{edges:?}"
    );
}

#[test]
fn local_constructor_of_a_foreign_type_is_no_interface_call() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[(
        "api/api.go",
        "package api\nimport \"net/http\"\ntype Client interface{ Do(r *http.Request) (*http.Response, error) }\nfunc newClient() *http.Client { return nil }\nfunc Fetch(r *http.Request) { c := newClient(); c.Do(r) }\n",
    )]);
    assert!(
        !edges
            .iter()
            .any(|e| e[0] == "api/api.go:Fetch()" && e[1] == "calls" && e[2].ends_with("Do()")),
        "{edges:?}"
    );
}

#[test]
fn typed_receiver_named_like_the_interface_path_is_no_interface_call() {
    kinds::register_kinds();
    // `s` is a `svc`, a path segment of store.go, not a `Store`.
    let edges = extract_all(&[
        (
            "svc/store.go",
            "package svc\ntype Store interface{ Put(k string) error }\n",
        ),
        (
            "svc/use.go",
            "package svc\ntype svc struct{}\nfunc f(s svc) { s.Put(\"x\") }\n",
        ),
    ]);
    assert!(
        !edges.contains(&edge("f()", "calls", "Store.Put()")),
        "{edges:?}"
    );
}

fn no_call_to(
    edges: &std::collections::BTreeSet<[String; 3]>,
    from: &str,
    to_suffix: &str,
) -> bool {
    !edges
        .iter()
        .any(|e| e[0] == from && e[1] == "calls" && e[2].ends_with(to_suffix))
}

#[test]
fn outside_type_does_not_bind_to_a_repo_interface_under_a_folder_of_its_name() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "internal/http/doer.go",
            "package http\nimport nethttp \"net/http\"\ntype Client interface{ Do(req *nethttp.Request) (*nethttp.Response, error) }\n",
        ),
        (
            "api/api.go",
            "package api\nimport \"net/http\"\nfunc Fetch(c *http.Client, req *http.Request) { c.Do(req) }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "api/api.go:Fetch()", "Do()"),
        "{edges:?}"
    );
}

#[test]
fn outside_type_does_not_bind_to_a_repo_interface_in_a_file_of_its_name() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "internal/cache/redis.go",
            "package cache\ntype Client interface{ Get(key string) (string, error) }\n",
        ),
        (
            "svc/svc.go",
            "package svc\nimport \"github.com/go-redis/redis\"\nfunc Load(rdb *redis.Client) { rdb.Get(\"k\") }\nfunc newRDB() *redis.Client { return nil }\nfunc Warm() { c := newRDB(); c.Get(\"w\") }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "svc/svc.go:Load()", "Get()"),
        "{edges:?}"
    );
    assert!(
        no_call_to(&edges, "svc/svc.go:Warm()", "Get()"),
        "{edges:?}"
    );
}

#[test]
fn aliased_import_of_a_repo_package_binds_to_its_interface() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "internal/store/store.go",
            "package store\ntype Store interface{ Put(k string) error }\n",
        ),
        (
            "svc/svc.go",
            "package svc\nimport st \"example.com/x/internal/store\"\nfunc Save(s st.Store) { s.Put(\"k\") }\n",
        ),
    ]);
    assert!(
        edges.contains(&[
            "svc/svc.go:Save()".to_string(),
            "calls".to_string(),
            "internal/store/store.go:Store.Put()".to_string()
        ]),
        "{edges:?}"
    );
}

#[test]
fn unqualified_type_does_not_bind_to_an_interface_of_another_package() {
    // f9: the embedding struct `pg.Store` is no `domain.Store`.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "domain/store.go",
            "package domain\ntype Store interface{ Put(k string) }\n",
        ),
        (
            "pg/base.go",
            "package pg\ntype base struct{}\nfunc (b *base) Put(k string) {}\n",
        ),
        (
            "pg/store.go",
            "package pg\ntype Store struct{ *base }\nfunc Use(s *Store) { s.Put(\"k\") }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "pg/store.go:Use()", "Store.Put()"),
        "{edges:?}"
    );
    // f10: a wrapper of an outside type is no `cache.Client`.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "cache/cache.go",
            "package cache\ntype Client interface{ Get(key string) (string, error) }\n",
        ),
        (
            "redisx/client.go",
            "package redisx\nimport \"github.com/go-redis/redis/v8\"\ntype Client struct{ *redis.Client }\nfunc Load(c *Client) { c.Get(nil, \"k\") }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "redisx/client.go:Load()", "Get()"),
        "{edges:?}"
    );
}

#[test]
fn dot_import_makes_an_unqualified_type_unknown() {
    // f3: `Client` may be `net/http.Client`.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "internal/http/doer.go",
            "package http\ntype Client interface{ Do(url string) error }\n",
        ),
        (
            "api/api.go",
            "package api\nimport . \"net/http\"\nfunc Fetch(c *Client, req *Request) { c.Do(req) }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "api/api.go:Fetch()", "Do()"),
        "{edges:?}"
    );
}

#[test]
fn own_package_interface_wins_over_one_of_the_same_name_elsewhere() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "a/a.go",
            "package a\ntype Store interface{ Put(k string) }\n",
        ),
        (
            "b/b.go",
            "package b\ntype Store interface{ Put(k string) }\nfunc Use(s Store) { s.Put(\"k\") }\n",
        ),
    ]);
    let calls: Vec<&[String; 3]> = edges
        .iter()
        .filter(|e| e[0] == "b/b.go:Use()" && e[1] == "calls")
        .collect();
    assert_eq!(calls.len(), 1, "{edges:?}");
    assert_eq!(calls[0][2], "b/b.go:Store.Put()", "{edges:?}");
}

#[test]
fn external_test_package_does_not_bind_to_the_interface_of_the_package_under_test() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        ("go.mod", "example.com/x"),
        (
            "store/store.go",
            "package store\ntype Store interface{ Put(k string) }\n",
        ),
        (
            "store/store_test.go",
            "package store_test\nimport \"testing\"\ntype fake struct{}\nfunc (f *fake) Put(k string) {}\ntype Store struct{ *fake }\nfunc use(s *Store) { s.Put(\"k\") }\nfunc TestX(t *testing.T) { use(nil) }\n",
        ),
    ]);
    assert!(
        no_call_to(&edges, "store/store_test.go:use()", "Store.Put()"),
        "{edges:?}"
    );
}

#[test]
fn tie_of_a_typed_receiver_binds_to_the_method_of_exactly_that_type() {
    // #554: `doc.Page` hangs off the node of `Doc` (one folded id), so both answer to `Doc`.
    let calls = |files: &[(&str, &str)], from: &str| -> Vec<String> {
        let mut all = vec![("go.mod", "example.com/x")];
        all.extend(files);
        let (_, edges) = crate::extract::tests::util::resolve_src(&all);
        edges
            .iter()
            .filter(|e| e[0] == from && e[1] == "calls" && e[2].contains("Page"))
            .map(|e| e[2].clone())
            .collect()
    };
    let doc = "type doc struct{}\nfunc (d *doc) Page(n int) {}\n";
    let iface = format!("package lib\ntype Doc interface{{ Page(n int) }}\n{doc}");
    let svc = |body: &str| format!("package svc\nimport \"example.com/x/lib\"\n{body}\n");
    let use_ = |lib: &str, body: &str| {
        calls(
            &[("lib/lib.go", lib), ("svc/svc.go", &svc(body))],
            "svc/svc.go:Use()",
        )
    };
    let own = |body: &str| {
        let user = format!("package lib\n{body}\n");
        calls(
            &[("lib/lib.go", &iface), ("lib/use.go", &user)],
            "lib/use.go:Use()",
        )
    };
    let hit = ["lib/lib.go:Doc.Page()"];
    let param = "func Use(d lib.Doc) { d.Page(1) }";
    assert_eq!(use_(&iface, param), hit);
    assert_eq!(use_(&iface, "func Use() { var d lib.Doc; d.Page(1) }"), hit);
    assert_eq!(own("func Use(d Doc) { d.Page(1) }"), hit);
    assert_eq!(
        own("func New() Doc { return nil }\nfunc Use() { d := New(); d.Page(1) }"),
        hit
    );
    // One candidate is no tie: `Doc` declares no `Page` of its own.
    let embeds = format!("package lib\ntype Doc interface{{ base }}\n{doc}");
    assert_eq!(use_(&embeds, param), ["lib/lib.go:doc.Page()"]);
    // Two files of the package declare it.
    let other = "package lib\ntype Doc interface{ Page(n int) }\n";
    assert!(
        calls(
            &[
                ("lib/lib.go", &iface),
                ("lib/lib_windows.go", other),
                ("svc/svc.go", &svc(param))
            ],
            "svc/svc.go:Use()"
        )
        .is_empty()
    );
    // The type or the variable of that name is another one.
    for body in [
        "func Use[Doc interface{ Page(int) }](d Doc) { d.Page(1) }",
        "func Use() { type Doc = other; var d Doc; d.Page(1) }",
        "func New[Doc any](x Doc) Doc { return x }\nfunc Use() { d := New(other{}); d.Page(1) }",
        "func New() Doc { return nil }\nfunc Use(New func() other) { d := New(); d.Page(1) }",
        "func Use(d Doc, c chan other) { select { case d := <-c: d.Page(1) } }",
        "type Box[T any] struct{}\nfunc (b *Box[Doc]) Get(d Doc) { d.Page(1) }",
    ] {
        let from = if body.contains("Box") {
            "lib/use.go:Box.Get()"
        } else {
            "lib/use.go:Use()"
        };
        let user = format!("package lib\n{body}\n");
        let got = calls(&[("lib/lib.go", &iface), ("lib/use.go", &user)], from);
        assert!(got.is_empty(), "{body}: {got:?}");
    }
}
