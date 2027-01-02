//! The optimizer pipeline: the rule order and the `optimize` entry point.

use super::annotate_types::annotate_types;
use super::canonicalize::canonicalize;
use super::eliminate_ctes::eliminate_ctes;
use super::eliminate_joins::eliminate_typed_joins;
use super::eliminate_subqueries::eliminate_subqueries;
use super::isolate_table_selects::isolate_table_selects;
use super::merge_subqueries::{self, merge_subqueries};
use super::normalize::{MAX_DISTANCE, normalize};
use super::normalize_identifiers::normalize_identifiers;
use super::optimize_joins::optimize_joins;
use super::pushdown_predicates::pushdown_predicates;
use super::pushdown_projections::pushdown_projections_with_scopes;
use super::qualify::{self, qualify_returning_order};
use super::qualify_columns::{self, qualify_columns, quote_identifiers};
use super::qualify_tables::{self, qualify_tables};
use super::schema::MappingSchema;
use super::scope::{ScopeId, Scopes};
use super::simplify::simplify;
use super::unnest_subqueries::unnest_subqueries;
use crate::ast::{Ast, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;

/// A rule `optimize` can run: the functions of the optimizer which rewrite a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Qualify,
    PushdownProjections,
    Normalize,
    UnnestSubqueries,
    PushdownPredicates,
    OptimizeJoins,
    EliminateSubqueries,
    MergeSubqueries,
    EliminateJoins,
    EliminateCtes,
    QuoteIdentifiers,
    AnnotateTypes,
    Canonicalize,
    Simplify,
    QualifyTables,
    QualifyColumns,
    IsolateTableSelects,
    NormalizeIdentifiers,
}

impl Rule {
    /// Looks up a rule by the name of its function.
    pub fn from_name(name: &str) -> Option<Self> {
        let names = [
            ("qualify", Self::Qualify),
            ("pushdown_projections", Self::PushdownProjections),
            ("normalize", Self::Normalize),
            ("unnest_subqueries", Self::UnnestSubqueries),
            ("pushdown_predicates", Self::PushdownPredicates),
            ("optimize_joins", Self::OptimizeJoins),
            ("eliminate_subqueries", Self::EliminateSubqueries),
            ("merge_subqueries", Self::MergeSubqueries),
            ("eliminate_joins", Self::EliminateJoins),
            ("eliminate_ctes", Self::EliminateCtes),
            ("quote_identifiers", Self::QuoteIdentifiers),
            ("annotate_types", Self::AnnotateTypes),
            ("canonicalize", Self::Canonicalize),
            ("simplify", Self::Simplify),
            ("qualify_tables", Self::QualifyTables),
            ("qualify_columns", Self::QualifyColumns),
            ("isolate_table_selects", Self::IsolateTableSelects),
            ("normalize_identifiers", Self::NormalizeIdentifiers),
        ];
        let found = names.into_iter().find(|(known, _)| *known == name);
        found.map(|(_, rule)| rule)
    }
}

// py: optimizer/optimizer.py::RULES
/// The default rules, in order.
pub const RULES: [Rule; 14] = [
    Rule::Qualify,
    Rule::PushdownProjections,
    Rule::Normalize,
    Rule::UnnestSubqueries,
    Rule::PushdownPredicates,
    Rule::OptimizeJoins,
    Rule::EliminateSubqueries,
    Rule::MergeSubqueries,
    Rule::EliminateJoins,
    Rule::EliminateCtes,
    Rule::QuoteIdentifiers,
    Rule::AnnotateTypes,
    Rule::Canonicalize,
    Rule::Simplify,
];

/// The arguments of `optimize`, with their defaults.
#[non_exhaustive]
pub struct Options<'a> {
    pub db: Option<&'a str>,
    pub catalog: Option<&'a str>,
    pub rules: &'a [Rule],
    /// The source, to highlight a column in errors.
    pub sql: Option<&'a str>,
    pub isolate_tables: bool,
    /// Whether `qualify` quotes identifiers itself.
    pub quote_identifiers: bool,
    /// Quote every identifier, not only those which need it.
    pub identify: bool,
    pub validate_qualify_columns: bool,
    pub leave_tables_isolated: bool,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            db: None,
            catalog: None,
            rules: &RULES,
            sql: None,
            isolate_tables: true,
            quote_identifiers: false,
            identify: true,
            validate_qualify_columns: true,
            leave_tables_isolated: false,
        }
    }
}

