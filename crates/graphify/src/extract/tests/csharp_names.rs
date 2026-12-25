//! #930, #921: the namespace, the interface and the outer type that a C# name is written with.
//! Expected edges as Python graphify 0.9.133, but where a test says otherwise.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::testutil::TempDir;

/// The edges as "label@file:line relation label@file:line", "?" for a stub; members and
/// namespaces left out.
fn edges(files: &[(&str, &str)]) -> BTreeSet<String> {
    kinds::register_kinds();
    let root = TempDir::new();
    let mut rels: Vec<&str> = Vec::new();
    for &(rel, src) in files {
        root.write(rel, src.as_bytes());
        rels.push(rel);
    }
    rels.sort();
    let results: Vec<_> = rels
        .iter()
        .map(|rel| file(root.path(), rel).unwrap_or_else(|e| panic!("File({rel}): {e}")))
        .collect();
    let rels: Vec<String> = rels.iter().map(|r| r.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    let label: BTreeMap<&str, String> = (ext.nodes.iter())
        .map(|n| match n.source_file.is_empty() {
            true => (n.id.as_str(), format!("{}@?", n.label)),
            false => {
                let at = format!("{}@{}:{}", n.label, n.source_file, n.source_location);
                (n.id.as_str(), at)
            }
        })
        .collect();
    let name = |id: &str| label.get(id).cloned().unwrap_or_default();
    (ext.edges.iter())
        .filter(|e| {
            !matches!(
                e.relation.as_str(),
                "contains" | "method" | "defines" | "imports"
            )
        })
        .map(|e| {
            let (from, to) = (name(&e.source), name(&e.target));
            format!("{from} {} {to}", e.relation.as_str())
        })
        .collect()
}

#[track_caller]
fn check(files: &[(&str, &str)], want: &[&str]) {
    let want: BTreeSet<String> = want.iter().map(|w| w.to_string()).collect();
    assert_eq!(edges(files), want);
}

const MODELS: &str =
    "namespace Acme.Models { public class User { public string Name() { return \"a\"; } } }";

#[test]
fn a_using_comes_before_a_namesake_of_the_file() {
    let repo = "using Acme.Models;
namespace Acme.Data { public class Repo { public string Go(User u) { return u.Name(); } } }
namespace Acme.Util { public class User { } }";
    check(
        &[("Models.cs", MODELS), ("Repo.cs", repo)],
        &[
            "Repo.Go()@Repo.cs:L2 references User@Models.cs:L1",
            "Repo.Go()@Repo.cs:L2 calls User.Name()@Models.cs:L1",
        ],
    );
}

#[test]
fn the_nearest_namespace_comes_before_a_using() {
    // `Acme` is around `Acme.Data`, the `using` is outside of both.
    let repo = "using Acme.Models;
namespace Acme { public class User { } }
namespace Acme.Data { public class Repo { private User u; } }";
    check(
        &[("Models.cs", MODELS), ("Repo.cs", repo)],
        &["Repo@Repo.cs:L3 references User@Repo.cs:L2"],
    );
    // One `using` relative to the namespace that it is in.
    let repo = "namespace Acme { using Models; public class Repo { private User u; } }
namespace Acme.Util { public class User { } }";
    check(
        &[("Models.cs", MODELS), ("Repo.cs", repo)],
        &["Repo@Repo.cs:L1 references User@Models.cs:L1"],
    );
}

#[test]
fn an_alias_comes_before_a_namesake() {
    let repo = "using User = Acme.Models.User;
namespace Acme.Data { public class Repo { public void Go(User u) { } } }
namespace Acme.Util { public class User { } }";
    check(
        &[("Models.cs", MODELS), ("Repo.cs", repo)],
        &["Repo.Go()@Repo.cs:L2 references User@Models.cs:L1"],
    );
}

#[test]
fn an_explicit_interface_member_is_a_member_of_its_own() {
    let src = "namespace N {
public interface IRepo { int Find(int id); int Size { get; } }
public interface IOther { int Find(int id); }
public class Repo : IRepo {
  int IRepo.Find(int id) { return Find(id) + Helper(); }
  public int Find(int id) { return 1; }
  int Helper() { return 2; }
  int IRepo.Size { get { return Helper(); } }
  public int Size { get { return 3; } }
}
public class Other : IOther {
  public int Find(int id) { return 1; }
  int IRepo.Find(int id) { return 2; }
}
public class User { public int Go(Repo r) { return r.Find(1); } }
}";
    check(
        &[("A.cs", src)],
        &[
            "Repo@A.cs:L4 implements IRepo@A.cs:L2",
            "Other@A.cs:L11 implements IOther@A.cs:L3",
            "IRepo.Find()@A.cs:L2 dispatches_to Repo.Find()@A.cs:L5",
            "Size@A.cs:L2 dispatches_to Size@A.cs:L8",
            "IOther.Find()@A.cs:L3 dispatches_to Other.Find()@A.cs:L12",
            "Repo.Find()@A.cs:L5 calls Repo.Find()@A.cs:L6",
            "Repo.Find()@A.cs:L5 calls Repo.Helper()@A.cs:L7",
            "Size@A.cs:L8 calls Repo.Helper()@A.cs:L7",
            "User.Go()@A.cs:L15 calls Repo.Find()@A.cs:L6",
            "User.Go()@A.cs:L15 references Repo@A.cs:L4",
        ],
    );
}

