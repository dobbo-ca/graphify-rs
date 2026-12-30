//! D-1200 (#1005, upstream `test_scala_member_call_receivers.py`) and D-1201 (#1009, upstream
//! `test_kotlin_chained_factory_calls.py`).

use crate::extract::tests::util::resolve_src;

/// The targets of the calls of `from`, a label such as `C.run()`.
fn targets(file: &str, src: &str, from: &str) -> Vec<String> {
    let (_, edges) = resolve_src(&[(file, src)]);
    let end = format!(":{from}");
    let mut out: Vec<String> = (edges.iter())
        .filter(|[s, rel, _]| rel == "calls" && s.ends_with(&end))
        .map(|[_, _, t]| t.split_once(':').map_or(t.as_str(), |x| x.1).to_string())
        .collect();
    out.sort();
    out
}

const TYPES: &str = "class Repo { def save(i: Int): Int = i }
class Other { def save(i: Int): Int = i }
object Util { def save(i: Int): Int = i }
";

fn scala(member: &str, from: &str) -> Vec<String> {
    let src = format!("{TYPES}class C(repo: Repo)(implicit val implied: Other) {{ {member} }}\n");
    targets("app.scala", &src, from)
}

#[test]
fn test_scala_call_binds_to_the_receivers_type() {
    assert_eq!(
        scala("def go(i: Int): Int = repo.save(i)", "C.go()"),
        ["Repo.save()"]
    );
    for (member, want) in [
        ("def run(r: Other): Int = r.save(1)", "Other.save()"),
        ("def run(r: => Other): Int = r.save(1)", "Other.save()"),
        (
            "def run(): Int = { val r = new Other; r.save(1) }",
            "Other.save()",
        ),
        (
            "val r: Other = null; def run(): Int = this.r.save(1)",
            "Other.save()",
        ),
        (
            "def r: Other = new Other; def run(): Int = r.save(1)",
            "Other.save()",
        ),
        ("def run(): Int = (new Other).save(1)", "Other.save()"),
        ("def run(): Int = Util.save(1)", "Util.save()"),
        ("def run(): Int = implied.save(1)", "Other.save()"),
        ("def run(repo: Other): Int = repo.save(1)", "Other.save()"),
        (
            "def run(x: Any): Int = x match { case repo: Other => repo.save(1) }",
            "Other.save()",
        ),
        (
            "def run(xs: List[Other]) = xs.map((repo: Other) => repo.save(1))",
            "Other.save()",
        ),
    ] {
        let got = scala(member, "C.run()");
        assert!(got.iter().any(|t| t == want), "{member}: {got:?}");
        assert!(
            got.iter().all(|t| t == want || !t.ends_with(".save()")),
            "{member}: {got:?}"
        );
    }
}

#[test]
fn test_scala_untyped_or_external_receiver_gets_no_edge() {
    for body in [
        "{ val repo = find(); repo.save(1) }",
        "xs.map(repo => repo.save(1))",
        "xs.map { repo => val n = 1; repo.save(n) }",
        "xs match { case List(repo) => repo.save(1) }",
        "for (repo <- xs) yield repo.save(1)",
        "{ val (repo, n) = pair; repo.save(n) }",
        "find().save(1)",
    ] {
        let got = scala(&format!("def run(xs: List[Other]) = {body}"), "C.run()");
        assert!(
            got.iter().all(|t| !t.ends_with(".save()")),
            "{body}: {got:?}"
        );
    }
    let src = "class A { def go(i: Int): Int = i }
class Semaphore(x: java.util.concurrent.Semaphore) { def go(i: Int): Int = x.go(i) }
class Box[A](x: A) { def go(i: Int): Int = x.go(i) }
";
    let (_, edges) = resolve_src(&[("app.scala", src)]);
    assert!(edges.iter().all(|e| e[1] != "calls"), "{edges:?}");
    let src = "import ext.Service
object Fake { class Service { def post(i: Int): Int = i } }
class C(service: Service) { def typed(): Int = service.post(1) }
";
    assert!(targets("app.scala", src, "C.typed()").is_empty());
}

