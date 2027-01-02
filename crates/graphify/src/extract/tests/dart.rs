//! Dart (`.dart`) as upstream 0.9.126 `extractors/dart.py`; D-482 for `part of`.

use std::collections::{BTreeSet, HashMap};

use crate::extract::dart::comments;
use crate::extract::{file_from_bytes, resolve};
use crate::graph::build;
use crate::idutil::make_id;
use crate::model::{Extraction, Relation};

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    resolve(&results, &names, 1)
}

/// The edges as `source -relation-> target@location`, by label.
fn edges(ext: &Extraction) -> BTreeSet<String> {
    let labels: HashMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let label = |id: &str| labels.get(id).map_or(id.to_string(), |l| l.to_string());
    ext.edges
        .iter()
        .map(|e| {
            format!(
                "{} -{}-> {}@{}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target),
                e.source_location
            )
        })
        .collect()
}

fn has(set: &BTreeSet<String>, want: &[&str]) {
    for w in want {
        assert!(set.contains(*w), "missing {w}: {set:#?}");
    }
}

#[test]
fn dart_declarations_uses_and_parts() {
    let lib = r#"import 'package:bloc/bloc.dart';
export 'stub.dart' if (dart.library.io) "io.dart";
part 'part.dart';

/* a comment
   class NotHere */
@riverpod @Tagged(@Inner)
class Cart extends Bloc<CartEvent, int> with Logs implements Store<int> {
  Cart() {
    on<Add>(_onAdd);
  }
  final Repo repo;
  void load(BuildContext context) {
    ref.watch(userProvider);
    context.push('/home');
    getIt<Api>();
  }
}
void pick<T>() => decode<T>(1);

typedef Id = Key;
typedef int Function(int) Make();
extension on Cart {}
"#;
    let ext = run(&[
        ("lib/cart.dart", lib),
        ("lib/part.dart", "part of 'cart.dart';\nclass Repo {}\n"),
        (
            "lib/lost.dart",
            "part of 'gone.dart';\nclass Lost {}\nfinal Repo other = x;\n",
        ),
    ]);
    let got = edges(&ext);
    // The cross-file types bind to the one definition: no stub is left.
    assert!(
        !ext.nodes
            .iter()
            .any(|n| n.label == "Repo" && n.source_file.is_empty()),
        "{:#?}",
        ext.nodes
    );
    has(
        &got,
        &[
            "cart.dart -imports-> package:bloc/bloc.dart@L1",
            "cart.dart -exports-> stub.dart@L2",
            "cart.dart -exports-> io.dart@L2",
            "cart.dart -defines-> Cart@L8",
            "Cart -inherits-> Bloc@L8",
            "Cart -references-> CartEvent@L8",
            "Cart -mixes_in-> Logs@L8",
            "Cart -implements-> Store@L8",
            "Cart -configures-> @riverpod@L7",
            "Cart -configures-> @Tagged@L7",
            "Cart -defines-> cartProvider@L7",
            "Cart -calls-> Add@L10",
            "cart.dart -references-> Repo@L12",
            "load -references-> userProvider@L14",
            "load -navigates-> Route /home@L15",
            "cart.dart -references-> Api@L16",
            "cart.dart -defines-> Id@L21",
            "Id -references-> Key@L21",
            "cart.dart -defines-> Make@L22",
            "Extension on Cart -extends-> Cart@L23",
            "cart.dart -includes-> part.dart@L1",
            "part.dart -contains-> Repo@L2",
            "cart.dart -defines-> Repo@L2",
            "lost.dart -defines-> Lost@L2",
            "lost.dart -references-> Repo@L3",
        ],
    );
    assert!(
        !got.iter().any(|e| e.contains("NotHere")
            || e.contains("-> T@")
            || e.contains("gone")
            || e.contains("@Inner")),
        "{got:#?}"
    );
}