#[test]
fn an_explicit_interface_member_of_a_nested_type() {
    let src = "namespace N {
public interface IRepo { int Find(int id); }
public class Outer { public class Repo : IRepo {
  int IRepo.Find(int id) { return Find(id); }
  public int Find(int id) { return 1; }
} } }";
    check(
        &[("A.cs", src)],
        &[
            "Repo@A.cs:L3 implements IRepo@A.cs:L2",
            "IRepo.Find()@A.cs:L2 dispatches_to Repo.Find()@A.cs:L4",
            "Repo.Find()@A.cs:L4 calls Repo.Find()@A.cs:L5",
        ],
    );
}

#[test]
fn a_nested_type_has_its_bases() {
    let src = "namespace N {
public interface IShape { double Area(); }
public class Outer {
  public class Imp : IShape { public double Area() { return 1; } }
  public class Sub : Imp { public double Two() { return Area(); } }
  public class By : IComparer<Imp> { }
}
public class Far : Outer.Imp { public double Three() { return Area(); } }
}";
    check(
        &[("A.cs", src)],
        &[
            "Imp@A.cs:L4 implements IShape@A.cs:L2",
            "Sub@A.cs:L5 inherits Imp@A.cs:L4",
            "By@A.cs:L6 implements IComparer@?",
            "By@A.cs:L6 references Imp@A.cs:L4",
            "Far@A.cs:L8 inherits Imp@A.cs:L4",
            "IShape.Area()@A.cs:L2 dispatches_to Imp.Area()@A.cs:L4",
            "Sub.Two()@A.cs:L5 calls Imp.Area()@A.cs:L4",
            "Far.Three()@A.cs:L8 calls Imp.Area()@A.cs:L4",
        ],
    );
}

#[test]
fn a_nested_base_that_may_be_inherited_stays_a_stub() {
    // `Imp` is `Base.Imp`, which `Outer` inherits. Upstream walks the bases; here no edge to it.
    let src = "namespace N {
public class Imp { }
public class Base { public class Imp { } }
public class Outer : Base { public class Sub : Imp { } }
}";
    check(
        &[("A.cs", src)],
        &[
            "Outer@A.cs:L4 inherits Base@A.cs:L3",
            "Sub@A.cs:L4 inherits Imp@?",
        ],
    );
}

#[test]
fn a_nested_implementer_does_not_split_the_interface() {
    // Upstream links both.
    let src = "namespace N {
public interface IShape { double Area(); }
public class Real : IShape { public double Area() { return 1; } }
public class Tests { class Fake : IShape { public double Area() { return 1; } } }
}";
    check(
        &[("A.cs", src)],
        &[
            "Real@A.cs:L3 implements IShape@A.cs:L2",
            "Fake@A.cs:L4 implements IShape@A.cs:L2",
            "IShape.Area()@A.cs:L2 dispatches_to Real.Area()@A.cs:L3",
        ],
    );
}

