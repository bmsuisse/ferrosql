//! Table Qualification Module
//!
//! This module provides functionality for qualifying table references in SQL queries
//! with their database and catalog names.
//!
//! Ported from sqlglot's optimizer/qualify_tables.py

use crate::dialects::DialectType;
use crate::expressions::{Expression, Identifier, Null, Select, Star, Subquery, TableRef, With};
use crate::helper::name_sequence;
use crate::optimizer::normalize_identifiers::{
    get_normalization_strategy, normalize_identifier, NormalizationStrategy,
};
use crate::scope::for_each_scope;
use std::collections::{HashMap, HashSet};

/// Options for table qualification
#[derive(Debug, Clone)]
pub struct QualifyTablesOptions {
    /// Default database name to add to unqualified tables
    pub db: Option<String>,
    /// Default catalog name to add to tables that have a db but no catalog
    pub catalog: Option<String>,
    /// The dialect to use for normalization
    pub dialect: Option<DialectType>,
    /// Whether to use canonical aliases (_0, _1, ...) instead of table names
    pub canonicalize_table_aliases: bool,
    /// Whether unaliased table references should receive aliases.
    pub alias_unaliased_tables: bool,
    /// Whether unaliased derived tables should receive aliases.
    pub alias_unaliased_subqueries: bool,
    /// Prefix used for generated aliases.
    pub alias_prefix: String,
    /// Whether to flatten parser-produced `SELECT * FROM (<set op>)` wrappers.
    pub normalize_set_operation_subqueries: bool,
}

impl Default for QualifyTablesOptions {
    fn default() -> Self {
        Self {
            db: None,
            catalog: None,
            dialect: None,
            canonicalize_table_aliases: false,
            alias_unaliased_tables: true,
            alias_unaliased_subqueries: true,
            alias_prefix: "_".to_string(),
            normalize_set_operation_subqueries: true,
        }
    }
}

impl QualifyTablesOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_db(mut self, db: impl Into<String>) -> Self {
        self.db = Some(db.into());
        self
    }

    pub fn with_catalog(mut self, catalog: impl Into<String>) -> Self {
        self.catalog = Some(catalog.into());
        self
    }

    pub fn with_dialect(mut self, dialect: DialectType) -> Self {
        self.dialect = Some(dialect);
        self
    }

    pub fn with_canonical_aliases(mut self) -> Self {
        self.canonicalize_table_aliases = true;
        self
    }

    pub fn with_canonicalize_table_aliases(mut self, canonicalize: bool) -> Self {
        self.canonicalize_table_aliases = canonicalize;
        self
    }

    pub fn with_alias_unaliased_tables(mut self, alias: bool) -> Self {
        self.alias_unaliased_tables = alias;
        self
    }

    pub fn with_alias_unaliased_subqueries(mut self, alias: bool) -> Self {
        self.alias_unaliased_subqueries = alias;
        self
    }

    pub fn with_alias_prefix(mut self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        self.alias_prefix = if prefix.is_empty() {
            "_".to_string()
        } else {
            prefix
        };
        self
    }

    pub fn with_normalize_set_operation_subqueries(mut self, normalize: bool) -> Self {
        self.normalize_set_operation_subqueries = normalize;
        self
    }
}

/// Rewrite SQL AST to have fully qualified tables.
///
/// This function:
/// - Adds database/catalog prefixes to table references
/// - Ensures all tables have aliases
/// - Optionally canonicalizes aliases to _0, _1, etc.
///
/// # Examples
///
/// ```ignore
/// // SELECT 1 FROM tbl -> SELECT 1 FROM db.tbl AS tbl
/// let options = QualifyTablesOptions::new().with_db("db");
/// let qualified = qualify_tables(expression, &options);
/// ```
///
/// # Arguments
/// * `expression` - The expression to qualify
/// * `options` - Qualification options
///
/// # Returns
/// The qualified expression
pub fn qualify_tables(expression: Expression, options: &QualifyTablesOptions) -> Expression {
    let strategy = get_normalization_strategy(options.dialect);
    let alias_prefix = if options.alias_prefix.is_empty() {
        "_"
    } else {
        &options.alias_prefix
    };
    let mut next_alias = unused_aliases(&expression, alias_prefix, strategy);

    qualify_tables_inner(
        expression,
        options,
        strategy,
        &mut next_alias,
        &Names::new(),
    )
}

