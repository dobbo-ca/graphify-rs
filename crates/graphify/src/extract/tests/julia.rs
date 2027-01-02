//! graphify-go `internal/extract/julia_test.go`. There is no upstream Julia test file.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::testdata;

/// Go `File` on each file of `testdata/extract/<proj>`, then `Resolve` (GOMAXPROCS workers).
fn extract_proj(proj: &str, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let root = testdata().join("extract").join(proj);
    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

#[test]
fn test_extract_julia() {
    let ext = extract_proj("juliaproj", &["math.jl", "geometry.jl"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.jl",
        "geometry.jl",
        "MathUtils",
        "square()",
        "cube()",
        "Circle",
        "Shapes",
        "area()",
        "scale()",
        "LinearAlgebra",
        "Printf",
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };

    // Module function scoped under its module (`defines`, julia.py:351), labelled by its own name (D-186).
    assert!(
        has("Shapes", "defines", "area()"),
        "expected Shapes --defines--> area()"
    );
    // Same-file call: area -> scale.
    assert!(
        has("area()", "calls", "scale()"),
        "expected area --calls--> scale"
    );
    // Cross-file call: scale -> square (unique global square).
    assert!(
        has("scale()", "calls", "square()"),
        "expected cross-file scale --calls--> square"
    );

    // `using LinearAlgebra` records an external import.
    let has_import = |spec: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == "imports" && id2label.get(e.target.as_str()) == Some(&spec)
        })
    };
    assert!(
        has_import("LinearAlgebra"),
        "expected import of LinearAlgebra"
    );
}

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs the extractor, without `resolve`, on the `juliaproj` files. The only other Julia sources
/// in the tests are `budget.rs`'s `STALL_JULIA` inputs, which must stop over budget, so they are
/// not here.
#[test]
fn smoke_extract_julia_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("juliaproj");
    // `None` is Go's parse-budget recover.
    for f in ["math.jl", "geometry.jl"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            crate::extract::julia::extract_julia(f, &src).is_some(),
            "juliaproj/{f}: parse over budget"
        );
    }
}

/// `(source label, relation, target label)` of every edge and the node labels of one `.jl` file.
fn one(src: &str) -> (Vec<String>, Vec<String>) {
    kinds::register_kinds();
    let r = crate::extract::file_from_bytes("t.jl", src.as_bytes());
    let files = vec!["t.jl".to_string()];
    let ext = resolve(&[r], &files, 1);
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let mut edges: Vec<String> = ext
        .edges
        .iter()
        .map(|e| {
            format!(
                "{} {} {}",
                id2label.get(e.source.as_str()).unwrap_or(&""),
                e.relation.as_str(),
                id2label.get(e.target.as_str()).unwrap_or(&"")
            )
        })
        .collect();
    edges.sort();
    let mut labels: Vec<String> = ext.nodes.iter().map(|n| n.label.to_string()).collect();
    labels.sort();
    (labels, edges)
}

fn has_edge(edges: &[String], e: &str) -> bool {
    edges.iter().any(|x| x == e)
}

// D-186, upstream julia.py:448-484: an import is a node labelled by the module name, `imports`
// edge from the file, at the statement's line.
#[test]
fn test_julia_import_node_is_the_module_name() {
    let (labels, edges) = one("using LinearAlgebra\nimport Base\nusing A, B.C\n");
    for l in ["LinearAlgebra", "Base", "A", "B.C"] {
        assert!(labels.iter().any(|x| x == l), "{l}: {labels:?}");
        assert!(has_edge(&edges, &format!("t.jl imports {l}")), "{edges:?}");
    }
}

// julia.py:452-462: `Base.Threads` keeps its dots; a relative `..Sibling` is its last identifier.
#[test]
fn test_julia_scoped_and_relative_import() {
    let (labels, _) = one("using Base.Threads\nimport ..Sibling\nimport .Local\n");
    for l in ["Base.Threads", "Sibling", "Local"] {
        assert!(labels.iter().any(|x| x == l), "{l}: {labels:?}");
    }
}

