//! D-204: Swift (`.swift`) as upstream 0.9.126 `extract_swift`. The fixtures are upstream's
//! `tests/fixtures/sample.swift`, `swift_cross_file/` and `objc_mixed/WidgetExtras.swift`; each
//! expectation is a node or an edge of upstream's graph of them (labels and lines).

use std::collections::{BTreeSet, HashMap};

use crate::extract::{file_from_bytes, kinds, resolve};

/// Nodes as `label@location` and edges as `source -relation-> target@location`, by label, of the
/// resolved files. A node with a source file names its id before a sourceless one (the graph
/// build keeps it).
fn run(files: &[(&str, &str)]) -> (BTreeSet<String>, BTreeSet<String>) {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let mut labels: HashMap<&str, &str> = HashMap::new();
    for n in &ext.nodes {
        if !n.source_file.is_empty() || !labels.contains_key(n.id.as_str()) {
            labels.insert(&n.id, &n.label);
        }
    }
    let label = |id: &str| labels.get(id).map_or(id.to_string(), |l| l.to_string());
    let nodes = ext
        .nodes
        .iter()
        .filter(|n| !n.source_location.is_empty())
        .map(|n| format!("{}@{}", n.label, n.source_location))
        .collect();
    let edges = ext
        .edges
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
        .collect();
    (nodes, edges)
}

fn has(set: &BTreeSet<String>, want: &[&str]) {
    for w in want {
        assert!(set.contains(*w), "missing {w:?} in {set:#?}");
    }
}

fn lacks(set: &BTreeSet<String>, unwanted: &[&str]) {
    for w in unwanted {
        assert!(!set.contains(*w), "unexpected {w:?} in {set:#?}");
    }
}

const SAMPLE: &str = r#"import Foundation
import UIKit

protocol Processor {
    func process() -> [String]
}

protocol Loggable {
    func log()
}

class BaseProcessor {}

class Result<T> {}

class DataProcessor: BaseProcessor, Processor {
    private var items: [String] = []
    var current: Result<DataProcessor> = Result<DataProcessor>()

    init() {}

    deinit {}

    func addItem(_ item: String) {
        items.append(item)
    }

    func process() -> [String] {
        return validate(items)
    }

    func run(input: DataProcessor) -> Result<DataProcessor> {
        return current
    }

    private func validate(_ data: [String]) -> [String] {
        return data.filter { !$0.isEmpty }
    }
}

struct Config {
    let baseUrl: String
    let timeout: Int

    subscript(key: String) -> String? {
        return nil
    }
}

enum NetworkError {
    case timeout
    case connectionFailed
    case unauthorized
    case failed(Config)

    func describe() -> String {
        return "error"
    }
}

actor CacheManager {
    private var store: [String: String] = [:]

    func get(_ key: String) -> String? {
        return store[key]
    }
}

extension DataProcessor: Loggable {
    func log() {
        print("logging")
    }
}

extension Config {
    func isValid() -> Bool {
        return !baseUrl.isEmpty
    }
}

func createProcessor() -> DataProcessor {
    return DataProcessor()
}
"#;