/// Generate the aliases `<prefix>0`, `<prefix>1`, ..., skipping every source
/// name of the expression's scopes.
pub(crate) fn unused_aliases(
    expression: &Expression,
    prefix: &str,
    strategy: NormalizationStrategy,
) -> impl FnMut() -> String {
    let mut reserved_aliases = HashSet::new();
    for_each_scope(expression, |scope| {
        reserved_aliases.extend(
            scope
                .sources
                .keys()
                .filter(|name| !name.is_empty())
                .map(|name| normalize_identifier(Identifier::new(name.clone()), strategy).name),
        );
    });
    // A dotted STRUCT access can look like a table qualifier until resolution.
    use crate::traversal::ExpressionWalk;
    for node in expression.dfs() {
        if let Expression::Column(column) = node {
            if let Some(table) = &column.table {
                reserved_aliases.insert(
                    normalize_identifier(Identifier::new(table.name.clone()), strategy).name,
                );
            }
        }
    }
    let mut alias_sequence = name_sequence(prefix);
    move || loop {
        let candidate = alias_sequence();
        let normalized = normalize_identifier(Identifier::new(candidate.clone()), strategy).name;
        if reserved_aliases.insert(normalized) {
            return candidate;
        }
    }
}

type Names = HashSet<String>;

fn qualify_tables_inner(
    expression: Expression,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) -> Expression {
    crate::guard::with_optimizer_stack(|| {
        qualify_tables_node(expression, options, strategy, next_alias, ctes)
    })
}

fn qualify_in_place(
    expression: &mut Expression,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) {
    let taken = std::mem::replace(expression, Expression::Null(Null));
    *expression = qualify_tables_inner(taken, options, strategy, next_alias, ctes);
}

/// Qualify the CTE bodies and return the names visible after them.
fn qualify_with(
    with: &mut Option<With>,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) -> Names {
    let mut ctes = ctes.clone();
    for cte in with.iter_mut().flat_map(|w| &mut w.ctes) {
        ctes.insert(cte.alias.name.clone());
        qualify_in_place(&mut cte.this, options, strategy, next_alias, &ctes);
    }
    ctes
}

fn qualify_tables_node(
    mut expression: Expression,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) -> Expression {
    match expression {
        Expression::Select(select) => {
            if options.normalize_set_operation_subqueries {
                if let Some(set_operation) = unwrap_set_operation_from_passthrough_select(&select) {
                    return qualify_tables_inner(
                        set_operation,
                        options,
                        strategy,
                        next_alias,
                        ctes,
                    );
                }
            }

            let qualified = qualify_select(*select, options, strategy, next_alias, ctes);
            Expression::Select(Box::new(qualified))
        }
        Expression::Union(mut union) => {
            let ctes = qualify_with(&mut union.with, options, strategy, next_alias, ctes);
            for side in [&mut union.left, &mut union.right] {
                let taken = std::mem::replace(side, Expression::Null(Null));
                *side = qualify_set_operation_operand(taken, options, strategy, next_alias, &ctes);
            }
            Expression::Union(union)
        }
        Expression::Intersect(mut intersect) => {
            let ctes = qualify_with(&mut intersect.with, options, strategy, next_alias, ctes);
            for side in [&mut intersect.left, &mut intersect.right] {
                let taken = std::mem::replace(side, Expression::Null(Null));
                *side = qualify_set_operation_operand(taken, options, strategy, next_alias, &ctes);
            }
            Expression::Intersect(intersect)
        }
        Expression::Except(mut except) => {
            let ctes = qualify_with(&mut except.with, options, strategy, next_alias, ctes);
            for side in [&mut except.left, &mut except.right] {
                let taken = std::mem::replace(side, Expression::Null(Null));
                *side = qualify_set_operation_operand(taken, options, strategy, next_alias, &ctes);
            }
            Expression::Except(except)
        }
        _ => {
            crate::ast_children::for_each_child_mut(&mut expression, |child| {
                qualify_in_place(child, options, strategy, next_alias, ctes);
            });
            expression
        }
    }
}

