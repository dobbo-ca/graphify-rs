//! #338 (D-248): a Python def that only mentions a from-imported class or constant `uses` it.

use std::collections::BTreeSet;

use crate::extract::tests::util::resolve_src;
use crate::extract::{file_from_bytes, resolve};
use crate::query::{AffectedOptions, affected_seeds, load};
use crate::testutil::TempDir;

/// The `uses` edges as "source target".
fn uses(srcs: &[(&str, &str)]) -> BTreeSet<String> {
    resolve_src(srcs)
        .1
        .into_iter()
        .filter(|e| e[1] == "uses")
        .map(|e| format!("{} {}", e[0], e[2]))
        .collect()
}

fn set(want: &[&str]) -> BTreeSet<String> {
    want.iter().map(|s| (*s).to_string()).collect()
}

const MODELS: &str = concat!(
    "class ApiError(Exception):\n",
    "    pass\n",
    "\n",
    "class Response:\n",
    "    code = 1\n",
    "\n",
    "class _Private:\n",
    "    pass\n",
);

// D-248: a specific relation on the pair wins over `uses`.
#[test]
fn a_called_name_has_no_uses_edge() {
    let got = uses(&[
        ("models.py", MODELS),
        (
            "auth.py",
            concat!(
                "from models import ApiError, Response\n",
                "def check(r):\n",
                "    Response()\n",
                "    return isinstance(r, (Response, ApiError))\n",
            ),
        ),
    ]);
    assert_eq!(got, set(&["auth.py:check() models.py:ApiError"]));
}

// Upstream tests/test_extract.py `test_inferred_uses_edge_*`: a class and its method mention.
#[test]
fn class_and_function_uses() {
    let got = uses(&[
        ("models.py", MODELS),
        (
            "auth.py",
            concat!(
                "from models import Response\n",
                "class DigestAuth:\n",
                "    def check(self, r):\n",
                "        return isinstance(r, Response)\n",
                "\n",
                "def check(r):\n",
                "    return isinstance(r, Response)\n",
            ),
        ),
    ]);
    assert_eq!(
        got,
        set(&[
            "auth.py:DigestAuth models.py:Response",
            "auth.py:check() models.py:Response",
        ])
    );
}

#[test]
fn every_mention_form_and_no_false_ones() {
    let srcs = [
        ("models.py", MODELS),
        (
            "app.py",
            concat!(
                "from models import ApiError, Response, _Private\n",
                "from models import Response as R\n",
                "X = Response\n",
                "def catches():\n",
                "    try:\n",
                "        pass\n",
                "    except ApiError as e:\n",
                "        pass\n",
                "def is_it(x):\n",
                "    return isinstance(x, Response)\n",
                "def attr():\n",
                "    return Response.code\n",
                "def listed():\n",
                "    return [ApiError, Response]\n",
                "def aliased():\n",
                "    return R.code\n",
                "def stores():\n",
                "    Response.code = 2\n",
                "def annotated(x: Response):\n",
                "    return isinstance(x, Response)\n",
                "def called():\n",
                "    return Response()\n",
                "def keyword():\n",
                "    return dict(Response=1)\n",
                "def member(o):\n",
                "    return o.Response\n",
                "def shadowed(Response):\n",
                "    return Response\n",
                "def rebound():\n",
                "    Response = 1\n",
                "    return Response\n",
                "def private():\n",
                "    return _Private.x\n",
            ),
        ),
        (
            "local.py",
            concat!(
                "def local_import():\n",
                "    from models import ApiError\n",
                "    return ApiError.code\n",
            ),
        ),
    ];
    assert_eq!(
        uses(&srcs),
        set(&[
            "app.py:catches() models.py:ApiError",
            "app.py:is_it() models.py:Response",
            "app.py:attr() models.py:Response",
            "app.py:listed() models.py:ApiError",
            "app.py:listed() models.py:Response",
            "app.py:aliased() models.py:Response",
            "app.py:stores() models.py:Response",
            "local.py:local_import() models.py:ApiError",
        ])
    );
    // A specific relation on the pair wins.
    let edges = resolve_src(&srcs).1;
    for (from, rel) in [("annotated()", "references"), ("called()", "calls")] {
        let e = [
            format!("app.py:{from}"),
            rel.to_string(),
            "models.py:Response".to_string(),
        ];
        assert!(edges.contains(&e), "{edges:?}");
    }
}

// Upstream tests/test_python_import_never_resolves_to_itself.py
// `test_uses_of_the_alias_do_not_point_at_the_local_class`.
#[test]
fn alias_uses_do_not_point_at_the_local_class() {
    let got = uses(&[
        ("base.py", "class Config:\n    pass\n"),
        (
            "app.py",
            concat!(
                "from base import Config as BaseConfig\n",
                "class Config:\n",
                "    parent = BaseConfig\n",
            ),
        ),
    ]);
    assert_eq!(got, set(&["app.py:Config base.py:Config"]));
}

