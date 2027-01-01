//! The time limit of the tool call on this thread. Only the HTTP server sets one (#1024): a loop
//! that a network client can make long asks [`passed`] and stops, and the caller asks [`cut`]
//! and drops the partial result.

use std::cell::Cell;
use std::time::Instant;

thread_local!(static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) });
thread_local!(static CUT: Cell<bool> = const { Cell::new(false) });

/// Sets the limit of this thread; `None` takes it off.
pub(crate) fn set(at: Option<Instant>) {
    DEADLINE.set(at);
    CUT.set(false);
}

/// Whether the limit is over. A `true` answer stops the loop that asked.
pub(crate) fn passed() -> bool {
    let passed = DEADLINE.get().is_some_and(|at| Instant::now() >= at);
    if passed {
        CUT.set(true);
    }
    passed
}

/// Whether a loop stopped, so that its result is partial. A call that only waited for `gh` or a
/// load has a whole answer, however long it took.
pub(crate) fn cut() -> bool {
    CUT.get()
}