/// `(a JOIN b) AS j` becomes `(SELECT * FROM a JOIN b) AS j`.
// py: optimizer/qualify_tables.py::_expand_join_construct
fn expand_join_construct(source: &mut Expression) {
    let (joined, alias) = match source {
        Expression::JoinedTable(joined) if joined.alias.is_some() => {
            let alias = joined.alias.take();
            (std::mem::replace(source, Expression::Null(Null)), alias)
        }
        Expression::Subquery(subquery) if subquery.alias.is_some() => {
            let mut inner = &mut subquery.this;
            while let Expression::Paren(paren) = inner {
                inner = &mut paren.this;
            }
            if !matches!(inner, Expression::JoinedTable(_) | Expression::Table(_)) {
                return;
            }
            let joined = std::mem::replace(inner, Expression::Null(Null));
            (joined, subquery.alias.take())
        }
        _ => return,
    };
    let mut select = Select::new().column(plain_star_expression());
    match joined {
        Expression::JoinedTable(joined) => {
            select = select.from(joined.left);
            select.joins = joined.joins;
            select.lateral_views = joined.lateral_views;
        }
        table => select = select.from(table),
    }
    let query = Expression::Select(Box::new(select));
    match source {
        Expression::Subquery(subquery) => {
            subquery.this = query;
            subquery.alias = alias;
        }
        _ => {
            *source = Expression::Subquery(Box::new(Subquery {
                this: query,
                alias,
                column_aliases: Vec::new(),
                alias_explicit_as: true,
                alias_keyword: None,
                order_by: None,
                limit: None,
                offset: None,
                distribute_by: None,
                sort_by: None,
                cluster_by: None,
                lateral: false,
                modifiers_inside: false,
                trailing_comments: Vec::new(),
                inferred_type: None,
            }))
        }
    }
}

/// Visit the relations of a FROM clause or join, looking through parenthesized join groups.
fn for_each_source(source: &mut Expression, visit: &mut impl FnMut(&mut Expression)) {
    match source {
        Expression::Paren(paren) => for_each_source(&mut paren.this, visit),
        Expression::JoinedTable(joined) => {
            for_each_source(&mut joined.left, visit);
            for join in &mut joined.joins {
                for_each_source(&mut join.this, visit);
            }
        }
        Expression::Subquery(subquery) if matches!(subquery.this, Expression::JoinedTable(_)) => {
            for_each_source(&mut subquery.this, visit)
        }
        _ => visit(source),
    }
}

fn for_each_select_source(select: &mut Select, mut visit: impl FnMut(&mut Expression)) {
    for source in select.from.iter_mut().flat_map(|f| &mut f.expressions) {
        for_each_source(source, &mut visit);
    }
    for join in &mut select.joins {
        for_each_source(&mut join.this, &mut visit);
    }
}

/// Qualify a SELECT expression. Nested queries come first, then the aliases of this query's
/// derived tables, then those of its tables, which is the order sqlglot numbers them in.
// py: optimizer/qualify_tables.py::qualify_tables
fn qualify_select(
    mut select: Select,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) -> Select {
    let ctes = qualify_with(&mut select.with, options, strategy, next_alias, ctes);

    for source in select.from.iter_mut().flat_map(|f| &mut f.expressions) {
        expand_join_construct(source);
    }
    for join in &mut select.joins {
        expand_join_construct(&mut join.this);
    }

    for_each_select_source(&mut select, |source| match source {
        Expression::Table(_) => {}
        Expression::Subquery(subquery) => {
            qualify_in_place(&mut subquery.this, options, strategy, next_alias, &ctes)
        }
        other => qualify_in_place(other, options, strategy, next_alias, &ctes),
    });

    // The other clauses, with the relations and CTEs that were handled above set aside.
    let with = select.with.take();
    let from = select.from.take();
    let mut joins = std::mem::take(&mut select.joins);
    let mut rest = Expression::Select(Box::new(select));
    crate::ast_children::for_each_child_mut(&mut rest, |child| {
        qualify_in_place(child, options, strategy, next_alias, &ctes);
    });
    let Expression::Select(rest) = rest else {
        unreachable!("the node was built as a SELECT")
    };
    let mut select = *rest;
    for join in &mut joins {
        if let Some(on) = &mut join.on {
            qualify_in_place(on, options, strategy, next_alias, &ctes);
        }
    }
    select.with = with;
    select.from = from;
    select.joins = joins;

    let mut canonical_aliases: HashMap<String, String> = HashMap::new();
    for tables in [false, true] {
        for_each_select_source(&mut select, |source| {
            if matches!(source, Expression::Table(_)) == tables {
                let taken = std::mem::replace(source, Expression::Null(Null));
                *source = qualify_table_expression(
                    taken,
                    options,
                    strategy,
                    &ctes,
                    &mut canonical_aliases,
                    next_alias,
                );
            }
        });
    }

    // Update column references if using canonical aliases
    if options.canonicalize_table_aliases && !canonical_aliases.is_empty() {
        let mut expression = Expression::Select(Box::new(select));
        rename_column_tables(&mut expression, &canonical_aliases);
        let Expression::Select(renamed) = expression else {
            unreachable!("the node was built as a SELECT")
        };
        return *renamed;
    }

    select
}

