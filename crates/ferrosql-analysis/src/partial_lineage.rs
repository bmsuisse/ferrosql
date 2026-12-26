//! Column lineage which never fails on a column it cannot resolve and never guesses a source.
//!
//! [`Analysis`] resolves names over the scopes of the parsed query without rewriting it; the graph
//! is built on top of it, so other questions about the query can ask it too.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use ferrosql_sql::ast::nodes;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, single_statement};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::lineage::{Lineage, Node};
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::qualify_tables::{self, qualify_tables};
use crate::optimizer::scope::{
    ScopeId, ScopeType, Scopes, Source, build_scope, find_all_in_scope, walk_in_scope,
};
use crate::parser::ParserOptions;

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
    let (ast, statement) = one_statement(sql, dialect)?;
    partial_lineage_of(ast, statement, dialect, schema)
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
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<PartialLineage, SqlglotError> {
    lineage_within(ast, statement, dialect, &mut schema, &mut 0)
}

/// [`partial_lineage_of`] which adds what it took to `total`.
pub(crate) fn lineage_within(
    mut ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    total: &mut usize,
) -> Result<PartialLineage, SqlglotError> {
    *total += check_size(&ast, statement)?;
    let (query, view_columns) = inner_query(&mut ast, statement)?;
    let (mut columns, graph) = match scopes_of(&mut ast, query, dialect) {
        Ok(Some((scopes, root))) => {
            let analysis = Analysis::new(&mut ast, scopes, schema, dialect);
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
    let query = qualify_tables(ast, query, dialect, qualify_tables::Options::default())?;
    build_scope(ast, query)
}

/// The query of a statement, and the column names a view gives it.
pub(crate) fn inner_query(
    ast: &mut Ast,
    statement: NodeId,
) -> Result<(NodeId, Vec<String>), SqlglotError> {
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
    while ast.is(query, Kind::Subquery)
        && ast.alias(query).is_empty()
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
    Ok((query, names))
}

/// An output of a query.
#[derive(Clone)]
pub(crate) struct Output {
    pub(crate) name: String,
    pub(crate) origin: Origin,
}

#[derive(Clone)]
pub(crate) enum Origin {
    /// A projection of a select.
    Projection(NodeId),
    /// What a `*` takes from a source: a column, or all of them when they are not known.
    Star {
        source: String,
        column: Option<String>,
    },
    /// The same position of both operands of a set operation; `open` where that is a `*`.
    Position {
        index: usize,
        open: bool,
    },
    /// `struct_column.*`, whose field names the types would tell.
    Struct(NodeId),
    Unsupported(String),
}

impl Output {
    /// The work of keeping a copy.
    fn size(&self) -> usize {
        let source = match &self.origin {
            Origin::Star { source, .. } => size(source) + size(&self.name),
            _ => 0,
        };
        2 + size(&self.name) + source
    }

    /// A `*` which stands for an unknown number of columns.
    pub(crate) fn is_open(&self) -> bool {
        matches!(
            self.origin,
            Origin::Star { column: None, .. }
                | Origin::Position { open: true, .. }
                | Origin::Struct(_)
                | Origin::Unsupported(_)
        )
    }
}

/// The outputs of a query, in order.
#[derive(Default)]
pub(crate) struct Outputs {
    list: Vec<Output>,
    /// The positions of those which are open.
    open: Vec<usize>,
}

impl Outputs {
    fn new(list: Vec<Output>) -> Self {
        let open = list.iter().enumerate().filter(|(_, o)| o.is_open());
        let open = open.map(|(i, _)| i).collect();
        Self { list, open }
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.open.is_empty()
    }
}

impl std::ops::Deref for Outputs {
    type Target = [Output];
    fn deref(&self) -> &[Output] {
        &self.list
    }
}

/// A source a scope selects from.
#[derive(Clone)]
pub(crate) struct Relation {
    pub(crate) name: String,
    pub(crate) node: NodeId,
    pub(crate) source: Source,
}

/// The columns a relation is known to have, and whether it may have more.
pub(crate) struct Columns {
    pub(crate) names: Vec<String>,
    pub(crate) open: bool,
    /// The positions of `names`, sorted by name.
    sorted: Vec<usize>,
}

impl Columns {
    fn new(names: Vec<String>, open: bool) -> Self {
        let mut sorted: Vec<usize> = (0..names.len()).collect();
        sorted.sort_by(|&a, &b| names[a].cmp(&names[b]));
        Self {
            names,
            open,
            sorted,
        }
    }

    /// The positions of `name`, in order.
    fn find(&self, name: &str) -> &[usize] {
        let from = self.sorted.partition_point(|&i| *self.names[i] < *name);
        let found = &self.sorted[from..];
        &found[..found.partition_point(|&i| self.names[i] == name)]
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        !self.find(name).is_empty()
    }
}

/// What the select list of a scope names and reads, by the positions of its projections.
#[derive(Default)]
pub(crate) struct SelectList {
    positions: HashMap<NodeId, usize>,
    /// The projections with an alias of that name.
    defined: HashMap<String, Vec<usize>>,
    /// The first projection which reads a column of that name, by the name and its qualifier.
    read: HashMap<String, HashMap<String, usize>>,
}

/// What a column reference means.
pub(crate) enum Resolution {
    /// Columns of relations of a scope, each with the struct path below it. Several for the merged
    /// column of a `USING` join.
    Relations {
        scope: ScopeId,
        relations: Vec<Relation>,
        column: String,
        fields: Vec<String>,
    },
    /// An earlier projection of the same select.
    Alias {
        projection: NodeId,
        name: String,
        fields: Vec<String>,
    },
    Unresolved(Unresolved),
}

/// Where each `*` of unknown width stands and what it is over.
pub(crate) type Shape = Vec<Option<String>>;

/// Catalog, db and name.
pub(crate) type TableName = (Option<String>, Option<String>, String);

pub(crate) fn table_name(ast: &Ast, table: NodeId) -> TableName {
    let part = |key| Some(ast.text(table, key).to_owned()).filter(|part| !part.is_empty());
    (part("catalog"), part("db"), ast.name(table).to_owned())
}

/// The `schema` of [`partial_lineage`] from a list of tables by their possibly dotted names,
/// matched as by [`check_tables`](crate::check::check_tables).
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::partial_lineage::{TableSchema, partial_lineage, table_lookup};
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let table = TableSchema { columns: vec![("a".to_owned(), None)], complete: true };
/// let tables = [("s.t".to_owned(), table)];
/// let found = partial_lineage("SELECT * FROM t", &dialect, table_lookup(&tables, &dialect))?;
/// assert_eq!(found.columns[0].name, "a");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn table_lookup<'t>(
    tables: &'t [(String, TableSchema)],
    dialect: &Dialect,
) -> impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema> + use<'t> {
    let named = NamedTables::new(tables, dialect);
    move |catalog, db, name| named.get(catalog, db, name)
}

/// Tables by their possibly dotted names, as [`check_tables`](crate::check::check_tables) and
/// [`output_schema_tables`](crate::output_schema::output_schema_tables) take them.
pub(crate) struct NamedTables<'t>(HashMap<String, Vec<NamedTable<'t>>>);

/// Catalog, db and schema of a table of one name.
type NamedTable<'t> = (Option<String>, Option<String>, &'t TableSchema);

impl<'t> NamedTables<'t> {
    pub(crate) fn new(tables: &'t [(String, TableSchema)], dialect: &Dialect) -> Self {
        let mut by_name: HashMap<_, Vec<_>> = HashMap::new();
        for (written, schema) in tables {
            if let Some((catalog, db, name)) = written_name(written, dialect) {
                let found = by_name.entry(name).or_default();
                found.push((catalog, db, schema));
            }
        }
        Self(by_name)
    }

