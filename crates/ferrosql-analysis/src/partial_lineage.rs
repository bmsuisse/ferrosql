//! Column lineage which never fails on a column it cannot resolve and never guesses a source.
//!
//! [`Analysis`] resolves names over the scopes of the parsed query without rewriting it; the graph
//! is built on top of it, so other questions about the query can ask it too.

use std::fmt;
use std::rc::Rc;

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::{FastMap, FastSet};

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, single_statement};
use crate::errors::SqlglotError;
use crate::generator::GeneratorOptions;
use crate::lineage::{Lineage, Node};
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::qualify_tables::{self, qualify_tables};
use crate::optimizer::scope::{ScopeId, ScopeType, Scopes, Source, build_scope, walk_in_scope};
use crate::parser::ParserOptions;

mod resolution;

pub use resolution::NamedTables;
pub(crate) use resolution::{
    Analysis, Origin, Relation, Resolution, TableName, position, table_name,
};
use resolution::{Output, not_followed};

/// The longest SQL text, the deepest and the largest tree which are analyzed.
pub(crate) const MAX_BYTES: usize = 1 << 20;
/// A tree takes up to 800 bytes for each token of the text.
const MAX_TOKENS: usize = 500_000;
const MAX_DEPTH: usize = 3_000;
pub(crate) const MAX_NODES: usize = 200_000;
/// CTEs, joins and lateral views: building the scopes is quadratic in a chain of them.
const MAX_RELATIONS: usize = 1_000;
/// Names the scopes hold: each has one for every CTE, a lateral view one for what is joined.
const MAX_SCOPE_NAMES: usize = 1_000_000;
/// What is made while analyzing one statement, in units of about 100 bytes, and what is looked
/// through, by [`SCAN`]: a `*` over self joins of CTEs doubles at each level.
pub(crate) const MAX_WORK: usize = 2_000_000;
/// The same for all statements of a script of [`MAX_BYTES`].
pub(crate) const MAX_TOTAL_WORK: usize = 5 * MAX_WORK;
/// Outputs of one name which are compared to find that they are the same column.
const MAX_SAME: usize = 100;
/// Items looked through for one unit of work.
pub(crate) const SCAN: usize = 64;

/// The work of keeping a copy of `text`.
pub(crate) fn size(text: &str) -> usize {
    1 + text.len() / SCAN
}

/// Options for [`partial_lineage_with`], [`partial_lineage_of_with`],
/// [`crate::blocks::query_blocks_with`], and [`crate::blocks::query_blocks_of_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineageOptions {
    /// On Spark/Databricks, treat a qualified reference `t.k` to an open relation without a known
    /// column `k` as potentially shadowed by any open sibling relation in the same scope (which
    /// may carry a struct column `t` with field `k`).
    pub strict_shadowing: bool,
}

/// What the caller knows about a table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableSchema {
    /// Names in table order, each with its type if known.
    pub columns: Vec<(String, Option<String>)>,
    /// The table has no other columns.
    pub complete: bool,
}

/// `(catalog, db, table)` to its schema. Called once per table of the query.
pub(crate) type Lookup<'a> =
    dyn FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema> + 'a;

/// A column of a physical table.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceColumn {
    pub catalog: Option<String>,
    pub db: Option<String>,
    pub table: String,
    /// `*` for every column of the table.
    pub column: String,
    /// The path into a struct column.
    pub fields: Vec<String>,
}

impl SourceColumn {
    /// The work of keeping a copy.
    pub(crate) fn size(&self) -> usize {
        let parts = [&self.catalog, &self.db].into_iter().flatten();
        let parts = parts.chain([&self.table, &self.column]).chain(&self.fields);
        parts.map(|part| size(part)).sum()
    }
}

impl fmt::Display for SourceColumn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for part in [&self.catalog, &self.db].into_iter().flatten() {
            write!(f, "{part}.")?;
        }
        write!(f, "{}.{}", self.table, self.column)?;
        self.fields
            .iter()
            .try_for_each(|field| write!(f, ".{field}"))
    }
}

/// Why a source of an output column is not known.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Unresolved {
    /// Several sources could own the column.
    Ambiguous {
        column: String,
        candidates: Vec<String>,
    },
    /// The name is a column of a source or an alias of an earlier projection.
    LateralAlias {
        column: String,
        candidates: Vec<String>,
        /// The position of the aliased projection in the select list which reads the name.
        projection: usize,
        /// The sources of that projection, which count only if the alias is meant, also those of
        /// aliases it may mean itself. Its other gaps are listed next to this one.
        sources: Vec<SourceColumn>,
    },
    /// No source has the column.
    UnknownColumn { column: String },
    /// A `*` over a table whose columns the schema does not list.
    AllColumns { table: String },
    /// A construct which is not followed.
    Unsupported { what: String },
}

impl Unresolved {
    /// The work of keeping a copy.
    pub(crate) fn size(&self) -> usize {
        let all = |names: &[String]| names.iter().map(|name| size(name)).sum::<usize>();
        1 + match self {
            Self::Ambiguous { column, candidates } => size(column) + all(candidates),
            Self::LateralAlias {
                column,
                candidates,
                sources,
                ..
            } => {
                let sources = sources.iter().map(SourceColumn::size);
                size(column) + all(candidates) + sources.sum::<usize>()
            }
            Self::UnknownColumn { column: text }
            | Self::AllColumns { table: text }
            | Self::Unsupported { what: text } => size(text),
        }
    }
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ambiguous { column, candidates } => {
                let candidates = candidates.join(", ");
                write!(f, "column '{column}' is ambiguous between {candidates}")
            }
            Self::LateralAlias {
                column, candidates, ..
            } => {
                let candidates = candidates.join(", ");
                write!(
                    f,
                    "'{column}' is a projection alias or a column of {candidates}"
                )
            }
            Self::UnknownColumn { column } => write!(f, "no source has the column '{column}'"),
            Self::AllColumns { table } => write!(f, "all columns of table {table}"),
            Self::Unsupported { what } => write!(f, "not supported: {what}"),
        }
    }
}

/// One output column of the query.
#[derive(Clone, Debug)]
pub struct OutputColumn {
    pub name: String,
    /// Its node in [`Lineage::nodes`].
    pub node: usize,
    /// The sources which are certain.
    pub sources: Vec<SourceColumn>,
    /// Empty when `sources` is complete.
    pub unresolved: Vec<Unresolved>,
}

impl OutputColumn {
    pub fn is_complete(&self) -> bool {
        self.unresolved.is_empty()
    }
}

const _: fn() = || {
    fn shareable<T: Send + Sync>() {}
    shareable::<Ast>();
    shareable::<PartialLineage>();
    shareable::<crate::check::Diagnostic>();
};

/// The graph of a query and what each output column comes from, in select order.
#[derive(Debug)]
pub struct PartialLineage {
    pub graph: Lineage,
    pub columns: Vec<OutputColumn>,
}