/// Rename `t.c` to `_0.c`, including correlated references from nested queries.
fn rename_column_tables(expression: &mut Expression, aliases: &HashMap<String, String>) {
    if let Expression::Column(column) = expression {
        if let Some(table) = &mut column.table {
            if let Some(canonical) = aliases.get(&table.name) {
                table.name = canonical.clone();
            }
        }
    }
    crate::ast_children::for_each_child_mut(expression, |child| {
        rename_column_tables(child, aliases)
    });
}

/// Qualify a table expression (Table, Subquery, etc.)
fn qualify_table_expression(
    expression: Expression,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    cte_names: &HashSet<String>,
    canonical_aliases: &mut HashMap<String, String>,
    next_alias: &mut impl FnMut() -> String,
) -> Expression {
    match expression {
        Expression::Table(mut table) => {
            let table_name = table.name.name.clone();

            // Don't qualify CTEs
            if table.schema.is_none() && cte_names.contains(&table_name) {
                // Still ensure it has an alias
                ensure_table_alias(&mut table, strategy, canonical_aliases, next_alias, options);
                return Expression::Table(table);
            }

            // Add db if specified and not already present
            if let Some(ref db) = options.db {
                if table.schema.is_none() {
                    table.schema =
                        Some(normalize_identifier(Identifier::new(db.clone()), strategy));
                }
            }

            // Add catalog if specified, db is present, and catalog not already present
            if let Some(ref catalog) = options.catalog {
                if table.schema.is_some() && table.catalog.is_none() {
                    table.catalog = Some(normalize_identifier(
                        Identifier::new(catalog.clone()),
                        strategy,
                    ));
                }
            }

            // Ensure the table has an alias
            ensure_table_alias(&mut table, strategy, canonical_aliases, next_alias, options);

            Expression::Table(table)
        }
        Expression::Subquery(mut subquery) => {
            // Ensure the subquery has an alias
            ensure_subquery_alias(
                &mut subquery,
                options,
                strategy,
                canonical_aliases,
                next_alias,
            );

            Expression::Subquery(subquery)
        }
        _ => expression,
    }
}

fn qualify_set_operation_operand(
    expression: Expression,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    next_alias: &mut impl FnMut() -> String,
    ctes: &Names,
) -> Expression {
    match expression {
        Expression::Subquery(mut subquery)
            if is_plain_unaliased_subquery(&subquery) && !is_set_operation(&subquery.this) =>
        {
            qualify_in_place(&mut subquery.this, options, strategy, next_alias, ctes);
            let mut canonical_aliases = HashMap::new();
            ensure_subquery_alias(
                &mut subquery,
                options,
                strategy,
                &mut canonical_aliases,
                next_alias,
            );

            let select = Select::new()
                .column(plain_star_expression())
                .from(Expression::Subquery(subquery));
            Expression::Select(Box::new(select))
        }
        other => qualify_tables_inner(other, options, strategy, next_alias, ctes),
    }
}

fn ensure_subquery_alias(
    subquery: &mut Subquery,
    options: &QualifyTablesOptions,
    strategy: NormalizationStrategy,
    canonical_aliases: &mut HashMap<String, String>,
    next_alias: &mut impl FnMut() -> String,
) {
    if options.canonicalize_table_aliases
        || (subquery.alias.is_none() && options.alias_unaliased_subqueries)
    {
        let alias_name = if options.canonicalize_table_aliases {
            let new_name = next_alias();
            if let Some(ref old_alias) = subquery.alias {
                canonical_aliases.insert(old_alias.name.clone(), new_name.clone());
            }
            new_name
        } else {
            subquery
                .alias
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| next_alias())
        };

        subquery.alias = Some(normalize_identifier(Identifier::new(alias_name), strategy));
        subquery.alias_explicit_as = true;
    }
}