    /// A name matches as far as both sides give it. Where several tables match and none exactly,
    /// the columns are not known.
    pub(crate) fn get(
        &self,
        catalog: Option<&str>,
        db: Option<&str>,
        name: &str,
    ) -> Option<TableSchema> {
        let fits = |part: &Option<String>, asked: Option<&str>| {
            part.is_none() || asked.is_none() || part.as_deref() == asked
        };
        let found = self.0.get(name)?.iter();
        let found: Vec<_> = found
            .filter(|(c, d, _)| fits(c, catalog) && fits(d, db))
            .collect();
        let exact = found
            .iter()
            .find(|(c, d, _)| c.as_deref() == catalog && d.as_deref() == db);
        match (exact, found.as_slice()) {
            (Some((.., schema)), _) | (None, [(.., schema)]) => Some((*schema).clone()),
            (None, []) => None,
            (None, _) => Some(TableSchema::default()),
        }
    }
}

/// A table name, normalized as those of a query are.
fn written_name(written: &str, dialect: &Dialect) -> Option<TableName> {
    let parsed = dialect.parse_into(Kind::Table, written, ParserOptions::default());
    let parsed = parsed.ok().and_then(|(ast, table)| {
        let table = table.into_iter().next().flatten()?;
        Some((ast, table))
    });
    let Some((mut ast, table)) = parsed else {
        // Such as `my-project.sales.orders`, written without quotes
        let mut parts = written.rsplit('.').map(str::to_lowercase);
        let [name, db, catalog] = std::array::from_fn(|_| parts.next());
        return Some((catalog, db, name?));
    };
    let table = normalize_identifiers(&mut ast, table, dialect, false);
    Some(table_name(&ast, table)).filter(|(.., name)| !name.is_empty())
}

/// The scopes of a query, and what names mean in them.
pub(crate) struct Analysis<'a, 'l> {
    pub(crate) ast: &'a mut Ast,
    pub(crate) scopes: Scopes,
    pub(crate) lookup: &'a mut Lookup<'l>,
    pub(crate) dialect: &'a Dialect,
    pub(crate) tables: HashMap<TableName, Rc<TableSchema>>,
    pub(crate) outputs: HashMap<ScopeId, Rc<Outputs>>,
    /// By the node of the relation.
    pub(crate) columns: HashMap<NodeId, Rc<Columns>>,
    pub(crate) work: usize,
    /// The tables `lookup` answered `None` for.
    pub(crate) unknown: HashSet<TableName>,
    /// The `SEMI` and `ANTI` joins of each scope.
    pub(crate) filtering: HashMap<ScopeId, Rc<Vec<NodeId>>>,
    /// What [`Analysis::relations_at`] found, by scope and the join around the place.
    pub(crate) seen: HashMap<(ScopeId, Option<NodeId>), Result<Vec<Relation>, Unresolved>>,
    pub(crate) select_lists: HashMap<ScopeId, Rc<SelectList>>,
    /// [`Analysis::shape`] of each scope, and a number for each shape.
    pub(crate) shapes: HashMap<ScopeId, (usize, Rc<Shape>)>,
    pub(crate) shape_ids: HashMap<Rc<Shape>, usize>,
    /// Take a query with an expression in its select list as having columns of unknown names, which
    /// each engine gives its own.
    pub(crate) opaque: bool,
    /// Look unqualified names up as if no source, at any depth, had unknown columns.
    pub(crate) closed_only: bool,
}

impl<'a, 'l> Analysis<'a, 'l> {
    pub(crate) fn new(
        ast: &'a mut Ast,
        scopes: Scopes,
        lookup: &'a mut Lookup<'l>,
        dialect: &'a Dialect,
    ) -> Self {
        Self {
            ast,
            scopes,
            lookup,
            dialect,
            tables: HashMap::new(),
            outputs: HashMap::new(),
            columns: HashMap::new(),
            unknown: HashSet::new(),
            filtering: HashMap::new(),
            seen: HashMap::new(),
            select_lists: HashMap::new(),
            shapes: HashMap::new(),
            shape_ids: HashMap::new(),
            opaque: false,
            closed_only: false,
            work: 0,
        }
    }

    /// Whether there was too much to do. What is found after that is cut short.
    pub(crate) fn exhausted(&self) -> bool {
        self.work > MAX_WORK
    }

    /// Counts `work`; `false` if that was too much.
    pub(crate) fn spend(&mut self, work: usize) -> bool {
        self.work = self.work.saturating_add(work);
        !self.exhausted()
    }

    /// What the caller knows about a table, its column names normalized like those of the query.
    pub(crate) fn table_schema(&mut self, table: NodeId) -> Rc<TableSchema> {
        let name = table_name(self.ast, table);
        if let Some(found) = self.tables.get(&name) {
            return Rc::clone(found);
        }
        if self.exhausted() {
            return Rc::default();
        }
        let mut schema = (self.lookup)(name.0.as_deref(), name.1.as_deref(), &name.2);
        if schema.is_none() {
            self.unknown.insert(name.clone());
        }
        // Not in the tree of the query, which would keep a node for each
        let mut scratch = Ast::new();
        for (column, _) in schema.iter_mut().flat_map(|schema| &mut schema.columns) {
            self.work += 1 + size(column);
            let name = Name::Str(column);
            let Ok(identifier) = scratch.to_identifier(name, Some(true), true) else {
                continue;
            };
            let identifier = normalize_identifiers(&mut scratch, identifier, self.dialect, false);
            scratch.name(identifier).clone_into(column);
        }
        let schema = Rc::new(schema.unwrap_or_default());
        self.tables.insert(name, Rc::clone(&schema));
        schema
    }

    /// Whether a source of `scope` has the column `name`; `None` if none is seen to but one may.
    pub(crate) fn listed(&mut self, scope: ScopeId, name: &str) -> Option<bool> {
        let mut open = false;
        for relation in self.relations(scope).ok()? {
            let columns = self.columns(&relation);
            if columns.has(name) {
                return Some(true);
            }
            open |= columns.open;
        }
        (!open).then_some(false)
    }

    /// The relations the select list and the clauses of `scope` see.
    pub(crate) fn relations(&mut self, scope: ScopeId) -> Result<Vec<Relation>, Unresolved> {
        let query = self.scopes[scope].expression;
        self.relations_at(scope, query)
    }

    /// The `SEMI` and `ANTI` joins among the sources of `scope`, those in parentheses too.
    pub(crate) fn filtering_joins(&mut self, scope: ScopeId) -> Rc<Vec<NodeId>> {
        if let Some(found) = self.filtering.get(&scope) {
            return Rc::clone(found);
        }
        let references = self.scopes.references(self.ast, scope);
        let ast = &*self.ast;
        let query = self.scopes[scope].expression;
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        let holders = references.iter().flat_map(|&(_, node)| {
            std::iter::successors(Some(node), |&at| ast[at].parent).take_while(|&at| at != query)
        });
        for holder in std::iter::once(query).chain(holders) {
            if seen.insert(holder) {
                let joins = nodes(ast, holder, "joins").into_iter();
                found.extend(joins.filter(|&join| ast.is_semi_or_anti_join(join)));
            }
        }
        let found = Rc::new(found);
        self.filtering.insert(scope, Rc::clone(&found));
        found
    }