/// The lineage of every output column of `sql`, a query or a `CREATE ... AS` / `INSERT` of one.
/// Fails only if `sql` does not parse, holds no query or is too large or deep. `schema` is asked
/// for the tables of the query, by their normalized names; `None` is a table it does not know.
/// The query is taken to run: a name only one source can be seen to have is that source's.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::partial_lineage::partial_lineage;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let sql = "SELECT __key AS id, id AS number FROM s.t";
/// let found = partial_lineage(sql, &dialect, |_, _, _| None)?;
/// assert_eq!(found.columns[0].sources[0].to_string(), "s.t.__key");
/// assert!(found.columns[1].sources.is_empty() && !found.columns[1].is_complete());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Scripts
///
/// Empty statements (`;;`, or only comments between or after `;`) are ignored. A script of several
/// others is an error, "sql must be a query", even if only one of them is a query. To analyze one,
/// parse the script and give it to [`partial_lineage_of`]:
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::parser::ParserOptions;
/// use ferrosql_core::partial_lineage::{partial_lineage, partial_lineage_of};
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let script = "USE s; SELECT a FROM t; SELECT b FROM u";
/// assert!(partial_lineage(script, &dialect, |_, _, _| None).is_err());
///
/// let (ast, statements) = dialect.parse(script, ParserOptions::default())?;
/// // `flatten` skips the `None` of an empty statement; clone the tree if you analyze more than one
/// let last = statements.into_iter().flatten().last().ok_or("no statement")?;
/// let found = partial_lineage_of(ast, last, &dialect, |_, _, _| None)?;
/// assert_eq!(found.columns[0].sources[0].to_string(), "u.b");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Each statement is analyzed on its own: a `USE` or a view made by an earlier one is not applied.
pub fn partial_lineage(
    sql: &str,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<PartialLineage, SqlglotError> {
    partial_lineage_with(sql, dialect, schema, LineageOptions::default())
}

/// [`partial_lineage`] with explicit [`LineageOptions`].
pub fn partial_lineage_with(
    sql: &str,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
    options: LineageOptions,
) -> Result<PartialLineage, SqlglotError> {
    let (ast, statement) = one_statement(sql, dialect)?;
    partial_lineage_of_with(ast, statement, dialect, schema, options)
}

/// The one statement of `sql`, within the limit on its length.
pub(crate) fn one_statement(sql: &str, dialect: &Dialect) -> Result<(Ast, NodeId), SqlglotError> {
    if sql.len() > MAX_BYTES {
        return Err(too_large("SQL text"));
    }
    check_tokens(sql, dialect)?;
    let (ast, statements) = dialect.parse(sql, ParserOptions::default())?;
    // `;;` and a comment after the last `;` parse as statements of their own
    let mut written = statements.iter().flatten().copied();
    let mut written = std::iter::from_fn(|| written.find(|&s| !ast.is(s, Kind::Semicolon)));
    Ok(match (written.next(), written.next()) {
        (Some(only), None) => (ast, only),
        _ => single_statement(sql, (ast, statements))?,
    })
}

/// Fails if the tree of `sql` would be too large to make.
pub(crate) fn check_tokens(sql: &str, dialect: &Dialect) -> Result<(), SqlglotError> {
    // Each token has a byte. What the tokenizer refuses is for the parser to report
    let many = |tokens: Vec<_>| tokens.len() > MAX_TOKENS;
    match sql.len() > MAX_TOKENS && dialect.tokenize(sql).is_ok_and(many) {
        true => Err(too_large("SQL text")),
        false => Ok(()),
    }
}

fn too_large(what: &str) -> SqlglotError {
    SqlglotError::Other(format!("Cannot build lineage, the {what} is too large"))
}

/// Fails if a statement is too large; the work of building its scopes otherwise.
pub(crate) fn check_size(ast: &Ast, statement: NodeId) -> Result<usize, SqlglotError> {
    let mut stack = vec![(statement, 0)];
    let (mut count, mut relations) = (0, 0);
    // Every scope holds the names of the CTEs, a generator also those of what is joined
    let (mut scopes, mut ctes, mut generators, mut joined) = (0, 0, 0, 0);
    while let Some((node, depth)) = stack.pop() {
        count += 1;
        let relation = ast.is_any(node, &[Kind::CTE, Kind::Join, Kind::Lateral]);
        relations += usize::from(relation);
        if ast.is(node, Kind::CTE) {
            ctes += size(ast.alias(node));
        } else if relation {
            let source = ast.child(node, "this").unwrap_or(node);
            joined += size(ast.alias_or_name(source)).max(size(ast.alias(node)));
        }
        let generator = ast.is(node, Kind::UDTF);
        generators += usize::from(generator);
        scopes += usize::from(generator || ast.is_any(node, &[Kind::Select, Kind::SetOperation]));
        if depth > MAX_DEPTH || count > MAX_NODES || relations > MAX_RELATIONS {
            return Err(too_large("syntax tree"));
        }
        stack.extend(ast.iter_expressions(node).map(|child| (child, depth + 1)));
    }
    let names = scopes * ctes + generators * joined;
    if names > MAX_SCOPE_NAMES {
        return Err(too_large("syntax tree"));
    }
    Ok(names + relations * relations)
}

/// [`partial_lineage`] of a statement already parsed. The limit on the SQL text is the caller's.
pub fn partial_lineage_of(
    ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<PartialLineage, SqlglotError> {
    partial_lineage_of_with(ast, statement, dialect, schema, LineageOptions::default())
}

/// [`partial_lineage_of`] with explicit [`LineageOptions`].
pub fn partial_lineage_of_with(
    ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
    options: LineageOptions,
) -> Result<PartialLineage, SqlglotError> {
    lineage_within(ast, statement, dialect, &mut schema, &mut 0, options)
}

/// Rewrites each statement form `PIVOT t ON ..` and `UNPIVOT t ON ..` below `statement` into the
/// `SELECT` which lineage reads, and gives the statement to read in place of `statement`.
pub fn select_of_pivots(ast: &mut Ast, statement: NodeId, dialect: &Dialect) -> NodeId {
    let written = |&n: &NodeId| ast.is(n, Kind::Pivot) && ast.child(n, "this").is_some();
    let pivots: Vec<NodeId> = ast.walk(statement, true).filter(written).collect();
    let mut statement = statement;
    // Inner ones first: the text of an outer one holds them
    for pivot in pivots.into_iter().rev() {
        let Some(select) = select_of_pivot(ast, pivot, dialect) else {
            continue;
        };
        if pivot == statement {
            statement = select;
        } else {
            ast.replace(pivot, select);
        }
    }
    statement
}

fn select_of_pivot(ast: &mut Ast, pivot: NodeId, dialect: &Dialect) -> Option<NodeId> {
    let sql = |ast: &mut Ast, found: &[NodeId]| -> Option<Vec<String>> {
        let one = |&n: &NodeId| dialect.generate(ast, n, GeneratorOptions::default()).ok();
        found.iter().map(one).collect()
    };
    let this = ast.child(pivot, "this")?;
    let source = sql(ast, &[this])?.concat();
    let expressions = nodes(ast, pivot, "expressions");
    let text = if ast.unpivot(pivot) {
        let (name, values) = match ast.child(pivot, "into") {
            Some(into) => {
                let name = ast.child(into, "this")?;
                let values = nodes(ast, into, "expressions");
                (sql(ast, &[name])?.concat(), sql(ast, &values)?.join(", "))
            }
            None => ("name".to_owned(), "value".to_owned()),
        };
        let values = match values.contains(", ") {
            true => format!("({values})"),
            false => values,
        };
        let on = sql(ast, &expressions)?.join(", ");
        format!("SELECT * FROM {source} UNPIVOT ({values} FOR {name} IN ({on}))")
    } else {
        let mut fields = String::new();
        for field in expressions {
            let (of, values) = match ast.is(field, Kind::In) {
                true => (ast.child(field, "this")?, nodes(ast, field, "expressions")),
                false => (field, Vec::new()),
            };
            if !ast.is(of, Kind::Column) {
                return None;
            }
            let of_sql = sql(ast, &[of])?.concat();
            let values = sql(ast, &values)?.join(", ");
            fields.push_str(&format!(" {of_sql} IN ({values})"));
        }
        let using = nodes(ast, pivot, "using");
        let aggregates = match using.is_empty() {
            true => "COUNT(*)".to_owned(),
            false => sql(ast, &using)?.join(", "),
        };
        if let Some(group) = ast.child(pivot, "group") {
            let group = nodes(ast, group, "expressions");
            fields.push_str(&format!(" GROUP BY {}", sql(ast, &group)?.join(", ")));
        }
        format!("SELECT * FROM {source} PIVOT ({aggregates} FOR{fields})")
    };
    let (parsed, statements) = dialect.parse(&text, ParserOptions::default()).ok()?;
    let select = ast.copy_from(&parsed, statements.into_iter().flatten().next()?);
    if let Some(with) = ast.child(pivot, "with_") {
        ast.set(select, "with_", with);
    }
    Some(select)
}

/// [`partial_lineage_of`] which adds what it took to `total`.
pub(crate) fn lineage_within(
    mut ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    total: &mut usize,
    options: LineageOptions,
) -> Result<PartialLineage, SqlglotError> {
    *total += check_size(&ast, statement)?;
    let statement = select_of_pivots(&mut ast, statement, dialect);
    let (query, view_columns) = inner_query(&mut ast, statement, dialect)?;
    let (mut columns, graph) = match scopes_of(&mut ast, query, dialect) {
        Ok(Some((scopes, root))) => {
            let mut analysis = Analysis::new(&mut ast, scopes, schema, dialect);
            analysis.strict_shadowing = options.strict_shadowing;
            let mut graph = Graph::new(analysis);
            let columns = graph.columns(root);
            *total += graph.analysis.work;
            if graph.analysis.exhausted() {
                return Err(too_large("query"));
            }
            (columns, (graph.nodes, graph.finished))
        }
        failed => {
            let what = match failed {
                Err(error) => error.to_string(),
                Ok(_) => "a query without a scope".to_owned(),
            };
            let node = Node {
                name: "*".to_owned(),
                expression: query,
                source: query,
                downstream: Vec::new(),
                source_name: String::new(),
                reference_node_name: String::new(),
            };
            let column = OutputColumn {
                name: "*".to_owned(),
                node: 0,
                sources: Vec::new(),
                unresolved: vec![Unresolved::Unsupported { what }],
            };
            (vec![column], (vec![node], vec![0]))
        }
    };
    if view_columns.len() == columns.len() {
        for (column, name) in columns.iter_mut().zip(view_columns) {
            column.name = name;
        }
    }
    let roots = columns.iter().map(|c| (c.name.clone(), c.node)).collect();
    Ok(PartialLineage {
        graph: Lineage {
            ast,
            nodes: graph.0,
            roots,
            finished: graph.1,
        },
        columns,
    })
}

/// Normalizes and qualifies the names of `query` and builds its scopes.
pub(crate) fn scopes_of(
    ast: &mut Ast,
    query: NodeId,
    dialect: &Dialect,
) -> Result<Option<(Scopes, ScopeId)>, SqlglotError> {
    let query = normalize_identifiers(ast, query, dialect, false);
    let query = qualify(ast, query, dialect)?;
    build_scope(ast, query)
}

pub(crate) const PIVOT_ALIAS: &str = "pivot_alias";

/// `qualify_tables` which keeps note of the tables without an alias: two of one name get aliases
/// such as `x_2`, while the query still calls both `x`. And of the alias of a `PIVOT`, which is
/// then the only name of what it pivots.
pub(crate) fn qualify(
    ast: &mut Ast,
    query: NodeId,
    dialect: &Dialect,
) -> Result<NodeId, SqlglotError> {
    let mut pivoted = Vec::new();
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    for node in ast.walk(query, true) {
        if ast.get(node, "pivots").truthy() {
            pivoted.push(node);
        }
        if ast.is(node, Kind::Table) && ast.alias(node).is_empty() {
            tables.push(node);
        } else if ast.is(node, Kind::Column) && !ast.text(node, "db").is_empty() {
            // `db.x.col` is rewritten to the alias of `db.x`, which then is exact
            columns.push(node);
        }
    }
    for source in pivoted {
        let pivot = nodes(ast, source, "pivots").last().copied();
        if let Some(name) = pivot.map(|pivot| ast.alias(pivot).to_owned())
            && !name.is_empty()
        {
            let name = Value::from(name);
            ast[source].meta.insert(PIVOT_ALIAS.into(), name);
        }
    }
    for node in tables {
        if !ast[node].meta.get(PIVOT_ALIAS).truthy() {
            ast[node].meta.insert("unaliased".into(), Value::Bool(true));
        }
    }
    for node in columns {
        ast[node].meta.insert("by_db".into(), Value::Bool(true));
    }
    qualify_tables(ast, query, dialect, qualify_tables::Options::default())
}

/// The query of a statement, and the column names a view gives it.
pub(crate) fn inner_query(
    ast: &mut Ast,
    statement: NodeId,
    dialect: &Dialect,
) -> Result<(NodeId, Vec<String>), SqlglotError> {
    // `CREATE FLOW f AS INSERT INTO t query`
    let statement = ast
        .child(statement, "expression")
        .filter(|&body| ast.is(statement, Kind::Create) && ast.is(body, Kind::Insert))
        .unwrap_or(statement);
    let mut query = statement;
    let mut names = Vec::new();
    if ast.is_any(statement, &[Kind::Create, Kind::Insert]) {
        if ast.is(statement, Kind::Create)
            && let Some(target) = ast.child(statement, "this")
            && ast.is(target, Kind::Schema)
        {
            let columns = nodes(ast, target, "expressions");
            names = columns
                .iter()
                .map(|&c| ast.name(c).to_lowercase())
                .collect();
        }
        if let Some(body) = ast.child(statement, "expression") {
            query = body;
        }
    }
    // The alias of `REPLACE ON cond (query) AS s` only names the query in the condition
    let replacing = ast.child(statement, "replace_on").is_some();
    while ast.is(query, Kind::Subquery)
        && (replacing || ast.alias(query).is_empty())
        && let Some(inner) = ast.child(query, "this")
    {
        query = inner;
    }
    if !ast.is_any(query, &[Kind::Select, Kind::SetOperation]) {
        return Err(SqlglotError::Other(
            "Cannot build lineage, sql must be a query".to_owned(),
        ));
    }
    // `WITH ... INSERT INTO t SELECT` keeps the CTEs on the statement
    if query != statement
        && let Some(with) = ast.child(statement, "with_")
        && ast.child(query, "with_").is_none()
    {
        ast.set(query, "with_", with);
    }
    let (mut has_stream, mut has_pivot, mut has_subquery) = (false, false, false);
    for node in ast.walk(query, true) {
        has_stream |= ast.is(node, Kind::Stream);
        has_pivot |= ast.get(node, "pivots").truthy();
        has_subquery |= ast.is(node, Kind::Subquery);
    }
    if has_stream {
        unstream(ast, query);
    }
    if has_pivot {
        pivot_joins(ast, query, is_spark(dialect));
    }
    if has_subquery {
        lift_column_lists(ast, query);
    }
    if has_pivot {
        keep_pivots(ast, query);
    }
    Ok((query, names))
}

pub(crate) fn is_spark(dialect: &Dialect) -> bool {
    let name = dialect.data.name.to_ascii_lowercase();
    matches!(name.as_str(), "databricks" | "spark" | "spark2")
}

/// `a JOIN b ON .. PIVOT (..)` is `(a JOIN b ON ..) PIVOT (..)`, and so is `a, b PIVOT (..)` in
/// Spark. This writes the parentheses.
fn pivot_joins(ast: &mut Ast, query: NodeId, spark: bool) {
    let joins = ast.walk(query, true).filter(|&n| ast.is(n, Kind::Join));
    for join in joins.collect::<Vec<_>>() {
        let source = ast.child(join, "this");
        let bare = ["on", "using"]
            .iter()
            .all(|key| !ast.get(join, key).truthy());
        let of = [Some(join), source.filter(|_| spark && bare)]
            .into_iter()
            .flatten();
        let Some(pivoted) = of.into_iter().find(|&at| ast.get(at, "pivots").truthy()) else {
            continue;
        };
        let Some(holder) = ast[join].parent else {
            continue;
        };
        let from = ast
            .child(holder, "from_")
            .and_then(|from| ast.child(from, "this"));
        if from.is_none() && !ast.is_any(holder, &[Kind::Table, Kind::Subquery]) {
            continue;
        }
        let mut first = from.unwrap_or(holder);
        let mut inner = nodes(ast, holder, "joins");
        let outer = inner.split_off(inner.iter().position(|&at| at == join).map_or(0, |i| i + 1));
        let pivots = ast.get(pivoted, "pivots").clone();
        ast.set(pivoted, "pivots", Value::None);
        let whole = ast.create(Kind::Subquery, []);
        ast.replace(first, whole);
        // `VALUES` and `LATERAL` hold no joins; the parser puts them in a table for that too
        if !ast.is_any(first, &[Kind::Table, Kind::Subquery]) {
            let alias = ast.get(first, "alias").clone();
            ast.set(first, "alias", Value::None);
            first = ast.create(
                Kind::Table,
                [("this", Value::Node(first)), ("alias", alias)],
            );
        }
        ast.set(whole, "this", first);
        ast.set(whole, "pivots", pivots);
        let list = |joins: Vec<NodeId>| Value::List(joins.into_iter().map(Value::Node).collect());
        if from.is_some() {
            inner.splice(0..0, nodes(ast, first, "joins"));
        }
        ast.set(first, "joins", list(inner));
        ast.set(
            if from.is_some() { holder } else { whole },
            "joins",
            list(outer),
        );
    }
}

/// `((..) i(a, b)) o` has the columns of `i`, which the scopes do not look at.
fn lift_column_lists(ast: &mut Ast, query: NodeId) {
    let sources = ast.walk(query, true).filter(|&n| ast.is(n, Kind::Subquery));
    // The innermost first
    for source in sources.collect::<Vec<_>>().into_iter().rev() {
        let plain = |&at: &NodeId| {
            ast.is(at, Kind::Subquery)
                && ["joins", "pivots"]
                    .iter()
                    .all(|key| !ast.get(at, key).truthy())
        };
        let below = std::iter::successors(ast.child(source, "this"), |&at| ast.child(at, "this"));
        let mut below = below.take_while(plain);
        let inner = below.find(|&at| !ast.alias(at).is_empty());
        let Some(listed) = inner.and_then(|inner| ast.child(inner, "alias")) else {
            continue;
        };
        let columns = ast.get(listed, "columns").clone();
        if !columns.truthy() {
            continue;
        }
        match ast.child(source, "alias") {
            Some(alias) if !ast.get(alias, "columns").truthy() => {
                ast.set(alias, "columns", columns);
            }
            // The name after a `PIVOT` is not one of what it pivots
            None if ast.get(source, "pivots").truthy() => {
                let alias = ast.copy(listed);
                ast.set(source, "alias", alias);
            }
            _ => {}
        }
    }
}

/// `qualify_tables` drops the `PIVOT` of parentheses inside others, as sqlglot does. An alias keeps
/// them, and what selects through it is then not followed.
fn keep_pivots(ast: &mut Ast, query: NodeId) {
    let wrappers: Vec<NodeId> = ast
        .walk(query, true)
        .filter(|&n| {
            ast.is(n, Kind::Subquery)
                && ast.alias(n).is_empty()
                && ast.get(n, "pivots").truthy()
                && ast[n].parent.is_some_and(|p| ast.is(p, Kind::Subquery))
                && ast
                    .child(n, "this")
                    .is_some_and(|this| ast.is_any(this, &[Kind::Table, Kind::Subquery]))
        })
        .collect();
    for (i, wrapper) in wrappers.into_iter().enumerate() {
        let pivot = nodes(ast, wrapper, "pivots").last().copied();
        let name = match pivot.map(|pivot| ast.alias(pivot)) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => format!("_pivot{i}"),
        };
        let name = ("this", Value::from(name));
        let name = ast.create(Kind::Identifier, [name]);
        let alias = ast.create(Kind::TableAlias, [("this", Value::Node(name))]);
        ast.set(wrapper, "alias", alias);
    }
}

/// `STREAM t` and `STREAM(t)` read the columns of `t`, but the scopes do not look into them.
fn unstream(ast: &mut Ast, query: NodeId) {
    let streams: Vec<NodeId> = ast
        .walk(query, true)
        .filter(|&n| ast.is(n, Kind::Stream))
        .collect();
    for stream in streams {
        let Some(mut source) = ast.child(stream, "this") else {
            continue;
        };
        // The parentheses of `STREAM(t) AS a`, which would make it a derived table
        if ast.is(source, Kind::Subquery)
            && ["sample", "pivots", "joins"]
                .iter()
                .all(|key| !ast.get(source, key).truthy())
            && let Some(table) = ast.child(source, "this")
            && ast.is(table, Kind::Table)
            && ast.alias(table).is_empty()
            && !ast.get(table, "joins").truthy()
        {
            if let Some(alias) = ast.child(source, "alias") {
                ast.set(table, "alias", alias);
            }
            source = table;
        }
        // In parentheses, a `Table` around the stream holds what follows it
        let holder = ast[stream]
            .parent
            .filter(|&p| ast.is(p, Kind::Table) && ast.child(p, "this") == Some(stream));
        for from in std::iter::once(stream).chain(holder) {
            for key in ["alias", "joins", "laterals", "pivots", "sample"] {
                let value = ast.get(from, key).clone();
                if value.truthy() {
                    ast.set(source, key, value);
                }
            }
        }
        ast.replace(holder.unwrap_or(stream), source);
    }
}

/// The column of a query which is looked up by name.
struct Wanted<'a> {
    /// Which of its closed outputs have that name.
    found: &'a [usize],
    /// The name of its node.
    label: &'a str,
    column: &'a str,
    fields: &'a [String],
    /// A column list named the outputs, which makes each a column of its own.
    renamed: bool,
    /// Where to remember a node made for it.
    key: Option<(NodeId, String, Vec<String>)>,
}