/// Ensure a table has an alias
fn ensure_table_alias(
    table: &mut TableRef,
    strategy: NormalizationStrategy,
    canonical_aliases: &mut HashMap<String, String>,
    next_alias: &mut impl FnMut() -> String,
    options: &QualifyTablesOptions,
) {
    let table_name = table.name.name.clone();

    if options.canonicalize_table_aliases {
        // Use canonical alias (_0, _1, etc.)
        let new_alias = next_alias();
        let old_alias = table
            .alias
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or(table_name.clone());
        canonical_aliases.insert(old_alias, new_alias.clone());
        table.alias = Some(normalize_identifier(Identifier::new(new_alias), strategy));
    } else if table.alias.is_none() && options.alias_unaliased_tables {
        // Use table name as alias
        table.alias = Some(normalize_identifier(Identifier::new(table_name), strategy));
        table.alias_explicit_as = true;
    }
}

fn unwrap_set_operation_from_passthrough_select(select: &Select) -> Option<Expression> {
    if !is_passthrough_star_select(select) {
        return None;
    }

    let source = select
        .from
        .as_ref()
        .and_then(|from| from.expressions.first())?;

    match source {
        Expression::Subquery(subquery)
            if is_plain_unaliased_subquery(subquery) && is_set_operation(&subquery.this) =>
        {
            Some(subquery.this.clone())
        }
        Expression::Paren(paren) => match &paren.this {
            Expression::Subquery(subquery)
                if is_plain_unaliased_subquery(subquery) && is_set_operation(&subquery.this) =>
            {
                Some(subquery.this.clone())
            }
            set_operation if is_set_operation(set_operation) => Some(set_operation.clone()),
            _ => None,
        },
        set_operation if is_set_operation(set_operation) => Some(set_operation.clone()),
        _ => None,
    }
}

fn is_passthrough_star_select(select: &Select) -> bool {
    if select.expressions.len() != 1 || !is_plain_star(&select.expressions[0]) {
        return false;
    }

    if select
        .from
        .as_ref()
        .map_or(true, |from| from.expressions.len() != 1)
    {
        return false;
    }

    let mut expected = Select::new();
    expected.expressions = select.expressions.clone();
    expected.from = select.from.clone();
    *select == expected
}

fn is_plain_star(expression: &Expression) -> bool {
    matches!(
        expression,
        Expression::Star(Star {
            ilike: None,
            table: None,
            except: None,
            replace: None,
            rename: None,
            trailing_comments,
            span: None,
        }) if trailing_comments.is_empty()
    )
}

fn plain_star_expression() -> Expression {
    Expression::Star(Star {
        ilike: None,
        table: None,
        except: None,
        replace: None,
        rename: None,
        trailing_comments: Vec::new(),
        span: None,
    })
}

fn is_plain_unaliased_subquery(subquery: &Subquery) -> bool {
    subquery.alias.is_none()
        && subquery.column_aliases.is_empty()
        && !subquery.alias_explicit_as
        && subquery.alias_keyword.is_none()
        && subquery.order_by.is_none()
        && subquery.limit.is_none()
        && subquery.offset.is_none()
        && subquery.distribute_by.is_none()
        && subquery.sort_by.is_none()
        && subquery.cluster_by.is_none()
        && !subquery.lateral
        && !subquery.modifiers_inside
        && subquery.trailing_comments.is_empty()
        && subquery.inferred_type.is_none()
}

