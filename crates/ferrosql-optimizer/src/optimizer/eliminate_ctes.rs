//! Removes CTEs that nothing references.

use ferrosql_sql::trie::FastMap as HashMap;

use super::journal::{Journal, record};

use super::scope::{ScopeType, Source, build_scope};
use crate::ast::{Ast, NodeId};
use crate::errors::SqlglotError;

/// Removes unused CTEs.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let (mut ast, root) = dialect.parse_one("WITH y AS (SELECT a FROM x) SELECT a FROM z", Default::default())?;
/// let root = eliminate_ctes(&mut ast, root, None)?;
/// assert_eq!(dialect.generate(&mut ast, root, Default::default())?, "SELECT a FROM z");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/eliminate_ctes.py::eliminate_ctes
pub fn eliminate_ctes(
    ast: &mut Ast,
    expression: NodeId,
    mut journal: Option<&mut Journal>,
) -> Result<NodeId, SqlglotError> {
    let Some((mut scopes, root)) = build_scope(ast, expression)? else {
        return Ok(expression);
    };
    let mut ref_count: HashMap<Source, isize> = scopes
        .ref_count(ast, root)?
        .into_iter()
        .map(|(source, count)| (source, count as isize))
        .collect();
    // In reverse, so that chains of unused CTEs go
    for scope in scopes.traverse(root).into_iter().rev() {
        if scopes[scope].scope_type != ScopeType::Cte
            || ref_count.get(&Source::Scope(scope)).copied().unwrap_or(0) > 0
        {
            continue;
        }
        let Some(cte) = ast[scopes[scope].expression].parent else {
            continue;
        };
        let with = ast[cte].parent;
        if let (Some(journal), Some(with)) = (journal.as_deref_mut(), with) {
            record(journal, ast, with, "expressions");
        }
        ast.pop(cte);
        if let Some(with) = with
            && ast.expressions(with).is_empty()
        {
            if let (Some(journal), Some(parent)) = (journal.as_deref_mut(), ast[with].parent) {
                record(journal, ast, parent, "with_");
            }
            ast.pop(with);
        }
        // Drop this CTE's direct references, including tables passed to functions.
        let selected = scopes
            .selected_sources(ast, scope)?
            .0
            .into_iter()
            .map(|(_, (_, source))| source);
        let arguments = scopes
            .table_argument_sources(ast, scope)
            .into_iter()
            .map(|(_, source)| source);
        let semi_anti = scopes
            .semi_anti_sources(ast, scope)
            .into_iter()
            .map(|(_, source)| source);
        for source in selected.chain(arguments).chain(semi_anti) {
            if let Source::Scope(_) = source {
                *ref_count.entry(source).or_default() -= 1;
            }
        }
    }
    Ok(expression)
}