#[test]
fn affected_reaches_an_except_clause() {
    crate::extract::kinds::register_kinds();
    let srcs = [
        ("models.py", MODELS),
        (
            "app.py",
            "from models import ApiError\ndef catches():\n    try:\n        pass\n    except ApiError:\n        pass\n",
        ),
    ];
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let nodes: Vec<String> = (ext.nodes.iter())
        .map(|n| {
            format!(
                r#"{{"id":{:?},"label":{:?},"source_file":{:?}}}"#,
                n.id, n.label, n.source_file
            )
        })
        .collect();
    let links: Vec<String> = (ext.edges.iter())
        .map(|e| {
            format!(
                r#"{{"source":{:?},"target":{:?},"relation":{:?}}}"#,
                e.source,
                e.target,
                e.relation.as_str()
            )
        })
        .collect();
    let dir = TempDir::new();
    let body = format!(
        r#"{{"directed":true,"nodes":[{}],"links":[{}]}}"#,
        nodes.join(","),
        links.join(",")
    );
    let g = load(&dir.write("graph.json", body.as_bytes())).unwrap_or_else(|e| panic!("{e}"));
    let seed = (ext.nodes.iter())
        .find(|n| n.label == "ApiError")
        .map(|n| n.id)
        .unwrap_or_default();
    let res = affected_seeds(&g, &[], &[seed.to_string()], &AffectedOptions::default());
    assert!(
        res.impacted.iter().any(|n| n.label == "catches()"),
        "{:?}",
        res.impacted
    );
}

#[test]
fn a_defs_own_name_is_no_mention() {
    for def in [
        "    def ApiError():\n        pass\n",
        "    class Response:\n        pass\n",
    ] {
        let name = if def.contains("class") {
            "Response"
        } else {
            "ApiError"
        };
        let src = format!("try:\n    from models import {name}\nexcept ImportError:\n{def}");
        assert_eq!(
            uses(&[("models.py", MODELS), ("app.py", &src)]),
            set(&[]),
            "{src}"
        );
    }
    let src = "from models import Response\nclass Response:\n    pass\n";
    assert_eq!(uses(&[("models.py", MODELS), ("app.py", src)]), set(&[]));
}

#[test]
fn a_function_local_import_stays_in_its_def() {
    let got = uses(&[
        ("models.py", MODELS),
        ("other.py", "class Response:\n    pass\n"),
        (
            "app.py",
            concat!(
                "from models import Response\n",
                "def local():\n",
                "    from other import Response as R\n",
                "    from models import ApiError\n",
                "    return R, ApiError\n",
                "def elsewhere():\n",
                "    return R, ApiError\n",
                "def module_one():\n",
                "    return Response.code\n",
                "def own():\n",
                "    from other import Response\n",
                "    return Response.code\n",
            ),
        ),
    ]);
    assert_eq!(
        got,
        set(&[
            "app.py:local() other.py:Response",
            "app.py:local() models.py:ApiError",
            "app.py:module_one() models.py:Response",
            "app.py:own() other.py:Response",
        ])
    );
}

#[test]
fn a_shadowed_name_makes_no_edge() {
    for body in [
        "import Response\n    return Response.code",
        "import a.b as Response\n    return Response.code",
        "from ext import Response\n    return Response.code",
        "match x:\n        case Response:\n            return Response",
        "match x:\n        case [*Response]:\n            return Response",
        "match x:\n        case {**Response}:\n            return Response",
        "match x:\n        case P(code=Response):\n            return Response",
        "match x:\n        case [1] as Response:\n            return Response",
    ] {
        let src = format!("from models import Response\ndef f(x):\n    {body}\n");
        assert_eq!(
            uses(&[("models.py", MODELS), ("app.py", &src)]),
            set(&[]),
            "{src}"
        );
    }
    // A class or value pattern is a use.
    for body in ["case Response():", "case Response.code:"] {
        let src = format!(
            "from models import Response\ndef f(x):\n    match x:\n        {body}\n            pass\n"
        );
        assert_eq!(
            uses(&[("models.py", MODELS), ("app.py", &src)]),
            set(&["app.py:f() models.py:Response"]),
            "{src}"
        );
    }
}

#[test]
fn a_module_rebind_makes_no_edge_but_a_fallback_does() {
    let f = "def f():\n    return Response.code\n";
    for head in [
        "from models import Response\nResponse = object\n",
        "from models import Response\nclass Response(Response):\n    extra = 1\n",
        "from models import Response\ndef Response():\n    pass\n",
        "from models import Response\nif X:\n    Response = None\n",
        "from models import Response\ntry:\n    import y\nexcept ImportError:\n    Response = None\n",
    ] {
        let src = format!("{head}{f}");
        assert_eq!(
            uses(&[("models.py", MODELS), ("app.py", &src)]),
            set(&[]),
            "{src}"
        );
    }
    let src = format!(
        "try:\n    from models import Response\nexcept ImportError:\n    Response = None\n{f}"
    );
    assert_eq!(
        uses(&[("models.py", MODELS), ("app.py", &src)]),
        set(&["app.py:f() models.py:Response"])
    );
}

/// #371: `x.Response` and `f(Response=1)` do not mention the import, and hide no later mention.
#[test]
fn a_mention_after_an_attribute_of_the_same_name_counts() {
    let head = "from models import Response\n";
    let edges = |body: &str| {
        let app = format!("{head}def f(x):\n    a = x.Response\n    g(Response=1)\n{body}");
        uses(&[("models.py", MODELS), ("app.py", &app)])
    };
    assert_eq!(edges(""), set(&[]));
    assert_eq!(
        edges("    return Response\n"),
        set(&["app.py:f() models.py:Response"])
    );
}