/// Builds the nodes of the graph. A node is a source, a gap, or what its downstream is.
pub(crate) struct Graph<'a, 'l> {
    pub(crate) analysis: Analysis<'a, 'l>,
    nodes: Vec<Node>,
    finished: Vec<usize>,
    sources: FastMap<usize, SourceColumn>,
    unresolved: FastMap<usize, Unresolved>,
    cache: FastMap<(ScopeId, usize, Vec<String>), usize>,
    /// Nodes of a column of a relation, by its node.
    relations: FastMap<(NodeId, String, Vec<String>), usize>,
    /// The subqueries of each scope, by their queries.
    subqueries: FastMap<ScopeId, Rc<FastMap<NodeId, ScopeId>>>,
}

impl<'a, 'l> Graph<'a, 'l> {
    pub(crate) fn new(analysis: Analysis<'a, 'l>) -> Self {
        Self {
            analysis,
            nodes: Vec::new(),
            finished: Vec::new(),
            sources: FastMap::default(),
            unresolved: FastMap::default(),
            cache: FastMap::default(),
            relations: FastMap::default(),
            subqueries: FastMap::default(),
        }
    }

    fn columns(&mut self, root: ScopeId) -> Vec<OutputColumn> {
        let outputs = self.analysis.outputs(root);
        let mut columns = Vec::new();
        for (i, output) in outputs.iter().enumerate() {
            let node = self.output(root, i, &[]);
            let (sources, unresolved) = self.reachable(node);
            if self.analysis.exhausted() {
                break;
            }
            columns.push(OutputColumn {
                name: output.name.clone(),
                node,
                sources,
                unresolved,
            });
        }
        columns
    }