#[test]
fn dart_relative_uris_bind_from_the_importer() {
    let ext = run(&[
        ("foo.dart", "class Root {}\n"),
        ("lib/foo.dart", "class Near {}\n"),
        (
            "lib/a.dart",
            "import 'foo.dart';\nexport '../foo.dart';\nimport 'gone.dart';\nvoid go() { context.push('/café'); }\nimport '../../foo.dart';\n",
        ),
        ("lib/out.dart", "part of '../../foo.dart';\nclass Out {}\n"),
    ]);
    let target = |relation: &str, line: &str| {
        let e = ext
            .edges
            .iter()
            .find(|e| e.relation.as_str() == relation && e.source_location.to_string() == line);
        e.map(|e| e.target.to_string())
    };
    assert_eq!(target("imports", "L1"), Some(make_id(&["lib/foo.dart"])));
    assert_eq!(target("exports", "L2"), Some(make_id(&["foo.dart"])));
    assert_eq!(target("imports", "L3"), Some(make_id(&["lib/gone.dart"])));
    assert!(edges(&ext).contains("go -navigates-> Route /café@L4"));
    // Above the root: not the root's `foo.dart`.
    assert_ne!(target("imports", "L5"), Some(make_id(&["foo.dart"])));
    assert!(edges(&ext).contains("out.dart -defines-> Out@L2"));
}

#[test]
fn dart_unclosed_bodies_stop_at_the_budget() {
    let r = file_from_bytes("a.dart", "class A {\n".repeat(3000).as_bytes());
    assert!(r.over_budget && r.nodes.len() == 1 && r.edges.is_empty());
    // One minified line of calls stays within it.
    let r = file_from_bytes("b.dart", "x=a<B>();".repeat(3000).as_bytes());
    assert!(!r.over_budget && r.edges.len() == 3000, "{}", r.edges.len());
}

/// A `<` or `(` of an expression, a string or a call is no bracket the patterns re-read.
#[test]
fn dart_ordinary_open_brackets_are_not_over_budget() {
    let shifts = "  static const int x = 1 << 3;\n".repeat(700);
    let lines = "  x = 1;\n".repeat(1_500);
    let map = "'aaaaaaaaaaaaaaaaaaaa': 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',\n".repeat(900);
    for src in [
        format!("class A {{\n{shifts}}}\n"),
        format!("class A {{\n  void m() {{\n  for (var i = 0; i < n; i++) {{}}\n{lines}}}\n}}\n"),
        format!("f({{\n{map}}});\nclass A {{}}\n"),
        format!("class A {{\n  String s = 'f(<';\n{lines}}}\n"),
    ] {
        let r = file_from_bytes("a.dart", src.as_bytes());
        assert!(!r.over_budget && r.nodes.len() > 1, "{}", &src[..40]);
    }
}

/// A no-break space is white space of two bytes: the type of a `typedef` starts inside it.
#[test]
fn dart_typedef_of_a_wide_space() {
    for space in ["\u{a0}", "\u{2028}", " \u{3000}"] {
        let r = file_from_bytes("a.dart", format!("typedef A = {space};\n").as_bytes());
        assert!(r.nodes.iter().any(|n| n.label == "A"), "{space:?}");
    }
}