    /// Every relation of `scope`, seen or not. `selected_sources` leaves out what only filters
    /// by name, which also hides a relation of that name on the other side.
    pub(crate) fn all_relations(&mut self, scope: ScopeId) -> Result<Vec<Relation>, Unresolved> {
        let references = self.scopes.references(self.ast, scope);
        let mut found = Vec::new();
        // Whether all of a name are tables
        let mut names = HashMap::new();
        for (name, node) in references {
            let table =
                self.ast.is(node, Kind::Table) && nodes(self.ast, node, "pivots").is_empty();
            // Sources are kept by name, so one of two of a name is lost there: a table is taken
            // by its node, and which of two queries is which is not known
            if let Some(tables) = names.insert(name.clone(), table)
                && !(tables && table)
            {
                return Err(used_twice(&name));
            }
            let source = if table {
                let cte = self.scopes[scope].cte_sources.get(self.ast.name(node));
                let cte = cte.filter(|_| self.ast.text(node, "db").is_empty());
                Some(cte.copied().unwrap_or(Source::Table(node)))
            } else {
                self.scopes[scope].sources.get(&name).copied()
            };
            if let Some(source) = source {
                found.push(Relation { name, node, source });
            }
        }
        Ok(found)
    }

    /// The relations which `at`, a node of `scope` or of a query inside it, sees. The side a
    /// `SEMI` or `ANTI` join only filters by is seen by its own condition alone.
    pub(crate) fn relations_at(
        &mut self,
        scope: ScopeId,
        at: NodeId,
    ) -> Result<Vec<Relation>, Unresolved> {
        if self.exhausted() {
            return Err(too_much());
        }
        let joins = self.filtering_joins(scope);
        if joins.is_empty() {
            return self.selected_relations(scope);
        }
        // Only the join conditions around `at` change what it sees
        let ast = &*self.ast;
        let join = std::iter::successors(Some(at), |&node| ast[node].parent)
            .find(|&node| ast.is(node, Kind::Join));
        if let Some(found) = self.seen.get(&(scope, join)) {
            let found = found.clone();
            self.work += copied(found.iter().flatten().map(|r| r.name.as_str()));
            return found;
        }
        let mut found = self.all_relations(scope);
        if let Ok(relations) = &mut found {
            // Every relation is compared to every join, for every join around a column
            if !self.spend(relations.len() * joins.len() / SCAN) {
                return Err(too_much());
            }
            let ast = &*self.ast;
            let filters = filters(ast, &joins, at);
            relations.retain(|relation| sees(ast, &filters, relation.node));
            let mut names = HashSet::new();
            let twice = relations.iter().find(|relation| {
                let db = ["catalog", "db"].map(|key| ast.text(relation.node, key));
                !names.insert((relation.name.as_str(), db))
            });
            if let Some(twice) = twice {
                found = Err(used_twice(&twice.name));
            }
        }
        self.seen.insert((scope, join), found.clone());
        found
    }

    fn selected_relations(&mut self, scope: ScopeId) -> Result<Vec<Relation>, Unresolved> {
        let selected = self.scopes.selected_sources(self.ast, scope);
        let names = selected.iter().flat_map(|selected| &selected.0);
        self.work += copied(names.map(|(name, _)| name.as_str()));
        match selected {
            Ok(selected) => Ok(selected
                .0
                .into_iter()
                .map(|(name, (node, source))| Relation { name, node, source })
                .collect()),
            Err(error) => Err(Unresolved::Unsupported {
                what: error.to_string(),
            }),
        }
    }

    /// The physical name of a table relation, its alias otherwise.
    pub(crate) fn describe(&self, relation: &Relation) -> String {
        match relation.source {
            Source::Table(table) => {
                let parts = ["catalog", "db"].map(|key| self.ast.text(table, key));
                let mut name: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
                name.push(self.ast.name(table));
                name.join(".")
            }
            Source::Scope(_) => relation.name.clone(),
        }
    }

    #[recursive::recursive]
    pub(crate) fn columns(&mut self, relation: &Relation) -> Rc<Columns> {
        if let Some(found) = self.columns.get(&relation.node) {
            return Rc::clone(found);
        }
        if self.exhausted() {
            return Rc::new(Columns::new(Vec::new(), true));
        }
        let mut aliases: Vec<String> = match relation.source {
            Source::Table(_) => self.ast.alias_column_names(relation.node),
            Source::Scope(child) => {
                let outer = &self.scopes[child].outer_columns;
                outer.iter().map(String::as_str).collect()
            }
        }
        .into_iter()
        .map(str::to_owned)
        .collect();
        // `FROM cte AS r(b, a)` renames on top of the CTE's own list, by position too
        if matches!(relation.source, Source::Scope(_)) && self.ast.is(relation.node, Kind::Table) {
            let renamed = self.ast.alias_column_names(relation.node);
            for (i, name) in renamed.into_iter().enumerate() {
                match aliases.get_mut(i) {
                    Some(alias) => name.clone_into(alias),
                    None => aliases.push(name.to_owned()),
                }
            }
        }
        let mut unnamed_values = false;
        // `qualify_tables` names the columns of bare `VALUES` `_col_0`; Spark says `col1`
        if let Source::Scope(child) = relation.source
            && self.ast.is(self.scopes[child].expression, Kind::Values)
            && aliases
                .iter()
                .enumerate()
                .all(|(i, a)| *a == format!("_col_{i}"))
        {
            // Other engines have other names, so `check` must not rely on these
            unnamed_values = self.opaque;
            for (i, alias) in aliases.iter_mut().enumerate() {
                *alias = format!("col{}", i + 1);
            }
        }
        let (mut names, mut open) = match relation.source {
            Source::Table(table) => {
                let schema = self.table_schema(table);
                let names = schema.columns.iter().map(|(name, _)| name.clone());
                (names.collect(), !schema.complete)
            }
            Source::Scope(child) if self.scopes[child].scope_type == ScopeType::Udtf => {
                let mut udtf = self.scopes[child].expression;
                // `LATERAL unnest(..) WITH ORDINALITY`: the ordinality column is the `UNNEST`'s
                if self.ast.is(udtf, Kind::Lateral) {
                    udtf = self.ast.child(udtf, "this").unwrap_or(udtf);
                }
                let ordinality = self.ast.get(udtf, "offset").truthy();
                (Vec::new(), aliases.is_empty() || ordinality)
            }
            Source::Scope(child) => {
                let outputs = self.outputs(child);
                let open = outputs.is_open() || self.opaque && self.names_expressions(child);
                let names = outputs.iter().filter(|output| !output.is_open());
                (
                    names.map(|output| output.name.clone()).collect::<Vec<_>>(),
                    open,
                )
            }
        };
        names.retain(|name| name != "*");
        // A column list renames by position
        for (i, alias) in aliases.into_iter().enumerate() {
            match names.get_mut(i) {
                Some(name) => *name = alias,
                None => names.push(alias),
            }
        }
        // Engines differ in whether `names` hold after a column list on a reference to a CTE
        if unnamed_values
            || !nodes(self.ast, relation.node, "pivots").is_empty()
            || self.opaque && self.refers_to_itself(relation.node)
            || self.opaque
                && matches!(relation.source, Source::Scope(_))
                && self.ast.is(relation.node, Kind::Table)
                && !self.ast.alias_column_names(relation.node).is_empty()
        {
            open = true;
        }
        self.work += names.iter().map(|name| size(name)).sum::<usize>();
        let columns = Rc::new(Columns::new(names, open));
        self.columns.insert(relation.node, Rc::clone(&columns));
        columns
    }

    /// Whether the reference stands inside the recursive CTE it names, which the scopes do not
    /// follow.
    fn refers_to_itself(&self, table: NodeId) -> bool {
        let ast = &*self.ast;
        let mut at = ast[table].parent;
        while let Some(node) = at {
            let with = ast[node].parent;
            if ast.is(node, Kind::CTE)
                && ast.alias(node).eq_ignore_ascii_case(ast.name(table))
                && with.is_some_and(|with| ast.get(with, "recursive").truthy())
            {
                return true;
            }
            at = with;
        }
        false
    }