// julia.py:470-484: `using A: x` is the package; `import A as B` makes no edge (quirk).
#[test]
fn test_julia_selected_import_and_alias() {
    let (labels, _) = one("using Foo.Bar: qux\nimport Foo: bar\nimport Pkg as P\n");
    assert!(labels.iter().any(|x| x == "Foo.Bar"), "{labels:?}");
    assert!(labels.iter().any(|x| x == "Foo"), "{labels:?}");
    assert!(!labels.iter().any(|x| x == "Pkg"), "{labels:?}");
}

// julia.py:277-288 + 448: an import inside a module is an edge of the module.
#[test]
fn test_julia_import_in_module_is_the_modules() {
    let (_, edges) = one("module M\nusing Printf\nend\n");
    assert!(has_edge(&edges, "M imports Printf"), "{edges:?}");
}

// julia.py:341-354 + 200-235: `Base.copy` keeps its qualifier in the label.
#[test]
fn test_julia_qualified_method_label() {
    let (labels, _) = one("function Base.copy(x)\nx\nend\nBase.length(x) = 1\nBase.:+(a, b) = a\n");
    for l in ["Base.copy()", "Base.length()", "Base.:+()"] {
        assert!(labels.iter().any(|x| x == l), "{l}: {labels:?}");
    }
}

// julia.py:277-288, 407-420: a function in a module is labelled by its own name.
#[test]
fn test_julia_module_function_unqualified() {
    let (labels, edges) = one("module Geo\nfunction area(c) 1 end\nend\n");
    assert!(labels.iter().any(|x| x == "area()"), "{labels:?}");
    assert!(has_edge(&edges, "Geo defines area()"), "{edges:?}");
}

// julia.py:175-224: a functor `(c::Circle)(x)` is `(Circle)()`.
#[test]
fn test_julia_functor_label() {
    let (labels, _) = one("(c::Circle)(x) = x\nfunction (b::Mod.Box{T})(x) where {T} x end\n");
    assert!(labels.iter().any(|x| x == "(Circle)()"), "{labels:?}");
    assert!(labels.iter().any(|x| x == "(Box)()"), "{labels:?}");
}

// julia.py:165-173: `where` and `::T` wrappers around the call head.
#[test]
fn test_julia_where_and_typed_signatures() {
    let (labels, _) = one(
        "function g(x::T) where {T<:Number} x end\nfunction h(x)::Int x end\nf(x)::Float64 = x\n",
    );
    for l in ["g()", "h()", "f()"] {
        assert!(labels.iter().any(|x| x == l), "{l}: {labels:?}");
    }
}

// julia.py:192-198: an operator is a name too.
#[test]
fn test_julia_operator_definition() {
    // Operators share one blank id (upstream's `make_id(stem, "⊕")` is the stem): one node each file.
    let (labels, _) = one("\u{2295}(a, b) = a\n");
    assert!(labels.iter().any(|x| x == "\u{2295}()"), "{labels:?}");
    let (labels, _) = one("function \u{2297}(a, b) a end\n");
    assert!(labels.iter().any(|x| x == "\u{2297}()"), "{labels:?}");
}

// julia.py:359-370: a macro is `@name` with no parentheses.
#[test]
fn test_julia_macro_label() {
    let (labels, _) = one("macro delegate(a) end\n");
    assert!(labels.iter().any(|x| x == "@delegate"), "{labels:?}");
}

// julia.py:290-339: `<:` is an inherits edge, a field type a references edge, a type parameter none.
#[test]
fn test_julia_struct_inherits_and_field_refs() {
    let (_, edges) = one(
        "abstract type Shape end\nstruct Box{T} <: Shape\n v::T\n w::Int\nend\nabstract type Sub <: Shape end\n",
    );
    assert!(has_edge(&edges, "Box inherits Shape"), "{edges:?}");
    assert!(has_edge(&edges, "Sub inherits Shape"), "{edges:?}");
    assert!(has_edge(&edges, "Box references Int"), "{edges:?}");
    assert!(!has_edge(&edges, "Box references T"), "{edges:?}");
}

// julia.py:372-430: `@enum` members are `case_of` nodes, also in block and valued forms.
#[test]
fn test_julia_enum_members() {
    let (labels, edges) = one("@enum Color red green\n@enum Big begin\n x1\n y1 = 2\nend\n");
    for m in ["red", "green"] {
        assert!(has_edge(&edges, &format!("Color case_of {m}")), "{edges:?}");
    }
    for m in ["x1", "y1"] {
        assert!(has_edge(&edges, &format!("Big case_of {m}")), "{edges:?}");
    }
    assert!(labels.iter().any(|x| x == "Big"), "{labels:?}");
}