#[test]
fn dart_comments_are_those_of_upstreams_pattern() {
    let found = |s: &str| -> Vec<String> {
        let spans = comments(s.as_bytes()).into_iter();
        spans.map(|(a, b)| s[a..b].to_string()).collect()
    };
    assert_eq!(found(r#"'/*' "\" //" /*a*/ //b"#), ["/*a*/", "//b"]);
    // An unclosed string or `/*` hides nothing after it.
    assert_eq!(found("' /*a*/\n/* //b"), ["/*a*/", "//b"]);
    assert_eq!(found("\"\"\"\n//a\n\"\"\" //b"), ["//b"]);
    // With no unescaped close, the triple quote ends at the last escaped one.
    assert_eq!(found(r#""""a\""" //b"#), ["//b"]);
    // A `\` before a newline ends the search for a quote.
    assert_eq!(found("\"a\\\n//b\n\""), ["//b"]);
}

/// Each shape took seconds to hours: now one linear pass, or `over_budget` before the patterns.
#[test]
fn dart_hostile_inputs_are_linear() {
    let spellings: String = (0..4096)
        .map(|i| {
            let s: String = (0..12)
                .map(|b| if i >> b & 1 == 1 { 'A' } else { 'a' })
                .collect();
            format!("void a{s}() {{}}\n")
        })
        .collect();
    let params = format!("class A {{\n  A(\n{});\n}}\n", "    this.x,\n".repeat(200));
    let start = std::time::Instant::now();
    for (src, over) in [
        ("/*\"\"".repeat(64_000), false),
        ("enum a\n".repeat(20_000), false),
        ("@a(".repeat(100_000), false),
        ("f<T>(x) => ".repeat(20_000), false),
        (
            "void f<T>(x);\n".repeat(12_000) + &"x=a<B>();\n".repeat(12_000),
            false,
        ),
        (spellings, false),
        (params, false),
        // A bracket that does not close, read again from every line.
        ("(\nfinal y = 1;\n".repeat(2_000), true),
        ("a\n      (\n      x;\nfinal y = 1;\n".repeat(2_000), true),
        ("extension A<\nextension on B {}\n".repeat(2_000), true),
        ("typedef a<\ntypedef B = C;\n".repeat(2_000), true),
    ] {
        let r = file_from_bytes("a.dart", src.as_bytes());
        assert_eq!(r.over_budget, over, "{}", &src[..20]);
    }
    let took = start.elapsed();
    assert!(took.as_secs() < 60, "{took:?}");
}

// #794: the graph build filters calls by language family; Dart's must survive it.
#[test]
fn dart_calls_survive_the_graph_build() {
    let ext = run(&[
        (
            "lib/cart.dart",
            "class CartBloc {\n  void go() {\n    bloc.add(Added());\n  }\n}\n",
        ),
        ("lib/event.dart", "class Added {}\n"),
    ]);
    let calls: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    assert!(!calls.is_empty(), "{:#?}", edges(&ext));
    let g = build(ext);
    for (s, t) in &calls {
        assert!(g.has_edge(s, t), "{s} -calls-> {t} was dropped");
    }
}

#[test]
fn dart_stub_binds_from_an_upper_case_extension() {
    let ext = run(&[
        ("event.dart", "class Added {}\n"),
        ("up.DART", "class Up extends Added {}\n"),
    ]);
    let inherits = ext.edges.iter().find(|e| e.relation.as_str() == "inherits");
    let target = inherits.map(|e| e.target.as_str());
    assert_eq!(target, Some("event_dart_added"), "{:#?}", edges(&ext));
    assert!(!ext.nodes.iter().any(|n| n.id == "added"));
}

// #994: the body of a top-level function sits at the two spaces of a declaration.
#[test]
fn dart_statements_of_a_function_body_are_no_declarations() {
    let defined = |src: &str| -> BTreeSet<String> {
        let r = file_from_bytes("a.dart", src.as_bytes());
        let label = |id: &str| {
            let node = r.nodes.iter().find(|n| n.id == id);
            node.map(|n| n.label.to_string()).unwrap_or_default()
        };
        r.edges
            .iter()
            .filter(|e| matches!(e.relation.as_str(), "defines" | "references"))
            .map(|e| format!("{} {}", e.relation.as_str(), label(e.target.as_str())))
            .collect()
    };
    let want = |s: &[&str]| -> BTreeSet<String> { s.iter().map(|s| s.to_string()).collect() };
    let body = "int run() {\n  return compute(1);\n  await connect();\n  throw error;\n  \
                yield n;\n  final doubled = x * 2;\n  AuthService auth = load();\n  \
                void retry(int n) {}\n  print('{');\n  final a = \"${f(\"}\")}\";\n  \
                final b = '''\n}\n''';\n  final c = r'\\';\n}\n";
    assert_eq!(
        defined(body),
        want(&["defines run", "references AuthService"])
    );
    // Type bodies keep their members.
    let types = "class C extends Cubit<({bool loading})> {\n  int seed = 0;\n}\n\
                 extension<T> on List<T> {\n  T head() => first;\n}\n\
                 mixin M {\n  int level = 0;\n}\n\
                 enum E {\n  a;\n\n  final int weight = 1;\n}\n\
                 extension type Meters(int v) {\n  void twice() {}\n}\n";
    let got = defined(types);
    for name in ["seed", "head", "level", "weight", "twice"] {
        assert!(got.contains(&format!("defines {name}")), "{name}: {got:?}");
    }
    // Cut off mid-body: the indent alone decides.
    assert!(defined("void main() {\n  final x = 1;\n").contains("defines x"));
    // Nested interpolations take no stack.
    let deep = "\"${".repeat(100_000);
    assert!(!file_from_bytes("a.dart", deep.as_bytes()).over_budget);
}
