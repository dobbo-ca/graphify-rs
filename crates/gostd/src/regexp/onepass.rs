//! Port of Go 1.27.4 regexp/onepass.go and `doOnePass` (exec.go): a program anchored at the start
//! of the text, where the next rune always selects the branch of each `Alt`, runs in one pass
//! with no thread list and no job stack.

use super::Regexp;
use super::exec::{LazyFlag, context, step};
use super::syntax::{EmptyOp, Flags, Inst, InstOp, Prog};
use crate::unicode::simple_fold;

/// Go `unicode.MaxRune`.
const MAX_RUNE: u32 = 0x10FFFF;

/// Go `onePassProg` and `onePassInst` (onepass.go:24,32). `next[pc]` is Go's `Next` field of
/// `inst[pc]`: the target for each rune pair of an `Alt`.
#[derive(Debug, Clone)]
pub(super) struct OnePass {
    inst: Vec<Inst>,
    next: Vec<Vec<u32>>,
    start: usize,
}

/// The literal that each match starts with, after the mandatory `\A`, and the pc after its last
/// rune instruction. Go `onePassPrefix` (onepass.go:42).
pub(super) fn prefix(p: &Prog) -> (String, u32) {
    let i = &p.inst[p.start];
    let empty = (String::new(), p.start as u32);
    if i.op != InstOp::EmptyWidth || i.arg as u8 & EmptyOp::BEGIN_TEXT.0 == 0 {
        return empty;
    }
    let mut pc = i.out;
    while p.inst[pc as usize].op == InstOp::Nop {
        pc = p.inst[pc as usize].out;
    }
    let mut i = &p.inst[pc as usize];
    let mut buf = String::new();
    while i.op() == InstOp::Rune
        && i.rune.len() == 1
        && i.arg as u16 & Flags::FOLD_CASE.0 == 0
        && i.rune[0] != 0xFFFD
    {
        buf.push(char::from_u32(i.rune[0]).unwrap_or('\u{FFFD}'));
        pc = i.out;
        i = &p.inst[pc as usize];
    }
    if buf.is_empty() {
        return empty;
    }
    (buf, pc)
}

/// Go `queueOnePass` (onepass.go:91): a sparse set that is also a queue.
struct Queue {
    sparse: Vec<u32>,
    dense: Vec<u32>,
    size: u32,
    next_index: u32,
}

impl Queue {
    fn new(n: usize) -> Queue {
        Queue {
            sparse: vec![0; n],
            dense: vec![0; n],
            size: 0,
            next_index: 0,
        }
    }

    fn next(&mut self) -> Option<u32> {
        if self.next_index >= self.size {
            return None;
        }
        self.next_index += 1;
        Some(self.dense[self.next_index as usize - 1])
    }

    fn clear(&mut self) {
        self.size = 0;
        self.next_index = 0;
    }

    fn contains(&self, u: u32) -> bool {
        self.sparse
            .get(u as usize)
            .is_some_and(|&s| s < self.size && self.dense[s as usize] == u)
    }

    fn insert(&mut self, u: u32) {
        if !self.contains(u) && (u as usize) < self.sparse.len() {
            self.sparse[u as usize] = self.size;
            self.dense[self.size as usize] = u;
            self.size += 1;
        }
    }
}

/// Go `mergeRuneSets` (onepass.go:146): two sorted lists of rune pairs as one, and the target of
/// each pair. `None` if the lists intersect.
fn merge_rune_sets(
    left: &[u32],
    right: &[u32],
    left_pc: u32,
    right_pc: u32,
) -> Option<(Vec<u32>, Vec<u32>)> {
    assert!(
        left.len().is_multiple_of(2) && right.len().is_multiple_of(2),
        "mergeRuneSets odd length []rune"
    );
    let (mut lx, mut rx) = (0, 0);
    let mut merged: Vec<u32> = Vec::new();
    let mut next = Vec::new();
    while lx < left.len() || rx < right.len() {
        let take_right = rx < right.len() && (lx >= left.len() || right[rx] < left[lx]);
        let (set, at, pc) = if take_right {
            (right, &mut rx, right_pc)
        } else {
            (left, &mut lx, left_pc)
        };
        if merged.last().is_some_and(|&hi| set[*at] <= hi) {
            return None;
        }
        merged.extend_from_slice(&set[*at..*at + 2]);
        *at += 2;
        next.push(pc);
    }
    Some((merged, next))
}