    /// Whether a column of the query of `scope` is named after an expression.
    fn names_expressions(&self, scope: ScopeId) -> bool {
        let mut scope = scope;
        while let Some(&left) = self.scopes[scope].set_operation_scopes.first() {
            scope = left;
        }
        let query = self.scopes[scope].expression;
        let plain = [Kind::Column, Kind::Alias, Kind::Aliases, Kind::Star];
        self.ast.is(query, Kind::Select)
            && nodes(self.ast, query, "expressions")
                .iter()
                .any(|&projection| !self.ast.is_any(projection, &plain))
    }

    /// The identifiers of a column reference and of the struct fields read from it.
    pub(crate) fn column_parts(&self, column: NodeId) -> Vec<NodeId> {
        let ast = &*self.ast;
        let mut parts = ast.parts(column).unwrap_or_default();
        // Fields past the fourth part are `Dot`s around the column
        let mut at = column;
        while let Some(parent) = ast[at].parent.filter(|&p| ast.is(p, Kind::Dot))
            && ast.child(parent, "this") == Some(at)
            && let Some(field) = ast.child(parent, "expression")
            && ast.is(field, Kind::Identifier)
        {
            parts.push(field);
            at = parent;
        }
        parts
    }

    fn select_list(&mut self, scope: ScopeId) -> Rc<SelectList> {
        if let Some(found) = self.select_lists.get(&scope) {
            return Rc::clone(found);
        }
        let ast = &*self.ast;
        let query = self.scopes[scope].expression;
        let mut found = SelectList::default();
        if ast.is(query, Kind::Select) {
            let projections = nodes(ast, query, "expressions");
            for (at, projection) in projections.into_iter().enumerate() {
                found.positions.insert(projection, at);
                let names = if ast.is(projection, Kind::Aliases) {
                    let aliases = nodes(ast, projection, "expressions").into_iter();
                    aliases.map(|alias| ast.name(alias)).collect()
                } else if ast.is(projection, Kind::Alias) {
                    vec![ast.alias(projection)]
                } else {
                    Vec::new()
                };
                for name in names {
                    found.defined.entry(name.to_owned()).or_default().push(at);
                }
                // A name in a lambda may be a parameter of it
                let binds = |n| ast.is_any(n, &[Kind::Lambda, Kind::Comprehension]);
                let unbound = ast.walk_pruned(projection, true, binds);
                let unbound: HashSet<NodeId> = unbound.collect();
                for column in find_all_in_scope(ast, projection, Kind::Column) {
                    if unbound.contains(&column) {
                        let name = found.read.entry(ast.name(column).to_owned());
                        let qualifier = ast.text(column, "table").to_owned();
                        name.or_default().entry(qualifier).or_insert(at);
                    }
                }
            }
        }
        let found = Rc::new(found);
        self.select_lists.insert(scope, Rc::clone(&found));
        found
    }

    /// Whether `column` cannot mean the alias of `projection`: it stands in an aggregate call, and
    /// aggregates do not nest.
    fn not_the_alias(&mut self, column: NodeId, projection: NodeId) -> bool {
        let ast = &*self.ast;
        let mut above = std::iter::successors(ast[column].parent, |&at| ast[at].parent)
            .take_while(|&at| !ast.is(at, Kind::Select));
        if !above.any(|at| ast.is(at, Kind::AggFunc) && !over_window(ast, at)) {
            return false;
        }
        let found = aggregates(ast, projection);
        let size = ast.walk(projection, true).count();
        self.spend(size / SCAN) && found
    }

    /// The projection whose alias the bare `column` of a clause could mean instead of a column of
    /// a source, and whether it is open which of both: no source is seen to have the name, but one
    /// may.
    pub(crate) fn alias_in_clause(
        &mut self,
        scope: ScopeId,
        column: NodeId,
    ) -> Option<(usize, bool)> {
        let query = self.scopes[scope].expression;
        if !self.ast.is(query, Kind::Select) || !self.ast.text(column, "table").is_empty() {
            return None;
        }
        let ast = &*self.ast;
        let mut site = column;
        while let Some(parent) = ast[site].parent
            && parent != query
        {
            site = parent;
        }
        let clause = ast[site].arg_key.as_deref().unwrap_or_default().to_owned();
        let dialect = self.dialect.data.name;
        let hidden = matches!(clause.as_str(), "where" | "joins")
            && NO_ALIAS_IN_WHERE
                .iter()
                .any(|name| dialect.eq_ignore_ascii_case(name));
        if clause == "expressions" || hidden {
            return None;
        }
        let name = ast.name(column).to_owned();
        let named: Vec<(usize, NodeId)> = nodes(ast, query, "expressions")
            .into_iter()
            .enumerate()
            .filter(|&(_, p)| {
                let of = ast.unalias(p);
                ast.alias(p) == name && !(ast.is(of, Kind::Column) && ast.name(of) == name)
            })
            .collect();
        self.spend(named.len());
        let (index, _) = named
            .into_iter()
            .find(|&(_, p)| !self.not_the_alias(column, p))?;
        let listed = self.listed(scope, &name);
        // `ORDER BY` takes the alias before the column
        (clause == "order" || listed != Some(true)).then_some((index, listed.is_none()))
    }

    /// The projection before `site` whose alias is `name`, and whether a source of `open` is proven
    /// to have that name: something up to the first such alias reads it, where no alias could be
    /// meant. It reads it bare or from one of `open`; `x.name` may also be a struct field.
    fn lateral_alias(
        &mut self,
        scope: ScopeId,
        site: Option<NodeId>,
        name: &str,
        open: &[Relation],
    ) -> Option<(usize, bool)> {
        let site = site?;
        let list = self.select_list(scope);
        let before = *list.positions.get(&site)?;
        let defined = list.defined.get(name)?;
        let defined = &defined[..defined.partition_point(|&at| at < before)];
        let (first, closest) = (*defined.first()?, *defined.last()?);
        let proven = list.read.get(name).is_some_and(|read| {
            let mut qualifiers = std::iter::once("").chain(open.iter().map(|r| r.name.as_str()));
            qualifiers.any(|qualifier| read.get(qualifier).is_some_and(|&at| at <= first))
        });
        Some((closest, proven))
    }