// julia.py:238-272: calls by method name, broadcast and pipe, none from a nested function.
#[test]
fn test_julia_call_forms() {
    let (_, edges) = one(
        "sq(x) = x\ncp(x) = x\nfunction apply(xs)\n xs .|> sq\n Base.cp(xs)\nend\nfunction other(f, xs)\n f.(xs)\nend\n",
    );
    assert!(has_edge(&edges, "apply() calls sq()"), "{edges:?}");
    assert!(has_edge(&edges, "apply() calls cp()"), "{edges:?}");
}

// julia.py:448-484: a dotted relative path wraps a `scoped_identifier` upstream, which
// `_julia_mod_name` does not name: no node (D-186).
#[test]
fn test_julia_dotted_relative_import_makes_none() {
    let (labels, edges) =
        one("import ..Parent.Child\nusing .A.B\nusing ..Up.Two: x\nimport ..Sib\n");
    assert_eq!(labels, ["Sib", "t.jl"], "{labels:?}");
    assert!(has_edge(&edges, "t.jl imports Sib"), "{edges:?}");
}

// julia.py:448-484: `import Base.:+` is one `scoped_identifier`, labelled `Base.:+`.
#[test]
fn test_julia_import_quoted_operator() {
    let (labels, _) = one("import Base.:+\n");
    assert!(labels.iter().any(|x| x == "Base.:+"), "{labels:?}");
    assert!(!labels.iter().any(|x| x == "Base"), "{labels:?}");
}

// julia.py:448-484 (D-186): only the first of `Base.:+, Base.:-` is named; the second is not.
#[test]
fn test_julia_import_quoted_operator_list() {
    let (labels, _) = one("import Base.:+, Base.:-\n");
    assert_eq!(labels, ["Base.:+", "t.jl"], "{labels:?}");
    let (labels, _) = one("import Base.:+, Foo\n");
    assert_eq!(labels, ["Base.:+", "Foo", "t.jl"], "{labels:?}");
}

// julia.py:448-484 (D-186): every item of an operator import list is named, whatever the grammar
// makes of the ERROR nodes; a selection names only its module; a following line stays apart.
#[test]
fn test_julia_import_operator_lists_and_lines() {
    let (labels, _) = one("import Foo, Base.:+, Bar.:-\n");
    assert_eq!(labels, ["Bar.:-", "Base.:+", "Foo", "t.jl"], "{labels:?}");
    let (labels, _) = one("import A.:+, B.:+, C\n");
    assert_eq!(labels, ["A.:+", "B.:+", "C", "t.jl"], "{labels:?}");
    let (labels, _) = one("import Base.:(==), Foo.:(<)\n");
    assert_eq!(labels, ["Base.:(==)", "Foo.:(<)", "t.jl"], "{labels:?}");
    let (labels, _) = one("using ..Rel.:+, Foo\n");
    assert_eq!(labels, ["Foo", "t.jl"], "{labels:?}");
    let (labels, _) = one("import Base.:+, ..Rel\n");
    assert_eq!(labels, ["Base.:+", "Rel", "t.jl"], "{labels:?}");
    let (labels, _) = one("using ..Rel.:+: x\n");
    assert_eq!(labels, ["t.jl"], "{labels:?}");
    let (labels, _) = one("import Base.:+\nexport area, scale\n");
    assert!(labels.contains(&"Base.:+".to_string()), "{labels:?}");
}

// julia.py:448-484 (D-186): `import Base.:(==)` is labelled `Base.:(==)`.
#[test]
fn test_julia_import_parenthesised_operator() {
    let (labels, _) = one("import Base.:(==)\n");
    assert_eq!(labels, ["Base.:(==)", "t.jl"], "{labels:?}");
}

// julia.py:448-484 (D-186): a relative path takes no operator: no node.
#[test]
fn test_julia_relative_operator_import_makes_none() {
    let (labels, _) = one("using ..Rel.:+\n");
    assert_eq!(labels, ["t.jl"], "{labels:?}");
}

