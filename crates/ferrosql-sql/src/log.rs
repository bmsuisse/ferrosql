//! Log records the tree code writes, kept per thread until taken.

use std::cell::RefCell;

use crate::ast::Kind;

/// The module that logs a record, and how.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// A parser warning.
    ParserWarning,
    /// A parser error.
    ParserError,
    /// A generator warning.
    GeneratorWarning,
    /// A scope warning, whose message is the SQL of a node of this kind.
    ScopeWarning(Kind),
    /// A builder info record.
    BuilderInfo,
}

/// A caller that never takes the records must not make them grow for ever.
const MAX_RECORDS: usize = 1000;

thread_local! {
    static RECORDS: RefCell<Vec<(Source, String)>> = const { RefCell::new(Vec::new()) };
}

pub fn log(source: Source, message: impl Into<String>) {
    RECORDS.with_borrow_mut(|records| {
        if records.len() < MAX_RECORDS {
            records.push((source, message.into()));
        }
    });
}

/// The records of this thread since the last call.
pub fn take() -> Vec<(Source, String)> {
    RECORDS.take()
}

/// Runs `work` without its log records: the parser's and generator's warnings quote the SQL.
pub fn quietly<T>(work: impl FnOnce() -> T) -> T {
    /// Drops what was logged since, also when `work` panics, and puts the earlier records back.
    struct Restore(Vec<(Source, String)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            take();
            for (source, message) in self.0.drain(..) {
                log(source, message);
            }
        }
    }
    let _restore = Restore(take());
    work()
}

#[cfg(test)]
mod tests {
    use super::{Source, log, quietly, take};

    #[test]
    fn a_panic_leaves_no_quoted_sql_in_the_log() {
        take();
        log(Source::ParserError, "earlier");
        let caught = std::panic::catch_unwind(|| {
            quietly(|| {
                log(Source::ParserWarning, "SELECT 'secret'");
                panic!("partway");
            })
        });
        assert!(caught.is_err());
        assert_eq!(take(), [(Source::ParserError, "earlier".to_owned())]);
    }
}