    /// What the column `parts` means in `scope`. `at` is where it stands, `site` the projection
    /// which holds it, `hidden` relations it cannot see.
    pub(crate) fn resolve(
        &mut self,
        scope: ScopeId,
        at: NodeId,
        site: Option<NodeId>,
        hidden: &[String],
        parts: &[String],
    ) -> Resolution {
        if !self.spend(1) {
            return Resolution::Unresolved(too_much());
        }
        // A qualifier names a relation of this scope, or of an outer one
        let mut missing = None;
        let mut filtered = false;
        let mut current = Some(scope);
        while let Some(of) = current {
            let relations = match self.relations_at(of, at) {
                Ok(relations) => relations,
                Err(error) => return Resolution::Unresolved(error),
            };
            if parts.len() > 1 && !self.filtering_joins(of).is_empty() {
                let all = self.all_relations(of).unwrap_or_default();
                filtered |= all.iter().any(|r| {
                    parts[..parts.len() - 1].contains(&r.name)
                        && !relations.iter().any(|seen| seen.node == r.node)
                });
            }
            for split in (1..parts.len()).rev() {
                let mut matching = relations.iter().filter(|relation| {
                    if relation.name != parts[split - 1] || hidden.contains(&relation.name) {
                        return false;
                    }
                    let prefix = parts[..split - 1].iter().rev();
                    match relation.source {
                        Source::Table(table) => prefix
                            .zip(["db", "catalog"])
                            .all(|(part, key)| self.ast.text(table, key) == part),
                        Source::Scope(_) => split == 1,
                    }
                });
                let found = matching.next();
                // Two tables of one name, which only a `SEMI` or `ANTI` join allows
                if let Some(second) = matching.next()
                    && let Some(first) = found
                {
                    return Resolution::Unresolved(Unresolved::Ambiguous {
                        column: parts[split].clone(),
                        candidates: vec![self.describe(first), self.describe(second)],
                    });
                }
                if let Some(relation) = found {
                    let columns = self.columns(relation);
                    let listed = columns.open || columns.has(&parts[split]);
                    let resolution = Resolution::Relations {
                        scope: of,
                        relations: vec![relation.clone()],
                        column: parts[split].clone(),
                        fields: parts[split + 1..].to_vec(),
                    };
                    if listed {
                        return resolution;
                    }
                    missing.get_or_insert(resolution);
                }
            }
            current = self.outer(of);
        }
        let Some((column, fields)) = parts.split_first() else {
            return Resolution::Unresolved(Unresolved::Unsupported {
                what: "a column without a name".to_owned(),
            });
        };
        let found = self.unqualified(scope, at, site, hidden, column, fields);
        // The name of a relation which is not seen here is a column only if one is listed
        if filtered
            && missing.is_none()
            && let Resolution::Relations {
                relations,
                column: name,
                ..
            } = &found
            && !relations.iter().all(|r| self.columns(r).has(name))
        {
            let what = "a reference to a SEMI or ANTI joined table".to_owned();
            return Resolution::Unresolved(Unresolved::Unsupported { what });
        }
        match (found, missing) {
            (Resolution::Unresolved(Unresolved::UnknownColumn { .. }), Some(missing)) => missing,
            (found, _) => found,
        }
    }

    /// Whether `at`, in a subquery of the select list of `scope`, may mean an alias before it: no
    /// source of `scope` is seen to have the name.
    fn may_be_outer_alias(&mut self, scope: ScopeId, at: NodeId, name: &str) -> bool {
        let query = self.scopes[scope].expression;
        let ast = &*self.ast;
        let mut above = std::iter::successors(Some(at), |&node| ast[node].parent);
        let site = above.find(|&node| ast[node].parent == Some(query));
        self.lateral_alias(scope, site, name, &[]).is_some()
            && self.listed(scope, name) != Some(true)
    }

    /// The scope a correlated reference of `scope` can reach.
    pub(crate) fn outer(&self, scope: ScopeId) -> Option<ScopeId> {
        let scope = &self.scopes[scope];
        scope.parent.filter(|_| scope.can_be_correlated)
    }

    #[recursive::recursive]
    fn unqualified(
        &mut self,
        scope: ScopeId,
        at: NodeId,
        site: Option<NodeId>,
        hidden: &[String],
        column: &str,
        fields: &[String],
    ) -> Resolution {
        let mut relations = match self.relations_at(scope, at) {
            Ok(relations) => relations,
            Err(error) => return Resolution::Unresolved(error),
        };
        self.work += relations.len() * (SCAN / 4 + hidden.len()) / SCAN;
        relations.retain(|relation| {
            !hidden.contains(&relation.name) && !(self.closed_only && self.columns(relation).open)
        });
        let mut hits = Vec::new();
        let mut open = Vec::new();
        for relation in relations {
            let columns = self.columns(&relation);
            if columns.has(column) {
                hits.push(relation);
            } else if columns.open {
                open.push(relation);
            }
        }

        let query = self.scopes[scope].expression;
        let mut joins = nodes(self.ast, query, "joins");
        self.work += joins.len() / 8;
        // What a `SEMI` or `ANTI` join merges, it merges in its own condition
        let ast = &*self.ast;
        if joins.iter().any(|&join| ast.is_semi_or_anti_join(join)) {
            let around = joins_around(ast, at);
            joins.retain(|join| !ast.is_semi_or_anti_join(*join) || around.contains(join));
        }
        let natural = joins.iter().any(|&j| self.ast.join_method(j) == "NATURAL");
        let using = joins.iter().any(|&join| {
            let keys = nodes(self.ast, join, "using");
            self.work += 1 + keys.len() / SCAN;
            keys.iter().any(|&key| self.ast.name(key) == column)
        });
        // The join itself says both sides have the column
        let merged = (using && (open.is_empty() || hits.len() + open.len() == 2))
            || (natural && open.is_empty());
        let alias = self
            .lateral_alias(scope, site, column, &open)
            .filter(|&(index, _)| {
                let query = self.scopes[scope].expression;
                let projection = self.ast.expressions(query)[index].as_node();
                !projection.is_some_and(|projection| self.not_the_alias(at, projection))
            });
        let candidates = |this: &mut Self, found: &[Relation]| -> Vec<String> {
            let mut names = Vec::new();
            for relation in found {
                let name = this.describe(relation);
                if !this.spend(size(&name)) {
                    break;
                }
                names.push(name);
            }
            names
        };
        let found = |relations| Resolution::Relations {
            scope,
            relations,
            column: column.to_owned(),
            fields: fields.to_vec(),
        };
        let ambiguous = |candidates| {
            Resolution::Unresolved(Unresolved::Ambiguous {
                column: column.to_owned(),
                candidates,
            })
        };

        if merged && !hits.is_empty() {
            hits.append(&mut open);
            return found(hits);
        }
        if natural && !open.is_empty() {
            hits.append(&mut open);
            return ambiguous(candidates(self, &hits));
        }
        match hits.len() {
            1 => return found(hits),
            0 => {}
            _ => return ambiguous(candidates(self, &hits)),
        }
        if let Some((projection, proven)) = alias
            && !(proven && !open.is_empty())
        {
            return match open.is_empty() {
                true => Resolution::Alias {
                    projection: nodes(self.ast, query, "expressions")[projection],
                    name: column.to_owned(),
                    fields: fields.to_vec(),
                },
                false => Resolution::Unresolved(Unresolved::LateralAlias {
                    column: column.to_owned(),
                    candidates: candidates(self, &open),
                    projection,
                    // The graph fills them in
                    sources: Vec::new(),
                }),
            };
        }
        if merged && !open.is_empty() {
            return found(open);
        }
        let mut outer = self.outer(scope);
        while let Some(of) = outer
            && self.relations_at(of, at).is_ok_and(|r| r.is_empty())
        {
            outer = self.outer(of);
        }
        match (open.len(), outer) {
            (0, Some(outer)) => {
                if self.may_be_outer_alias(outer, at, column) {
                    let relations = self.relations_at(outer, at).unwrap_or_default();
                    let mut names = candidates(self, &relations);
                    names.push("an alias of the query around".to_owned());
                    return ambiguous(names);
                }
                self.unqualified(outer, at, None, &[], column, fields)
            }
            (0, None) => Resolution::Unresolved(Unresolved::UnknownColumn {
                column: column.to_owned(),
            }),
            (1, None) => found(open),
            // The column may be one of an outer query
            (_, outer) => {
                let mut names = candidates(self, &open);
                if let Some(outer) = outer {
                    let relations = self.relations_at(outer, at).unwrap_or_default();
                    names.extend(candidates(self, &relations));
                }
                ambiguous(names)
            }
        }
    }