#[test]
fn the_arguments_of_a_constructor_initializer_are_calls_of_it() {
    let src = "namespace N {
public class Address { public Address(string s) { } public string Text() { return \"\"; } }
public class Base { public Base(Address a) { } public Base(string s) { } }
public class User : Base {
  Address a;
  public User() : this(Mk()) { }
  public User(Address x) : base(new Address(\"x\")) { }
  public User(User a) : base(a.Text()) { }
  static Address Mk() { return null; }
}
}";
    let got = edges(&[("A.cs", src)]);
    // Not `Address.Text()` at line 8: the parameter `a` hides the field.
    let calls: Vec<&str> = (got.iter().map(String::as_str))
        .filter(|e| e.contains(" calls "))
        .collect();
    assert_eq!(
        calls,
        [
            "User.User()@A.cs:L6 calls User.Mk()@A.cs:L9",
            "User.User()@A.cs:L7 calls Address.Address()@A.cs:L2",
            "User.User()@A.cs:L7 calls Address@A.cs:L2",
        ]
    );
}

#[test]
fn a_name_in_full_tells_two_namespaces_apart() {
    let a = "namespace App { public class Foo { public void M() {} } }";
    let b = "namespace App.Models { public class Foo { public void Q() {} } }";
    let u = "namespace Q { public class X : App.Foo {
  void R() { var y = new App.Models.Foo(); y.Q(); }
  void S(App.Models.Foo p) { p.Q(); }
  void T() { new App.Models.Foo().Q(); }
  void U() { M(); }
} }
namespace App { public class Y : Models.Foo { } public class Z : Foo { } }";
    let got = edges(&[("a/A.cs", a), ("b/B.cs", b), ("U.cs", u)]);
    let want = [
        "X@U.cs:L1 inherits Foo@a/A.cs:L1",
        "Y@U.cs:L7 inherits Foo@b/B.cs:L1",
        "Z@U.cs:L7 inherits Foo@a/A.cs:L1",
        "X.R()@U.cs:L2 calls Foo@b/B.cs:L1",
        "X.R()@U.cs:L2 calls Foo.Q()@b/B.cs:L1",
        "X.S()@U.cs:L3 calls Foo.Q()@b/B.cs:L1",
        "X.S()@U.cs:L3 references Foo@b/B.cs:L1",
        "X.T()@U.cs:L4 calls Foo@b/B.cs:L1",
        "X.T()@U.cs:L4 calls Foo.Q()@b/B.cs:L1",
        "X.U()@U.cs:L5 calls Foo.M()@a/A.cs:L1",
    ];
    assert_eq!(got, want.iter().map(|w| w.to_string()).collect());
}

#[test]
fn a_base_of_a_nested_type_does_not_hide_a_new() {
    // Upstream has no call here, as its base of the nested type is a stub too.
    let a = "namespace App.Resources;
public class LanguageManager { public string GetString(string k) { return k; } }";
    let t = "namespace App.Tests;
public class LanguageManagerTests {
  public void Direct() { var m = new LanguageManager(); }
  public class CustomLanguageManager : LanguageManager { }
}";
    let want = [
        "LanguageManagerTests.Direct()@T.cs:L3 calls LanguageManager@A.cs:L2",
        "CustomLanguageManager@T.cs:L4 inherits LanguageManager@A.cs:L2",
    ];
    let relative = t.replacen(';', "; using Resources;", 1);
    check(&[("A.cs", a), ("T.cs", &relative)], &want);
    let global = "global using App.Resources;";
    check(
        &[("A.cs", a), ("GlobalUsings.cs", global), ("T.cs", t)],
        &want,
    );
}

/// The `dispatches_to` edges.
fn dispatches(files: &[(&str, &str)]) -> Vec<String> {
    let got = edges(files).into_iter();
    got.filter(|e| e.contains(" dispatches_to ")).collect()
}

#[test]
fn an_explicit_member_is_of_the_interface_with_that_arity() {
    let one = "namespace N; public interface IHandler { void Handle(object o); }";
    let of = "namespace N; public interface IHandler<T> { void Handle(T o); }";
    let c = "namespace N; public class OrderHandler : IHandler, IHandler<int> {
  void IHandler.Handle(object o) { Handle((int)o); }
  public void Handle(int o) { }
}";
    assert_eq!(
        dispatches(&[("I.cs", one), ("IT.cs", of), ("Impl.cs", c)]),
        [
            "IHandler.Handle()@I.cs:L1 dispatches_to OrderHandler.Handle()@Impl.cs:L2",
            "IHandler.Handle()@IT.cs:L1 dispatches_to OrderHandler.Handle()@Impl.cs:L3",
        ]
    );
}