#[test]
fn sample_types_members_cases_and_imports() {
    let (nodes, edges) = run(&[("tests/fixtures/sample.swift", SAMPLE)]);
    has(
        &nodes,
        &[
            "sample.swift@L1",
            "Foundation@L1",
            "UIKit@L2",
            "Processor@L4",
            ".process()@L5",
            "Loggable@L8",
            ".log()@L9",
            "BaseProcessor@L12",
            "Result@L14",
            "DataProcessor@L16",
            ".init()@L20",
            ".deinit()@L22",
            ".addItem()@L24",
            ".process()@L28",
            ".run()@L32",
            ".validate()@L36",
            "Config@L41",
            ".subscript()@L45",
            "NetworkError@L50",
            "timeout@L51",
            "connectionFailed@L52",
            "unauthorized@L53",
            "failed@L54",
            ".describe()@L56",
            "CacheManager@L61",
            ".get()@L64",
            ".log()@L70",
            ".isValid()@L76",
            "createProcessor()@L81",
        ],
    );
    has(
        &edges,
        &[
            "sample.swift -imports-> Foundation@L1",
            "sample.swift -imports-> UIKit@L2",
            "sample.swift -contains-> DataProcessor@L16",
            "sample.swift -contains-> createProcessor()@L81",
            "Processor -method-> .process()@L5",
            "DataProcessor -inherits-> BaseProcessor@L16",
            "DataProcessor -implements-> Processor@L16",
            // The extension in the type's own file is the type's node.
            "DataProcessor -implements-> Loggable@L69",
            "DataProcessor -method-> .log()@L70",
            "DataProcessor -method-> .init()@L20",
            "DataProcessor -method-> .deinit()@L22",
            "Config -method-> .subscript()@L45",
            "Config -method-> .isValid()@L76",
            "NetworkError -case_of-> timeout@L51",
            "NetworkError -case_of-> failed@L54",
            "NetworkError -references-> Config@L54",
            "NetworkError -method-> .describe()@L56",
            "CacheManager -method-> .get()@L64",
            "DataProcessor -references-> String@L17",
            "DataProcessor -references-> Result@L18",
            "Config -references-> Int@L43",
            ".isValid() -references-> Bool@L76",
            ".process() -calls-> .validate()@L29",
            "createProcessor() -calls-> DataProcessor@L82",
            ".process() -dispatches_to-> .process()@L28",
            ".log() -dispatches_to-> .log()@L70",
        ],
    );
    // Upstream draws no edge from a type to itself, and binds no call to a builtin. Its graph
    // keeps one edge per pair (D-164): `method` and `calls` replace a `references`.
    lacks(
        &edges,
        &[
            "DataProcessor -references-> DataProcessor@L18",
            ".run() -references-> DataProcessor@L32",
            "createProcessor() -references-> DataProcessor@L81",
            "sample.swift -contains-> DataProcessor@L69",
        ],
    );
    assert!(
        !edges.iter().any(|e| e.contains("-> print")),
        "print is a builtin: {edges:#?}"
    );
}

#[test]
fn extension_in_another_file_is_its_own_node() {
    let (nodes, edges) = run(&[
        (
            "tests/fixtures/swift_cross_file/Foo.swift",
            "class Foo {\n    func one() {}\n}\n",
        ),
        (
            "tests/fixtures/swift_cross_file/Foo+Ext.swift",
            "extension Foo {\n    func two() {}\n}\n",
        ),
    ]);
    has(
        &nodes,
        &["Foo.swift@L1", "Foo+Ext.swift@L1", ".one()@L2", ".two()@L2"],
    );
    has(
        &edges,
        &[
            "Foo.swift -contains-> Foo@L1",
            "Foo+Ext.swift -contains-> Foo@L1",
            "Foo -method-> .one()@L2",
            "Foo -method-> .two()@L2",
        ],
    );
}

#[test]
fn receiver_types_generics_and_operands() {
    let src = "class Engine {
    func start() {}
}

class Box<T> {
    var item: T
    let engine: Engine = Engine()

    func go(other: Engine) -> Bool {
        engine.start()
        let ok = !ready()
        return ok
    }

    func ready() -> Bool { return true }
}
";
    let (nodes, edges) = run(&[("app/Box.swift", src)]);
    has(&nodes, &["Engine@L1", "Box@L5", ".go()@L9", ".ready()@L15"]);
    has(
        &edges,
        &[
            // `engine` is a property of type Engine.
            ".go() -calls-> .start()@L10",
            // `!ready()` is a call of `ready`, not of `!ready`.
            ".go() -calls-> .ready()@L11",
            ".go() -references-> Engine@L9",
            "Box -references-> Engine@L7",
            "Box -calls-> Engine@L7",
        ],
    );
    // `T` is the type's own generic parameter.
    assert!(
        !edges.iter().any(|e| e.ends_with("-> T@L6")),
        "T is a generic parameter: {edges:#?}"
    );
}
