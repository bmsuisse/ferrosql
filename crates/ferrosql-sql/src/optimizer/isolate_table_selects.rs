use super::qualify_columns::{QualifiedScopes, is_table_pseudocolumn};
use super::schema::MappingSchema;
use super::scope::{Source, expr_error, traverse_scope};
use crate::ast::{Ast, Kind, NodeId};
use crate::errors::SqlglotError;
use crate::expressions::Name;

/// Wraps the schema's tables in `SELECT *` subqueries where a query reads several sources.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::isolate_table_selects::isolate_table_selects;
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
///
/// let columns = || Mapping::from_iter([("a", "INT".into())]);
/// let tables = Mapping::from_iter([("x", columns()), ("y", columns())]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let sql = "SELECT * FROM x AS x, y AS y";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// isolate_table_selects(&mut ast, root, &mut schema)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT * FROM (SELECT * FROM x AS x) AS x, (SELECT * FROM y AS y) AS y");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/isolate_table_selects.py::isolate_table_selects
pub fn isolate_table_selects(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
) -> Result<NodeId, SqlglotError> {
    Ok(isolate_table_selects_with_scopes(ast, expression, schema, None)?.0)
}

pub(crate) fn isolate_table_selects_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    prebuilt: Option<QualifiedScopes>,
) -> Result<(NodeId, Option<QualifiedScopes>), SqlglotError> {
    let pseudocolumns = schema.dialect.table_pseudocolumns;
    let (mut scopes, order) = match prebuilt {
        Some(pair) => pair,
        None => traverse_scope(ast, expression)?,
    };
    let mut mutated = false;
    for &scope in &order {
        if scopes.ensure_selected_sources(ast, scope)?.0.len() == 1 {
            continue;
        }
        let selected = scopes.selected_sources(ast, scope)?;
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
            if !schema.has_columns(ast, source)?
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
            let star = make!(ast, Kind::Star);
            let select = make!(ast, Kind::Select, expressions = vec![star]);
            let select = ast.from_(select, table, false);
            let subquery = ast
                .subquery(select, Some(Name::Str(&alias)), false)
                .map_err(expr_error)?;
            ast.replace(source, subquery);
            mutated = true;
        }
    }
    Ok((expression, (!mutated).then_some((scopes, order))))
}
