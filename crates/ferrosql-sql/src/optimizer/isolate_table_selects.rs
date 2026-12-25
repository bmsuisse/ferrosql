
use super::qualify_columns::is_table_pseudocolumn;
use super::schema::MappingSchema;
use super::scope::{Source, expr_error, traverse_scope};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::Name;

/// Wraps the schema's tables in `SELECT *` subqueries where a query reads several sources.
pub fn isolate_table_selects(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
) -> Result<NodeId, SqlglotError> {
    let pseudocolumns = schema.dialect.table_pseudocolumns;
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    for scope in order {
        let selected = scopes.selected_sources(ast, scope)?;
        if selected.0.len() == 1 {
            continue;
        }
        // A SELECT * wrapper hides the pseudocolumns of the table below
        if !pseudocolumns.is_empty()
            && scopes
                .columns(ast, scope)?
                .into_iter()
                .any(|column| is_table_pseudocolumn(ast, column, pseudocolumns))
        {
            continue;
        }
        for (_, (_, source)) in selected.0 {
            let Source::Table(source) = source else {
                continue;
            };
            let Some(parent) = ast[source].parent else {
                continue;
            };
            if schema.column_names(ast, source, false)?.is_empty()
                || ast.is(parent, Kind::Subquery)
                || ast[parent]
                    .parent
                    .is_some_and(|above| ast.is(above, Kind::Table))
            {
                continue;
            }
            if ast.alias(source).is_empty() {
                return Err(SqlglotError::Optimize(
                    "Tables require an alias. Run qualify_tables optimization.".to_owned(),
                ));
            }
            let alias = ast.alias(source).to_owned();
            let name = ast.alias_or_name(source).to_owned();
            let table = ast
                .alias_(source, Some(Name::Str(&name)), Some(&[]), None, true)
                .map_err(expr_error)?;
            let star = ast.create(Kind::Star, []);
            let select = ast.create(Kind::Select, [("expressions", Value::from(vec![star]))]);
            let select = ast.from_(select, table, false);
            let subquery = ast
                .subquery(select, Some(Name::Str(&alias)), false)
                .map_err(expr_error)?;
            ast.replace(source, subquery);
        }
    }
    Ok(expression)
}