#[test]
fn test_scala_trait_order_own_instance_and_inherited_field() {
    let src = "trait Root { def go(i: Int): Int = i }
trait Left extends Root { override def go(i: Int): Int = i }
trait Right extends Root { override def go(i: Int): Int = i }
class C extends Left with Right {
  def viaThis(): Int = this.go(1)
  def viaSuper(): Int = super.go(1)
  def viaNamed(): Int = super[Left].go(1)
}
class D extends Right with Left { self => def viaAlias(): Int = self.go(1) }
class Typed { def run(c: C): Int = c.go(1) }
";
    for (from, want) in [
        ("C.viaThis()", "Right.go()"),
        ("C.viaSuper()", "Right.go()"),
        ("C.viaNamed()", "Left.go()"),
        ("D.viaAlias()", "Left.go()"),
        ("Typed.run()", "Right.go()"),
    ] {
        assert_eq!(targets("app.scala", src, from), [want], "{from}");
    }
    let src = format!(
        "{TYPES}trait HasRepo {{ val repo: Other = new Other }}
class Holder(repo: Repo) extends HasRepo
class User {{ def run(h: Holder): Int = 1 }}
class Sub extends HasRepo {{ def run(): Int = repo.save(1) }}
"
    );
    assert_eq!(targets("app.scala", &src, "Sub.run()"), ["Other.save()"]);
}

#[test]
fn test_kotlin_chained_factory_calls() {
    let src = "open class Base { fun inherited() {} }
class Product : Base() { fun run() {}
    fun next(): Product = this }
class Other { fun run() {}
    fun inherited() {} }
object Builder { fun make(): Product = Product() }
class Helper { fun ping() {} }
class Svc {
    fun helper(): Helper = Helper()
    fun go() { this.helper().ping() }
    fun bare() { helper().ping() }
}
fun caller() { Builder.make().run() }
fun deep() { Builder.make().next().run() }
fun up() { Builder.make().inherited() }
fun hidden(Builder: Any) { Builder.make().run() }
fun unknown() { external().run() }
";
    for (from, want) in [
        ("caller()", vec!["Builder.make()", "Product.run()"]),
        ("Svc.go()", vec!["Helper.ping()", "Svc.helper()"]),
        ("Svc.bare()", vec!["Helper.ping()", "Svc.helper()"]),
        ("up()", vec!["Base.inherited()", "Builder.make()"]),
    ] {
        assert_eq!(targets("App.kt", src, from), want, "{from}");
    }
    assert!(targets("App.kt", src, "deep()").contains(&"Product.run()".to_string()));
    for from in ["hidden()", "unknown()"] {
        let got = targets("App.kt", src, from);
        assert!(
            got.iter().all(|t| !t.ends_with(".run()")),
            "{from}: {got:?}"
        );
    }
}

#[test]
fn test_kotlin_unsure_factory_gets_no_edge() {
    for builder in [
        "object Builder { fun make(): Product = Product()\n fun make(flag: Boolean): Other = Other() }",
        "object Builder { fun make() = Product() }",
        "object Builder { fun <Product> make(): Product = TODO() }",
    ] {
        let src = format!(
            "class Product {{ fun run() {{}} }}\nclass Other {{ fun run() {{}} }}\n{builder}\nfun caller() {{ Builder.make().run() }}\n"
        );
        let got = targets("App.kt", &src, "caller()");
        assert!(
            got.iter().all(|t| !t.ends_with(".run()")),
            "{builder}: {got:?}"
        );
    }
}

#[test]
fn test_kotlin_extension_function_receiver_gets_no_edge() {
    let src = "class Helper { fun ping() {} }
class Svc { fun helper(): Helper = Helper()
    fun String.go() { helper().ping() } }
";
    assert!(!targets("App.kt", src, "Svc.go()").contains(&"Helper.ping()".to_string()));
}

#[test]
fn test_scala_nested_call_removed_first_keeps_the_other_edges() {
    let src = "object Outer { class Inner { def a(): Int = b(); def b(): Int = 1 } }
class Repo { def save(i: Int): Int = i }
class C(repo: Repo) {
  def go(): Int = repo.save(1)
  def run(): Int = helper()
  def helper(): Int = 1
}
";
    assert_eq!(targets("app.scala", src, "C.run()"), ["C.helper()"]);
    assert_eq!(targets("app.scala", src, "C.go()"), ["Repo.save()"]);
}

