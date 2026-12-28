//! Upstream `test_languages.py` Elixir cases and `test_elixir_*.py`, on the whole pipeline. Not
//! ported: the two incremental-rebuild cases (`ex_refs` is part of each file's cached result).

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

/// `source relation target`; a function reads `Module.name()`.
fn edges(x: &Extraction) -> Vec<String> {
    let label = |id: &str| {
        let node = x.nodes.iter().find(|n| n.id == id);
        node.map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let name = |id: &str| {
        let owner = x
            .edges
            .iter()
            .find(|e| e.relation.as_str() == "method" && e.target == id);
        owner.map_or_else(
            || label(id),
            |e| format!("{}.{}", label(&e.source), label(id)),
        )
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let relation = e.relation.as_str();
            format!("{} {relation} {}", name(&e.source), name(&e.target))
        })
        .collect();
    out.sort();
    out
}

fn want(x: &Extraction, present: &[&str], absent: &[&str]) {
    let got = edges(x);
    for w in present {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
    for w in absent {
        assert!(!got.iter().any(|g| g == w), "`{w}` in {got:#?}");
    }
    assert!(!got.iter().any(|g| g.contains('?')), "dangling: {got:#?}");
}

const SAMPLE: &str = r#"defmodule MyApp.Accounts.User do
  alias MyApp.Repo
  alias MyApp.Schemas.{Account, Token}
  import Ecto.Query

  def create(attrs) do
    validate(attrs)
  end

  defp validate(attrs) when is_map(attrs), do: attrs

  defmacro trace(expr) do
    quote do: unquote(expr)
  end

  defguard is_even(n) when rem(n, 2) == 0
  defdelegate start(x), to: Worker, as: :halt

  def run(x), do: start(x)
end

defprotocol Sizeable do
  def size(data)
end

defimpl Sizeable, for: List do
  def size(data), do: length(data)
end
"#;

#[test]
fn modules_functions_imports_and_calls() {
    let x = run(&[("sample.ex", SAMPLE)]);
    want(
        &x,
        &[
            "sample.ex contains MyApp.Accounts.User",
            "MyApp.Accounts.User method MyApp.Accounts.User.create()",
            "MyApp.Accounts.User method MyApp.Accounts.User.trace()",
            "MyApp.Accounts.User method MyApp.Accounts.User.is_even()",
            "MyApp.Accounts.User.create() calls MyApp.Accounts.User.validate()",
            "MyApp.Accounts.User.run() calls MyApp.Accounts.User.start()",
            "sample.ex imports myapp_repo",
            "sample.ex imports myapp_schemas_account",
            "sample.ex imports myapp_schemas_token",
            "sample.ex imports ecto_query",
            "Sizeable method Sizeable.size()",
            "Sizeable (for List) implements Sizeable",
            "Sizeable (for List) method Sizeable (for List).size()",
        ],
        &[],
    );
}

#[test]
fn imports_and_calls_of_other_files() {
    let x = run(&[
        (
            "lib/accounts.ex",
            "defmodule App.Accounts do\n  def get_user(id), do: id\nend\n",
        ),
        (
            "lib/helpers.ex",
            "defmodule App.Helpers do\n  def fmt(x), do: x\n  def table(x), do: x\nend\n",
        ),
        (
            "lib/web.ex",
            "defmodule App.Web do\n  alias App.Accounts, as: Acc\n  import App.Helpers\n\n  \
             def show(id), do: Acc.get_user(id)\n  def full(id), do: App.Accounts.get_user(id)\n  \
             def go(x), do: fmt(x)\n  def own(x), do: Repo.fmt(x)\nend\n",
        ),
        (
            "lib/other.ex",
            "defmodule App.Other do\n  alias App.Helpers\n  use Ecto.Migration\n\n  \
             def change, do: table(:users)\nend\n",
        ),
    ]);
    want(
        &x,
        &[
            "web.ex imports App.Accounts",
            "web.ex imports App.Helpers",
            "other.ex imports ecto_migration",
            "App.Web.show() calls App.Accounts.get_user()",
            "App.Web.full() calls App.Accounts.get_user()",
            "App.Web.go() calls App.Helpers.fmt()",
        ],
        &[
            "App.Other.change() calls App.Helpers.table()",
            "App.Web.own() calls App.Helpers.fmt()",
        ],
    );
}

#[test]
fn a_same_file_or_ambiguous_module_stays_external() {
    let x = run(&[
        (
            "a.ex",
            "defmodule Demo.Dup do\nend\ndefmodule Demo.Inner do\nend\n\
             defmodule Demo.Outer do\n  alias Demo.Inner\n  alias Demo.Dup\nend\n",
        ),
        ("b.ex", "defmodule Demo.Dup do\nend\n"),
        (
            "c.ex",
            "defmodule C do\n  alias Demo.Dup\n  use Supervisor\nend\n",
        ),
        (
            "d.ex",
            "defmodule D do\n  defmodule Supervisor do\n  end\nend\n",
        ),
    ]);
    let real: Vec<&str> = x
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .filter(|e| {
            x.nodes
                .iter()
                .any(|n| n.id == e.target && !n.source_file.is_empty())
        })
        .map(|e| e.target.as_str())
        .collect();
    assert!(real.is_empty(), "{real:?}");
    want(&x, &["a.ex contains Demo.Inner"], &[]);
}

#[test]
fn names_that_differ_by_underscore_or_bang_stay_apart() {
    let x = run(&[(
        "foo.ex",
        "defmodule Foo do\n  def bar, do: helper()\n  def _bar, do: other()\n  \
         def get!(x), do: other()\n  def get(x), do: helper()\n  def helper, do: :ok\n  \
         def other, do: :ok\nend\n",
    )]);
    let id = |label: &str| {
        let n = x.nodes.iter().find(|n| n.label == label);
        n.map(|n| n.id.to_string()).unwrap_or_default()
    };
    assert!(id("bar()").ends_with("_foo_bar"), "{}", id("bar()"));
    assert!(id("get()").ends_with("_foo_get"), "{}", id("get()"));
    assert_ne!(id("bar()"), id("_bar()"));
    assert_ne!(id("get()"), id("get!()"));
    want(
        &x,
        &[
            "Foo.bar() calls Foo.helper()",
            "Foo._bar() calls Foo.other()",
            "Foo.get!() calls Foo.other()",
        ],
        &["Foo.bar() calls Foo.other()"],
    );
}

#[test]
fn an_import_covers_its_module_and_those_in_it() {
    let x = run(&[
        ("h.ex", "defmodule Helpers do\n  def fmt(x), do: x\nend\n"),
        (
            "pair.ex",
            "defmodule Importer do\n  import Helpers\n  def show(x), do: fmt(x)\n  \
             defmodule Nested do\n    def inner(x), do: fmt(x)\n  end\nend\n\
             defmodule Sibling do\n  def go(x), do: fmt(x)\n  def again, do: __MODULE__.go(1)\n  \
             def fmt2, do: go(2)\nend\n",
        ),
    ]);
    want(
        &x,
        &[
            "Importer.show() calls Helpers.fmt()",
            "Nested.inner() calls Helpers.fmt()",
            "Sibling.again() calls Sibling.go()",
            "Sibling.fmt2() calls Sibling.go()",
        ],
        &["Sibling.go() calls Helpers.fmt()"],
    );
}

/// `__MODULE__.{B,C}` is one name, not a list with the module `C` in it.
#[test]
fn a_braced_module_name_imports_no_member() {
    let x = run(&[
        ("a.ex", "defmodule C do\n  def cc, do: 1\nend\n"),
        (
            "b.ex",
            "defmodule T do\n  import __MODULE__.{B,C,\tD}\n  def t, do: cc()\nend\n",
        ),
    ]);
    want(&x, &["b.ex imports module_b_c_d"], &["T.t() calls C.cc()"]);
}

/// A node has the name that first takes its id, and only that one is a target of other files.
#[test]
fn modules_that_share_an_id_have_one_name() {
    let x = run(&[
        (
            "a.ex",
            "defmodule Foo.Bar do\n  def f, do: 1\nend\n\
             defmodule Foo_Bar do\n  def g, do: 1\nend\n\
             defmodule O do\n  defmodule In do\n    def f, do: 1\n  end\nend\n\
             defmodule In do\n  def g, do: 1\nend\n",
        ),
        (
            "b.ex",
            "defmodule U do\n  import In\n  def a, do: Foo.Bar.f()\n  \
             def b, do: Foo_Bar.g()\n  def c, do: In.f()\n  def d, do: g()\nend\n",
        ),
    ]);
    let calls: Vec<String> = edges(&x)
        .into_iter()
        .filter(|e| e.contains(" calls "))
        .collect();
    assert_eq!(calls, ["U.a() calls Foo.Bar.f()"]);
}

/// `A.B` and `B` in `A` are both `A.B`: the later one is meant, on every run.
#[test]
fn of_two_modules_of_one_name_the_later_is_called() {
    let src = "defmodule A.B do\n  def f, do: 1\nend\n\
               defmodule A do\n  defmodule B do\n    def g, do: 2\n    def f, do: 2\n  end\nend\n\
               defmodule C do\n  import A.B\n  def j, do: f()\n  def k, do: A.B.f()\nend\n";
    for _ in 0..8 {
        let x = run(&[("a.ex", src)]);
        want(
            &x,
            &["C.j() calls B.f()", "C.k() calls B.f()"],
            &["C.j() calls A.B.f()"],
        );
    }
}

/// D-041 gives `B.Ex` of `a.ex` another id, because the file `a_ex_b.ex` has its id.
#[test]
fn a_module_with_the_id_of_a_file_is_still_found() {
    let x = run(&[
        (
            "a.ex",
            "defmodule B.Ex do\n  alias D.E\n  def go, do: E.e()\nend\n",
        ),
        (
            "a_ex_b.ex",
            "defmodule D.E do\n  alias B.Ex\n  def e, do: Ex.go()\nend\n",
        ),
    ]);
    want(
        &x,
        &[
            "a_ex_b.ex imports B.Ex",
            "D.E.e() calls B.Ex.go()",
            "B.Ex.go() calls D.E.e()",
        ],
        &[],
    );
}

/// The facts of a file grow with its size, not with imports times calls or with the depth.
#[test]
fn facts_stay_linear() {
    let lines = |f: &dyn Fn(usize) -> String| (0..2000).map(f).collect::<String>();
    let wide = format!(
        "defmodule A do\n{}def f do\n{}end\nend\n",
        lines(&|i| format!("import Q{i}\n")),
        lines(&|i| format!("g{i}()\n")),
    );
    let deep = format!(
        "{}{}",
        lines(&|i| format!("defmodule M{i} do\nimport I{i}\ndef f, do: (g(); B.h())\n")),
        "end\n".repeat(2000),
    );
    for src in [wide, deep] {
        let r = file_from_bytes("a.ex", src.as_bytes());
        let size: usize = r.ex_refs.iter().map(String::len).sum();
        assert!(
            size > 2000 && size < 10 * src.len(),
            "{size} of {}",
            src.len()
        );
    }
}

/// The formatter breaks a long one-liner after `do:`; a remote call may break after its dot.
#[test]
fn a_line_break_after_a_keyword_or_a_dot() {
    let x = run(&[
        (
            "a.ex",
            "defmodule A do\n  alias B.C, as:\n    D\n\n  def f(x),\n    do:\n      g(x)\n\n  \
             def g(x), do:\tD.c(x)\n\n  def h(x), do: B.C.\n    c(x)\nend\n\
             defprotocol P do\nend\ndefimpl P, for:\n  List do\nend\n",
        ),
        ("b.ex", "defmodule B.C do\n  def c(x), do: x\nend\n"),
    ]);
    want(
        &x,
        &[
            "A.f() calls A.g()",
            "A.g() calls B.C.c()",
            "A.h() calls B.C.c()",
            "P (for List) implements P",
        ],
        &[],
    );
}
