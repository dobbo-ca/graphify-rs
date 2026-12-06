//! D-041 (B50): a symbol whose id is another file's file id or markdown heading id takes a
//! salted id, so `a.js`'s class `Js` and the file `a_js.js` (both `a_js_js`) stay two nodes.
//! Tests: `src/extract/tests/idsalt.rs`.

use std::collections::HashMap;

use super::extract::Result;
use crate::idutil::salt_id;

/// `results` with each colliding symbol renamed, or `None` when nothing collides (the usual
/// case, which copies nothing). The file node and the headings keep their ids.
pub(crate) fn salt_file_collisions(results: &[Result]) -> Option<Vec<Result>> {
    let mut owner: HashMap<&str, usize> = HashMap::new();
    for (i, r) in results.iter().enumerate() {
        // The first node is the file's own; a hand-made result with no file has none.
        if let Some(n) = r.nodes.first().filter(|_| !r.file.is_empty()) {
            owner.entry(&n.id).or_insert(i);
        }
        for n in r.nodes.iter().filter(|n| n.file_type == "heading") {
            owner.entry(&n.id).or_insert(i);
        }
    }
    let mut renames: Vec<(usize, &str, String)> = Vec::new();
    for (i, r) in results.iter().enumerate() {
        for n in r.nodes.iter().skip(1) {
            if n.file_type == "code"
                && n.source_file == r.file
                && owner.get(n.id.as_str()).is_some_and(|&o| o != i)
            {
                renames.push((i, &n.id, salt_id(&n.id, &r.file)));
            }
        }
    }
    if renames.is_empty() {
        return None;
    }
    let mut out = results.to_vec();
    for (i, old, new) in renames {
        rename(&mut out[i], old, &new);
    }
    Some(out)
}

/// Every id of one file's result that names `old`. ponytail: `call_text` also holds callee
/// names, so a callee spelled exactly like a colliding id would be renamed too.
fn rename(r: &mut Result, old: &str, new: &str) {
    let fix = |s: &mut String| {
        if *s == old {
            *s = new.to_string();
        }
    };
    for n in &mut r.nodes {
        fix(&mut n.id);
    }
    for e in &mut r.edges {
        fix(&mut e.source);
        fix(&mut e.target);
    }
    for d in &mut r.defs {
        fix(&mut d.id);
    }
    r.call_text.iter_mut().for_each(fix);
    for t in &mut r.type_refs {
        fix(&mut t.from_id);
    }
    for m in &mut r.mod_refs {
        fix(&mut m.from_id);
    }
    for m in &mut r.md_refs {
        fix(&mut m.from_id);
    }
    for m in &mut r.imps {
        fix(&mut m.file_id);
    }
}