    /// What a column standing in `scope`, outside the select list, comes from. Such a clause may
    /// name a projection.
    pub(crate) fn column_sources(
        &mut self,
        scope: ScopeId,
        column: NodeId,
    ) -> (Vec<SourceColumn>, Vec<Unresolved>) {
        let query = self.analysis.scopes[scope].expression;
        let node = self.push(String::new(), query, query);
        self.reference(node, scope, None, column, &[]);
        let (sources, unresolved) = self.reachable(node);
        let unknown = |gap: &Unresolved| matches!(gap, Unresolved::UnknownColumn { .. });
        if !sources.is_empty()
            || !unresolved.iter().all(unknown)
            || !self.analysis.ast.text(column, "table").is_empty()
        {
            return (sources, unresolved);
        }
        let name = self.analysis.ast.name(column).to_owned();
        let outputs = self.analysis.outputs(scope);
        self.analysis.work += outputs.len() / SCAN;
        let aliased = outputs.iter().position(|output| {
            matches!(output.origin, Origin::Projection(p) if self.analysis.ast.is(p, Kind::Alias))
                && output.name == name
        });
        match aliased {
            Some(index) => {
                let found = self.output(scope, index, &[]);
                self.reachable(found)
            }
            None => (sources, unresolved),
        }
    }

    /// What the name `column` means in `scope`, as a key of `USING` does.
    pub(crate) fn named_sources(
        &mut self,
        scope: ScopeId,
        join: NodeId,
        column: &str,
    ) -> (Vec<SourceColumn>, Vec<Unresolved>) {
        let query = self.analysis.scopes[scope].expression;
        let node = self.push(String::new(), query, query);
        self.named_parts(node, scope, join, None, &[column.to_owned()]);
        let renamed = self.renamed_only(node);
        let (sources, mut unresolved) = self.reachable(node);
        if !renamed {
            let what = "a computed USING key".to_owned();
            unresolved.push(Unresolved::Unsupported { what });
        }
        (sources, unresolved)
    }

    /// Whether everything below `node` passes a column on, computing nothing.
    fn renamed_only(&mut self, node: usize) -> bool {
        let mut seen = FastSet::default();
        let mut stack = self.nodes[node].downstream.clone();
        while let Some(at) = stack.pop() {
            if !self.analysis.spend(1 + self.nodes[at].downstream.len()) {
                return false;
            }
            if !seen.insert(at) || self.sources.contains_key(&at) {
                continue;
            }
            // A gap says so itself
            if self.unresolved.contains_key(&at) {
                continue;
            }
            let ast = &*self.analysis.ast;
            let expression = ast.unalias(self.nodes[at].expression);
            let passes = [Kind::Column, Kind::Select, Kind::SetOperation];
            if !ast.is_any(expression, &passes) {
                return false;
            }
            stack.extend(&self.nodes[at].downstream);
        }
        true
    }

    /// The one physical column which `column` passes on unchanged: columns down to a source,
    /// without a gap. Only a set operation may have several ways down, which all end at it.
    pub(crate) fn plain(
        &mut self,
        scope: ScopeId,
        site: Option<NodeId>,
        column: NodeId,
    ) -> Option<SourceColumn> {
        let query = self.analysis.scopes[scope].expression;
        let root = self.push(String::new(), query, query);
        self.reference(root, scope, site, column, &[]);
        let [first] = self.nodes[root].downstream[..] else {
            return None;
        };
        let mut found: Option<SourceColumn> = None;
        let mut seen = FastSet::default();
        let mut stack = vec![first];
        while let Some(at) = stack.pop() {
            if !self.analysis.spend(1) {
                return None;
            }
            if !seen.insert(at) {
                continue;
            }
            if self.unresolved.contains_key(&at) {
                return None;
            }
            let downstream = &self.nodes[at].downstream;
            if let Some(source) = self.sources.get(&at) {
                if !downstream.is_empty()
                    || !self.analysis.spend(source.size())
                    || found.as_ref().is_some_and(|found| found != source)
                {
                    return None;
                }
                if found.is_none() {
                    found = Some(source.clone());
                }
                continue;
            }
            let ast = &*self.analysis.ast;
            let expression = self.nodes[at].expression;
            let passes = [Kind::Column, Kind::Select, Kind::SetOperation];
            if !ast.is_any(ast.unalias(expression), &passes)
                || downstream.is_empty()
                || downstream.len() > 1 && !ast.is(expression, Kind::SetOperation)
                || !self.analysis.spend(downstream.len())
            {
                return None;
            }
            stack.extend(&self.nodes[at].downstream);
        }
        found
    }

