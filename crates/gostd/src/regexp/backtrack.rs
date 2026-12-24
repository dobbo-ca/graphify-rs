//! Port of Go 1.27.4 regexp/backtrack.go: a backtracking search for small programs and short
//! inputs. A bit per (instruction, position) stops a second visit, so the time stays linear.
//! `longest` is always false (`Compile`, not `CompilePOSIX`).

use super::Regexp;
use super::exec::{context, index, step};
use super::syntax::{EmptyOp, InstOp, Prog};
use std::cell::Cell;

/// Go `maxBacktrackProg` (backtrack.go:32).
const MAX_BACKTRACK_PROG: usize = 500;
/// Go `maxBacktrackVector` (backtrack.go:33), in bits.
const MAX_BACKTRACK_VECTOR: usize = 256 * 1024;

/// Go `maxBitStateLen` (backtrack.go:64): inputs shorter than this are backtracked.
pub(super) fn max_bit_state_len(prog: &Prog) -> usize {
    if prog.inst.len() <= MAX_BACKTRACK_PROG {
        MAX_BACKTRACK_VECTOR / prog.inst.len()
    } else {
        0
    }
}

/// Go `job` (backtrack.go:25). For the second visit of a `Capture`, `pos` is the slot value to
/// put back.
struct Job {
    pc: u32,
    arg: bool,
    pos: isize,
}

/// The buffers of a search that the next search on this thread uses again (Go `bitStatePool`).
/// The bit vector keeps at most `MAX_BACKTRACK_VECTOR` bits.
#[derive(Default)]
struct Buffers {
    visited: Vec<u32>,
    jobs: Vec<Job>,
    cap: Vec<isize>,
}

thread_local! {
    static BUFFERS: Cell<Buffers> = Cell::default();
}

/// Go `bitState` (backtrack.go:40) with the input.
struct BitState<'a> {
    prog: &'a Prog,
    b: &'a [u8],
    visited: Vec<u32>,
    jobs: Vec<Job>,
    cap: Vec<isize>,
    matchcap: Vec<isize>,
}

