//! Upstream `reflect` (`cli.py`), flags as argparse reads them; no `--analysis`/`--labels`
//! (D-245).

use std::ffi::OsString;
use std::path::PathBuf;

use gostd::filepath::join;

use super::main::out_dir_for;
use super::save_result::MEMORY_DIR_PATH;
use super::{Error, Out, msg};
use crate::detect::go_lossy;
use crate::reflect::{Options, fresh, reflect};

const USAGE: &str = "usage: graphify reflect [--memory-dir D] [--out F] [--graph path] [--half-life-days N] [--min-corroboration N] [--if-stale]";

pub fn cmd_reflect(args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let out_dir = out_dir_for(".");
    let graph = join(&[&out_dir, "graph.json"]);
    let mut o = Options {
        // Where `save-result` writes, whatever GRAPHIFY_OUT says (D-245).
        memory_dir: MEMORY_DIR_PATH.into(),
        out: PathBuf::from(join(&[&out_dir, "reflections", "LESSONS.md"])),
        graph: std::fs::metadata(&graph).is_ok().then(|| graph.into()),
        half_life_days: 30.0,
        min_corroboration: 2,
    };
    let mut if_stale = false;
    let mut it = args.iter().map(|a| go_lossy(a.as_encoded_bytes()));
    while let Some(a) = it.next() {
        if a == "--if-stale" {
            if_stale = true;
            continue;
        }
        let (name, val) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (a.clone(), None),
        };
        let val = val.or_else(|| it.next());
        let bad = || Error::Msg(format!("bad argument {a}\n{USAGE}"));
        let val = val.ok_or_else(bad)?;
        match name.as_str() {
            "--memory-dir" => o.memory_dir = val.into(),
            "--out" => o.out = val.into(),
            "--graph" => o.graph = Some(val.into()),
            "--half-life-days" => o.half_life_days = val.parse().map_err(|_| bad())?,
            "--min-corroboration" => o.min_corroboration = val.parse().map_err(|_| bad())?,
            _ => return Err(bad()),
        }
    }
    let out = o.out.display();
    if if_stale && fresh(&o) {
        return w!(
            stdout,
            "Lessons already up to date -> {out} (skipped; omit --if-stale to force)\n"
        );
    }
    let (total, [useful, dead, corrected, _]) = reflect(&o).map_err(msg)?;
    w!(
        stdout,
        "Reflected {total} memories ({useful} useful, {dead} dead ends, {corrected} corrected) -> {out}\n"
    )
}