    /// The sources and gaps at and below `node`.
    fn reachable(&mut self, node: usize) -> (Vec<SourceColumn>, Vec<Unresolved>) {
        let (mut sources, mut unresolved) = (Vec::new(), Vec::new());
        let mut known_small: Vec<&SourceColumn> = Vec::new();
        let mut known_set: Option<FastSet<&SourceColumn>> = None;
        let mut gaps_small: Vec<&Unresolved> = Vec::new();
        let mut gaps_set: Option<FastSet<&Unresolved>> = None;
        let mut seen = FastSet::default();
        let mut queue = vec![node];
        while let Some(at) = queue.pop() {
            if !self.analysis.spend(1) {
                break;
            }
            if !seen.insert(at) {
                continue;
            }
            queue.extend(self.nodes[at].downstream.iter().rev());
            if let Some(source) = self.sources.get(&at) {
                let is_new = if let Some(set) = &mut known_set {
                    set.insert(source)
                } else if known_small.contains(&source) {
                    false
                } else if known_small.len() < 8 {
                    known_small.push(source);
                    true
                } else {
                    let mut set: FastSet<&SourceColumn> = known_small.drain(..).collect();
                    let inserted = set.insert(source);
                    known_set = Some(set);
                    inserted
                };
                if is_new {
                    self.analysis.work += source.size();
                    sources.push(source.clone());
                }
            }
            if let Some(gap) = self.unresolved.get(&at) {
                let is_new = if let Some(set) = &mut gaps_set {
                    set.insert(gap)
                } else if gaps_small.contains(&gap) {
                    false
                } else if gaps_small.len() < 8 {
                    gaps_small.push(gap);
                    true
                } else {
                    let mut set: FastSet<&Unresolved> = gaps_small.drain(..).collect();
                    let inserted = set.insert(gap);
                    gaps_set = Some(set);
                    inserted
                };
                if is_new {
                    self.analysis.work += gap.size();
                    unresolved.push(gap.clone());
                }
            }
        }
        (sources, unresolved)
    }

    fn push(&mut self, name: String, expression: NodeId, source: NodeId) -> usize {
        self.analysis.work += 1 + size(&name);
        self.nodes.push(Node {
            name,
            expression,
            source,
            downstream: Vec::new(),
            source_name: String::new(),
            reference_node_name: String::new(),
        });
        self.nodes.len() - 1
    }

    /// A node without downstream under `parent`.
    fn leaf(&mut self, parent: usize, name: String, expression: Option<NodeId>) -> usize {
        let expression =
            expression.unwrap_or_else(|| self.analysis.ast.create(Kind::Placeholder, []));
        let leaf = self.push(name, expression, expression);
        self.nodes[parent].downstream.push(leaf);
        self.finished.push(leaf);
        leaf
    }

    fn gap(&mut self, parent: usize, name: String, gap: Unresolved) {
        self.analysis.work += gap.size();
        let leaf = self.leaf(parent, name, None);
        self.unresolved.insert(leaf, gap);
    }

    /// The node of output `index` of a scope, followed through the struct path `fields`.
    fn output(&mut self, scope: ScopeId, index: usize, fields: &[String]) -> usize {
        ferrosql_sql::helper::maybe_grow(|| {
            let key = (scope, index, fields.to_vec());
            if let Some(&node) = self.cache.get(&key) {
                return node;
            }
            let outputs = self.analysis.outputs(scope);
            let query = self.analysis.scopes[scope].expression;
            let output = outputs[index].clone();
            let expression = match output.origin {
                Origin::Projection(projection) => projection,
                _ => query,
            };
            let node = self.push(output.name.clone(), expression, query);
            self.analysis.work += fields.iter().map(|field| size(field)).sum::<usize>();
            self.cache.insert(key, node);
            if self.analysis.exhausted() {
                return node;
            }
            match output.origin {
                Origin::Projection(projection) => self.projection(node, scope, projection, fields),
                Origin::Star {
                    source,
                    column,
                    merged,
                } => {
                    let relations = self.analysis.relations(scope).unwrap_or_default();
                    if let Some(relation) = relations.iter().find(|r| r.node == source) {
                        let column = column.unwrap_or_else(|| "*".to_owned());
                        if self.analysis.is_another(scope, index, relation) {
                            let candidates = vec![format!("{}.{column}", relation.name)];
                            let gap = Unresolved::Ambiguous { column, candidates };
                            self.gap(node, output.name, gap);
                            self.finished.push(node);
                            return node;
                        }
                        self.relation(node, scope, relation, &column, fields);
                        let (others, unsure) = match merged {
                            true => self.analysis.merged(scope, source, &column),
                            false => Default::default(),
                        };
                        for other in others {
                            self.relation(node, scope, &other, &column, fields);
                        }
                        if !unsure.is_empty() {
                            let candidates = unsure;
                            let gap = Unresolved::Ambiguous {
                                column: column.clone(),
                                candidates,
                            };
                            self.gap(node, format!("{}.{column}", relation.name), gap);
                        }
                    }
                }
                Origin::Position { index: at, .. } => {
                    let operands = self.analysis.scopes[scope].set_operation_scopes.clone();
                    let shape = operands.first().map(|&left| self.analysis.shape(left).0);
                    for operand in operands {
                        let outputs = self.analysis.outputs(operand);
                        let aligned = shape == Some(self.analysis.shape(operand).0);
                        // Positions after an unexpanded `*` are only known if the operands line up
                        let open = outputs.open.first().is_some_and(|&first| first <= at);
                        // An operand's own `*` stands for all of its columns, wherever it is
                        let star =
                            output.name == "*" && outputs.get(at).is_some_and(Output::is_open);
                        if at < outputs.len() && (aligned || !open || star) {
                            let child = self.output(operand, at, fields);
                            self.nodes[node].downstream.push(child);
                        } else {
                            let what = match open {
                                true => "a column position after an unexpanded `*`",
                                false => "set operands of different width",
                            };
                            let what = what.to_owned();
                            let name = output.name.clone();
                            self.gap(node, name, Unresolved::Unsupported { what });
                        }
                    }
                }
                Origin::Named => {
                    for operand in self.analysis.scopes[scope].set_operation_scopes.clone() {
                        let outputs = self.analysis.outputs(operand);
                        if !self.analysis.spend(1 + outputs.len() / SCAN) {
                            break;
                        }
                        if let Some(at) = outputs.iter().position(|o| o.name == output.name) {
                            let child = self.output(operand, at, fields);
                            self.nodes[node].downstream.push(child);
                        }
                    }
                }
                Origin::Struct(column) => self.struct_star(node, scope, Some(column), column),
                Origin::Ambiguous {
                    sources,
                    candidates,
                } => {
                    let relations = self.analysis.relations(scope).unwrap_or_default();
                    for source in sources {
                        if let Some(relation) = relations.iter().find(|r| r.node == source) {
                            self.relation(node, scope, relation, "*", fields);
                        }
                    }
                    let gap = Unresolved::Ambiguous {
                        column: "*".to_owned(),
                        candidates,
                    };
                    self.gap(node, output.name, gap);
                }
                Origin::Unsupported(what) => {
                    self.gap(node, output.name, Unresolved::Unsupported { what });
                }
            }
            self.finished.push(node);
            node
        })
    }

    /// Links `node` to everything the projection reads.
    fn projection(&mut self, node: usize, scope: ScopeId, projection: NodeId, fields: &[String]) {
        // A struct path only carries through a column which is passed on unchanged
        let inner = self.analysis.ast.unalias(projection);
        let fields = match self.analysis.ast.is(inner, Kind::Column) {
            true => fields,
            false => &[],
        };
        self.expression(node, scope, Some(projection), projection, fields);
    }

