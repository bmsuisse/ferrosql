//! Records argument mutations so they can be reverted.

use crate::ast::{Ast, NodeId, Value};

/// One recorded argument mutation: node, argument, value before the mutation.
pub type JournalEntry = (NodeId, &'static str, Value);
pub type Journal = Vec<JournalEntry>;

/// Records the value of an argument that is about to change.
///
/// ```
/// use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
/// use ferrosql_core::optimizer::journal::{Journal, revert};
///
/// let dialect = ferrosql_core::dialects::Dialect::get_or_raise("")?;
/// let sql = "WITH y AS (SELECT a FROM x) SELECT a FROM z";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let mut journal = Journal::new();
/// eliminate_ctes(&mut ast, root, Some(&mut journal))?;
/// revert(&mut ast, &mut journal, 0);
/// assert_eq!(dialect.generate(&mut ast, root, Default::default())?, sql);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/journal.py::record
pub fn record(journal: &mut Journal, ast: &Ast, node: NodeId, arg_key: &'static str) {
    journal.push((node, arg_key, ast.get(node, arg_key).clone()));
}

/// Restores every argument recorded from `start` onwards, newest first, and drops those entries.
// py: optimizer/journal.py::revert
pub fn revert(ast: &mut Ast, journal: &mut Journal, start: usize) {
    for (node, arg_key, value) in journal.drain(start.min(journal.len())..).rev() {
        ast.set(node, arg_key, value);
    }
}