// julia.py:238-272: receiver, broadcast and pipe calls target `make_id(stem, name)`: the same
// file only, never another file's function of that name.
#[test]
fn test_julia_receiver_calls_bind_in_file_only() {
    kinds::register_kinds();
    let src = |s: &str| s.as_bytes().to_vec();
    let a = crate::extract::file_from_bytes(
        "a.jl",
        &src("g(x) = 1\nloc(x) = 1\nf(o, xs) = (o.g(); g.(xs); xs |> g; o.loc())\n"),
    );
    let b = crate::extract::file_from_bytes(
        "b.jl",
        &src("other(o, xs) = (o.loc(); loc.(xs); xs |> loc)\n"),
    );
    let files = vec!["a.jl".to_string(), "b.jl".to_string()];
    let ext = resolve(&[a, b], &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or("", |n| n.label.as_str())
    };
    let calls: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| format!("{} {}", label(&e.source), label(&e.target)))
        .collect();
    assert!(calls.contains(&"f() g()".to_string()), "{calls:?}");
    assert!(calls.contains(&"f() loc()".to_string()), "{calls:?}");
    assert!(!calls.iter().any(|c| c.starts_with("other()")), "{calls:?}");
}

// D-402 (#466): a bare call crosses files to a plain function, never to a method that extends
// `Base`.
#[test]
fn test_julia_bare_call_does_not_bind_a_base_method_d402() {
    let edges = crate::extract::tests::util::resolve_src(&[
        (
            "a.jl",
            "struct Acc end\nBase.length(a::Acc) = length(a.map)\nhelper(x) = x\n",
        ),
        (
            "b.jl",
            "include(\"a.jl\")\nf(xs) = length(xs) + helper(xs)\n",
        ),
    ])
    .1;
    let calls: Vec<_> = edges
        .iter()
        .filter(|[_, r, _]| r == "calls")
        .map(|[s, _, t]| format!("{s} {t}"))
        .collect();
    assert_eq!(calls, ["b.jl:f() a.jl:helper()"], "{edges:?}");
}

// D-402 (#466): `import Base: length` makes a later `length(..)` method extend `Base` too.
#[test]
fn test_julia_method_of_an_imported_base_name_d402() {
    for import in ["import Base: length", "import Base.length"] {
        let a = format!("{import}\nstruct Acc end\nlength(a::Acc) = length(a.map)\n");
        let edges = crate::extract::tests::util::resolve_src(&[
            ("a.jl", a.as_str()),
            ("b.jl", "include(\"a.jl\")\nf(xs) = length(xs)\n"),
        ])
        .1;
        let calls: Vec<_> = edges.iter().filter(|[_, r, _]| r == "calls").collect();
        assert!(calls.is_empty(), "{import}: {calls:?}");
    }
}

/// Each statement read the rest of its line when that held a `.:`.
#[test]
fn test_julia_import_operator_ends_at_the_statement() {
    let (labels, _) = one("using A, B; using C; import Base.:+; x = 1\n");
    assert_eq!(labels, ["A", "B", "Base.:+", "C", "t.jl"], "{labels:?}");
    let src = format!("{} .:\n", "using a,b;".repeat(300));
    let r = crate::extract::file_from_bytes("t.jl", src.as_bytes());
    assert_eq!(r.edges.len(), 600);
}

/// The ERROR of an operator takes the word of the next statement, whose names were lost.
#[test]
fn test_julia_import_after_an_operator_import() {
    for (src, want) in [
        ("import Base.:+; using D1, D2\n", "Base.:+ D1 D2 t.jl"),
        // `Base.:+` and `Base.:-` share an id.
        (
            "import Base.:+; import Base.:-; using D1: x\n",
            "Base.:+ D1 t.jl",
        ),
        (
            "import Base.:+; import D1 as D; import Base.f\n",
            "Base.:+ Base.f t.jl",
        ),
        ("import Base.:+; # using Q\nusing D1\n", "Base.:+ D1 t.jl"),
        ("import Base.:+; f(x) = 1; using D1\n", "Base.:+ D1 t.jl"),
        (
            "if true import Base.:/ else using H2 end\n",
            "Base.:/ H2 t.jl",
        ),
    ] {
        assert_eq!(one(src).0.join(" "), want, "{src}");
    }
    let r = crate::extract::file_from_bytes("t.jl", b"import Base.:+;\nusing D1\n");
    assert_eq!(r.edges[1].source_location.to_string(), "L2");
}