    /// Links `node` to the columns, stars and subqueries of `expression`.
    fn expression(
        &mut self,
        node: usize,
        scope: ScopeId,
        site: Option<NodeId>,
        expression: NodeId,
        fields: &[String],
    ) {
        let ast = &*self.analysis.ast;
        let mut found = walk_in_scope(ast, expression);
        if found.iter().any(|&n| ast.is(n, Kind::Window)) {
            let (windows, defined) = named_windows(ast, found.iter().copied());
            found.extend(windows.into_iter().flat_map(|w| walk_in_scope(ast, w)));
            if !defined {
                let what = NO_WINDOW.to_owned();
                self.gap(node, String::new(), Unresolved::Unsupported { what });
            }
        }
        let ast = &*self.analysis.ast;
        let mut columns = Vec::new();
        let mut stars = Vec::new();
        for &item in &found {
            if ast.is(item, Kind::Column) && !excludes(ast, item) {
                columns.push(item);
            } else if is_call_star(ast, item) {
                stars.push(item);
            }
        }
        for column in columns {
            self.reference(node, scope, site, column, fields);
        }
        for star in stars {
            self.call_star(node, scope, star);
        }

        if !self.analysis.scopes[scope].subquery_scopes.is_empty() {
            let analysis = &self.analysis;
            let subqueries = self.subqueries.entry(scope).or_insert_with(|| {
                let children = analysis.scopes[scope].subquery_scopes.iter();
                Rc::new(
                    children
                        .map(|&child| (analysis.scopes[child].expression, child))
                        .collect(),
                )
            });
            let subqueries = Rc::clone(subqueries);
            for query in found {
                // `EXISTS` reads rows, not columns
                let ast = &*self.analysis.ast;
                let exists = ast[query]
                    .parent
                    .is_some_and(|parent| ast.is(parent, Kind::Exists));
                if let Some(&child) = subqueries.get(&query)
                    && !exists
                {
                    self.all_outputs(node, child);
                }
            }
        }
    }

    /// `struct(*)`: every column of every source.
    fn call_star(&mut self, node: usize, scope: ScopeId, star: NodeId) {
        let relations = self.analysis.relations(scope).unwrap_or_default();
        for relation in relations.iter() {
            self.relation_star(node, scope, relation, star);
        }
    }

    /// Links `node` to the columns of a relation which the `*` at `star` takes.
    fn relation_star(&mut self, node: usize, scope: ScopeId, relation: &Relation, star: NodeId) {
        let except = self.analysis.excluded(star);
        if self.analysis.excludes_a_joined_column(scope, &except) {
            let what = EXCEPT_JOINED.to_owned();
            self.gap(node, "*".to_owned(), Unresolved::Unsupported { what });
        }
        let except: FastSet<&str> = except
            .iter()
            .filter(|(table, _)| table.is_empty() || *table == relation.name)
            .map(|(_, name)| name.as_str())
            .collect();
        if except.is_empty() {
            return self.relation(node, scope, relation, "*", &[]);
        }
        let columns = self.analysis.columns(relation);
        // Names may repeat in a query, so its columns are taken by position
        if let Source::Scope(child) = relation.source
            && !columns.open
            && self.analysis.scopes[child].scope_type != ScopeType::Udtf
            && nodes(self.analysis.ast, relation.node, "pivots").is_empty()
            && self.analysis.outputs(child).len() == columns.names.len()
        {
            for (i, name) in columns.names.iter().enumerate() {
                if !except.contains(name.as_str()) && self.analysis.spend(1) {
                    let found = self.output(child, i, &[]);
                    self.nodes[node].downstream.push(found);
                }
            }
            return;
        }
        for name in &columns.names {
            if !except.contains(name.as_str()) && self.analysis.spend(1) {
                self.relation(node, scope, relation, name, &[]);
            }
        }
        if columns.open {
            self.relation(node, scope, relation, "*", &[]);
        }
    }

    /// The sources and gaps of a `*` in a call which stands outside the select list.
    pub(crate) fn star_sources(
        &mut self,
        scope: ScopeId,
        star: NodeId,
    ) -> (Vec<SourceColumn>, Vec<Unresolved>) {
        let query = self.analysis.scopes[scope].expression;
        let node = self.push(String::new(), query, query);
        self.call_star(node, scope, star);
        self.reachable(node)
    }

    /// Links `node` to every output of `scope`.
    fn all_outputs(&mut self, node: usize, scope: ScopeId) {
        for i in 0..self.analysis.outputs(scope).len() {
            if !self.analysis.spend(1) {
                return;
            }
            let found = self.output(scope, i, &[]);
            self.nodes[node].downstream.push(found);
        }
    }

    fn reference(
        &mut self,
        node: usize,
        scope: ScopeId,
        site: Option<NodeId>,
        column: NodeId,
        fields: &[String],
    ) {
        let ast = &*self.analysis.ast;
        let star = ast
            .child(column, "this")
            .filter(|&this| ast.is(this, Kind::Star));
        if let Some(star) = star {
            let qualifier: Vec<String> = self
                .analysis
                .star_qualifier(column)
                .into_iter()
                .map(str::to_owned)
                .collect();
            let parts: Vec<&str> = qualifier.iter().map(String::as_str).collect();
            let relations = self
                .analysis
                .relations_at(scope, column)
                .unwrap_or_default();
            let matching: Vec<&Relation> = relations
                .iter()
                .filter(|relation| self.analysis.matches_qualifier(relation, &parts, column))
                .collect();
            let Some(&first) = matching.first() else {
                self.struct_star(node, scope, site, column);
                return;
            };
            if matching
                .iter()
                .skip(1)
                .any(|relation| !self.analysis.same_table(relation, first))
            {
                for relation in &matching {
                    self.relation_star(node, scope, relation, star);
                }
                let candidates = matching
                    .iter()
                    .map(|relation| self.analysis.describe(relation))
                    .collect();
                let gap = Unresolved::Ambiguous {
                    column: "*".to_owned(),
                    candidates,
                };
                self.gap(node, "*".to_owned(), gap);
                return;
            }
            self.relation_star(node, scope, first, star);
            return;
        }
        let ast = &*self.analysis.ast;
        let identifiers = self.analysis.column_parts(column);
        let mut parts: Vec<String> = identifiers
            .into_iter()
            .map(|part| ast.name(part).to_owned())
            .collect();
        parts.extend_from_slice(fields);
        self.named_parts(node, scope, column, site, &parts);
    }

    /// The names of the struct column of `column.*`.
    fn struct_path(&self, column: NodeId) -> Vec<String> {
        let ast = &*self.analysis.ast;
        let parts = ast.parts(column).unwrap_or_default();
        let mut parts: Vec<String> = parts.into_iter().map(|p| ast.name(p).to_owned()).collect();
        parts.pop();
        parts
    }

    /// Links `node` to the struct column of `column.*`, with the gap of its unknown fields.
    fn struct_star(&mut self, node: usize, scope: ScopeId, site: Option<NodeId>, column: NodeId) {
        let mut parts = self.struct_path(column);
        parts.push("*".to_owned());
        let name = parts.join(".");
        self.named_parts(node, scope, column, site, &parts);
        let what = "the fields of a struct".to_owned();
        self.gap(node, name, Unresolved::Unsupported { what });
    }

    /// Links `node` to what the column `parts` means in `scope`.
    fn named_parts(
        &mut self,
        node: usize,
        scope: ScopeId,
        at: NodeId,
        site: Option<NodeId>,
        parts: &[String],
    ) {
        match self.analysis.resolve(scope, at, site, parts) {
            Resolution::Relations {
                scope,
                relations,
                column,
                fields,
                unsure,
            } => {
                for relation in relations {
                    self.relation(node, scope, &relation, &column, &fields);
                }
                if !unsure.is_empty() {
                    let candidates = unsure;
                    self.gap(
                        node,
                        parts.join("."),
                        Unresolved::Ambiguous { column, candidates },
                    );
                }
            }
            Resolution::Alias {
                projection,
                name,
                fields,
            } => match self.alias(scope, projection, &name, &fields) {
                Some(child) => self.nodes[node].downstream.push(child),
                None => self.gap(node, parts.join("."), not_followed()),
            },
            Resolution::Shadowed {
                relation,
                column,
                by,
                ..
            } => {
                let mut candidates = Vec::with_capacity(by.len() + 1);
                for candidate in by.iter().chain(std::iter::once(&relation)) {
                    let name = self.analysis.describe(candidate);
                    if !self.analysis.spend(size(&name)) {
                        break;
                    }
                    candidates.push(name);
                }
                self.gap(
                    node,
                    parts.join("."),
                    Unresolved::Ambiguous { column, candidates },
                );
            }
            Resolution::Unresolved(mut gap) => {
                let name = parts.join(".");
                let mut carried = Vec::new();
                if let Unresolved::LateralAlias {
                    column,
                    candidates,
                    projection,
                    sources,
                } = &mut gap
                {
                    let query = self.analysis.scopes[scope].expression;
                    let aliased = nodes(self.analysis.ast, query, "expressions")[*projection];
                    // Not linked under `node`: these are not its sources
                    carried = match self.alias(scope, aliased, column, &parts[1..]) {
                        Some(found) => self.possible(found, candidates, sources),
                        None => vec![not_followed()],
                    };
                }
                for gap in std::iter::once(gap).chain(carried) {
                    self.gap(node, name.clone(), gap);
                }
            }
        }
    }

