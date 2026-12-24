//! What sqlglot writes to its `logger`: kept per thread until the caller takes it.

use std::cell::RefCell;

/// The `logger` method sqlglot calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    Warning,
    Error,
}

/// A caller that never takes the records must not make them grow for ever.
const MAX_RECORDS: usize = 1000;

thread_local! {
    static RECORDS: RefCell<Vec<(Level, String)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn log(level: Level, message: impl Into<String>) {
    RECORDS.with_borrow_mut(|records| {
        if records.len() < MAX_RECORDS {
            records.push((level, message.into()));
        }
    });
}

/// The records of this thread since the last call.
pub fn take() -> Vec<(Level, String)> {
    RECORDS.take()
}