    /// The column an output passes on unchanged, by its relations. Spark takes outputs of one
    /// name which are the same column as one; an alias or a struct field makes a new one.
    #[recursive::recursive]
    fn passed_on(&mut self, scope: ScopeId, index: usize) -> Option<(Vec<NodeId>, String)> {
        if !self.spend(1) {
            return None;
        }
        match self.outputs(scope)[index].origin.clone() {
            Origin::Projection(projection) if self.ast.is(projection, Kind::Column) => {
                let parts = self.ast.parts(projection).unwrap_or_default();
                let parts: Vec<String> = parts
                    .into_iter()
                    .map(|part| self.ast.name(part).to_owned())
                    .collect();
                match self.resolve(scope, projection, Some(projection), &[], &parts) {
                    Resolution::Relations {
                        relations,
                        column,
                        fields,
                        ..
                    } if fields.is_empty() => {
                        Some((relations.iter().map(|r| r.node).collect(), column))
                    }
                    _ => None,
                }
            }
            Origin::Star {
                source,
                column: Some(column),
            } => {
                let relations = self.relations(scope).ok()?;
                let relation = relations.into_iter().find(|r| r.name == source)?;
                Some((vec![relation.node], column))
            }
            Origin::Position { index, .. } => {
                let left = *self.scopes[scope].set_operation_scopes.first()?;
                self.passed_on(left, index)
            }
            _ => None,
        }
    }

    /// Whether the outputs are all one column. Only a few are compared.
    fn one_column(&mut self, scope: ScopeId, indexes: &[usize]) -> bool {
        let Some((&first, rest)) = indexes.split_first().filter(|_| indexes.len() <= MAX_SAME)
        else {
            return false;
        };
        let first = self.passed_on(scope, first);
        first.is_some() && rest.iter().all(|&i| self.passed_on(scope, i) == first)
    }

    #[recursive::recursive]
    pub(crate) fn outputs(&mut self, scope: ScopeId) -> Rc<Outputs> {
        if let Some(found) = self.outputs.get(&scope) {
            return Rc::clone(found);
        }
        if self.exhausted() {
            return Rc::default();
        }
        let query = self.scopes[scope].expression;
        let outputs = if self.ast.is(query, Kind::SetOperation) {
            self.set_outputs(scope)
        } else if self.ast.is(query, Kind::Select) {
            let mut outputs = Vec::new();
            for (i, projection) in nodes(self.ast, query, "expressions")
                .into_iter()
                .enumerate()
            {
                self.projection_outputs(scope, i, projection, &mut outputs);
            }
            outputs
        } else if self.ast.is(query, Kind::Subquery)
            && let Some(&child) = self.scopes[scope].derived_table_scopes.first()
        {
            let outputs = self.outputs(child);
            match self.spend(outputs.iter().map(Output::size).sum()) {
                true => outputs.to_vec(),
                false => Vec::new(),
            }
        } else {
            vec![Output {
                name: "*".to_owned(),
                origin: Origin::Unsupported("this kind of query".to_owned()),
            }]
        };
        let outputs = Rc::new(Outputs::new(outputs));
        self.outputs.insert(scope, Rc::clone(&outputs));
        outputs
    }

    fn set_outputs(&mut self, scope: ScopeId) -> Vec<Output> {
        let query = self.scopes[scope].expression;
        let operands = self.scopes[scope].set_operation_scopes.clone();
        let by_name = self.ast.get(query, "by_name").truthy();
        let Some(&left) = operands.first().filter(|_| !by_name) else {
            return vec![Output {
                name: "*".to_owned(),
                origin: Origin::Unsupported("a set operation by name".to_owned()),
            }];
        };
        let outputs = self.outputs(left);
        if !self.spend(outputs.iter().map(Output::size).sum()) {
            return Vec::new();
        }
        outputs
            .iter()
            .enumerate()
            .map(|(index, output)| Output {
                origin: Origin::Position {
                    index,
                    open: output.is_open(),
                },
                name: output.name.clone(),
            })
            .collect()
    }

    /// The [`Shape`] of a query, with its number. Operands of a set operation with the same shape
    /// line up column by column.
    #[recursive::recursive]
    fn shape(&mut self, scope: ScopeId) -> (usize, Rc<Shape>) {
        if let Some(&left) = self.scopes[scope].set_operation_scopes.first() {
            return self.shape(left);
        }
        if let Some(found) = self.shapes.get(&scope) {
            return found.clone();
        }
        let relations = self.relations(scope).unwrap_or_default();
        let outputs = self.outputs(scope);
        let mut shape = vec![None; outputs.len()];
        for &at in &outputs.open {
            let Origin::Star { source, .. } = &outputs[at].origin else {
                continue;
            };
            self.work += relations.len() / SCAN;
            let Some(relation) = relations.iter().find(|r| r.name == *source) else {
                continue;
            };
            let token = match relation.source {
                Source::Table(_) => self.describe(relation),
                // A derived table has the layout of what its own stars are over
                Source::Scope(child) => {
                    let (_, inner) = self.shape(child);
                    // This doubles at each level too
                    let length = inner.iter().flatten().map(String::len).sum::<usize>();
                    if !self.spend((length + inner.len()) / SCAN) {
                        break;
                    }
                    let inner = inner.iter().map(|token| token.as_deref().unwrap_or(""));
                    inner.collect::<Vec<_>>().join(",")
                }
            };
            self.work += size(&token);
            shape[at] = Some(token);
        }
        let shape = Rc::new(shape);
        let next = self.shape_ids.len();
        let id = *self.shape_ids.entry(Rc::clone(&shape)).or_insert(next);
        self.shapes.insert(scope, (id, Rc::clone(&shape)));
        (id, shape)
    }

    /// The last key of a JSON path, which names an unaliased `variant:path`.
    fn json_key(&self, extract: NodeId) -> Option<String> {
        let path = self.ast.child(extract, "expression")?;
        let last = *nodes(self.ast, path, "expressions").last()?;
        match self.ast.get(last, "this") {
            Value::Str(key) => Some(key.clone()),
            _ => None,
        }
    }