/// Rewrites a tree into an optimized form. `copy` the tree first to keep the input.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::{Options, optimize};
/// use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
///
/// let tables = Mapping::from_iter([("x", Mapping::from_iter([("a", "INT".into())]))]);
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;
/// let (mut ast, root) = dialect.parse_one("SELECT a FROM (SELECT * FROM x) AS y", Default::default())?;
/// let root = optimize(&mut ast, root, &dialect, &mut schema, Options::default())?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, r#"SELECT "x"."a" AS "a" FROM "x" AS "x""#);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/optimizer.py::optimize
pub fn optimize(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    schema: &mut MappingSchema,
    options: Options<'_>,
) -> Result<NodeId, SqlglotError> {
    let tables = || qualify_tables::Options {
        db: options.db,
        catalog: options.catalog,
        ..qualify_tables::Options::default()
    };
    let mut expression = expression;
    let mut pending_scopes: Option<(Scopes, Vec<ScopeId>)> = None;
    for (idx, &rule) in options.rules.iter().enumerate() {
        let reused_in = if rule == Rule::PushdownProjections {
            pending_scopes.take()
        } else {
            pending_scopes = None;
            None
        };
        expression = match rule {
            Rule::Qualify => {
                let arguments = qualify::Options {
                    tables: tables(),
                    isolate_tables: options.isolate_tables,
                    validate_qualify_columns: options.validate_qualify_columns,
                    quote_identifiers: options.quote_identifiers,
                    identify: options.identify,
                    sql: options.sql,
                    ..qualify::Options::default()
                };
                let (expr, reused) =
                    qualify_returning_order(ast, expression, dialect, schema, arguments)?;
                if options.rules.get(idx + 1) == Some(&Rule::PushdownProjections) {
                    pending_scopes = reused;
                }
                expr
            }
            Rule::PushdownProjections => {
                pushdown_projections_with_scopes(ast, expression, None, reused_in)?
            }
            Rule::Normalize => normalize(ast, expression, false, MAX_DISTANCE)?,
            Rule::UnnestSubqueries => unnest_subqueries(ast, expression)?,
            Rule::PushdownPredicates => pushdown_predicates(ast, expression, dialect)?,
            Rule::OptimizeJoins => optimize_joins(ast, expression)?,
            Rule::EliminateSubqueries => eliminate_subqueries(ast, expression)?,
            Rule::MergeSubqueries => {
                let arguments = merge_subqueries::Options {
                    leave_tables_isolated: options.leave_tables_isolated,
                    ..merge_subqueries::Options::default()
                };
                merge_subqueries(ast, expression, arguments)?
            }
            Rule::EliminateJoins => eliminate_typed_joins(ast, expression, Some(&mut *schema))?,
            Rule::EliminateCtes => eliminate_ctes(ast, expression, None)?,
            Rule::QuoteIdentifiers => quote_identifiers(ast, expression, dialect, options.identify),
            Rule::AnnotateTypes => annotate_types(ast, expression, schema, true)?,
            Rule::Canonicalize => canonicalize(ast, expression, dialect)?,
            Rule::Simplify => simplify(ast, expression, false, false, dialect)?,
            Rule::QualifyTables => qualify_tables(ast, expression, dialect, tables())?,
            Rule::QualifyColumns => {
                let arguments = qualify_columns::Options::default();
                qualify_columns(ast, expression, schema, arguments)?
            }
            Rule::IsolateTableSelects => isolate_table_selects(ast, expression, schema)?,
            Rule::NormalizeIdentifiers => normalize_identifiers(ast, expression, dialect, false),
        };
    }
    Ok(expression)
}
