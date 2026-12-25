//! Property test (graphify-rs-0gc.103, D-156): `update` after any edit, add, delete, rename or copy
//! gives the graph a clean `build` of the same tree gives, but for the community ids `update`
//! keeps (#712). A small xorshift generator picks a
//! tree (names drawn from a pool that overlaps the import targets) of cross-calling Go, Python, Rust, TypeScript and Markdown files and a sequence of edits; no dependency.

use std::path::Path;

use super::core_util::{copy_tree, write_tree};
use super::{cmd_build, cmd_update};
use crate::cli::maintenance::maint_util::args;
use crate::testutil::TempDir;

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const EXTS: [&str; 5] = ["go", "py", "rs", "ts", "md"];

/// One source file of `ext` that defines a few of the shared function names and calls others.
fn gen_file(rng: &mut Rng, ext: &str) -> String {
    let mut s = match ext {
        "go" => "package p\n\n".to_string(),
        "py" => format!("from m{} import f{}\n\n", rng.next(6), rng.next(8)),
        "ts" => format!(
            "import {{ f{} }} from './m{}';\n\n",
            rng.next(8),
            rng.next(6)
        ),
        "md" => "# Notes\n\n".to_string(),
        _ => String::new(),
    };
    for _ in 0..1 + rng.next(3) {
        let (name, c1, c2) = (rng.next(8), rng.next(8), rng.next(8));
        s += &match ext {
            "go" => format!("func F{name}() {{\n\tF{c1}()\n\tF{c2}()\n}}\n\n"),
            "md" => format!("See `f{name}` and `F{c1}`.\n\n"),
            "ts" => format!("export function f{name}() {{\n  f{c1}();\n  f{c2}();\n}}\n\n"),
            "py" => format!("def f{name}():\n    f{c1}()\n    f{c2}()\n\n\n"),
            _ => format!("fn f{name}() {{\n    f{c1}();\n    f{c2}();\n}}\n\n"),
        };
    }
    s
}

/// A path in a small pool that overlaps the `m0..m5` import targets, not already taken: an added
/// or renamed file can become the target of an existing import, and same-stem pairs occur.
fn pick(rng: &mut Rng, live: &[String], ext: &str) -> String {
    loop {
        let rel = format!("d{}/m{}.{ext}", rng.next(2), rng.next(6));
        if !live.contains(&rel) {
            return rel;
        }
    }
}

/// graph.json with the community ids numbered in the order they first appear: `update` keeps
/// ids (#712), so only the partition equals a build's.
fn graph(root: &Path) -> String {
    let g = std::fs::read_to_string(root.join("graphify-out/graph.json")).expect("read graph.json");
    let mut parts = g.split("\"community\":");
    let mut out = parts.next().unwrap_or("").to_string();
    let mut ids: Vec<&str> = Vec::new();
    for p in parts {
        let (id, rest) = p.split_at(p.find([',', '}']).expect("end of community"));
        let n = ids.iter().position(|&i| i == id).unwrap_or_else(|| {
            ids.push(id);
            ids.len() - 1
        });
        out += &format!("\"community\":{n}{rest}");
    }
    out
}

fn run(root: &Path, update: bool) {
    let a = args(&[root.to_str().expect("UTF-8 temp path")]);
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    let r = if update {
        cmd_update(&a, &mut out, &mut err)
    } else {
        cmd_build(&a, &mut out, &mut err)
    };
    if let Err(e) = r {
        panic!("update={update}: {e}");
    }
}