fn is_alt(op: InstOp) -> bool {
    matches!(op, InstOp::Alt | InstOp::AltMatch)
}

/// Go `onePassCopy` (onepass.go:222): a copy of the instructions, with the `Alt` idioms rewritten
/// that would else stop a one-pass program (`A:BC + B:DA => A:BC + B:CD` and
/// `A:BC + B:DC => A:DC + B:DC`).
fn copy(prog: &Prog) -> Vec<Inst> {
    let mut inst = prog.inst.clone();
    for pc in 0..inst.len() {
        if !is_alt(inst[pc].op) {
            continue;
        }
        // Go's pointers `p_A_Other` and `p_A_Alt`: whether each is the `arg` field of A.
        let target = |i: &Inst, arg: bool| if arg { i.arg } else { i.out };
        let mut alt_is_arg = true;
        // One target must be another Alt.
        if !is_alt(inst[target(&inst[pc], alt_is_arg) as usize].op) {
            alt_is_arg = false;
            if !is_alt(inst[target(&inst[pc], alt_is_arg) as usize].op) {
                continue;
            }
        }
        let other = target(&inst[pc], !alt_is_arg);
        // Both legs point to Alts: too complicated.
        if is_alt(inst[other as usize].op) {
            continue;
        }
        let b = target(&inst[pc], alt_is_arg) as usize;
        // Go's `instAlt` is a copy of B from before the patch.
        let (out, arg) = (inst[b].out, inst[b].arg);
        // Whether `p_B_Alt` is the `arg` field of B.
        let b_alt_is_arg = out != pc as u32 && arg == pc as u32;
        // A simple empty transition loop.
        if out == pc as u32 || arg == pc as u32 {
            if b_alt_is_arg {
                inst[b].arg = other;
            } else {
                inst[b].out = other;
            }
        }
        // An empty transition to a common target.
        if other == target(&inst[b], b_alt_is_arg) {
            let to = target(&inst[b], !b_alt_is_arg);
            if alt_is_arg {
                inst[pc].arg = to;
            } else {
                inst[pc].out = to;
            }
        }
    }
    inst
}

/// The state of `makeOnePass`.
struct Builder {
    p: OnePass,
    inst_queue: Queue,
    visit_queue: Queue,
    /// Go `m`: whether the match is reachable from `pc` with no input.
    matches: Vec<bool>,
    /// Go `onePassRunes`: the runes that can come next at `pc`.
    runes: Vec<Vec<u32>>,
}