#[test]
fn an_explicit_member_is_of_the_interface_of_that_namespace() {
    let a = "namespace A { public interface IFoo { void M(); } }";
    let b = "namespace B { public interface IFoo { void M(); } }";
    let c = |bases: &str, of: &str| {
        format!(
            "public class Impl : {bases} {{\n  void {of}.M() {{ }}\n  public void M() {{ }}\n}}"
        )
    };
    let (to_a, to_b) = (
        "IFoo.M()@A.cs:L1 dispatches_to Impl.M()@C.cs:",
        "IFoo.M()@B.cs:L1 dispatches_to Impl.M()@C.cs:",
    );
    let got = |c: &str| dispatches(&[("A.cs", a), ("B.cs", b), ("C.cs", c)]);
    let both = [format!("{to_a}L2"), format!("{to_b}L3")];
    assert_eq!(got(&c("A.IFoo, B.IFoo", "A.IFoo")), both);
    // An alias in one of the two places, or in both.
    let alias = |c: String| format!("using IBar = A.IFoo; {c}");
    assert_eq!(got(&alias(c("IBar", "IBar"))), both[..1]);
    assert_eq!(got(&alias(c("A.IFoo, B.IFoo", "IBar"))), both);
    assert_eq!(got(&alias(c("IBar, B.IFoo", "A.IFoo"))), both);
    // One of the two, but not known which: none.
    assert_eq!(got(&c("A.IFoo, B.IFoo", "IFoo")), Vec::<String>::new());
}

#[test]
fn an_attribute_is_no_other_class_of_the_name() {
    // `Route` is the `RouteAttribute` of ASP.NET. Upstream links the model.
    let models = "namespace App.Models { public class Route { } public class MyAttribute { } }";
    let maps = "namespace App.Maps { public class Route { } public class MyAttribute { } }";
    let users = "using Microsoft.AspNetCore.Mvc; using App.Models;
namespace App.Controllers { public class Users { [Route(\"x\")] [MyAttribute] public void Get() { } } }";
    check(
        &[
            ("Models.cs", models),
            ("Maps.cs", maps),
            ("Web/Users.cs", users),
        ],
        &[
            "Users.Get()@Web/Users.cs:L2 references Route@?",
            "Users.Get()@Web/Users.cs:L2 references MyAttribute@Models.cs:L1",
        ],
    );
}

#[test]
fn a_long_base_path_is_not_read() {
    let src = |n: usize| {
        let path = "A.".repeat(n);
        format!(
            "namespace N {{ class Out {{ class T {{ }} }} class O {{ class C : {path}T {{ }} }} }}"
        )
    };
    let got = edges(&[("A.cs", &src(200_000))]);
    assert_eq!(got, ["C@A.cs:L1 inherits T@?".to_string()].into());
}

#[test]
fn many_explicit_members_of_one_name() {
    // Each interface reads its own member only: this took minutes.
    let n = 10_000;
    let ifaces: String = (0..n)
        .map(|i| format!("interface I{i} {{ void M(); }}\n"))
        .collect();
    let bases: Vec<String> = (0..n).map(|i| format!("I{i}")).collect();
    let members: String = (0..n).map(|i| format!("void I{i}.M() {{ }}\n")).collect();
    let src = format!(
        "namespace N {{ {ifaces} class C : {} {{ {members} }} }}",
        bases.join(", ")
    );
    assert_eq!(dispatches(&[("A.cs", &src)]).len(), n);
}