#[test]
fn test_update_equals_full_build() {
    for seed in 1..=20u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let tmp = TempDir::new();
        let r = tmp.path();
        let mut live: Vec<String> = Vec::new();
        for step in 0..8 {
            // Step 0 seeds the tree; later steps edit, add, delete, rename or copy one to three files.
            for _ in 0..if step == 0 { 5 } else { 1 + rng.next(3) } {
                let op = if live.is_empty() || step == 0 {
                    0
                } else {
                    rng.next(5)
                };
                let i = rng.next(live.len().max(1));
                match op {
                    0 => {
                        let ext = EXTS[rng.next(EXTS.len())];
                        if live.len() >= 12 {
                            continue;
                        }
                        let rel = pick(&mut rng, &live, ext);
                        write_tree(r, &[(&rel, &gen_file(&mut rng, ext))]);
                        live.push(rel);
                    }
                    1 => {
                        let ext = live[i].rsplit('.').next().expect("extension").to_string();
                        write_tree(r, &[(&live[i], &gen_file(&mut rng, &ext))]);
                    }
                    2 => {
                        std::fs::remove_file(r.join(live.remove(i))).expect("remove");
                    }
                    3 => {
                        // The same bytes under a second path.
                        let ext = live[i].rsplit('.').next().expect("extension").to_string();
                        if live.len() >= 12 {
                            continue;
                        }
                        let to = pick(&mut rng, &live, &ext);
                        write_tree(r, &[(&to, "")]);
                        std::fs::copy(r.join(&live[i]), r.join(&to)).expect("copy");
                        live.push(to);
                    }
                    _ => {
                        let ext = live[i].rsplit('.').next().expect("extension").to_string();
                        if live.len() >= 12 {
                            continue;
                        }
                        let to = pick(&mut rng, &live, &ext);
                        write_tree(r, &[(&to, "")]);
                        std::fs::rename(r.join(&live[i]), r.join(&to)).expect("rename");
                        live[i] = to;
                    }
                }
            }
            if live.is_empty() {
                continue;
            }
            if step == 0 {
                run(r, false);
                continue;
            }
            run(r, true);
            let inc = graph(r);
            // A clean build of a copy of the tree, so `r` keeps its cache for the next step.
            let full = TempDir::new();
            copy_tree(r, full.path());
            std::fs::remove_dir_all(full.path().join("graphify-out")).expect("rm out");
            run(full.path(), false);
            assert!(
                inc == graph(full.path()),
                "seed {seed} step {step}: update != build"
            );
        }
    }
}

/// Build `before`, apply `change`, then check `update` equals a clean build of the result.
fn check(before: &[(&str, &str)], change: impl FnOnce(&Path)) {
    let tmp = TempDir::new();
    let r = tmp.path();
    write_tree(r, before);
    run(r, false);
    change(r);
    run(r, true);
    let full = TempDir::new();
    copy_tree(r, full.path());
    std::fs::remove_dir_all(full.path().join("graphify-out")).expect("rm out");
    run(full.path(), false);
    assert!(graph(r) == graph(full.path()), "update != build");
}

// Ported from upstream tests/test_incremental_added_import_target.py (#5729, #5651).
#[test]
fn test_update_added_import_target() {
    check(
        &[(
            "app.ts",
            "import { f } from './lib';\n\nexport function g() {\n  f();\n}\n",
        )],
        |r| write_tree(r, &[("lib.ts", "export function f() {}\n")]),
    );
    check(
        &[("a.py", "from lib import f\n\n\ndef g():\n    f()\n")],
        |r| write_tree(r, &[("lib.py", "def f():\n    pass\n")]),
    );
}

// Ported from upstream tests/test_incremental_id_collision.py (#5464, #5634): same stem, two files.
#[test]
fn test_update_same_stem_collision() {
    check(
        &[
            ("src/math.h", "int add(int a, int b);\n"),
            (
                "src/math.c",
                "int add(int a, int b) {\n  return a + b;\n}\n",
            ),
        ],
        |r| {
            write_tree(r, &[("api/index.ts", "export function a() {}\n")]);
            write_tree(r, &[("api/index.js", "export function a() {}\n")]);
        },
    );
}

// Upstream #5638: the importer is deleted.
#[test]
fn test_update_deleted_importer() {
    check(
        &[
            ("lib.ts", "export function f() {}\n"),
            (
                "app.ts",
                "import { f } from './lib';\n\nexport function g() {\n  f();\n}\n",
            ),
        ],
        |r| std::fs::remove_file(r.join("app.ts")).expect("remove"),
    );
}
