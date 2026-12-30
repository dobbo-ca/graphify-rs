//! #868: upstream 0.9.133 `test_rust_struct_literal_receiver_calls.py` and
//! `test_rust_chained_factory_calls.py`.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// `caller -> target confidence` of the `calls` edges that end on a method called one of `names`.
fn calls(srcs: &[(&str, &str)], names: &[&str]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = (srcs.iter())
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let ext = resolve(&results, &files, 2);
    let label = |id: &str| {
        let node = ext.nodes.iter().find(|n| *n.id == *id);
        node.map_or(String::new(), |n| n.label.to_string())
    };
    let mut out: Vec<String> = (ext.edges.iter())
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| (label(&e.source), label(&e.target), &e.confidence))
        .filter(|(_, t, _)| names.iter().any(|m| t.ends_with(&format!(".{m}()"))))
        .map(|(s, t, c)| format!("{s} -> {t} {c}"))
        .collect();
    out.sort();
    out
}

#[test]
fn a_call_on_a_struct_literal_binds_to_its_type() {
    let util = "pub struct Boxed;\nimpl Boxed {\n pub fn bar(&self) {}\n pub fn ref_call(&self) {}\n pub fn paren_call(&self) {}\n pub fn self_lit() { Self {}.bar(); }\n}\n";
    let lib = "pub mod util;\nuse crate::util::Boxed;\npub fn call_lit() { Boxed {}.bar(); }\npub fn call_ref() { (&Boxed {}).ref_call(); }\npub fn call_paren() { (Boxed {}).paren_call(); }\npub fn call_qual() { crate::util::Boxed {}.bar(); }\npub fn call_mut() { (&mut Boxed {}).bar(); }\n";
    let got = calls(
        &[("src/util.rs", util), ("src/lib.rs", lib)],
        &["bar", "ref_call", "paren_call"],
    );
    let want = [
        "Boxed.self_lit() -> Boxed.bar() EXTRACTED",
        "call_lit() -> Boxed.bar() EXTRACTED",
        "call_mut() -> Boxed.bar() EXTRACTED",
        "call_paren() -> Boxed.paren_call() EXTRACTED",
        "call_qual() -> Boxed.bar() EXTRACTED",
        "call_ref() -> Boxed.ref_call() EXTRACTED",
    ];
    assert_eq!(got, want);
}

#[test]
fn a_struct_literal_that_is_not_certain_makes_no_edge() {
    let a = "pub struct Item;\nimpl Item { pub fn only_a(&self) {} pub fn shared(&self) {} }\n";
    let b = "pub struct Item;\nimpl Item { pub fn shared(&self) {} }\npub struct Unimported;\nimpl Unimported { pub fn ping(&self) {} }\n";
    let lib = "pub mod a;\npub mod b;\npub struct LocalA;\nimpl LocalA { pub fn dup(&self) {} }\npub struct LocalB;\nimpl LocalB { pub fn dup(&self) {} }\npub enum Marker { One }\npub fn qual_a() { crate::a::Item {}.only_a(); }\npub fn ambig_bare() { Item {}.shared(); }\npub fn unimported_bare() { Unimported {}.ping(); }\npub fn local_only() { LocalA {}.dup(); }\npub fn no_type_match() { LocalA {}.Marker(); }\npub fn hidden() { use crate::b::Item as LocalA; LocalA {}.dup(); }\n";
    let got = calls(
        &[("src/a.rs", a), ("src/b.rs", b), ("src/lib.rs", lib)],
        &["only_a", "shared", "ping", "dup", "Marker"],
    );
    let want = [
        "local_only() -> LocalA.dup() EXTRACTED",
        "qual_a() -> Item.only_a() EXTRACTED",
    ];
    assert_eq!(got, want);
}