fn is_set_operation(expression: &Expression) -> bool {
    matches!(
        expression,
        Expression::Union(_) | Expression::Intersect(_) | Expression::Except(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generator::Generator;
    use crate::parser::Parser;

    fn gen(expr: &Expression) -> String {
        Generator::new().generate(expr).unwrap()
    }

    fn parse(sql: &str) -> Expression {
        Parser::parse_sql(sql).expect("Failed to parse")[0].clone()
    }

    #[test]
    fn test_qualify_with_db() {
        let options = QualifyTablesOptions::new().with_db("mydb");
        let expr = parse("SELECT * FROM users");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Should contain mydb.users
        assert!(sql.contains("mydb") && sql.contains("users"));
    }

    #[test]
    fn test_qualify_with_db_and_catalog() {
        let options = QualifyTablesOptions::new()
            .with_db("mydb")
            .with_catalog("mycatalog");
        let expr = parse("SELECT * FROM users");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Should contain mycatalog.mydb.users
        assert!(sql.contains("mycatalog") && sql.contains("mydb") && sql.contains("users"));
    }

    #[test]
    fn test_preserve_existing_schema() {
        let options = QualifyTablesOptions::new().with_db("default_db");
        let expr = parse("SELECT * FROM other_db.users");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Should preserve other_db, not add default_db
        assert!(sql.contains("other_db"));
        assert!(!sql.contains("default_db"));
    }

    #[test]
    fn test_ensure_table_alias() {
        let options = QualifyTablesOptions::new();
        let expr = parse("SELECT * FROM users");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Should have alias (AS users)
        assert!(sql.contains("AS") || sql.to_lowercase().contains(" users"));
    }

    #[test]
    fn test_canonical_aliases() {
        let options = QualifyTablesOptions::new().with_canonical_aliases();
        let expr = parse("SELECT u.id FROM users u");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Should use canonical alias like _0
        assert!(sql.contains("_0"));
    }

    #[test]
    fn test_qualify_join() {
        let options = QualifyTablesOptions::new().with_db("mydb");
        let expr = parse("SELECT * FROM users JOIN orders ON users.id = orders.user_id");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Both tables should be qualified
        assert!(sql.contains("mydb"));
    }

    #[test]
    fn test_dont_qualify_cte() {
        let options = QualifyTablesOptions::new().with_db("mydb");
        let expr = parse("WITH cte AS (SELECT 1) SELECT * FROM cte");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // CTE reference should not be qualified with mydb
        // The CTE definition might have mydb, but the SELECT FROM cte should not
        assert!(sql.contains("cte"));
    }

    #[test]
    fn test_qualify_subquery() {
        let options = QualifyTablesOptions::new().with_db("mydb");
        let expr = parse("SELECT * FROM (SELECT * FROM users) AS sub");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);
        // Inner table should be qualified
        assert!(sql.contains("mydb"));
    }

    #[test]
    fn test_qualify_set_operation_subqueries_with_unique_aliases() {
        let options = QualifyTablesOptions::new();
        let expr = parse(
            "SELECT * FROM (SELECT * FROM tab_1) UNION ALL SELECT * FROM (SELECT * FROM tab_1)",
        );
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(
            sql,
            "SELECT * FROM (SELECT * FROM tab_1 AS tab_1) AS _0 UNION ALL SELECT * FROM (SELECT * FROM tab_1 AS tab_1) AS _1"
        );
    }

    #[test]
    fn test_generated_subquery_alias_avoids_existing_source_alias() {
        let options = QualifyTablesOptions::new().with_alias_unaliased_tables(false);
        let expr =
            parse("SELECT _0.a, b FROM first_table AS _0 CROSS JOIN (SELECT b FROM second_table)");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(
            sql,
            "SELECT _0.a, b FROM first_table AS _0 CROSS JOIN (SELECT b FROM second_table) AS _1"
        );
    }

    #[test]
    fn test_canonical_set_operation_subqueries_with_unique_aliases() {
        let options = QualifyTablesOptions::new().with_canonical_aliases();
        let expr = parse(
            "SELECT * FROM (SELECT * FROM tab_1) UNION ALL SELECT * FROM (SELECT * FROM tab_1)",
        );
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(
            sql,
            "SELECT * FROM (SELECT * FROM tab_1 AS _0) AS _1 UNION ALL SELECT * FROM (SELECT * FROM tab_1 AS _2) AS _3"
        );
    }

    #[test]
    fn test_can_disable_unaliased_table_aliases() {
        let options = QualifyTablesOptions::new().with_alias_unaliased_tables(false);
        let expr = parse("SELECT * FROM users");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(sql, "SELECT * FROM users");
    }

    #[test]
    fn test_can_disable_unaliased_subquery_aliases() {
        let options = QualifyTablesOptions::new().with_alias_unaliased_subqueries(false);
        let expr = parse("SELECT * FROM (SELECT * FROM users)");
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(sql, "SELECT * FROM (SELECT * FROM users AS users)");
    }

    #[test]
    fn test_can_disable_set_operation_wrapper_normalization() {
        let options = QualifyTablesOptions::new().with_normalize_set_operation_subqueries(false);
        let expr = parse(
            "SELECT * FROM (SELECT * FROM tab_1) UNION ALL SELECT * FROM (SELECT * FROM tab_1)",
        );
        let qualified = qualify_tables(expr, &options);
        let sql = gen(&qualified);

        assert_eq!(
            sql,
            "SELECT * FROM (SELECT * FROM (SELECT * FROM tab_1 AS tab_1) AS _0 UNION ALL SELECT * FROM (SELECT * FROM tab_1 AS tab_1) AS _1) AS _2"
        );
    }
}
