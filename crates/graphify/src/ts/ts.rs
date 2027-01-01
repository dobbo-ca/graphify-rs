//! Port of `ts.go`. Extractors use `arborist::Node` directly: the Go adapter's methods map 1:1.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use arborist::{Language, Node, Parser};

/// Go `ts.Budget`: the most parser steps in a row without progress for a source of up to 4 KB;
/// 0 is no limit. `GRAPHIFY_PARSE_BUDGET` (Go `strconv.ParseUint(s, 10, 32)`), default 65,536,
/// read once; inside [`with_budget`] on this thread, that budget instead.
pub fn budget() -> u32 {
    static BUDGET: OnceLock<u32> = OnceLock::new();
    OVERRIDE.with(Cell::get).unwrap_or_else(|| {
        *BUDGET.get_or_init(|| {
            std::env::var("GRAPHIFY_PARSE_BUDGET")
                .ok()
                .and_then(|s| gostd::strconv::parse_uint(&s, 10, 32).ok())
                .map_or(65536, |n| n as u32)
        })
    })
}

thread_local! {
    /// The budget [`with_budget`] puts in place of the env one on this thread.
    static OVERRIDE: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Runs `f` with `budget` in place of [`budget`] for this thread's parses (and [`limit`]), then
/// puts the previous value back, also when `f` panics. The seam for tests that set Go's
/// `ts.Budget` and restore it; production code does not call it.
pub fn with_budget<R>(budget: u32, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<u32>);
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERRIDE.with(|o| o.set(self.0));
        }
    }
    let _restore = Restore(OVERRIDE.with(|o| o.replace(Some(budget))));
    f()
}

/// Go `limit`: the budget scaled by the source size (`ts.go:100-104`), at most `u32::MAX`.
pub fn limit(n: usize) -> u32 {
    limit_with(budget(), n)
}

/// `limit` for a given budget: Go's `TestLimit` sets the `Budget` var, which here is read once.
/// 4 times at 16 KB, back to 1 from 64 KB: a stalled step can cost time in proportion to the
/// size, so a large file gets no more steps.
pub(crate) fn limit_with(budget: u32, n: usize) -> u32 {
    let n = n.max(4096);
    let f = n.min(16384).min(((1usize << 28) / n).max(4096));
    (u64::from(budget) * f as u64 / 4096).min(u64::from(u32::MAX)) as u32
}

thread_local! {
    /// Go's `sync.Pool` of parsers: they keep their arenas between files. A stack, so an `f`
    /// that parses again gets a parser of its own. Each carries the language it holds.
    static PARSERS: RefCell<Vec<(Option<&'static Language>, Parser)>> =
        const { RefCell::new(Vec::new()) };
}

/// Go `ts.Parse`: parses `src` with `lang` on a pooled parser and runs `f` on the root; `None` is Go's `ErrBudget`. The tree lives in the parser's
/// arenas, so no node outlives `f`; the parser is reset before it goes back to the pool (an idle
/// parser holds no chunks another could use).
pub fn parse<R>(src: &[u8], lang: &'static Language, f: impl FnOnce(Node<'_>) -> R) -> Option<R> {
    // A tree carries mask bits only for the kinds named before its parse.
    crate::extract::kinds::register_kinds_for(lang);
    let (held, mut p) = PARSERS.with(|ps| ps.borrow_mut().pop()).unwrap_or_default();
    // `set_language` drops the external scanner that `reset` keeps, so only call it on a change.
    if !held.is_some_and(|h| std::ptr::eq(h, lang)) {
        // Go ignores the error too: every grammar here has a supported ABI version.
        let _ = p.set_language(lang);
    }
    TOO_DEEP.set(None);
    let out = p.parse_budget(src, limit(src.len())).and_then(|tree| {
        let root = tree.root_node();
        let deep = find_too_deep(root);
        TOO_DEEP.set(deep);
        deep.is_none().then(|| f(root))
    });
    p.reset();
    PARSERS.with(|ps| ps.borrow_mut().push((Some(lang), p)));
    out
}

/// The most levels of a syntax tree (D-1362). The extractors walk a tree with recursion: in a release
/// build the largest frame, of a Rust `mod` in a `mod`, fills [`crate::STACK_BYTES`] at about
/// 360,000 levels, and that of most languages at more than 400,000.
pub(crate) const MAX_DEPTH: u32 = 1 << 18;

thread_local! {
    static TOO_DEEP: Cell<Option<u32>> = const { Cell::new(None) };
}

/// The line at which the tree of this thread's last [`parse`] passes [`MAX_DEPTH`], the reason
/// for its `None`; `None` when the budget is.
pub(crate) fn too_deep_line() -> Option<u32> {
    TOO_DEEP.get()
}

/// The line of a node below [`MAX_DEPTH`] levels. A node of `n` bytes has less than `32 * (n + 1)`
/// levels (the most of any grammar here is 15 for each byte, in PowerShell), so only the large
/// nodes are opened, and none of a file of less than 9 KB.
fn find_too_deep(root: Node<'_>) -> Option<u32> {
    let mut stack = vec![(root, 1)];
    let mut kids = Vec::new();
    while let Some((n, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Some(n.start_position().row + 1);
        }
        let levels = 32 * (n.end_byte() as u64 - n.start_byte() as u64 + 1);
        if u64::from(depth) + levels > u64::from(MAX_DEPTH) {
            kids.clear();
            n.children(&mut kids);
            stack.extend(kids.iter().map(|&c| (c, depth + 1)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_parser_keeps_its_language() {
        let bash = arborist_grammars::bash::language();
        let json = arborist_grammars::json::language();
        for (lang, src) in [
            (bash, "cat <<E\nx\nE\n"),
            (bash, "f() { :; }\n"),
            (json, "[1]"),
            (bash, "a=1\n"),
        ] {
            assert_eq!(
                parse(src.as_bytes(), lang, |r| r.has_error()),
                Some(false),
                "{src}"
            );
            let held = PARSERS.with(|ps| ps.borrow().last().and_then(|(l, _)| *l));
            assert!(held.is_some_and(|h| std::ptr::eq(h, lang)));
        }
    }
}
