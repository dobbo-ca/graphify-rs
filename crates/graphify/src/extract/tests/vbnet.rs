//! Upstream `tests/test_vbnet_extractor.py` (0.9.133), on the whole pipeline and the built graph.
//! Not ported: the cache-schema and missing-parser cases, and the incremental rebuild
//! (`vb_refs` is part of each file's cached result).

use crate::extract::{file_from_bytes, resolve};
use crate::graph;
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

fn label(x: &Extraction, id: &str) -> String {
    let node = x.nodes.iter().find(|n| n.id == id);
    node.map_or_else(|| format!("?{id}"), |n| n.label.to_string())
}

/// `source relation target`, by label.
fn edges(x: &Extraction) -> Vec<String> {
    (x.edges.iter())
        .map(|e| {
            let (s, t) = (label(x, &e.source), label(x, &e.target));
            format!("{s} {} {t}", e.relation.as_str())
        })
        .collect()
}

/// `label file confidence context` of each call of the functions of `file` labelled `Run()`.
fn calls_of(x: &Extraction, caller: &str, file: &str) -> Vec<String> {
    let node = |id: &str| x.nodes.iter().find(|n| n.id == id).unwrap();
    let mut out: Vec<String> = (x.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .filter(|e| {
            let s = node(&e.source);
            s.label.ends_with(caller) && s.source_file == file
        })
        .map(|e| {
            let t = node(&e.target);
            let target = t.label.trim_start_matches('.');
            let confidence = e.confidence.as_str();
            format!("{target} {} {confidence} {}", t.source_file, e.context)
        })
        .collect();
    out.sort();
    out
}

fn has_call(x: &Extraction, file: &str, target: &str, to: &str) -> bool {
    let want = format!("{target} {to} ");
    calls_of(x, "Run()", file)
        .iter()
        .any(|c| c.starts_with(&want))
}

const MODULE: &str =
    "Public Module Helpers\n Public Sub LogIt(msg As String)\n End Sub\nEnd Module\n";
const WORKER: &str = "Public Class Worker\n Public Sub Save()\n End Sub\nEnd Class\n";

fn caller(body: &str, members: &str, inherits: &str) -> String {
    format!(
        "Public Class Caller\n{inherits}{members} Public Sub Run()\n  {body}\n End Sub\nEnd Class\n"
    )
}

/// The calls of `Caller.vb`'s `Run()` beside the other files.
fn from_caller(others: &[(&str, &str)], source: &str) -> Vec<String> {
    let mut files = others.to_vec();
    files.push(("Caller.vb", source));
    calls_of(&run(&files), "Run()", "Caller.vb")
}

#[test]
fn types_members_relationships_and_partial_calls() {
    let x = run(&[
        (
            "Counter.vb",
            "Imports System.Text\nNamespace Demo\n Public Interface IWorker\n  Sub Run()\n End Interface\n \
             Public Class BaseCounter\n End Class\n Public Partial Class Counter\n  \
             Inherits BaseCounter\n  Implements IWorker\n  Private count As Integer\n  \
             Public Event Changed As EventHandler\n  Public Property Value As Integer\n  \
             Public Sub New()\n  End Sub\n  \
             Public Sub Run() Implements IWorker.Run Handles Me.Changed\n   hElPeR()\n  End Sub\n \
             End Class\n Public Structure Pair\n End Structure\n Public Enum State\n  OnValue\n  \
             OffValue\n End Enum\nEnd Namespace\n",
        ),
        (
            "Counter.Designer.vb",
            "Namespace Demo\n Partial Public Class Counter\n  Private Sub Helper(Of T)(\n      \
             Optional value As T = Nothing)\n  End Sub\n End Class\nEnd Namespace\n",
        ),
    ]);
    let labels: Vec<&str> = x.nodes.iter().map(|n| n.label.as_str()).collect();
    for l in [
        "Demo",
        "IWorker",
        "BaseCounter",
        "Counter",
        "Pair",
        "State",
        "OnValue",
        "OffValue",
        "count",
        "Changed",
        "Value",
        "New()",
        "Run()",
        "Helper()",
        "System.Text",
    ] {
        assert!(labels.contains(&l), "{l}: {labels:?}");
    }
    let got = edges(&x);
    for w in [
        "Counter inherits BaseCounter",
        "Counter implements IWorker",
        "Run() calls Helper()",
        "Run() handles Changed",
        "State case_of OnValue",
        "Counter contains count",
    ] {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
    assert!(!got.iter().any(|g| g == "State contains OnValue"));
    assert!(!got.iter().any(|g| g.contains('?')), "{got:#?}");
}

#[test]
fn imported_namespaces_and_external_bases_are_shared_stubs() {
    let x = run(&[
        (
            "Caller.vb",
            "Imports System.Collections.Generic\nPublic Class Caller\n Inherits ExternalBase\nEnd Class\n",
        ),
        (
            "Other.vb",
            "Imports System.Collections.Generic\nPublic Class Other\n Inherits ExternalBase\nEnd Class\n",
        ),
    ]);
    for (label, relation) in [
        ("System.Collections.Generic", "imports"),
        ("ExternalBase", "inherits"),
    ] {
        let ids: Vec<_> = (x.nodes.iter())
            .filter(|n| n.label == label)
            .map(|n| (n.id, n.source_file.as_str()))
            .collect();
        assert!(
            !ids.is_empty() && ids.iter().all(|i| i == &(ids[0].0, "")),
            "{ids:?}"
        );
        let targets = x.edges.iter().filter(|e| e.relation.as_str() == relation);
        assert_eq!(targets.filter(|e| e.target == ids[0].0).count(), 2);
    }
}

#[test]
fn same_file_calls_and_value_receivers() {
    let x = run(&[(
        "App.vb",
        "Namespace Demo\n Public Module Helpers\n  Public Sub Log()\n  End Sub\n End Module\n \
         Public Class Service\n  Public Sub Run()\n   Helpers.Log()\n   obj.Save()\n  End Sub\n  \
         Public Sub Save()\n  End Sub\n End Class\nEnd Namespace\n",
    )]);
    assert_eq!(calls_of(&x, "Run()", "App.vb"), ["Log() App.vb EXTRACTED "]);
}

#[test]
fn cross_file_module_and_typed_local_calls() {
    let logit = ["LogIt() Helpers.vb EXTRACTED call"];
    let helpers = [("Helpers.vb", MODULE)];
    for body in [
        "LogIt(\"x\")",
        "logit(\"x\")",
        "LOGIT(\"x\")",
        "Helpers.LogIt(\"x\")",
    ] {
        assert_eq!(
            from_caller(&helpers, &caller(body, "", "")),
            logit,
            "{body}"
        );
    }
    let worker = [("Worker.vb", WORKER)];
    for decl in [
        "Dim w As New Worker()",
        "Dim w As Worker = New Worker()",
        "Dim w = New Worker()",
    ] {
        let source = caller(&format!("{decl}\n  w.Save()"), "", "");
        assert_eq!(
            from_caller(&worker, &source),
            ["Save() Worker.vb INFERRED call"],
            "{decl}"
        );
    }
    // An operator's body is a caller too.
    let operator = "Public Class Caller\n Shared Operator +(a As Caller, b As Caller) As Caller\n  \
                    LogIt(\"x\")\n End Operator\nEnd Class\n";
    let x = run(&[("Helpers.vb", MODULE), ("Caller.vb", operator)]);
    assert!(edges(&x).iter().any(|e| e.ends_with("() calls LogIt()")));
    let parameter =
        "Public Class Caller\n Public Sub Run(x As Worker)\n  x.Save()\n End Sub\nEnd Class\n";
    assert_eq!(from_caller(&worker, parameter).len(), 1);
}

#[test]
fn what_hides_a_module_member_gives_no_edge() {
    let helpers = [("Helpers.vb", MODULE)];
    for members in [
        " Public Property LogIt As String\n",
        " Private LogIt As Action(Of String)\n",
    ] {
        let source = caller("LogIt(\"x\")", members, "");
        assert!(from_caller(&helpers, &source).is_empty(), "{members}");
    }
    let field = caller("Helpers.LogIt(\"x\")", " Private Helpers As Integer\n", "");
    assert!(from_caller(&helpers, &field).is_empty());
    let nested =
        " Public Class Helpers\n  Public Shared Sub LogIt(msg As String)\n  End Sub\n End Class\n";
    let got = from_caller(&helpers, &caller("Helpers.LogIt(\"x\")", nested, ""));
    assert!(!got.iter().any(|c| c.contains("Helpers.vb")), "{got:?}");
    // The caller's own method, at any arity.
    let own = " Public Sub LogIt(msg As String, n As Integer)\n End Sub\n";
    assert!(from_caller(&helpers, &caller("LogIt(\"x\")", own, "")).is_empty());
    // Two Modules with the name.
    let second = "Public Module Helpers2\n Public Sub LogIt(msg As String)\n End Sub\nEnd Module\n";
    let two = [("Helpers.vb", MODULE), ("Helpers2.vb", second)];
    assert!(from_caller(&two, &caller("LogIt(\"x\")", "", "")).is_empty());
    // An Object receiver, a With block, a local delegate.
    let worker = [("Worker.vb", WORKER)];
    let object = caller("Dim o As Object = New Worker()\n  o.Save()", "", "");
    assert!(from_caller(&worker, &object).is_empty());
    let save = " Public Sub Save()\n End Sub\n";
    let with = caller(
        "Dim w As New Worker()\n  With w\n   .Save()\n  End With",
        save,
        "",
    );
    assert!(from_caller(&worker, &with).is_empty());
    let handler = caller(
        "Dim handler As Action(Of Integer) = Nothing\n  handler(1)",
        " Public Sub handler(x As Integer)\n End Sub\n",
        "",
    );
    assert!(from_caller(&[], &handler).is_empty());
    assert!(from_caller(&worker, &caller("Save()", "", "")).is_empty());
}

#[test]
fn namespaces_scope_modules() {
    let acme = format!("Namespace Acme\n{MODULE}End Namespace\n");
    let helpers = [("Helpers.vb", acme.as_str())];
    let plain = caller("LogIt(\"x\")", "", "");
    assert!(from_caller(&helpers, &plain).is_empty());
    let imported = format!("Imports Acme\n{plain}");
    assert_eq!(from_caller(&helpers, &imported).len(), 1);
    let enclosing = format!("Namespace Acme.Sub1\n{plain}End Namespace\n");
    assert_eq!(from_caller(&helpers, &enclosing).len(), 1);
}

#[test]
fn inherited_partial_and_external_bases() {
    let base = "Public Class BaseC\n Public Sub LogIt(msg As String)\n End Sub\nEnd Class\n";
    let files = [("Helpers.vb", MODULE), ("BaseC.vb", base)];
    for call in ["LogIt(\"x\")", "MyBase.LogIt(\"x\")"] {
        assert_eq!(
            from_caller(&files, &caller(call, "", " Inherits BaseC\n")),
            ["LogIt() BaseC.vb EXTRACTED call"],
            "{call}"
        );
    }
    let form = caller("LogIt(\"x\")", "", " Inherits System.Windows.Forms.Form\n");
    assert_eq!(
        from_caller(&[("Helpers.vb", MODULE)], &form),
        ["LogIt() Helpers.vb INFERRED external_base_may_hide"]
    );
    let x = run(&[
        (
            "Counter.vb",
            "Public Partial Class Counter\n Public Sub Run()\n  Helper()\n End Sub\nEnd Class\n",
        ),
        (
            "Counter.Designer.vb",
            "Partial Public Class Counter\n Private Sub Helper()\n End Sub\nEnd Class\n",
        ),
    ]);
    assert_eq!(
        calls_of(&x, "Run()", "Counter.vb"),
        ["Helper() Counter.Designer.vb EXTRACTED partial_type_call"]
    );
}

/// The calls that are left in the built graph, where the cross-language filter runs.
fn built_calls(x: Extraction) -> Vec<(String, String)> {
    let g = graph::build(x);
    let label = |id: &str| g.node(id).map_or(String::new(), |n| n.label.to_string());
    g.edges()
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect()
}

#[test]
fn csharp_targets_and_callers() {
    let rules = "namespace Acme.Rules {\n    public static class NsRules { public static bool Check(int x) { return x > 0; } }\n    public class Inst { public void Go() { } }\n}\n";
    for (body, inherits, callee) in [
        ("Acme.Rules.NsRules.Check(1)", "", "Check"),
        ("acme.rules.nsrules.check(1)", "", "Check"),
        (
            "Acme.Rules.NsRules.Check(1)",
            " Inherits System.Windows.Forms.Form\n",
            "Check",
        ),
        ("Dim r As New Acme.Rules.Inst()\n  r.Go()", "", "Go"),
    ] {
        let source = caller(body, "", inherits);
        let x = run(&[("NsRules.cs", rules), ("Caller.vb", &source)]);
        let got = built_calls(x);
        assert!(got.iter().any(|c| c.1.contains(callee)), "{body}: {got:?}");
    }
    let cs = "public class CsCaller {\n    public void Run() { Helpers.LogIt(\"x\"); }\n}\n";
    let x = run(&[("Helpers.vb", MODULE), ("CsCaller.cs", cs)]);
    assert!(
        has_call(&x, "CsCaller.cs", "LogIt()", "Helpers.vb"),
        "{:?}",
        edges(&x)
    );
    assert_eq!(built_calls(x).len(), 1);
    let bare = "public class CsCaller {\n    public void Run() { LogIt(\"x\"); }\n}\n";
    let x = run(&[("Helpers.vb", MODULE), ("CsCaller.cs", bare)]);
    assert!(built_calls(x).is_empty());
    // Arity picks the overload, and a parameter of the type is a receiver too.
    let two = "Public Module Helpers\n Public Sub LogIt(a As String)\n End Sub\n \
               Public Sub LogIt(a As String, n As Integer)\n End Sub\nEnd Module\n";
    let x = run(&[("Helpers.vb", two), ("CsCaller.cs", cs)]);
    let call = x
        .edges
        .iter()
        .find(|e| e.relation.as_str() == "calls")
        .unwrap();
    let target = x.nodes.iter().find(|n| n.id == call.target).unwrap();
    assert_eq!(target.source_location.as_str(), "L2");
    // A Python function of the name is no target.
    let py = [("helpers.py", "def LogIt(msg):\n    pass\n")];
    assert!(from_caller(&py, &caller("LogIt(\"x\")", "", "")).is_empty());
}

#[test]
fn multiline_strings_keep_the_methods_and_the_line_numbers() {
    let source = "Class C\n Sub A()\n  Dim s = \"one\n it's ( \"\"two\"\"\n three\" : B()\n  Dim t = $\"x {1}\n ' y\"\n ' a \" comment\n End Sub\n Sub B()\n End Sub\nEnd Class\n";
    let x = run(&[("C.vb", source)]);
    let b = x.nodes.iter().find(|n| n.label == "B()").expect("B()");
    assert_eq!(b.source_location.as_str(), "L10");
    assert!(
        edges(&x).iter().any(|e| e == "A() calls B()"),
        "{:?}",
        edges(&x)
    );
}

#[test]
fn optional_parameters_operators_and_broken_tails() {
    let x = run(&[(
        "A.vb",
        "Class A\n Sub Run()\n  F()\n End Sub\n Sub F(ByVal Optional x As Integer = 0)\n End Sub\n \
         Public Shared Operator +(a As A, b As A) As A\n  G()\n End Operator\n \
         Shared Sub G()\n End Sub\nEnd Class\n???\n' Sub Ghost()\n",
    )]);
    let got = edges(&x);
    assert!(got.iter().any(|e| e == "Run() calls F()"), "{got:?}");
    assert!(got.iter().any(|e| e.ends_with("() calls G()")), "{got:?}");
    assert!(!x.nodes.iter().any(|n| n.label == "Ghost()"));
}

/// A file whose id is a type's id (D-041) takes it: the facts follow the salted id.
#[test]
fn salted_type_ids_keep_their_calls() {
    let source = "Public Class C\n Public Sub Run()\n  LogIt(\"x\")\n End Sub\nEnd Class\n";
    let x = run(&[
        ("Helpers.vb", MODULE),
        ("a_vb/type.c", ""),
        ("a.vb", source),
    ]);
    assert!(
        has_call(&x, "a.vb", "LogIt()", "Helpers.vb"),
        "{:?}",
        edges(&x)
    );
}

/// Names are compared as Python `casefold` does, and a stub of a name with no ASCII letter
/// (upstream's key of it is empty) follows to nothing.
#[test]
fn non_ascii_names() {
    let module = "Module Straße\n Sub Go()\n End Sub\nEnd Module\n";
    let got = from_caller(&[("S.vb", module)], &caller("STRASSE.Go()", "", ""));
    assert_eq!(got, ["Go() S.vb EXTRACTED call"]);
    let x = run(&[
        ("A.vb", "Class A\n Inherits 甲\nEnd Class\n"),
        ("B.vb", "Class 乙\nEnd Class\n"),
    ]);
    assert!(edges(&x).iter().any(|e| e == "A inherits 甲"));
}

/// A base or type of a C# file is the one VB type spelled so, unless a C# type has the name.
#[test]
fn csharp_references_to_vb_types() {
    let vb = "Public Class Base\n Public Label As String\nEnd Class\nPublic Enum Color\n Red\nEnd Enum\n\
              Public Class Both\nEnd Class\nPublic Interface ISave\nEnd Interface\n";
    let cs = "public class D : Base, ISave {\n  Color c; Label l; Both b; base x;\n}\n";
    let x = run(&[
        ("T.vb", vb),
        ("D.cs", cs),
        ("Both.cs", "public class Both { }\n"),
    ]);
    let file_of = |relation: &str, name: &str| {
        let node = |id: &str| x.nodes.iter().find(|n| n.id == id).unwrap();
        let hit = (x.edges.iter()).find(|e| {
            e.source_file.as_str() == "D.cs"
                && e.relation.as_str() == relation
                && node(&e.target).label == name
        });
        hit.map(|e| node(&e.target).source_file.to_string())
    };
    assert_eq!(file_of("inherits", "Base").as_deref(), Some("T.vb"));
    assert_eq!(file_of("references", "Color").as_deref(), Some("T.vb"));
    assert_eq!(file_of("references", "Label").as_deref(), Some(""));
    assert_eq!(file_of("references", "Both").as_deref(), Some("Both.cs"));
    let interface = file_of("implements", "ISave").or_else(|| file_of("inherits", "ISave"));
    assert_eq!(interface.as_deref(), Some("T.vb"));
    // The stubs these edges left are gone.
    let stubs: Vec<_> = (x.nodes.iter())
        .filter(|n| n.source_file.is_empty())
        .map(|n| n.label.as_str())
        .collect();
    assert_eq!(stubs, ["Label"]);
}

/// `this` and `base` reach a VB base, in the exact case; a property typed as a VB type is a
/// receiver; the only method of a name is meant at any number of arguments (`ParamArray`).
#[test]
fn csharp_calls_through_vb_bases() {
    let vb = "Public Class Base\n Public Sub Save()\n End Sub\n \
              Public Sub Log(ParamArray a() As Object)\n End Sub\nEnd Class\n";
    let calls = |body: &str| {
        let cs = format!(
            "public class Mid : Base {{ }}\npublic class D : Mid {{\n  Base Store {{ get; }}\n  void Run() {{ {body} }}\n}}\n"
        );
        calls_of(&run(&[("Base.vb", vb), ("D.cs", &cs)]), "Run()", "D.cs")
    };
    for body in ["this.Save();", "base.Save();", "Store.Save();"] {
        assert_eq!(calls(body), ["Save() Base.vb EXTRACTED call"], "{body}");
    }
    assert_eq!(
        calls("this.Log(1, 2, 3);"),
        ["Log() Base.vb EXTRACTED call"]
    );
    assert!(calls("this.save();").is_empty());
}

/// A nested C# type is a base of a VB type as a top-level one is.
#[test]
fn nested_csharp_base() {
    let cs = "public class Outer {\n  public class Inner {\n    public void Go() { }\n  }\n}\n";
    let got = from_caller(
        &[("Outer.cs", cs)],
        &caller("Go()", "", " Inherits Inner\n"),
    );
    assert_eq!(got, ["Inner.Go() Outer.cs EXTRACTED call"]);
}

/// Of two types with one id the first says what it is.
#[test]
fn first_of_two_types_with_one_id_wins() {
    let two = "Module M\n Sub Go()\n End Sub\nEnd Module\nClass M\nEnd Class\n";
    let got = from_caller(&[("M.vb", two)], &caller("Go()", "", ""));
    assert_eq!(got, ["Go() M.vb EXTRACTED call"]);
}

/// A type is found through the enclosing namespaces and the imports, whichever list is shorter.
#[test]
fn types_and_modules_through_many_imports() {
    let t = "Namespace A.B\n Public Class T\n  Public Shared Sub Go()\n  End Sub\n End Class\n \
             Public Module M\n  Public Sub Log()\n  End Sub\n End Module\nEnd Namespace\n";
    for many in [0, 9] {
        let more: String = (0..many).map(|i| format!("Imports X{i}\n")).collect();
        for (import, body, want) in [
            ("Imports A.B\n", "T.Go()", 1),
            ("Imports a\n", "B.T.Go()", 1),
            ("", "Global.A.B.T.Go()", 1),
            ("", "A.B.T.Go()", 1),
            ("Imports A\n", "T.Go()", 0),
            ("Imports A.B\n", "Global.T.Go()", 0),
            ("Imports A.B\n", "Log()", 1),
            ("Imports A\n", "Log()", 0),
        ] {
            let source = format!("{more}{import}{}", caller(body, "", ""));
            let got = from_caller(&[("T.vb", t)], &source);
            assert_eq!(got.len(), want, "{many} {import}{body}: {got:?}");
        }
    }
}

/// The caps that keep the time linear: a long call chain is read at its ends, and a chain of more
/// than 256 bases gives no edge.
#[test]
fn long_chains() {
    let chain = format!("x{}.Helpers.LogIt(\"x\")", ".b()".repeat(1000));
    let source = format!("{MODULE}{}", caller(&chain, "", ""));
    let got = calls_of(&run(&[("A.vb", &source)]), "Run()", "A.vb");
    assert_eq!(got, ["LogIt() A.vb EXTRACTED "]);
    for (depth, want) in [(200, 1), (300, 0)] {
        let mut bases: String = (0..depth)
            .map(|i| format!("Class A{i}\n Inherits A{}\nEnd Class\n", i + 1))
            .collect();
        bases += &format!("Class A{depth}\n Sub Go()\n End Sub\nEnd Class\n");
        let got = from_caller(&[("A.vb", &bases)], &caller("Go()", "", " Inherits A0\n"));
        assert_eq!(got.len(), want, "{depth}: {got:?}");
    }
}

/// D-1051: an event of no file is no function of the same label, a stub keeps the spelling of the
/// first file, and `.VB` files are resolved.
#[test]
fn stubs_and_upper_case_extension() {
    let x = run(&[
        (
            "A.VB",
            "Imports Acme.Ui\nClass A\n Sub Bar_Moved() Handles Bar.Moved\n End Sub\n Sub BarMoved()\n End Sub\n Sub Run()\n  LogIt(1)\n End Sub\nEnd Class\n",
        ),
        (
            "B.VB",
            "Imports ACME.UI\nModule B\n Sub LogIt(a)\n End Sub\nEnd Module\n",
        ),
    ]);
    let got = edges(&x);
    for want in [
        "Bar_Moved() handles Bar.Moved",
        "A.VB imports Acme.Ui",
        "B.VB imports Acme.Ui",
        "Run() calls LogIt()",
    ] {
        assert!(got.iter().any(|e| e == want), "{want}: {got:?}");
    }
}