    /// Adds what an alias which may be meant reads to `candidates` and `sources`, also through the
    /// aliases it may mean itself. Returns its other gaps, which hold for whoever may mean it.
    fn possible(
        &mut self,
        alias: usize,
        candidates: &mut Vec<String>,
        sources: &mut Vec<SourceColumn>,
    ) -> Vec<Unresolved> {
        let (certain, gaps) = self.reachable(alias);
        let mut listed: FastSet<String> = candidates.iter().cloned().collect();
        let mut known = FastSet::default();
        let mut carried = Vec::new();
        let mut found = vec![certain];
        for gap in gaps {
            match gap {
                Unresolved::LateralAlias {
                    candidates: others,
                    sources,
                    ..
                } => {
                    for name in others {
                        if self.analysis.spend(size(&name)) && listed.insert(name.clone()) {
                            candidates.push(name);
                        }
                    }
                    found.push(sources);
                }
                gap => carried.push(gap),
            }
        }
        for source in found.into_iter().flatten() {
            if self.analysis.spend(source.size()) && known.insert(source.clone()) {
                sources.push(source);
            }
        }
        carried
    }

    /// [`Graph::possible`] of the projection at `projection`, which a clause of `scope` may mean.
    pub(crate) fn clause_alias(
        &mut self,
        scope: ScopeId,
        projection: usize,
        candidates: &mut Vec<String>,
        sources: &mut Vec<SourceColumn>,
    ) -> Vec<Unresolved> {
        let query = self.analysis.scopes[scope].expression;
        let aliased = nodes(self.analysis.ast, query, "expressions")[projection];
        let name = self.analysis.ast.alias(aliased).to_owned();
        match self.alias(scope, aliased, &name, &[]) {
            Some(found) => self.possible(found, candidates, sources),
            None => vec![not_followed()],
        }
    }

    /// The node of the output `projection` names `name`.
    fn alias(
        &mut self,
        scope: ScopeId,
        projection: NodeId,
        name: &str,
        fields: &[String],
    ) -> Option<usize> {
        let outputs = self.analysis.outputs(scope);
        self.analysis.work += outputs.len() / SCAN;
        let index = outputs.iter().position(|output| {
            output.name == name && matches!(output.origin, Origin::Projection(p) if p == projection)
        })?;
        Some(self.output(scope, index, fields))
    }

    /// Links `node` to a column of a relation of `scope`; `*` for all of them.
    fn relation(
        &mut self,
        node: usize,
        scope: ScopeId,
        relation: &Relation,
        column: &str,
        fields: &[String],
    ) {
        let name = format!("{}.{column}", relation.name);
        if self.analysis.rewraps(relation) {
            let what = "joins or a PIVOT around parentheses".to_owned();
            self.gap(node, name, Unresolved::Unsupported { what });
            return;
        }
        if nodes(self.analysis.ast, relation.node, "pivots").is_empty() {
            return self.unpivoted(node, scope, relation, column, fields);
        }
        match self.analysis.pivot_sources(relation, column) {
            Ok(sources) => {
                // A path into a struct holds only for a column which passes through
                let through = matches!(&sources[..], [only] if only == column);
                let fields = if through { fields } else { &[] };
                for source in sources {
                    self.unpivoted(node, scope, relation, &source, fields);
                }
            }
            Err(what) => {
                let what = what.to_owned();
                self.gap(node, name, Unresolved::Unsupported { what });
            }
        }
    }

    /// [`Self::relation`] before any `PIVOT` of it.
    fn unpivoted(
        &mut self,
        node: usize,
        scope: ScopeId,
        relation: &Relation,
        column: &str,
        fields: &[String],
    ) {
        let child = match relation.source {
            Source::Table(table) => return self.table(node, relation, table, column, fields),
            Source::Scope(child) => child,
        };
        // A generated column or one behind a `*` gets one node, however often it is read
        let key = (relation.whole, column.to_owned(), fields.to_vec());
        self.analysis.work += fields.iter().map(|field| size(field)).sum::<usize>();
        if let Some(&found) = self.relations.get(&key) {
            self.nodes[node].downstream.push(found);
            return;
        }
        if self.analysis.scopes[child].scope_type == ScopeType::Udtf {
            self.udtf(node, scope, relation, child, key);
        } else {
            self.query_column(node, relation, child, key);
        }
    }

    fn table(
        &mut self,
        node: usize,
        relation: &Relation,
        table: NodeId,
        column: &str,
        fields: &[String],
    ) {
        let name = format!("{}.{column}", relation.name);
        let ast = &*self.analysis.ast;
        let function = ast
            .child(table, "this")
            .is_some_and(|this| !ast.is(this, Kind::Identifier));
        if function {
            let what = "a table function".to_owned();
            self.gap(node, name, Unresolved::Unsupported { what });
            return;
        }
        let (catalog, db, base) = table_name(self.analysis.ast, table);
        let mut column = column.to_owned();

        let known = self.analysis.base_columns(relation);
        let physical = self.analysis.table_schema(table);
        let aliases = self.analysis.ast.alias_column_names(relation.node);
        self.analysis.work += aliases.len() / SCAN;
        let mut gap = None;
        if column == "*" {
            if !physical.complete {
                let table = self.analysis.describe(relation);
                gap = Some(Unresolved::AllColumns { table });
            }
        } else if let Some(position) = aliases.iter().position(|&alias| alias == column) {
            // A column list renames by position, which takes the schema to undo
            match physical.columns.get(position).filter(|_| physical.complete) {
                Some((found, _)) => column.clone_from(found),
                None => {
                    let what = "a column list over a table without a schema".to_owned();
                    self.gap(node, name, Unresolved::Unsupported { what });
                    return;
                }
            }
        } else if !known.open && !known.has(&column) {
            self.gap(node, name, Unresolved::UnknownColumn { column });
            return;
        }
        let leaf = self.leaf(node, name, Some(table));
        let source = SourceColumn {
            catalog,
            db,
            table: base,
            column,
            fields: fields.to_vec(),
        };
        self.analysis.work += source.size();
        self.sources.insert(leaf, source);
        if let Some(gap) = gap {
            self.unresolved.insert(leaf, gap);
        }
    }

    /// Every column of a generated table comes from what the generator reads.
    fn udtf(
        &mut self,
        node: usize,
        scope: ScopeId,
        relation: &Relation,
        child: ScopeId,
        key: (NodeId, String, Vec<String>),
    ) {
        let name = format!("{}.{}", relation.name, key.1);
        let udtf = self.analysis.scopes[child].expression;
        let generated = self.push(name.clone(), udtf, udtf);
        self.relations.insert(key, generated);
        self.nodes[node].downstream.push(generated);
        let subqueries = self.analysis.scopes[child].subquery_scopes.clone();
        let ast = &*self.analysis.ast;
        let inputs = match ast.is(udtf, Kind::Lateral) {
            true => ast.child(udtf, "this").into_iter().collect(),
            false => nodes(ast, udtf, "expressions"),
        };
        if inputs.iter().any(|&input| ast.is(input, Kind::Subquery)) {
            // Which column is which is not followed, but a `*` takes them all
            if name.ends_with(".*") {
                for &subquery in &subqueries {
                    self.all_outputs(generated, subquery);
                }
            }
            let what = "a lateral subquery".to_owned();
            self.gap(generated, name, Unresolved::Unsupported { what });
            self.finished.push(generated);
            return;
        }
        // The subqueries of a generator are in its own scope
        for subquery in subqueries {
            let query = self.analysis.scopes[subquery].expression;
            let ast = &*self.analysis.ast;
            if !ast[query].parent.is_some_and(|p| ast.is(p, Kind::Exists)) {
                self.all_outputs(generated, subquery);
            }
        }
        let ast = &*self.analysis.ast;
        if !ast.is(udtf, Kind::Values) {
            for input in inputs {
                self.expression(generated, scope, None, input, &[]);
            }
        }
        self.finished.push(generated);
    }

    /// A column of a derived table or CTE.
    fn query_column(
        &mut self,
        node: usize,
        relation: &Relation,
        child: ScopeId,
        key: (NodeId, String, Vec<String>),
    ) {
        let (column, fields) = (key.1.clone(), key.2.clone());
        if column == "*" {
            return self.all_outputs(node, child);
        }
        let renamed = self.analysis.ast.alias_column_names(relation.whole).len();
        self.analysis.work += renamed / SCAN;
        let listed = !self.analysis.scopes[child].outer_columns.is_empty() || renamed > 0;
        if listed && self.analysis.outputs(child).is_open() {
            let what = "a column list over a `*`".to_owned();
            let label = format!("{}.{column}", relation.name);
            self.gap(node, label, Unresolved::Unsupported { what });
            return;
        }
        // The names after a column list; those of closed outputs line up with them
        let columns = self.analysis.base_columns(relation);
        let label = format!("{}.{column}", relation.name);
        let wanted = Wanted {
            found: columns.find(&column),
            label: &label,
            column: &column,
            fields: &fields,
            renamed: listed,
            key: Some(key),
        };
        self.named(node, child, wanted);
    }

