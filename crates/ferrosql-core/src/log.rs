//! What sqlglot writes to its `logger`: kept per thread until the caller takes it.

use std::cell::RefCell;

use crate::ast::Kind;

/// The module whose `logger` sqlglot calls, and how.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// `parser.logger.warning`
    ParserWarning,
    /// `parser.logger.error`
    ParserError,
    /// `generator.logger.warning`
    GeneratorWarning,
    /// `logger.warning` of `optimizer/scope.py`; the message is the SQL of a node of this kind
    ScopeWarning(Kind),
    /// `logger.info` of `expressions/builders.py`
    BuilderInfo,
}

/// A caller that never takes the records must not make them grow for ever.
const MAX_RECORDS: usize = 1000;

thread_local! {
    static RECORDS: RefCell<Vec<(Source, String)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn log(source: Source, message: impl Into<String>) {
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
