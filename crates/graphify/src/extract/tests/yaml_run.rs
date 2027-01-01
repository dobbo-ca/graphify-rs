//! #566: the `run:` steps of a workflow are read as bash.

use crate::extract::extract::file_from_bytes;
use crate::extract::kinds;
use crate::extract::resolve::resolve;

#[test]
fn run_steps_reach_the_scripts_they_run_and_source() {
    kinds::register_kinds();
    let ci = "on: push
defaults:
  run:
    working-directory: scripts
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: |
          source ./lib.sh
          ./build.sh ${{ matrix.x }}
      - run: python3 \"$GITHUB_WORKSPACE/tools/gen.py\"
      - run: ./skipped.sh
        shell: pwsh
  b:
    runs-on: windows-latest
    steps:
      - run: ./skipped.sh
";
    let files = [
        (".github/workflows/ci.yml", ci),
        ("scripts/lib.sh", "x() { :; }\n"),
        ("scripts/build.sh", "echo\n"),
        ("scripts/skipped.sh", "echo\n"),
        ("tools/gen.py", "x = 1\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    let file = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.source_file.to_string())
    };
    let mut got: Vec<(String, String, Option<String>)> = ext
        .edges
        .iter()
        .filter(|e| e.source_file.to_string() == ".github/workflows/ci.yml")
        .filter(|e| e.relation.as_str() != "contains")
        .map(|e| (e.relation.to_string(), e.loc().to_string(), file(&e.target)))
        .collect();
    got.sort();
    let want =
        |rel: &str, loc: &str, f: &str| (rel.to_string(), loc.to_string(), Some(f.to_string()));
    assert_eq!(
        got,
        [
            want("calls", "L11", "scripts/build.sh"),
            want("imports_from", "L10", "scripts/lib.sh"),
            want("invokes", "L12", "tools/gen.py"),
        ],
        "{got:?}"
    );
}

/// zsh, ksh and dash steps are read; a sourced path with no extension and an expression as the
/// command word give no edge.
#[test]
fn run_steps_of_other_posix_shells_and_what_names_no_file() {
    kinds::register_kinds();
    let ci = "on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: ./build.sh
        shell: zsh {0}
      - run: source scripts/env
      - run: ${{ matrix.formatter }} app.py
";
    let files = [
        (".github/workflows/ci.yml", ci),
        ("build.sh", "echo\n"),
        ("scripts/env.md", "# env\n"),
        ("app.py", "x = 1\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    let got: Vec<(String, String)> = ext
        .edges
        .iter()
        .filter(|e| e.source_file.to_string() == ".github/workflows/ci.yml")
        .filter(|e| e.relation.as_str() != "contains")
        .map(|e| (e.relation.to_string(), e.loc().to_string()))
        .collect();
    assert_eq!(got, [("calls".to_string(), "L6".to_string())]);
}

/// A script whose name starts with a two-byte letter has an extension too.
#[test]
fn run_steps_source_a_script_with_a_non_ascii_name() {
    kinds::register_kinds();
    let ci = "on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: source ./\u{fc}bung.sh
";
    let files = [
        (".github/workflows/ci.yml", ci),
        ("\u{fc}bung.sh", "x() { :; }\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "imports_from"),
        "{:?}",
        ext.edges
    );
}

/// A step behind an alias was read as bash for each alias.
#[test]
fn run_steps_of_one_alias_are_read_once() {
    kinds::register_kinds();
    let ci = format!(
        "on: push\nx:\n{}jobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - &s\n        \
         run: |\n{}{}  c:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        \
         working-directory: d\n    steps:\n      - *s\n",
        "  - a\n".repeat(4000), // so that the aliases are no expansion bomb
        "          ./a.sh\n".repeat(4000),
        "      - *s\n".repeat(4000)
    );
    let start = std::time::Instant::now();
    let res = file_from_bytes(".github/workflows/a.yml", ci.as_bytes());
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    // In another directory it runs another script.
    let paths: Vec<_> = (res.path_refs.iter())
        .filter_map(|p| p.split_once('\t').map(|p| p.1))
        .collect();
    assert_eq!(paths, ["a.sh", "d/a.sh"]);
}

/// A long script that many jobs share, each in its directory, is read for each of them.
#[test]
fn run_steps_of_many_directories_are_all_read() {
    kinds::register_kinds();
    let mut ci = String::from("on: push\njobs:\n");
    for i in 0..40 {
        let steps = match i {
            0 => format!(
                " &steps\n      - run: |\n          ./build.sh\n{}",
                "          echo one line of a long script that says what it builds\n".repeat(100)
            ),
            _ => " *steps\n".to_string(),
        };
        ci += &format!(
            "  p{i}:\n    runs-on: ubuntu-latest\n    defaults: {{run: {{working-directory: \
             packages/p{i}}}}}\n    steps:{steps}"
        );
    }
    let res = file_from_bytes(".github/workflows/ci.yml", ci.as_bytes());
    assert_eq!(res.path_refs.len(), 40);
}