    /// Links `node` to the column of `scope` which is `found` among its closed outputs.
    fn named(&mut self, node: usize, scope: ScopeId, wanted: Wanted<'_>) {
        ferrosql_sql::helper::maybe_grow(|| {
            let Wanted {
                found,
                label,
                column,
                fields,
                renamed,
                key,
            } = wanted;
            let outputs = self.analysis.outputs(scope);
            let explicit: Vec<usize> = match outputs.is_open() {
                // A column list may be longer than the query is wide
                false => {
                    let listed = found.iter().copied().take(MAX_SAME + 1);
                    listed.filter(|&i| i < outputs.len()).collect()
                }
                true if found.is_empty() => Vec::new(),
                true => {
                    self.analysis.work += outputs.len() / SCAN;
                    let closed = (0..outputs.len()).filter(|&i| outputs[i].is_named());
                    let closed: Vec<usize> = closed.collect();
                    let listed = found.iter().filter_map(|&i| closed.get(i).copied());
                    listed.take(MAX_SAME + 1).collect()
                }
            };
            let one = explicit.len() == 1 || !renamed && self.analysis.one_column(scope, &explicit);
            if let Some(&index) = explicit.first().filter(|_| one) {
                let found = self.output(scope, index, fields);
                self.analysis.work += size(label);
                label.clone_into(&mut self.nodes[found].name);
                self.nodes[node].downstream.push(found);
                return;
            }
            let owned = column.to_owned();
            if explicit.len() > 1 {
                let candidates = vec![label.to_owned()];
                let column = owned;
                let gap = Unresolved::Ambiguous { column, candidates };
                self.gap(node, label.to_owned(), gap);
                return;
            }
            // Not listed, so it comes through one of the stars
            self.analysis.work += outputs.open.len() / SCAN;
            let open: Vec<&Output> = outputs.open.iter().map(|&i| &outputs[i]).collect();
            let Some(first) = open.first() else {
                let gap = Unresolved::UnknownColumn { column: owned };
                self.gap(node, label.to_owned(), gap);
                return;
            };
            if let Origin::Unsupported(what) = &first.origin {
                let what = what.clone();
                self.gap(node, label.to_owned(), Unresolved::Unsupported { what });
                return;
            }
            let query = self.analysis.scopes[scope].expression;
            let through = self.push(label.to_owned(), query, query);
            if let Some(key) = key {
                self.relations.insert(key, through);
            }
            self.nodes[node].downstream.push(through);
            self.finished.push(through);

            // A set operation: by name in the first operand, and in those which line up with it
            let operands = self.analysis.scopes[scope].set_operation_scopes.clone();
            if let Some(&left) = operands.first() {
                let (shape, _) = self.analysis.shape(left);
                for operand in operands {
                    if self.analysis.shape(operand).0 == shape {
                        let outputs = self.analysis.outputs(operand);
                        self.analysis.work += outputs.len() / SCAN;
                        let closed = outputs.iter().filter(|output| output.is_named());
                        let named = closed
                            .enumerate()
                            .filter(|(_, output)| output.name == column);
                        let found: Vec<usize> = named.map(|(i, _)| i).collect();
                        let wanted = Wanted {
                            found: &found,
                            label,
                            column,
                            fields,
                            renamed: false,
                            key: None,
                        };
                        self.named(through, operand, wanted);
                    } else {
                        let what = "a column position after an unexpanded `*`".to_owned();
                        self.gap(through, label.to_owned(), Unresolved::Unsupported { what });
                    }
                }
                return;
            }
            let relations = self.analysis.relations(scope).unwrap_or_default();
            self.analysis.work += open.len() * relations.len() / SCAN;
            let stars: Vec<&Relation> = open
                .iter()
                .filter_map(|output| match &output.origin {
                    Origin::Star { source, .. } => relations.iter().find(|r| r.node == *source),
                    _ => None,
                })
                .collect();
            // A field of the only struct which was expanded
            if let [Output { origin, .. }] = open[..]
                && let Origin::Struct(star) = origin
            {
                let mut parts = self.struct_path(*star);
                parts.push(owned);
                parts.extend_from_slice(fields);
                self.named_parts(through, scope, *star, Some(*star), &parts);
                return;
            }
            match stars[..] {
                [only] if open.len() == 1 => self.relation(through, scope, only, column, fields),
                _ => {
                    let mut candidates = Vec::new();
                    for output in &open {
                        match &output.origin {
                            Origin::Star { source, .. } => {
                                if let Some(relation) = relations.iter().find(|r| r.node == *source)
                                {
                                    let name = self.analysis.describe(relation);
                                    if !candidates.contains(&name) {
                                        candidates.push(name);
                                    }
                                }
                            }
                            Origin::Ambiguous {
                                candidates: amb, ..
                            } => {
                                for name in amb {
                                    if !candidates.contains(name) {
                                        candidates.push(name.clone());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let column = owned;
                    let gap = Unresolved::Ambiguous { column, candidates };
                    self.gap(through, label.to_owned(), gap);
                }
            }
        })
    }
}

/// Which columns are then left is not followed.
const EXCEPT_JOINED: &str = "`* EXCEPT` of one side of a USING or NATURAL join";

/// A `*` which an argument of a call is, as in `struct(*)`; `count(*)` reads rows.
pub(crate) fn is_call_star(ast: &Ast, node: NodeId) -> bool {
    let except = ["except_", "except"]
        .iter()
        .any(|key| ast.get(node, key).truthy());
    ast.is(node, Kind::Star)
        && ast[node].parent.is_some_and(|parent| {
            !ast.is_any(parent, &[Kind::Column, Kind::Select])
                && (except || !ast.is(parent, Kind::Count))
        })
}

/// Whether `column` is named by the `EXCEPT` of a `*`.
pub(crate) fn excludes(ast: &Ast, column: NodeId) -> bool {
    ast.is(column, Kind::Column)
        && ast[column]
            .parent
            .is_some_and(|parent| ast.is(parent, Kind::Star))
}

/// Dialects which are known not to see the names of the select list in `WHERE` and `ON`.
const NO_ALIAS_IN_WHERE: &[&str] = &[
    "bigquery",
    "databricks",
    "hive",
    "mysql",
    "postgres",
    "spark",
    "spark2",
    "tsql",
];

pub(crate) const NO_WINDOW: &str = "a window which is not defined, or by too many others";

/// The definitions in `WINDOW` clauses which the windows among `nodes` name, with those which
/// these name, and whether that is all. Each is looked up among all others, so not without end.
pub(crate) fn named_windows(
    ast: &Ast,
    found: impl IntoIterator<Item = NodeId>,
) -> (Vec<NodeId>, bool) {
    let (mut definitions, mut complete) = (Vec::new(), true);
    for node in found {
        let mut at = node;
        while ast.is(at, Kind::Window) && !ast.text(at, "alias").is_empty() {
            let name = ast.text(at, "alias");
            let mut above = std::iter::successors(ast[at].parent, |&at| ast[at].parent);
            let query = above.find(|&at| ast.is(at, Kind::Select));
            let windows = query.map_or(&[][..], |query| ast.get(query, "windows").items());
            let mut windows = windows.iter().filter_map(|window| window.as_node());
            let definition = windows.find(|&window| ast.name(window) == name);
            if definition.is_some_and(|definition| definitions.contains(&definition)) {
                break;
            }
            let Some(definition) = definition.filter(|_| definitions.len() < 16) else {
                complete = false;
                break;
            };
            definitions.push(definition);
            at = definition;
        }
    }
    (definitions, complete)
}

/// Whether an aggregate call is one over a window.
fn over_window(ast: &Ast, aggregate: NodeId) -> bool {
    let wrappers = [
        Kind::Filter,
        Kind::IgnoreNulls,
        Kind::RespectNulls,
        Kind::WithinGroup,
    ];
    let mut call = aggregate;
    while let Some(parent) = ast[call].parent
        && ast.child(parent, "this") == Some(call)
    {
        if ast.is(parent, Kind::Window) {
            return true;
        }
        if !ast.is_any(parent, &wrappers) {
            break;
        }
        call = parent;
    }
    false
}

/// Whether `node` has an aggregate, not counting those which are window calls or in a subquery.
pub(crate) fn aggregates(ast: &Ast, node: NodeId) -> bool {
    let query = |n| ast.is_any(n, &[Kind::Select, Kind::SetOperation]);
    ast.walk_pruned(node, true, query)
        .any(|at| ast.is(at, Kind::AggFunc) && !over_window(ast, at))
}
