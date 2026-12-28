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
module A = struct let inner x = area x end
and B = struct let other = A.inner 1 end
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

#[test]
fn deep_nesting_does_not_overflow() {
    let src = format!("let x = {}f 1{}\n", "(".repeat(20_000), ")".repeat(20_000));
    let x = run(&[("deep.ml", &src)]);
    assert!(x.nodes.iter().any(|n| n.label == "x"));
}