    fn projection_outputs(
        &mut self,
        scope: ScopeId,
        index: usize,
        projection: NodeId,
        outputs: &mut Vec<Output>,
    ) {
        let named = |name: String| Output {
            name,
            origin: Origin::Projection(projection),
        };
        if self.ast.is(projection, Kind::Aliases) {
            for alias in nodes(self.ast, projection, "expressions") {
                outputs.push(named(self.ast.name(alias).to_owned()));
            }
            return;
        }
        let this = self.ast.child(projection, "this");
        let star = match self.ast.is(projection, Kind::Star) {
            true => Some(projection),
            false => this.filter(|this| {
                self.ast.is(projection, Kind::Column) && self.ast.is(*this, Kind::Star)
            }),
        };
        let Some(star) = star else {
            // Spark's names for an unaliased generator
            if self.ast.is(projection, Kind::Posexplode) {
                outputs.push(named("pos".to_owned()));
                outputs.push(named("col".to_owned()));
                return;
            }
            let name = match self.ast.alias_or_name(projection) {
                "" if self.ast.is(projection, Kind::Explode) => "col".to_owned(),
                "" => match self.ast.is(projection, Kind::JSONExtract) {
                    true => self.json_key(projection),
                    false => None,
                }
                .unwrap_or_else(|| format!("_col_{index}")),
                name => name.to_owned(),
            };
            outputs.push(named(name));
            return;
        };
        let unsupported = |what: &str| Output {
            name: "*".to_owned(),
            origin: Origin::Unsupported(what.to_owned()),
        };
        if ["replace", "rename", "ilike"]
            .iter()
            .any(|key| self.ast.get(star, key).truthy())
        {
            outputs.push(unsupported("`*` with REPLACE, RENAME or ILIKE"));
            return;
        }
        let except: HashSet<String> = ["except_", "except"]
            .iter()
            .flat_map(|key| nodes(self.ast, star, key))
            .map(|column| self.ast.name(column).to_owned())
            .collect();
        let mut relations = match self.relations(scope) {
            Ok(relations) => relations,
            Err(error) => {
                outputs.push(unsupported(&error.to_string()));
                return;
            }
        };
        let qualifier = self.ast.text(projection, "table");
        if !qualifier.is_empty() {
            relations.retain(|relation| relation.name == qualifier);
            if relations.is_empty() {
                outputs.push(Output {
                    name: "*".to_owned(),
                    origin: Origin::Struct(projection),
                });
                return;
            }
        }
        let query = self.scopes[scope].expression;
        let joins = nodes(self.ast, query, "joins").into_iter();
        let merged: HashSet<String> = joins
            .filter(|&join| !self.ast.is_semi_or_anti_join(join))
            .flat_map(|join| nodes(self.ast, join, "using"))
            .map(|key| self.ast.name(key).to_owned())
            .collect();
        let mut seen = HashSet::new();
        for relation in relations {
            let columns = self.columns(&relation);
            let star = |column: Option<String>| Output {
                name: column.clone().unwrap_or_else(|| "*".to_owned()),
                origin: Origin::Star {
                    source: relation.name.clone(),
                    column,
                },
            };
            // The positions of an incomplete table are not known
            let listed = !(columns.open && matches!(relation.source, Source::Table(_)));
            for name in columns.names.iter().filter(|_| listed) {
                if except.contains(name) || (merged.contains(name) && !seen.insert(name.clone())) {
                    continue;
                }
                let output = star(Some(name.clone()));
                // A `*` over self joins of CTEs doubles at each level
                if !self.spend(output.size()) {
                    return;
                }
                outputs.push(output);
            }
            if columns.open {
                let output = star(None);
                if !self.spend(output.size()) {
                    return;
                }
                outputs.push(output);
            }
        }
    }
}

fn not_followed() -> Unresolved {
    let what = "an alias which is not followed".to_owned();
    Unresolved::Unsupported { what }
}

fn within(ast: &Ast, node: NodeId, top: NodeId) -> bool {
    std::iter::successors(Some(node), |&at| ast[at].parent).any(|at| at == top)
}

fn too_much() -> Unresolved {
    Unresolved::Unsupported {
        what: "the query is too large".to_owned(),
    }
}

/// The work of copying `names` for a short time.
fn copied<'n>(names: impl Iterator<Item = &'n str>) -> usize {
    1 + names.map(size).sum::<usize>() / 8
}

fn used_twice(name: &str) -> Unresolved {
    Unresolved::Unsupported {
        what: format!("Alias already used: {name}"),
    }
}

/// The joins whose conditions or sources hold `node`.
fn joins_around(ast: &Ast, node: NodeId) -> HashSet<NodeId> {
    let above = std::iter::successors(Some(node), |&at| ast[at].parent);
    above.filter(|&at| ast.is(at, Kind::Join)).collect()
}

/// Where `node` stands among the sources of `holder`: 0 for the first, `i + 1` in the join at `i`,
/// past them all in a lateral view.
pub(crate) fn position(
    ast: &Ast,
    holder: NodeId,
    joins: &HashMap<NodeId, usize>,
    node: NodeId,
) -> Option<usize> {
    let mut below = node;
    while below != holder {
        let parent = ast[below].parent?;
        if parent == holder {
            if ast.is(below, Kind::Lateral) {
                return Some(joins.len() + 1);
            }
            return Some(joins.get(&below).map_or(0, |i| i + 1));
        }
        below = parent;
    }
    Some(0)
}

type Positions = Rc<HashMap<NodeId, usize>>;

/// What a `SEMI` or `ANTI` join hides from a place.
struct Filter {
    /// What the join is of, with the positions of all its joins.
    holder: NodeId,
    joins: Positions,
    /// The position of the join itself.
    own: usize,
    right: bool,
    /// The place sees the side which only filters.
    sees_filtered: bool,
    /// The place is in the condition, which sees nothing that is joined later.
    condition: bool,
}

fn filters(ast: &Ast, filtering: &[NodeId], at: NodeId) -> Vec<Filter> {
    let around = joins_around(ast, at);
    let mut holders: HashMap<NodeId, (Positions, Option<usize>)> = HashMap::new();
    let filter = |&join: &NodeId| {
        let holder = ast[join].parent?;
        let (joins, first) = holders.entry(holder).or_insert_with(|| {
            let joins = nodes(ast, holder, "joins");
            let first = joins.iter().position(|join| around.contains(join));
            (Rc::new(joins.into_iter().zip(0..).collect()), first)
        });
        let own = *joins.get(&join)?;
        let here = around.contains(&join);
        let right = ast.side(join) == "RIGHT";
        Some(Filter {
            holder,
            joins: Rc::clone(joins),
            own,
            right,
            // What is left of a `RIGHT` join sees its own side in its conditions
            sees_filtered: here || right && first.is_some_and(|first| first < own),
            condition: here
                && ast
                    .child(join, "this")
                    .is_none_or(|this| !within(ast, at, this)),
        })
    };
    filtering.iter().filter_map(filter).collect()
}

/// Whether the place the `filters` are for sees the relation at `relation`.
fn sees(ast: &Ast, filters: &[Filter], relation: NodeId) -> bool {
    let mut found: Option<(NodeId, Option<usize>)> = None;
    filters.iter().all(|filter| {
        let of = match found {
            Some((holder, of)) if holder == filter.holder => of,
            _ => position(ast, filter.holder, &filter.joins, relation),
        };
        found = Some((filter.holder, of));
        let Some(of) = of else {
            return true;
        };
        let filters = match filter.right {
            true => of <= filter.own,
            false => of == filter.own + 1,
        };
        !(filters && !filter.sees_filtered || filter.condition && of > filter.own + 1)
    })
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
    sources: HashMap<usize, SourceColumn>,
    unresolved: HashMap<usize, Unresolved>,
    cache: HashMap<(ScopeId, usize, Vec<String>), usize>,
    /// Nodes of a column of a relation, by its node.
    relations: HashMap<(NodeId, String, Vec<String>), usize>,
    /// The subqueries of each scope, by their queries.
    subqueries: HashMap<ScopeId, Rc<HashMap<NodeId, ScopeId>>>,
}