impl Builder {
    /// Go's `check` (onepass.go:318): whether the paths from `pc` are unambiguous. It rewrites
    /// each `Alt` to a dispatch on the next rune.
    fn check(&mut self, pc: u32) -> bool {
        if self.visit_queue.contains(pc) {
            return true;
        }
        self.visit_queue.insert(pc);
        let at = pc as usize;
        let (op, out, arg) = {
            let i = &self.p.inst[at];
            (i.op, i.out, i.arg)
        };
        match op {
            InstOp::Alt | InstOp::AltMatch => {
                let ok = self.check(out) && self.check(arg);
                let (mut out, mut arg) = (out, arg);
                let mut match_out = self.matches[out as usize];
                let match_arg = self.matches[arg as usize];
                // Paths to the match with no input.
                if match_out && match_arg {
                    return false;
                }
                // The match on empty input goes in `out`.
                if match_arg {
                    std::mem::swap(&mut out, &mut arg);
                    (self.p.inst[at].out, self.p.inst[at].arg) = (out, arg);
                    match_out = true;
                }
                if match_out {
                    self.matches[at] = true;
                    self.p.inst[at].op = InstOp::AltMatch;
                }
                // A dispatch on the two legs.
                let Some((runes, next)) = merge_rune_sets(
                    &self.runes[out as usize],
                    &self.runes[arg as usize],
                    out,
                    arg,
                ) else {
                    self.runes[at] = Vec::new();
                    return false;
                };
                self.runes[at] = runes;
                self.p.next[at] = next;
                ok
            }
            InstOp::Capture | InstOp::Nop | InstOp::EmptyWidth => {
                let ok = self.check(out);
                self.matches[at] = self.matches[out as usize];
                // Pass the runes back through these.
                self.runes[at] = self.runes[out as usize].clone();
                ok
            }
            InstOp::Match | InstOp::Fail => {
                self.matches[at] = op == InstOp::Match;
                true
            }
            InstOp::Rune | InstOp::Rune1 | InstOp::RuneAny | InstOp::RuneAnyNotNL => {
                self.matches[at] = false;
                if !self.p.next[at].is_empty() {
                    return true;
                }
                self.inst_queue.insert(out);
                let i = &self.p.inst[at];
                let fold = i.arg as u16 & Flags::FOLD_CASE.0 != 0;
                let runes = match op {
                    InstOp::RuneAny => vec![0, MAX_RUNE],
                    InstOp::RuneAnyNotNL => {
                        vec![0, '\n' as u32 - 1, '\n' as u32 + 1, MAX_RUNE]
                    }
                    InstOp::Rune if i.rune.is_empty() => {
                        self.runes[at] = Vec::new();
                        self.p.next[at] = vec![out];
                        return true;
                    }
                    // The case folds of one rune.
                    InstOp::Rune | InstOp::Rune1 if fold && i.rune.len() == 1 => {
                        let r0 = i.rune[0];
                        let fold_rune = |r| char::from_u32(r).map_or(r, |c| simple_fold(c) as u32);
                        let mut runes = vec![r0, r0];
                        let mut r1 = fold_rune(r0);
                        while r1 != r0 {
                            runes.extend([r1, r1]);
                            r1 = fold_rune(r1);
                        }
                        runes.sort_unstable();
                        runes
                    }
                    InstOp::Rune1 => vec![i.rune[0], i.rune[0]],
                    _ => i.rune.to_vec(),
                };
                self.p.next[at] = vec![out; runes.len() / 2 + 1];
                self.runes[at] = runes;
                if op == InstOp::Rune1 {
                    self.p.inst[at].op = InstOp::Rune;
                }
                true
            }
        }
    }
}

/// Go `compileOnePass` (onepass.go:454) with `makeOnePass` and `cleanupOnePass`: the one-pass
/// program of `prog`, `None` if at some `Alt` the next rune does not select the branch.
pub(super) fn compile(prog: &Prog) -> Option<OnePass> {
    let begin_text = EmptyOp::BEGIN_TEXT.0;
    // A one-pass program is anchored.
    if prog.start == 0
        || prog.inst[prog.start].op != InstOp::EmptyWidth
        || prog.inst[prog.start].arg as u8 & begin_text != begin_text
    {
        return None;
    }
    // With alternates, each instruction that leads to the match must be `\z`, and a match on
    // empty text must be `$`.
    let has_alt = prog.inst.iter().any(|i| is_alt(i.op));
    for i in &prog.inst {
        let out_match = prog.inst[i.out as usize].op == InstOp::Match;
        match i.op {
            InstOp::Alt | InstOp::AltMatch => {
                if out_match || prog.inst[i.arg as usize].op == InstOp::Match {
                    return None;
                }
            }
            InstOp::EmptyWidth => {
                if out_match && i.arg as u8 & EmptyOp::END_TEXT.0 == 0 {
                    return None;
                }
            }
            _ => {
                if out_match && has_alt {
                    return None;
                }
            }
        }
    }
    // A very long program is not worth the check.
    let n = prog.inst.len();
    if n >= 1000 {
        return None;
    }
    let mut b = Builder {
        p: OnePass {
            inst: copy(prog),
            next: vec![Vec::new(); n],
            start: prog.start,
        },
        inst_queue: Queue::new(n),
        visit_queue: Queue::new(n),
        matches: vec![false; n],
        runes: vec![Vec::new(); n],
    };
    b.inst_queue.clear();
    b.inst_queue.insert(prog.start as u32);
    while let Some(pc) = b.inst_queue.next() {
        b.visit_queue.clear();
        if !b.check(pc) {
            return None;
        }
    }
    let mut p = b.p;
    for (i, runes) in p.inst.iter_mut().zip(b.runes) {
        i.rune = runes.into();
    }
    // Restore the single-rune and any-rune instructions, which have their own cases.
    for (i, orig) in p.inst.iter_mut().zip(&prog.inst) {
        if matches!(
            orig.op,
            InstOp::Rune1 | InstOp::RuneAny | InstOp::RuneAnyNotNL
        ) {
            *i = orig.clone();
        }
    }
    Some(p)
}

