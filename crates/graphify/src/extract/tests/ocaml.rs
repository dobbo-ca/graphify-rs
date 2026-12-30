//! Upstream `extractors/ocaml.py` on the whole pipeline.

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

/// `source relation target` by label (`@file` of a defined node), `?` for an INFERRED edge.
fn edges(x: &Extraction) -> Vec<String> {
    let label = |id: &str| {
        x.nodes.iter().find(|n| n.id == id).map_or_else(
            || format!("!{id}"),
            |n| {
                if n.source_file.is_empty() {
                    n.label.to_string()
                } else {
                    format!("{}@{}", n.label, n.source_file.as_str())
                }
            },
        )
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let sure = e.confidence.as_str() == "EXTRACTED";
            format!(
                "{} {} {}{}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target),
                if sure { "" } else { " ?" }
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn ml_definitions_and_calls() {
    let x = run(&[(
        "geo.ml",
        r#"open Stdlib.Printf
type shape = Circle of float | Square of float
let area s = s
let rec even n = odd n and odd n = n
let () = printf "%f" (area 1.0); let local = 1 in ignore (helper local)
module rec A : S = struct let inner x = area x end
and B : S = struct let other = A.inner 1 end
class counter init = object
  val mutable n = init
  method incr = area n
end
and other2 = object method z = 1 end
let create () = Reg_spec.create ()
let main () = Reg_spec.area ()
"#,
    )]);
    let got = edges(&x);
    for w in [
        "geo.ml@geo.ml imports_from Printf ?",
        "geo.ml@geo.ml defines shape@geo.ml",
        "shape@geo.ml contains Circle@geo.ml",
        "geo.ml@geo.ml calls area@geo.ml",
        "geo.ml@geo.ml calls helper ?",
        "even@geo.ml calls odd@geo.ml",
        "A@geo.ml contains inner@geo.ml",
        "inner@geo.ml calls area@geo.ml",
        "B@geo.ml contains other@geo.ml",
        "other@geo.ml calls inner@geo.ml",
        "counter@geo.ml contains n@geo.ml",
        "counter@geo.ml method incr@geo.ml",
        "incr@geo.ml calls area@geo.ml",
        "other2@geo.ml method z@geo.ml",
        // Another library's `create` and `area` are not the file's.
        "create@geo.ml calls Reg_spec.create ?",
        "main@geo.ml calls Reg_spec.area ?",
    ] {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
    // A local `let` is no definition.
    assert!(!x.nodes.iter().any(|n| n.label == "local"));
}

#[test]
fn mli_and_cross_file_binding() {
    let x = run(&[
        (
            "lib/geo.mli",
            "open Util\nval area : int -> int\nmodule type S = sig val run : unit -> unit end\n\
             class c : object val n : int method get : int end\n",
        ),
        (
            "lib/util.ml",
            "let twice x = x\nlet shout () = Geo.area 1\n",
        ),
        (
            "lib/use.ml",
            "open Geo\nlet go () = twice (area 1); printf \"x\"\n",
        ),
        ("lib/x.py", "def printf():\n    pass\n"),
    ]);
    let got = edges(&x);
    for w in [
        "geo.mli@lib/geo.mli imports_from Util ?",
        "S@lib/geo.mli contains run@lib/geo.mli",
        "c@lib/geo.mli method get@lib/geo.mli",
        "c@lib/geo.mli contains n@lib/geo.mli",
        "go@lib/use.ml calls twice@lib/util.ml ?",
        "go@lib/use.ml calls area@lib/geo.mli ?",
        "shout@lib/util.ml calls area@lib/geo.mli ?",
        // No binding to another language (D-1010).
        "go@lib/use.ml calls printf ?",
    ] {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
    // A name two files define stays a stub.
    let two = run(&[
        ("a.ml", "let f x = x\n"),
        ("a.mli", "val f : int -> int\n"),
        ("b.ml", "let g () = f 1\n"),
    ]);
    let got = edges(&two);
    assert!(got.iter().any(|g| g == "g@b.ml calls f ?"), "{got:#?}");
}

/// The parser gives a missing name the empty text, and `__` has no id: neither names a node.
#[test]
fn no_node_without_a_name() {
    let x = run(&[
        (
            "a.ml",
            "module = struct let x = 1 end\nlet = 3\nclass = object end\nlet y = __ 1\n",
        ),
        ("b.mli", "val : int\nval f : int\n"),
    ]);
    let got = edges(&x);
    assert!(
        x.nodes
            .iter()
            .all(|n| !n.id.is_empty() && !n.label.is_empty()),
        "{:?}",
        x.nodes
    );
    let want = ["a.ml@a.ml defines y@a.ml", "b.mli@b.mli defines f@b.mli"];
    assert_eq!(got, want);
}

/// `module _` is a node of its own, not the file's.
#[test]
fn anonymous_module_keeps_the_file_node() {
    let got = edges(&run(&[(
        "a.ml",
        "module _ = struct let v = f 1 end\nmodule type S = sig open Import type t end\n",
    )]));
    for w in [
        "a.ml@a.ml defines _@a.ml",
        "_@a.ml contains v@a.ml",
        "a.ml@a.ml defines S@a.ml",
        "S@a.ml imports_from Import ?",
    ] {
        assert!(got.iter().any(|g| g == w), "no `{w}` in {got:#?}");
    }
}

/// D-1010: no other language names an OCaml definition.
#[test]
fn other_languages_do_not_bind_to_ocaml() {
    let x = run(&[
        ("a.ml", "let shared x = x\nmodule Widget = struct end\n"),
        (
            "x.py",
            "def f(w: Widget):\n    return shared(1)\n\n\nclass K(Widget):\n    pass\n",
        ),
    ]);
    let got = edges(&x);
    assert!(
        got.iter().any(|g| g == "K@x.py inherits Widget"),
        "{got:#?}"
    );
    assert!(
        !got.iter().any(|g| g.contains("x.py") && g.contains("a.ml")),
        "{got:#?}"
    );
}

#[test]
fn deep_nesting_does_not_overflow() {
    let src = format!("let x = {}f 1{}\n", "(".repeat(20_000), ")".repeat(20_000));
    let x = run(&[("deep.ml", &src)]);
    assert!(x.nodes.iter().any(|n| n.label == "x"));
}

/// The EXTRACTED calls of `s.ml`, as ids without the file's prefix.
fn local_calls(src: &str) -> Vec<String> {
    let x = run(&[("s.ml", src)]);
    let id = |i: &str| i.trim_start_matches("s_ml_").to_string();
    let mut out: Vec<String> = x
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.confidence.as_str() == "EXTRACTED")
        .map(|e| format!("{} {}", id(&e.source), id(&e.target)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Upstream `test_same_named_members_of_sibling_modules_stay_apart` (#6317).
#[test]
fn sibling_modules_stay_apart() {
    let src = "module Circle = struct\n  type t = Unit | Sized of float\n  let create r = Sized r\n  let double r = create (r *. 2.)\nend\n\nmodule Square = struct\n  type t = Unit | Side of float\n  let create s = Side s\n  let double s = create (s *. 2.)\nend\n\nlet run () = Square.create 1.\n";
    let x = run(&[("s.ml", src)]);
    for (name, lines) in [
        ("t", ["L2", "L8"]),
        ("create", ["L3", "L9"]),
        ("double", ["L4", "L10"]),
        ("Unit", ["L2", "L8"]),
    ] {
        let found: Vec<_> = x.nodes.iter().filter(|n| n.label == name).collect();
        let mut at: Vec<&str> = found.iter().map(|n| n.source_location.as_str()).collect();
        at.sort_by_key(|l| l.len());
        assert_eq!(at, lines, "{name}");
        assert_ne!(found[0].id, found[1].id, "{name}");
    }
    let want = [
        "circle_double circle_create",
        "run square_create",
        "square_double square_create",
    ];
    assert_eq!(local_calls(src), want);
    let mli = run(&[(
        "s.mli",
        "module A : sig val f : int end\nmodule B : sig val f : int end\n",
    )]);
    assert_eq!(mli.nodes.iter().filter(|n| n.label == "f").count(), 2);
}

/// Types, values and modules are separate namespaces; a repeat of one definition is one node.
#[test]
fn names_that_normalize_alike_stay_apart() {
    let cases: &[(&str, &[&str])] = &[
        ("type t = int\nlet t = 1\n", &["t", "t"]),
        (
            "module Shape = struct end\nlet shape = 1\ntype shape = int\n",
            &["Shape", "shape", "shape"],
        ),
        (
            "module type S = sig end\nmodule S = struct end\n",
            &["S", "S"],
        ),
        (
            "let f x = x\nlet f' x = f x\nlet _f x = x\n",
            &["_f", "f", "f'"],
        ),
        (
            "class c = object val n = 1 method n = n end\n",
            &["c", "n", "n"],
        ),
        ("let x = 1\nlet x = 2\n", &["x"]),
        (
            "module M : sig val f : int end = struct let f = 1 end\n",
            &["M", "f"],
        ),
    ];
    for (src, want) in cases {
        let x = run(&[("s.ml", src)]);
        let mut got: Vec<&str> = x
            .nodes
            .iter()
            .map(|n| n.label.as_str())
            .filter(|l| *l != "s.ml")
            .collect();
        got.sort();
        assert_eq!(&got, want, "{src}");
    }
}

/// Upstream `test_calls_follow_ocaml_scoping`.
#[test]
fn calls_follow_ocaml_scoping() {
    let modules = "module A = struct let f x = x let g x = x module Deep = struct let h x = x end end\nmodule B = struct let f x = x let g x = x end\n";
    let cases: &[(&str, &[&str])] = &[
        ("let run () = A.f 1; B.f 2", &["run a_f", "run b_f"]),
        ("let run () = A.Deep.h 1", &["run a_deep_h"]),
        ("module X = B\nlet run () = X.f 1", &["run b_f"]),
        ("module X = A.Deep\nlet run () = X.h 1", &["run a_deep_h"]),
        ("module X = (B : S)\nlet run () = X.f 1", &["run b_f"]),
        (
            "module C = struct include B let z x = f x end\nlet run () = C.g 1",
            &["c_z b_f", "run b_g"],
        ),
        (
            "module Make (K : Key) = struct let mk x = x end\nmodule I = Make (Int)\nlet run () = I.mk 1",
            &["run make_mk"],
        ),
        (
            "module Make = functor (K : Key) -> struct let mk x = x end\nmodule I = Make (Int)\nlet run () = I.mk 1",
            &["run make_mk"],
        ),
        ("let run () = let module Q = B in Q.f 1", &["run b_f"]),
        ("open B\nlet run () = f 1", &["run b_f"]),
        ("open A\nopen B\nlet run () = f 1", &["run b_f"]),
        (
            "open A\nlet f x = x\nlet run () = f 1; g 1",
            &["run a_g", "run f"],
        ),
        ("let f x = x\nopen A\nlet run () = f 1", &["run a_f"]),
        ("let run () = ignore B.[f 1]; g 1", &["run b_f"]),
        (
            "let run () = let open B in f 1\nlet after () = f 1",
            &["run b_f"],
        ),
        ("let run () = B.(f 1)\nlet after () = f 1", &["run b_f"]),
        ("module C = struct open B end\nlet run () = C.f 1", &[]),
        (
            "let f x = x\nmodule C = struct let run () = f 1 end",
            &["c_run f"],
        ),
        (
            "let f x = x\nmodule C = struct let f x = x let run () = f 1 end",
            &["c_run c_f"],
        ),
        (
            "let f x = x\nmodule C = struct let f x = f x end",
            &["c_f f"],
        ),
        ("module C = struct let f x = f x end", &[]),
        ("module C = struct let rec f x = f x end", &["c_f c_f"]),
        (
            "module C = struct let rec p x = q x and q x = p x end",
            &["c_p c_q", "c_q c_p"],
        ),
        (
            "module C = struct let run () = late 1 let late x = x end",
            &[],
        ),
        (
            "module rec C : S = struct let run () = D.d 1 end and D : S = struct let d x = x end",
            &["c_run d_d"],
        ),
        (
            "let f x = x\nlet run f = f 1\nlet after () = f 1",
            &["after f"],
        ),
        ("let f x = x\nlet run () = let f = f 1 in f", &["run f"]),
        ("let f x = x\nlet run ?(f = f 1) () = f 2", &["run f"]),
        (
            "let f x = x\nlet run x = (match x with Some f -> 1 | None -> f 2)",
            &["run f"],
        ),
        (
            "let f x = x\nlet run () = (let f = 1 in f); f 2",
            &["run f"],
        ),
        ("let f x = x\nlet run { f = g } = f 1", &["run f"]),
        (
            "let f x = x\nclass c f = object method m = f 1 end\nlet after () = f 1",
            &["after f"],
        ),
        ("open A\nlet run f = f 1", &[]),
        ("let run f = A.(f 1)", &["run a_f"]),
        ("let run f = let open A in f 1", &["run a_f"]),
        ("let run f = A.f 1", &["run a_f"]),
        (
            "let run f = let module L = struct let f x = x let go () = f 1 end in 1",
            &["l_go l_f"],
        ),
        (
            "let run () = let module A = B in A.f 1\nlet after () = A.f 1",
            &["after a_f", "run b_f"],
        ),
        (
            "let run (module A : S) = A.f 1\nlet after () = A.f 1",
            &["after a_f"],
        ),
        ("let run x = let (module A) = x in A.f 1", &[]),
        ("let run () = Ext.f 1", &[]),
        ("module X = Ext\nlet run () = X.f 1", &[]),
        ("module X = Ext.Make (B)\nlet run () = X.f 1", &[]),
        ("module Make (B : S) = struct let run () = B.f 1 end", &[]),
        ("let run f = f 1", &[]),
        ("let run () = A.missing 1", &[]),
        ("type f = int\nlet run f = f 1", &[]),
        (
            "module rec C : S = D and D : S = C\nlet run () = C.f 1",
            &[],
        ),
        (
            "module rec C : S = struct include D end and D : S = struct include C end\nlet run () = C.f 1",
            &[],
        ),
    ];
    let mut wrong = Vec::new();
    for (src, want) in cases {
        let got = local_calls(&format!("{modules}{src}\n"));
        let mut want = want.to_vec();
        want.sort();
        if got != want {
            wrong.push(format!("{src:?}: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Upstream `test_calls_to_parameters_and_locals_are_not_linked`.
#[test]
fn calls_to_parameters_and_locals_are_not_linked() {
    let cases = [
        "let run f = f 1",
        "let run ~f = f 1",
        "let run ~(f : int -> int) = f 1",
        "let run ?f () = f 1",
        "let run ~g:f = f 1",
        "let run ?(f = g) () = f 1",
        "let run (a, f) = f 1",
        "let run (x as f) = f 1",
        "let run { f; _ } = f 1",
        "let run { M.f; _ } = f 1",
        "let run { g = f } = f 1",
        "let run = fun f -> ignore 1; f 1",
        "let run = function Some f when f 1 -> f 2 | _ -> 3",
        "let run x = match x with (`A f | `B f) -> ignore 1; f 1",
        "let run () = try 1 with E f -> f 1",
        "let run () = let f x = x in ignore 1; f 1",
        "let run () = let rec f x = f x in f 1",
        "let run () = let (g, f) = 1 in f 1",
        "let run () = let g = 1 and f = 2 in f 1",
        "let run () = let* f = 1 in f 1",
        "let run f = List.iter (fun x -> f x) []",
        "let run f = let module L = struct let go () = f 1 end in 1",
        "class c f = object method m = f 1 end",
        "class c = fun f -> object method m = f 1 end",
        "class c x = let f = x in object method m = f 1 end",
        "class c = object val f = 1 method m = f 1 end",
        "class c = object method m f = f 1 end",
    ];
    let mut wrong = Vec::new();
    for case in cases {
        for before in ["", "let f x = x\n"] {
            let got = edges(&run(&[("s.ml", &format!("{before}{case}\n"))]));
            if got
                .iter()
                .any(|g| g.ends_with("calls f ?") || g.ends_with("calls f@s.ml"))
            {
                wrong.push(format!("{before:?} {case}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A long alias chain does not overflow the stack.
#[test]
fn long_alias_chain_does_not_overflow() {
    let mut src = String::from("module A0 = struct let f x = x end\n");
    for i in 1..20_000 {
        src += &format!("module A{i} = A{}\n", i - 1);
    }
    src += "let run () = A19999.f 1\n";
    assert!(
        run(&[("s.ml", &src)])
            .nodes
            .iter()
            .any(|n| n.label == "run")
    );
}

/// A `val` of an inline signature is not in scope in the structure it seals or in the body of a
/// functor, and an `open` of an anonymous structure or a signature ends with it (D-1220, D-1221).
#[test]
fn signatures_and_anonymous_structs_do_not_leak() {
    let cases: &[(&str, &[&str])] = &[
        (
            "let hash x = x\nmodule Make (K : sig val hash : int -> int end) = struct let run x = hash x end",
            &["make_run hash"],
        ),
        (
            "let h x = x\nmodule M : sig val h : int -> int end = struct let go x = h x let h x = go x end",
            &["m_go h", "m_h m_go"],
        ),
        (
            "module M : sig val f : int -> int end = struct external f : int -> int = \"f\" end\nlet run () = M.f 1",
            &["run m_f"],
        ),
        (
            "let f x = x\nmodule B = struct let f x = x end\ninclude struct open B let g x = f x end\nlet run () = f 1",
            &["g b_f", "run f"],
        ),
        (
            "let f x = x\nmodule B = struct let f x = x end\nmodule M : sig open B end = struct let run () = f 1 end",
            &["m_run f"],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(local_calls(&format!("{src}\n")), *want, "{src}");
    }
}

/// D-1222: an id does not grow with the depth of the modules.
#[test]
fn deep_modules_keep_ids_bounded() {
    let src = format!(
        "{}let x = 1 {}\n",
        "module Abcdefgh=struct ".repeat(2_000),
        "end ".repeat(2_000)
    );
    let x = run(&[("s.ml", &src)]);
    assert!(x.nodes.iter().any(|n| n.label == "x"));
    assert!(x.nodes.iter().all(|n| n.id.len() <= 600));
}

/// D-1223: a call that would search too far gets no edge.
#[test]
fn hostile_scopes_stop_at_a_limit() {
    let many = format!(
        "module M = struct end\n{}let a = f 1\n",
        "open M\n".repeat(1_100)
    );
    let deep = format!(
        "let f x = x\n{}let a = f 1 {}\n",
        "module N = struct ".repeat(70),
        "end ".repeat(70)
    );
    let rebound = format!(
        "let t x = x\n{}let a = t 1\n",
        "let g t = t\n".repeat(4_100)
    );
    for src in [many, deep, rebound] {
        let x = run(&[("s.ml", &src)]);
        assert!(!x.edges.iter().any(|e| e.relation.as_str() == "calls"));
    }
}

/// #1043, D-1251: a struct that no name or `include` exports keeps its names to itself.
#[test]
fn anonymous_structs_keep_their_names() {
    let cases: &[(&str, &[&str])] = &[
        (
            "let m = (module struct let g y = y let h = g 1 end : S)\nlet run () = g 1",
            &["h g"],
        ),
        (
            "let m = (module struct include struct let g y = y end end : S)\nlet run () = g 1",
            &[],
        ),
        (
            "let m = (module struct module N = struct let g y = y end end : S)\nlet run () = N.g 1",
            &[],
        ),
        (
            "module B = struct let g y = y end\nlet m = (module struct include B end : S)\nlet run () = g 1",
            &[],
        ),
        (
            "module M = F (struct let g y = y end)\nlet run () = g 1",
            &[],
        ),
        // These export.
        (
            "include struct let g y = y end\nlet run () = g 1",
            &["run g"],
        ),
        (
            "include (struct let g y = y end : S)\nlet run () = g 1",
            &["run g"],
        ),
        (
            "include struct include struct let g y = y end end\nlet run () = g 1",
            &["run g"],
        ),
        (
            "module M = struct let g y = y end\nlet run () = M.g 1",
            &["run m_g"],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(local_calls(&format!("{src}\n")), *want, "{src}");
    }
}

/// #1051, D-1280: `open struct .. end` is walked; its names stay in what holds the `open`.
#[test]
fn open_struct_is_walked_and_not_exported() {
    let cases: &[(&str, &[&str])] = &[
        (
            "let run () = let open struct let g y = y let h = g 1 end in g 1",
            &["h g", "run g"],
        ),
        ("open struct let g y = y end\nlet run () = g 1", &["run g"]),
        (
            "open (struct let g y = y end : S)\nlet run () = g 1",
            &["run g"],
        ),
        (
            "module M = struct open struct let g y = y end let a = g 1 end\nlet run () = M.g 1",
            &["m_a m_g"],
        ),
        (
            "open struct include struct let g y = y end module N = struct let k y = y end end\nlet run () = g (N.k 1)",
            &["run g", "run n_k"],
        ),
        (
            "let run () = let open struct let g y = y end in 1\nlet other () = g 1",
            &[],
        ),
        (
            "let g y = y\nmodule M = struct open struct let g y = y end end\nlet run () = g 1",
            &["run g"],
        ),
        (
            "let side y = y\nlet run () = let open struct let () = side 1 end in 2",
            &["run side"],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(local_calls(&format!("{src}\n")), *want, "{src}");
    }
    // A private name neither takes nor spoils a call of another file.
    let x = run(&[
        ("a.ml", "open struct let g y = y let k y = y end\n"),
        ("b.ml", "let g y = y\n"),
        ("c.ml", "let run () = g (k 1)\n"),
    ]);
    let calls: Vec<String> = edges(&x)
        .into_iter()
        .filter(|e| e.starts_with("run@c.ml calls"))
        .collect();
    assert_eq!(calls, ["run@c.ml calls g@b.ml ?", "run@c.ml calls k ?"]);
    // Nor does it take a call of its own file that it does not have in scope.
    for src in [
        "module A = struct open struct let g y = y end end\nlet run () = B.g 1\n",
        "module A = struct open struct let g y = y end end\nlet run () = g 1\n",
        "module A = struct open (B : sig val g : int -> int end) end\nlet run () = g 1\n",
    ] {
        let x = run(&[("a.ml", src), ("b.ml", "let g y = y\n")]);
        let calls = edges(&x);
        assert!(
            calls.contains(&"run@a.ml calls g@b.ml ?".to_string()),
            "{src}: {calls:?}"
        );
    }
}