#[test]
fn a_call_on_what_a_factory_returns_binds_to_the_returned_type() {
    let util = "pub struct Runner;\nimpl Runner { pub fn execute(&self) {} }\npub struct Boxed;\nimpl Boxed {\n pub fn new() -> Self { Boxed }\n pub fn to_runner() -> Runner { Runner }\n pub fn bar(&self) {}\n pub fn ref_call(&self) {}\n pub fn paren_call(&self) {}\n pub fn self_chain() { Self::new().bar(); }\n pub fn build(&self) -> Runner { Runner }\n pub fn run(&self) {}\n}\npub fn make_boxed() -> Boxed { Boxed }\n";
    let lib = "pub mod util;\nuse crate::util::{Boxed, make_boxed, make_boxed as mk};\npub fn call_assoc() { Boxed::new().bar(); }\npub fn call_qual() { crate::util::Boxed::new().bar(); }\npub fn call_ref() { (&Boxed::new()).ref_call(); }\npub fn call_paren() { (Boxed::new()).paren_call(); }\npub fn call_free_factory() { make_boxed().bar(); }\npub fn call_alias() { mk().bar(); }\npub fn call_cross_type() { Boxed::to_runner().execute(); }\npub fn make() { Boxed::new().build(); }\npub fn go() { Boxed::new().run(); }\n";
    let got = calls(
        &[("src/util.rs", util), ("src/lib.rs", lib)],
        &["execute", "bar", "ref_call", "paren_call", "build", "run"],
    );
    let want = [
        "Boxed.self_chain() -> Boxed.bar() EXTRACTED",
        "call_alias() -> Boxed.bar() INFERRED",
        "call_assoc() -> Boxed.bar() INFERRED",
        "call_cross_type() -> Runner.execute() INFERRED",
        "call_free_factory() -> Boxed.bar() INFERRED",
        "call_paren() -> Boxed.paren_call() INFERRED",
        "call_qual() -> Boxed.bar() INFERRED",
        "call_ref() -> Boxed.ref_call() INFERRED",
        "go() -> Boxed.run() INFERRED",
        "make() -> Boxed.build() INFERRED",
    ];
    assert_eq!(got, want);
}

#[test]
fn a_factory_that_a_block_hides_or_that_gives_a_future_makes_no_edge() {
    let types = "pub struct A;\npub struct B;\nimpl A { pub fn m(&self) {} pub async fn open() -> A { A } }\nimpl B { pub fn m(&self) {} }\nfn mk() -> A { A }\nfn other() -> B { B }\npub async fn load() -> A { A }\n";
    for (body, want) in [
        ("fn u() { mk().m(); }", &["u() -> A.m() EXTRACTED"][..]),
        ("fn u() { const mk: fn() -> B = other; mk().m(); }", &[]),
        ("fn u() { static mk: fn() -> B = other; mk().m(); }", &[]),
        ("fn u() { extern \"C\" { fn mk() -> B; } mk().m(); }", &[]),
        ("fn u() { { let mk = other; mk().m(); } }", &[]),
        (
            "fn u() { { let mk = other; } mk().m(); }",
            &["u() -> A.m() EXTRACTED"],
        ),
        ("fn u() { A::open().m(); load().m(); }", &[]),
        // In both orders.
        (
            "#[cfg(a)]\nfn p() -> Option<B> { None }\n#[cfg(b)]\nfn p() -> A { A }\nfn u() { p().m(); }",
            &[],
        ),
        (
            "#[cfg(b)]\nfn p() -> A { A }\n#[cfg(a)]\nfn p() -> Option<B> { None }\nfn u() { p().m(); }",
            &[],
        ),
    ] {
        let got = calls(&[("src/lib.rs", &format!("{types}{body}\n"))], &["m"]);
        assert_eq!(got, want, "{body}");
    }
}