impl BitState<'_> {
    /// Go `bitState.shouldVisit` (backtrack.go:126): whether `(pc, pos)` is new.
    fn should_visit(&mut self, pc: u32, pos: usize) -> bool {
        let n = pc as usize * (self.b.len() + 1) + pos;
        let (word, bit) = (&mut self.visited[n / 32], 1 << (n % 32));
        if *word & bit != 0 {
            return false;
        }
        *word |= bit;
        true
    }

    /// Go `bitState.push` (backtrack.go:137). With `arg` the job goes on with an earlier visit,
    /// so it is not checked.
    fn push(&mut self, pc: u32, pos: isize, arg: bool) {
        if self.prog.inst[pc as usize].op != InstOp::Fail
            && (arg || self.should_visit(pc, pos as usize))
        {
            self.jobs.push(Job { pc, arg, pos });
        }
    }

    /// Go `tryBacktrack` (backtrack.go:146): a search for a match that starts at `pos`. Go's
    /// `goto CheckAndLoop` is `continue` of the inner loop, and its `continue` is `break`.
    fn try_backtrack(&mut self, pos: usize) -> bool {
        let prog = self.prog;
        self.push(prog.start as u32, pos as isize, false);
        while let Some(Job {
            mut pc,
            mut arg,
            pos,
        }) = self.jobs.pop()
        {
            // A capture slot to put back can be -1; every other `pos` is a position.
            let old = pos;
            let mut pos = pos as usize;
            let mut check = false;
            loop {
                if check && !self.should_visit(pc, pos) {
                    break;
                }
                check = true;
                let i = &prog.inst[pc as usize];
                match i.op {
                    InstOp::Fail => panic!("unexpected InstFail"),
                    InstOp::Alt => {
                        // Not two pushes: that would stop a visit of `arg` from inside `out`.
                        if arg {
                            arg = false;
                            pc = i.arg;
                        } else {
                            self.push(pc, pos as isize, true);
                            pc = i.out;
                        }
                    }
                    InstOp::AltMatch => {
                        // One branch consumes runes; the other leads to the match.
                        if matches!(
                            prog.inst[i.out as usize].op,
                            InstOp::Rune | InstOp::Rune1 | InstOp::RuneAny | InstOp::RuneAnyNotNL
                        ) {
                            self.push(i.arg, pos as isize, false);
                            pc = i.arg;
                            pos = self.b.len();
                        } else {
                            // `out` is the match: non-greedy.
                            self.push(i.out, self.b.len() as isize, false);
                            pc = i.out;
                        }
                    }
                    InstOp::Rune | InstOp::Rune1 | InstOp::RuneAny | InstOp::RuneAnyNotNL => {
                        let (r, width) = step(self.b, pos);
                        let Some(r) = r else {
                            break;
                        };
                        let ok = match i.op {
                            InstOp::Rune => i.match_rune(r),
                            InstOp::Rune1 => r as u32 == i.rune[0],
                            InstOp::RuneAnyNotNL => r != '\n',
                            _ => true,
                        };
                        if !ok {
                            break;
                        }
                        pos += width;
                        pc = i.out;
                    }
                    InstOp::Capture => {
                        let slot = i.arg as usize;
                        if arg {
                            // `out` is done: put the old value back.
                            self.cap[slot] = old;
                            break;
                        }
                        if slot < self.cap.len() {
                            self.push(pc, self.cap[slot], true);
                            self.cap[slot] = pos as isize;
                        }
                        pc = i.out;
                    }
                    InstOp::EmptyWidth => {
                        if !context(self.b, pos).matches(EmptyOp(i.arg as u8)) {
                            break;
                        }
                        pc = i.out;
                    }
                    InstOp::Nop => pc = i.out,
                    InstOp::Match => {
                        // Leftmost-first: the first match of this start position is the one.
                        if self.cap.len() > 1 {
                            self.cap[1] = pos as isize;
                        }
                        self.matchcap.clone_from(&self.cap);
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Go `Regexp.backtrack` (backtrack.go:301): the same result as [`super::exec::find`].
pub(super) fn find(re: &Regexp, b: &[u8], mut pos: usize, ncap: usize) -> Option<Vec<isize>> {
    if re.cond == EmptyOp(!0) {
        // impossible
        return None;
    }
    let anchored = re.cond.0 & EmptyOp::BEGIN_TEXT.0 != 0;
    if anchored && pos != 0 {
        return None;
    }
    let Buffers {
        mut visited,
        mut jobs,
        mut cap,
    } = BUFFERS.take();
    visited.clear();
    visited.resize((re.prog.inst.len() * (b.len() + 1)).div_ceil(32), 0);
    jobs.clear();
    cap.clear();
    cap.resize(ncap, -1);
    let mut s = BitState {
        prog: &re.prog,
        b,
        visited,
        jobs,
        cap,
        matchcap: Vec::new(),
    };
    // Each start position in turn, the end of the text included. `visited` stays set, so no
    // work is done two times.
    let mut matched = false;
    while pos <= b.len() {
        if !anchored && !re.prefix.is_empty() {
            let Some(advance) = index(b, re.prefix.as_bytes(), pos) else {
                break;
            };
            pos += advance;
        }
        if ncap > 0 {
            s.cap[0] = pos as isize;
        }
        if s.try_backtrack(pos) {
            matched = true;
            break;
        }
        let width = step(b, pos).1;
        if anchored || width == 0 {
            break;
        }
        pos += width;
    }
    BUFFERS.set(Buffers {
        visited: s.visited,
        jobs: s.jobs,
        cap: s.cap,
    });
    matched.then_some(s.matchcap)
}

#[cfg(test)]
mod tests {
    use super::super::{Regexp, exec};

    /// The backtracker takes these searches, and it finds what the NFA machine finds: the same
    /// match and groups from each start position. The buffers of one search do not reach the next.
    #[test]
    fn matches_the_nfa_machine() {
        let patterns = [
            "",
            "a*?",
            "(a*)*b",
            "(?:a|ab)(c|bcd)(d*)",
            "(?m)^(a+)$",
            r"\b(é+)\b",
            "(?i)^k(b|c)*?d",
            r"a.c|a.*z\z",
            "x{0}[^a]+",
            "abc",
        ];
        let inputs: [&[u8]; 8] = [
            b"",
            b"abcd",
            b"aaab abc aaz",
            b"a\naa\n",
            "é éé kbcd KBCD".as_bytes(),
            b"\xffa\x80c",
            b"xxxxxxxxxxxxxxxxxxxxabc",
            b"abbbbbbbz",
        ];
        for p in patterns {
            let re = Regexp::compile(p).expect("pattern compiles");
            for b in inputs {
                assert!(b.len() < re.max_bit_state_len, "{p:?}");
                for pos in 0..=b.len() {
                    for ncap in [0, 2, re.prog.num_cap] {
                        assert_eq!(
                            super::find(&re, b, pos, ncap),
                            exec::find(&re, b, pos, ncap),
                            "{p:?} {b:?} from {pos}, {ncap} slots"
                        );
                    }
                }
            }
        }
    }
}
