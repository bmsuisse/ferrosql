use super::isolate_table_selects::isolate_table_selects_with_scopes;
use super::normalize_identifiers::normalize_identifiers;
use super::qualify_columns::{
    self, qualify_columns_with_prebuilt, quote_identifiers, validate_qualify_columns,
    validate_qualify_columns_with_scopes,
};
use super::qualify_tables::{self, qualify_tables_with_scopes};
use super::schema::MappingSchema;
use super::scope::{ScopeId, Scopes};
use crate::ast::{Ast, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;

/// The arguments of [`qualify`].
pub struct Options<'a> {
    pub tables: qualify_tables::Options<'a>,
    pub columns: qualify_columns::Options<'a>,
    pub isolate_tables: bool,
    pub qualify_columns: bool,
    pub validate_qualify_columns: bool,
    pub quote_identifiers: bool,
    /// Quote every identifier, not only those which need it.
    pub identify: bool,
    /// The source, to highlight a column in errors.
    pub sql: Option<&'a str>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            tables: qualify_tables::Options::default(),
            columns: qualify_columns::Options::default(),
            isolate_tables: false,
            qualify_columns: true,
            validate_qualify_columns: true,
            quote_identifiers: true,
            identify: true,
            sql: None,
        }
    }
}

/// Rewrites `expression` to have normalized and qualified tables and columns.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::qualify::{Options, qualify};
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
///
/// let tables = Mapping::from_iter([("tbl", Mapping::from_iter([("col", "INT".into())]))]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let (mut ast, root) = dialect.parse_one("SELECT col FROM tbl", Default::default())?;
/// let root = qualify(&mut ast, root, &dialect, &mut schema, Options::default())?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, r#"SELECT "tbl"."col" AS "col" FROM "tbl" AS "tbl""#);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/qualify.py::qualify
pub fn qualify(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Result<NodeId, SqlglotError> {
    Ok(qualify_with_scopes(ast, expression, dialect, schema, options)?.0)
}

#[doc(hidden)]
pub fn qualify_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Result<(NodeId, Option<(Scopes, ScopeId)>), SqlglotError> {
    let (expr, scopes) = qualify_returning_order(ast, expression, dialect, schema, options)?;
    let root = scopes.and_then(|(scopes, order)| {
        let root = *order.last()?;
        (scopes[root].parent.is_none() && scopes[root].expression == expr).then_some((scopes, root))
    });
    Ok((expr, root))
}

#[doc(hidden)]
pub type ScopeOrder = (Scopes, Vec<ScopeId>);

#[doc(hidden)]
pub fn qualify_returning_order(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    mut options: Options<'_>,
) -> Result<(NodeId, Option<ScopeOrder>), SqlglotError> {
    let tables = std::mem::take(&mut options.tables);
    let expression = normalize_identifiers(ast, expression, dialect, true);
    let (expression, reused) = qualify_tables_with_scopes(ast, expression, dialect, tables)?;
    qualify_rest_returning_order_with_scopes(ast, expression, dialect, schema, options, reused)
}

/// The steps of [`qualify`] up to the point where every table has been passed to `on_qualify`.
// py: optimizer/qualify.py::qualify
pub fn qualify_names(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    options: qualify_tables::Options<'_>,
) -> Result<NodeId, SqlglotError> {
    let expression = normalize_identifiers(ast, expression, dialect, true);
    qualify_tables_with_scopes(ast, expression, dialect, options).map(|(e, _)| e)
}

/// The steps of [`qualify`] after [`qualify_names`]; `options.tables` is not read.
// py: optimizer/qualify.py::qualify
pub fn qualify_rest(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Result<NodeId, SqlglotError> {
    Ok(
        qualify_rest_returning_order_with_scopes(ast, expression, dialect, schema, options, None)?
            .0,
    )
}

fn qualify_rest_returning_order_with_scopes(
    ast: &mut Ast,
    mut expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    options: Options<'_>,
    mut reused: Option<ScopeOrder>,
) -> Result<(NodeId, Option<ScopeOrder>), SqlglotError> {
    if options.isolate_tables {
        let (expr, next) = isolate_table_selects_with_scopes(ast, expression, schema, reused)?;
        expression = expr;
        reused = next;
    }
    if options.qualify_columns {
        let (expr, next) =
            qualify_columns_with_prebuilt(ast, expression, schema, options.columns, reused)?;
        expression = expr;
        reused = next;
    } else {
        reused = None;
    }
    if options.quote_identifiers {
        expression = quote_identifiers(ast, expression, dialect, options.identify);
    }
    if options.validate_qualify_columns {
        if let Some((ref mut scopes, ref order)) = reused {
            validate_qualify_columns_with_scopes(ast, expression, scopes, order, options.sql)?;
        } else {
            validate_qualify_columns(ast, expression, options.sql)?;
        }
    }
    let reused = reused.filter(|(scopes, order)| {
        order.last().is_some_and(|&root| {
            scopes[root].parent.is_none() && scopes[root].expression == expression
        })
    });
    Ok((expression, reused))
}