#[test]
fn a_factory_that_is_not_certain_makes_no_edge() {
    let a = "pub struct Item;\nimpl Item {\n pub fn build_a() -> Self { Item }\n pub fn only_a(&self) {}\n pub fn shared(&self) {}\n}\npub fn make_result() -> Result<Item, ()> { Ok(Item) }\npub fn make_item() -> Item { Item }\n";
    let b = "pub struct Item;\nimpl Item {\n pub fn make_b() -> Self { Item }\n pub fn shared(&self) {}\n}\n";
    let lib = "pub mod a;\npub mod b;\nuse crate::a::{make_item, make_result};\npub struct LocalA;\nimpl LocalA { pub fn make() -> Self { LocalA } pub fn dup(&self) {} }\npub struct LocalB;\nimpl LocalB { pub fn dup(&self) {} }\npub fn qual_a() { crate::a::Item::build_a().only_a(); }\npub fn ambig_bare() { Item::make_b().shared(); }\npub fn result_wrapped() { make_result().only_a(); }\npub fn local_only() { LocalA::make().dup(); }\npub fn boxed() { Box::<LocalA>::make().dup(); }\npub fn shadowed(make_item: fn() -> LocalB) { make_item().only_a(); }\npub fn param<LocalA: T>() { LocalA::make().dup(); }\n#[cfg(unix)]\nfn pick() -> LocalA { LocalA }\n#[cfg(windows)]\nfn pick() -> LocalB { LocalB }\npub fn picked() { pick().dup(); }\n";
    let got = calls(
        &[("src/a.rs", a), ("src/b.rs", b), ("src/lib.rs", lib)],
        &["only_a", "shared", "dup"],
    );
    let want = [
        "local_only() -> LocalA.dup() EXTRACTED",
        "qual_a() -> Item.only_a() INFERRED",
    ];
    assert_eq!(got, want);
}

/// #1019, upstream 6311.
#[test]
fn a_chain_through_methods_binds_through_each_return_type() {
    let util = "pub struct Builder;\npub struct Product;\npub struct Other;\nimpl Builder {\n pub fn new() -> Self { Builder }\n pub fn with(&mut self) -> &mut Self { self }\n pub fn build(self) -> Product { Product }\n}\nimpl Product { pub fn run(&self) {} pub fn next(&self) -> Other { Other } }\nimpl Other { pub fn run(&self) {} pub fn ping(&self) {} }\n";
    let lib = "pub mod util;\nuse crate::util::{Builder, Other};\npub fn two_hop() { Builder::new().build().run(); }\npub fn three_hop() { Builder::new().with().build().run(); }\npub fn literal() { Builder {}.build().run(); }\npub fn wrapped() { (&Builder::new().build()).run(); }\npub fn further() { Builder::new().build().next().ping(); }\npub struct Host;\nimpl Host {\n fn helper(&self) -> Other { Other }\n fn go(&self) { self.helper().ping(); }\n}\npub struct Rival;\nimpl Rival { pub fn ping(&self) {} }\npub fn run() {}\npub fn ping() {}\n";
    let got = calls(
        &[("src/util.rs", util), ("src/lib.rs", lib)],
        &["run", "ping"],
    );
    let want = [
        "Host.go() -> Other.ping() INFERRED",
        "further() -> Other.ping() INFERRED",
        "literal() -> Product.run() INFERRED",
        "three_hop() -> Product.run() INFERRED",
        "two_hop() -> Product.run() INFERRED",
        "wrapped() -> Product.run() INFERRED",
    ];
    assert_eq!(got, want);
}

#[test]
fn a_chain_with_an_uncertain_step_makes_no_edge() {
    let types = "pub struct S;\npub struct A;\npub struct B;\nimpl A { pub fn m(&self) {} }\nimpl B { pub fn m(&self) {} }\nfn m() {}\n";
    for methods in [
        "fn h(&self) -> Result<A, ()> { Ok(A) }",
        "fn h(&self) -> Option<A> { None }",
        "async fn h(&self) -> A { A }",
        "#[cfg(a)]\n fn h(&self) -> A { A }\n #[cfg(b)]\n fn h(&self) -> B { B }",
        "#[cfg(a)]\n fn h(&self) -> A { A }\n #[cfg(b)]\n fn h(&self) -> Option<B> { None }",
        "fn h<T>(&self) -> T { todo!() }",
        "fn h(&self) -> (A, B) { (A, B) }",
        "fn h(&self) {}",
    ] {
        let src = format!(
            "{types}impl S {{\n {methods}\n fn go(&self) {{ self.h().m(); }}\n}}\nfn u() {{ S {{}}.h().m(); }}\nfn v(x: S) {{ x.h().m(); S {{}}.missing().m(); }}\n"
        );
        let got = calls(&[("src/lib.rs", &src)], &["m"]);
        assert_eq!(got, [""; 0], "{methods}");
    }
}