impl<'a, 'l> Graph<'a, 'l> {
    pub(crate) fn new(analysis: Analysis<'a, 'l>) -> Self {
        Self {
            analysis,
            nodes: Vec::new(),
            finished: Vec::new(),
            sources: HashMap::new(),
            unresolved: HashMap::new(),
            cache: HashMap::new(),
            relations: HashMap::new(),
            subqueries: HashMap::new(),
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
        self.reference(node, scope, None, &[], column, &[]);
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
        self.named_parts(node, scope, join, None, &[], &[column.to_owned()]);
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
        let mut seen = HashSet::new();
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
        self.reference(root, scope, site, &[], column, &[]);
        let [first] = self.nodes[root].downstream[..] else {
            return None;
        };
        let mut found: Option<SourceColumn> = None;
        let mut seen = HashSet::new();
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
        let (mut known, mut gaps) = (HashSet::new(), HashSet::new());
        let mut seen = HashSet::new();
        let mut queue = vec![node];
        while let Some(at) = queue.pop() {
            if !self.analysis.spend(1) {
                break;
            }
            if !seen.insert(at) {
                continue;
            }
            queue.extend(self.nodes[at].downstream.iter().rev());
            if let Some(source) = self.sources.get(&at)
                && known.insert(source)
            {
                self.analysis.work += source.size();
                sources.push(source.clone());
            }
            if let Some(gap) = self.unresolved.get(&at)
                && gaps.insert(gap)
            {
                self.analysis.work += gap.size();
                unresolved.push(gap.clone());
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
    #[recursive::recursive]
    fn output(&mut self, scope: ScopeId, index: usize, fields: &[String]) -> usize {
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
            Origin::Star { source, column } => {
                let relations = self.analysis.relations(scope).unwrap_or_default();
                if let Some(relation) = relations.into_iter().find(|r| r.name == source) {
                    let column = column.unwrap_or_else(|| "*".to_owned());
                    self.relation(node, scope, &relation, &column, fields);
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
                    let star = output.name == "*" && outputs.get(at).is_some_and(Output::is_open);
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
            Origin::Struct(column) => self.struct_star(node, scope, Some(column), column),
            Origin::Unsupported(what) => {
                self.gap(node, output.name, Unresolved::Unsupported { what });
            }
        }
        self.finished.push(node);
        node
    }

    /// Links `node` to everything the projection reads.
    fn projection(&mut self, node: usize, scope: ScopeId, projection: NodeId, fields: &[String]) {
        // A struct path only carries through a column which is passed on unchanged
        let inner = self.analysis.ast.unalias(projection);
        let fields = match self.analysis.ast.is(inner, Kind::Column) {
            true => fields,
            false => &[],
        };
        self.expression(node, scope, Some(projection), &[], projection, fields);
    }

    /// Links `node` to the columns, stars and subqueries of `expression`.
    fn expression(
        &mut self,
        node: usize,
        scope: ScopeId,
        site: Option<NodeId>,
        hidden: &[String],
        expression: NodeId,
        fields: &[String],
    ) {
        let ast = &*self.analysis.ast;
        let found = walk_in_scope(ast, expression);
        // `struct(*)`: every column of every source
        let bare = found.iter().any(|&star| {
            let parent = ast[star].parent;
            ast.is(star, Kind::Star)
                && parent.is_some_and(|parent| !ast.is_any(parent, &[Kind::Column, Kind::Count]))
        });
        let columns = found.iter().filter(|&&column| ast.is(column, Kind::Column));
        for column in columns.copied().collect::<Vec<_>>() {
            self.reference(node, scope, site, hidden, column, fields);
        }
        if bare {
            for relation in self.analysis.relations(scope).unwrap_or_default() {
                self.relation(node, scope, &relation, "*", &[]);
            }
        }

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
        hidden: &[String],
        column: NodeId,
        fields: &[String],
    ) {
        let ast = &*self.analysis.ast;
        let star = ast
            .child(column, "this")
            .is_some_and(|this| ast.is(this, Kind::Star));
        if star {
            let qualifier = ast.text(column, "table").to_owned();
            let relations = self.analysis.relations(scope).unwrap_or_default();
            match relations.into_iter().find(|r| r.name == qualifier) {
                Some(relation) => self.relation(node, scope, &relation, "*", &[]),
                None => self.struct_star(node, scope, site, column),
            }
            return;
        }
        let ast = &*self.analysis.ast;
        let identifiers = self.analysis.column_parts(column);
        let mut parts: Vec<String> = identifiers
            .into_iter()
            .map(|part| ast.name(part).to_owned())
            .collect();
        parts.extend_from_slice(fields);
        self.named_parts(node, scope, column, site, hidden, &parts);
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
        self.named_parts(node, scope, column, site, &[], &parts);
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
        hidden: &[String],
        parts: &[String],
    ) {
        let name = parts.join(".");
        match self.analysis.resolve(scope, at, site, hidden, parts) {
            Resolution::Relations {
                scope,
                relations,
                column,
                fields,
            } => {
                for relation in relations {
                    self.relation(node, scope, &relation, &column, &fields);
                }
            }
            Resolution::Alias {
                projection,
                name,
                fields,
            } => match self.alias(scope, projection, &name, &fields) {
                Some(child) => self.nodes[node].downstream.push(child),
                None => self.gap(node, name, not_followed()),
            },
            Resolution::Unresolved(mut gap) => {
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
        let mut listed: HashSet<String> = candidates.iter().cloned().collect();
        let mut known = HashSet::new();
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
        if !nodes(self.analysis.ast, relation.node, "pivots").is_empty() {
            let what = "PIVOT and UNPIVOT".to_owned();
            self.gap(node, name, Unresolved::Unsupported { what });
            return;
        }
        let child = match relation.source {
            Source::Table(table) => return self.table(node, relation, table, column, fields),
            Source::Scope(child) => child,
        };
        // A generated column or one behind a `*` gets one node, however often it is read
        let key = (relation.node, column.to_owned(), fields.to_vec());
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

        let known = self.analysis.columns(relation);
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
        let ast = &*self.analysis.ast;
        let inputs = match ast.is(udtf, Kind::Lateral) {
            true => ast.child(udtf, "this").into_iter().collect(),
            false => nodes(ast, udtf, "expressions"),
        };
        if inputs.iter().any(|&input| ast.is(input, Kind::Subquery)) {
            let what = "a lateral subquery".to_owned();
            self.gap(generated, name, Unresolved::Unsupported { what });
        } else if !ast.is(udtf, Kind::Values) {
            // It reads only what stands before it
            let query = self.analysis.scopes[scope].expression;
            let laterals = nodes(self.analysis.ast, query, "laterals");
            let joins = nodes(self.analysis.ast, query, "joins");
            let ast = &*self.analysis.ast;
            let joined: Vec<NodeId> = joins
                .iter()
                .filter_map(|&join| ast.child(join, "this"))
                .collect();
            let order: Vec<NodeId> = joined.into_iter().chain(laterals).collect();
            let from = order.iter().position(|&n| n == relation.node);
            let later: Vec<NodeId> = from.map_or(Vec::new(), |from| order[from..].to_vec());
            let relations = self.analysis.relations(scope).unwrap_or_default();
            self.analysis.work += relations.len() * later.len() / SCAN;
            let hidden: Vec<String> = relations
                .into_iter()
                .filter(|r| r.node == relation.node || later.contains(&r.node))
                .map(|r| r.name)
                .collect();
            for input in inputs {
                self.expression(generated, scope, None, &hidden, input, &[]);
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
        let renamed = self.analysis.ast.alias_column_names(relation.node).len();
        self.analysis.work += renamed / SCAN;
        let listed = !self.analysis.scopes[child].outer_columns.is_empty() || renamed > 0;
        if listed && self.analysis.outputs(child).is_open() {
            let what = "a column list over a `*`".to_owned();
            let label = format!("{}.{column}", relation.name);
            self.gap(node, label, Unresolved::Unsupported { what });
            return;
        }
        // The names after a column list; those of closed outputs line up with them
        let columns = self.analysis.columns(relation);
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
    #[recursive::recursive]
    fn named(&mut self, node: usize, scope: ScopeId, wanted: Wanted<'_>) {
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
                let closed = (0..outputs.len()).filter(|&i| !outputs[i].is_open());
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
                    let closed = outputs.iter().filter(|output| !output.is_open());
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
                Origin::Star { source, .. } => relations.iter().find(|r| r.name == *source),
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
            self.named_parts(through, scope, *star, Some(*star), &[], &parts);
            return;
        }
        match stars[..] {
            [only] if open.len() == 1 => self.relation(through, scope, only, column, fields),
            _ => {
                let candidates = stars.iter().map(|r| self.analysis.describe(r)).collect();
                let column = owned;
                let gap = Unresolved::Ambiguous { column, candidates };
                self.gap(through, label.to_owned(), gap);
            }
        }
    }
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