/// Go `onePassNext` (onepass.go:72): the instruction that follows the `Alt` at `pc` on the rune
/// `r`.
fn one_pass_next(p: &OnePass, pc: usize, r: Option<char>) -> u32 {
    let i = &p.inst[pc];
    if let Some(n) = r.and_then(|r| i.match_rune_pos(r)) {
        return p.next[pc][n];
    }
    if i.op == InstOp::AltMatch {
        return i.out;
    }
    0
}

/// Go `Regexp.doOnePass` (exec.go): the same result as [`super::exec::find`].
pub(super) fn find(
    re: &Regexp,
    p: &OnePass,
    b: &[u8],
    mut pos: usize,
    ncap: usize,
) -> Option<Vec<isize>> {
    if re.cond == EmptyOp(!0) {
        // impossible
        return None;
    }
    let mut matchcap = vec![-1; ncap];
    let (mut r, mut width) = step(b, pos);
    let (mut r1, mut width1) = (None, 0);
    if r.is_some() {
        (r1, width1) = step(b, pos + width);
    }
    let mut flag = if pos == 0 {
        LazyFlag(None, r)
    } else {
        context(b, pos)
    };
    let mut pc = p.start;
    // Skip over a literal prefix.
    if pos == 0 && !re.prefix.is_empty() && flag.matches(EmptyOp(p.inst[pc].arg as u8)) {
        if !b.starts_with(re.prefix.as_bytes()) {
            return None;
        }
        pos += re.prefix.len();
        (r, width) = step(b, pos);
        (r1, width1) = step(b, pos + width);
        flag = context(b, pos);
        pc = re.prefix_end as usize;
    }
    loop {
        let at = pc;
        let i = &p.inst[at];
        pc = i.out as usize;
        match i.op {
            InstOp::Match => {
                if ncap > 0 {
                    matchcap[0] = 0;
                    matchcap[1] = pos as isize;
                }
                return Some(matchcap);
            }
            InstOp::Rune => {
                if !r.is_some_and(|r| i.match_rune(r)) {
                    return None;
                }
            }
            InstOp::Rune1 => {
                if r.is_none_or(|r| r as u32 != i.rune[0]) {
                    return None;
                }
            }
            InstOp::RuneAny => {}
            InstOp::RuneAnyNotNL => {
                if r == Some('\n') {
                    return None;
                }
            }
            // The next rune selects the branch.
            InstOp::Alt | InstOp::AltMatch => {
                pc = one_pass_next(p, at, r) as usize;
                continue;
            }
            InstOp::Fail => return None,
            InstOp::Nop => continue,
            InstOp::EmptyWidth => {
                if !flag.matches(EmptyOp(i.arg as u8)) {
                    return None;
                }
                continue;
            }
            InstOp::Capture => {
                if (i.arg as usize) < ncap {
                    matchcap[i.arg as usize] = pos as isize;
                }
                continue;
            }
        }
        if width == 0 {
            return None;
        }
        flag = LazyFlag(r, r1);
        pos += width;
        (r, width) = (r1, width1);
        if r.is_some() {
            (r1, width1) = step(b, pos + width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Regexp, exec, syntax};
    use super::compile;

    /// Go `onePassTests` (onepass_test.go).
    #[test]
    fn test_compile_one_pass() {
        let long = format!("^l{}ng$", "o".repeat(2 << 8));
        let rows: &[(&str, bool)] = &[
            (r"^(?:a|(?:a*))$", false),
            (r"^(?:(a)|(?:a*))$", false),
            (r"^(?:(?:(?:.(?:$))?))$", true),
            (r"^abcd$", true),
            (r"^abcd", true),
            (r"^(?:(?:a{0,})*?)$", false),
            (r"^(?:(?:a+)*)$", true),
            (r"^(?:(?:a|(?:aa)))$", true),
            (r"^(?:[^\s\S])$", true),
            (r"^(?:(?:a{3,4}){0,})$", false),
            (r"^(?:(?:(?:a*)+))$", true),
            (r"^[a-c]+$", true),
            (r"^[a-c]*$", true),
            (r"^(?:a*)$", true),
            (r"^(?:(?:aa)|a)$", true),
            (r"^[a-c]*", false),
            (r"^...$", true),
            (r"^...", true),
            (r"^(?:a|(?:aa))$", true),
            (r"^a((b))c$", true),
            (r"^a.[l-nA-Cg-j]?e$", true),
            (r"^a((b))$", true),
            (r"^a(?:(b)|(c))c$", true),
            (r"^a(?:(b*)|(c))c$", false),
            (r"^a(?:b|c)$", true),
            (r"^a(?:b?|c)$", true),
            (r"^a(?:b?|c?)$", false),
            (r"^a(?:b?|c+)$", true),
            (r"^a(?:b+|(bc))d$", false),
            (r"^a(?:bc)+$", true),
            (r"^a(?:[bcd])+$", true),
            (r"^a((?:[bcd])+)$", true),
            (r"^a(:?b|c)*d$", true),
            (r"^.bc(d|e)*$", true),
            (r"^(?:(?:aa)|.)$", false),
            (r"^(?:(?:a{1,2}){1,2})$", false),
            (&long, true),
        ];
        for &(re, is_one_pass) in rows {
            let parsed = syntax::parse(re, syntax::Flags::PERL).expect("parses");
            let prog = syntax::compile(&parsed.simplify()).expect("compiles");
            assert_eq!(compile(&prog).is_some(), is_one_pass, "{re:?}");
        }
    }

    /// Go `TestRunOnePass` (golang.org/issue/11905), then the onepass engine against the NFA
    /// machine: the same match and groups from each start position.
    #[test]
    fn matches_the_nfa_machine() {
        assert!(
            Regexp::must_compile(r"^a(/b+(#c+)*)*$").match_string("a/b#c"),
            "Go issue 11905"
        );
        let patterns = [
            r"^a(/b+(#c+)*)*$",
            "^abcd$",
            "^abcd",
            "^[a-c]+$",
            "^...",
            "^a(?:(b)|(c))c$",
            "^a(?:b?|c+)$",
            "(?i)^k(?:é|b)*$",
            r"^(\w+)\s+(\S*)$",
            "(?i)^straße",
            "^(?s:.)x(?-s:.)$",
            r"^é\b.*$",
        ];
        let inputs: [&[u8]; 12] = [
            b"",
            b"a",
            b"abcd",
            b"abcde",
            b"abc",
            b"acc",
            b"a/bb#cc/b",
            "KéBbé".as_bytes(),
            "STRAẞE!".as_bytes(),
            b"foo  bar",
            b"\nx\xff",
            "é x".as_bytes(),
        ];
        for p in patterns {
            let re = Regexp::compile(p).expect("pattern compiles");
            let one = re.one_pass.as_ref().unwrap_or_else(|| panic!("{p:?}"));
            // The NFA machine searches for a prefix that does not follow `\A`.
            let mut nfa = re.clone();
            nfa.prefix.clear();
            nfa.prefix_rune = None;
            for b in inputs {
                for pos in 0..=b.len() {
                    for ncap in [0, 2, re.prog.num_cap] {
                        assert_eq!(
                            super::find(&re, one, b, pos, ncap),
                            exec::find(&nfa, b, pos, ncap),
                            "{p:?} {b:?} from {pos}, {ncap} slots"
                        );
                    }
                }
            }
        }
    }
}