#[test]
fn a_chain_stops_at_a_wrapper_between_steps_and_past_sixteen_methods() {
    let types = "pub struct S;\nimpl S { pub fn h(&self) -> Box<S> { todo!() } pub fn s(&self) -> S { S } pub fn m(&self) {} }\n";
    let chain = |n: usize| format!("{types}fn u() {{ S {{}}{}.m(); }}\n", ".s()".repeat(n));
    for (src, want) in [
        (chain(16), &["u() -> S.m() EXTRACTED"][..]),
        (chain(17), &[]),
        (format!("{types}fn u() {{ S {{}}.h().s().m(); }}\n"), &[]),
    ] {
        assert_eq!(calls(&[("src/lib.rs", &src)], &["m"]), want, "{src}");
    }
}

/// Review of #1041: a hop must not be surer than a typed receiver.
#[test]
fn a_hop_that_rustc_may_pick_otherwise_makes_no_edge() {
    let types = "pub struct S;\npub struct A;\npub struct B;\nimpl A { pub fn m(&self) {} }\nimpl B { pub fn m(&self) {} }\n";
    let a = format!(
        "{types}pub trait Tr {{ fn h(&self) -> B {{ B }} }}\nimpl Tr for S {{}}\nimpl S {{ pub fn h(&mut self) -> A {{ A }} }}\n"
    );
    for lib in [
        "pub mod a;\nuse crate::a::S;\nfn u() { use crate::a::Tr; S {}.h().m(); }\n",
        "pub mod a;\nmod t { use crate::a::S; use crate::a::Tr; fn u() { S {}.h().m(); } }\n",
    ] {
        let got = calls(&[("src/a.rs", &a), ("src/lib.rs", lib)], &["m"]);
        assert_eq!(got, [""; 0], "{lib}");
    }
    for body in [
        // `&mut self` takes the `&mut self` default first.
        "trait Tr { fn h(&mut self) -> B { B } }\nimpl Tr for S {}\nimpl S { fn h(&self) -> A { A } fn go(&mut self) { self.h().m(); } }",
        "trait Tr { fn h(&mut self) -> B { B } }\nimpl Tr for S {}\nimpl S { fn h(&self) -> A { A } }\nfn u() { (&mut S {}).h().m(); }",
        // `Arc` answers `as_ref` itself.
        "impl AsRef<A> for S { fn as_ref(&self) -> &A { todo!() } }\nimpl S { fn go(self: std::sync::Arc<Self>) { self.as_ref().m(); } }",
        // `R` is `Pg` here, which has its own `m`.
        "pub trait Repo { fn m(&self); }\npub struct Pg;\nimpl Pg { pub fn m(&self) {} }\nimpl Repo for Pg { fn m(&self) {} }\npub struct Svc<R>(R);\nimpl<R: Repo> Svc<R> { pub fn new(r: R) -> Self { Svc(r) } pub fn repo(&self) -> &R { &self.0 } }\nfn u() { Svc::new(Pg).repo().m(); }",
        "trait Repo { fn get(&self) -> A { A } }\nimpl Repo for S {}\nfn id<T: Repo>(t: T) -> T { t }\nfn u() { id(S).get().m(); }",
    ] {
        let got = calls(&[("src/lib.rs", &format!("{types}{body}\n"))], &["m"]);
        assert_eq!(got, [""; 0], "{body}");
    }
    // `&mut self` still takes the inherent `&mut self` method.
    let body = "impl S { fn h(&mut self) -> A { A } fn go(&mut self) { self.h().m(); } }";
    let got = calls(&[("src/lib.rs", &format!("{types}{body}\n"))], &["m"]);
    assert_eq!(got, ["S.go() -> A.m() EXTRACTED"]);
}