#[test]
fn test_scala_constructor_argument_sees_the_callers_names() {
    let src = "class Repo { def save(i: Int): Int = i }
class Other { def save(i: Int): Int = i }
class Holder(val repo: Other)
class C(repo: Repo) { def run() = new Holder(repo.save(1)) }
";
    assert_eq!(targets("app.scala", src, "C.run()"), ["Repo.save()"]);
}

#[test]
fn test_scala_this_in_an_anonymous_override() {
    let src = "class Repo { def save(i: Int): Int = i }
class D { def run() = new Repo { override def save(i: Int): Int = 2; def go() = this.save(1) } }
";
    assert!(!targets("app.scala", src, "D.run()").contains(&"Repo.save()".to_string()));
}

#[test]
fn test_kotlin_qualified_type_is_not_the_local_one() {
    for decl in [
        "object Builder { fun make(): ext.Product = ext.Product() }",
        "open class Base { fun run() {} }\nclass Sub : ext.Base()\nobject Builder { fun make(): Sub = Sub() }",
        "typealias Alias = ext.Product\nobject Builder { fun make(): Alias = TODO() }",
    ] {
        let src = format!(
            "class Product {{ fun run() {{}} }}\n{decl}\nfun caller() {{ Builder.make().run() }}\n"
        );
        let got = targets("App.kt", &src, "caller()");
        assert!(
            got.iter().all(|t| !t.ends_with(".run()")),
            "{decl}: {got:?}"
        );
    }
}

/// Each file is small; before the fixes each took gigabytes or minutes.
fn timed(file: &str, src: String) {
    let start = std::time::Instant::now();
    resolve_src(&[(file, &src)]);
    let took = start.elapsed();
    eprintln!("{file}: {took:?}");
    assert!(took.as_secs() < 20, "{file}: {took:?}");
}

fn list(n: usize, f: impl Fn(usize) -> String) -> Vec<String> {
    (0..n).map(f).collect()
}

#[test]
fn test_hostile_type_parameters() {
    let params = list(10_000, |_| "A".into()).join(",");
    timed("a.kt", format!("class X<{params}>\n"));
}

#[test]
fn test_hostile_scala_depth() {
    let (open, close) = ("x.a(".repeat(3000), ")".repeat(3000));
    timed(
        "a.scala",
        format!("object O {{ def f() = {open}1{close} }}\n"),
    );
}

#[test]
fn test_hostile_kotlin_depth() {
    let (open, close) = ("h().g(".repeat(3000), ")".repeat(3000));
    timed("b.kt", format!("fun f() {{ {open}1{close} }}\n"));
}

#[test]
fn test_hostile_linearization() {
    let mut chain = String::from("class C0 { def go(i: Int): Int = i }\n");
    for i in 1..20_000 {
        chain += &format!("class C{i} extends C{}\n", i - 1);
    }
    chain += "class D(c: C19999) { def run(): Int = c.go(1) }\n";
    timed("c.scala", chain);
}

#[test]
fn test_hostile_wide_bases() {
    let mut wide = list(10_000, |i| format!("interface I{i}")).join("\n");
    let bases = list(10_000, |i| format!("I{i}")).join(", ");
    let calls = "f().g()\n".repeat(10_000);
    wide += &format!(
        "\nclass A : {bases}\nclass B {{ fun f(): A = TODO()\n fun m() {{ {calls} }} }}\n"
    );
    timed("d.kt", wide);
}

/// In `new Repo { ... }`, `super` is Repo itself, not a base of it.
#[test]
fn test_scala_super_in_an_anonymous_class() {
    let src = "class Base { def save(i: Int): Int = i }
class Repo extends Base { override def save(i: Int): Int = 2 }
class D { def run() = new Repo { def go() = super.save(1) } }
class E extends Repo { def run() = super.save(1) }
";
    assert_eq!(targets("app.scala", src, "D.run()"), ["Repo.save()"]);
    assert_eq!(targets("app.scala", src, "E.run()"), ["Repo.save()"]);
}
