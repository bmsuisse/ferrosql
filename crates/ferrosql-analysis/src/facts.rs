//! What each statement of a script reads and writes, for access checks and logs.
//!
//! Table lists come from every `Table` node, not from the scopes; what could hide a table is listed
//! in [`StatementFacts::incomplete`]. Columns are resolved by [`crate::partial_lineage`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use ferrosql_sql::ast::nodes;

use crate::ast::{Ast, Kind, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::log::quietly;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::scope::{ScopeId, Scopes, Source, build_scope, find_all_in_scope};
use crate::parser::ParserOptions;
use crate::partial_lineage::{
    Analysis, Graph, Lookup, MAX_BYTES, MAX_NODES, MAX_TOTAL_WORK, MAX_WORK, NO_WINDOW, Origin,
    Relation, Resolution, SCAN, SourceColumn, TableSchema, Unresolved, check_size, check_tokens,
    excludes, inner_query, is_call_star, named_windows, qualify, size,
};
use crate::redact::redact_node;

/// Work budget for resolving columns.
const MAX_RESOLVE_WORK: usize = 20_000_000;
/// Nodes of predicates written out, in all: nested subqueries repeat one another.
pub(crate) const MAX_WRITTEN: usize = 1_000_000;

/// Words which, unquoted and read as a table name, mean the parser misread the syntax: it takes
/// `(TABLE t)` as a table `TABLE` aliased `t`.
const MISREAD: &[&str] = &[
    "from",
    "identifier",
    "lateral",
    "only",
    "select",
    "stream",
    "table",
    "unnest",
    "values",
    "with",
];

/// Where `UPDATE a ... FROM t AS a` writes `t`. DuckDB, for one, writes the table `a`.
const ALIAS_TARGETS: &[&str] = &[
    "doris",
    "fabric",
    "mysql",
    "singlestore",
    "starrocks",
    "teradata",
    "tsql",
];

/// Databricks built-ins the parser does not know. A persisted function cannot take their place
/// when called unqualified.
const DATABRICKS_BUILTINS: &[&str] = &[
    "arrays_overlap",
    "date_part",
    "format_number",
    "get",
    "is_account_group_member",
    "is_variant_null",
    "make_date",
    "raise_error",
    "range",
    "try_variant_get",
    "url_decode",
    "url_encode",
    "variant_explode",
    "variant_explode_outer",
    "variant_get",
    "weekday",
    "xxhash64",
];

/// Whether `name` is one of `patterns`, ignoring case. A pattern ending in `*` is a prefix.
pub fn function_matches(patterns: &[impl AsRef<str>], name: &str) -> bool {
    let name = name.to_lowercase();
    patterns.iter().any(|pattern| {
        let pattern = pattern.as_ref().to_lowercase();
        match pattern.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == pattern,
        }
    })
}

/// A table as the statement names it, normalized by the dialect.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableRef {
    pub catalog: Option<String>,
    pub db: Option<String>,
    pub name: String,
}

impl fmt::Display for TableRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for part in [&self.catalog, &self.db].into_iter().flatten() {
            write!(f, "{part}.")?;
        }
        f.write_str(&self.name)
    }
}

/// Why the tables of a statement may not be all it touches.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Incomplete {
    /// A part the parser only keeps as raw text.
    Command,
    /// A statement whose effects are not followed, by its node kind.
    Statement(String),
    /// A function the parser does not know, which may be a user's and read tables.
    Function(String),
    /// A table function, or another source which is not a table.
    TableFunction(String),
    /// A table named by a variable, a placeholder or syntax which is not understood.
    DynamicTable,
    /// `x IN name`, where `name` may be a table.
    InName,
    /// A write through a name which is also a CTE's: what is written is not known.
    CteTarget(String),
    /// A comment which the engine runs, such as `/*! ... */` of MySQL.
    ExecutableComment,
    /// Files, or a write to something which is not a table.
    Files,
}

impl fmt::Display for Incomplete {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command => f.write_str("syntax kept as a raw command"),
            Self::Statement(kind) => write!(f, "statement not supported: {kind}"),
            Self::Function(name) => write!(f, "unknown function: {name}"),
            Self::TableFunction(name) => write!(f, "table function: {name}"),
            Self::DynamicTable => f.write_str("a table name which is not known"),
            Self::InName => f.write_str("`IN` with a name which may be a table"),
            Self::CteTarget(name) => write!(f, "write to '{name}', which is also a CTE"),
            Self::ExecutableComment => f.write_str("a comment which the engine may run"),
            Self::Files => f.write_str("files, or a target which is not a table"),
        }
    }
}

/// What a statement does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StatementKind {
    Query,
    Insert,
    Update,
    Delete,
    Merge,
    Create,
    Drop,
    Alter,
    Truncate,
    Other,
}

impl StatementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Merge => "merge",
            Self::Create => "create",
            Self::Drop => "drop",
            Self::Alter => "alter",
            Self::Truncate => "truncate",
            Self::Other => "other",
        }
    }
}

/// An output column of a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnFacts {
    pub name: String,
    /// Every table its expression reads, sorted. A column of a CTE or derived table reads all that
    /// its body reads. What only filters or joins the outer query is not listed here.
    pub reads: Vec<TableRef>,
    /// `false` if `reads` may lack a table, also when the statement is incomplete.
    pub complete: bool,
}

/// Where a [`Predicate`] stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Clause {
    Where,
    Having,
    Qualify,
    On,
    /// The node is the join itself.
    Using,
    MergeOn,
    /// The condition of a `WHEN` of a `MERGE`.
    When,
}

impl Clause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Where => "where",
            Self::Having => "having",
            Self::Qualify => "qualify",
            Self::On => "on",
            Self::Using => "using",
            Self::MergeOn => "merge_on",
            Self::When => "when",
        }
    }
}

/// A column a predicate names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredicateColumn {
    /// As written, normalized: `t.a`.
    pub name: String,
    /// The table columns it certainly comes from.
    pub sources: Vec<SourceColumn>,
    /// Empty when `sources` is complete.
    pub unresolved: Vec<Unresolved>,
}

/// A condition which filters or joins rows.
#[derive(Clone, Debug)]
pub struct Predicate {
    pub clause: Clause,
    /// In [`QueryFacts::ast`]. Render it with [`QueryFacts::predicate_sql`].
    pub node: NodeId,
    pub columns: Vec<PredicateColumn>,
}

/// The facts of one statement.
#[derive(Clone, Debug)]
pub struct StatementFacts {
    pub kind: StatementKind,
    /// Every table read, sorted: also those only filtered on, joined or in a subquery. Names of
    /// CTEs are not tables. The target of `UPDATE`, `DELETE` and `MERGE` is read and written.
    pub reads: Vec<TableRef>,
    /// Every table written, created, altered or dropped, sorted.
    pub writes: Vec<TableRef>,
    /// The output columns of a query, `CREATE ... AS` or `INSERT ... SELECT`.
    pub columns: Vec<ColumnFacts>,
    pub predicates: Vec<Predicate>,
    /// Empty when `reads` and `writes` are all the statement names. What a view, a function
    /// the parser knows or a policy reads is not in them.
    pub incomplete: Vec<Incomplete>,
}

impl StatementFacts {
    pub fn is_complete(&self) -> bool {
        self.incomplete.is_empty()
    }
}

/// The statements of a script and the tree their predicates are in.
#[derive(Debug)]
pub struct QueryFacts {
    pub ast: Ast,
    pub statements: Vec<StatementFacts>,
}

impl QueryFacts {
    /// The SQL of every predicate, in the order of the statements and their predicates, with
    /// literals as `?` if `redact`. `None` where one cannot be written in full, also because too
    /// much was written before it.
    pub fn predicate_sql<'a>(
        &'a self,
        dialect: &'a Dialect,
        redact: bool,
    ) -> impl Iterator<Item = Option<String>> + 'a {
        let mut budget = MAX_WRITTEN;
        let predicates = self.statements.iter().flat_map(|s| &s.predicates);
        predicates.map(move |predicate| {
            let nodes = self.ast.walk(predicate.node, true);
            let size = nodes.take(budget + 1).count();
            let fits = size <= budget;
            budget = budget.saturating_sub(size);
            match (fits, redact) {
                (false, _) => None,
                (true, true) => redact_node(&self.ast, predicate.node, dialect).ok(),
                (true, false) => sql_of(&self.ast, predicate.node, dialect),
            }
        })
    }
}

/// The SQL of a subtree; `None` if the dialect cannot write it.
pub(crate) fn sql_of(ast: &Ast, node: NodeId, dialect: &Dialect) -> Option<String> {
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, node);
    dialect
        .generate_in_place(&mut copy, root, Default::default())
        .ok()
}

/// The facts of every statement of `sql`. Fails if it does not parse or is too large or deep.
/// `schema` is asked for tables by their normalized names, as by
/// [`crate::partial_lineage::partial_lineage`]; it only sharpens the resolution of columns, never
/// the table lists. Each statement is taken on its own: a `USE` or temporary view is not applied.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::facts::query_facts;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let sql = "DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.k = t.k)";
/// let found = query_facts(sql, &dialect, |_, _, _| None)?;
/// let reads: Vec<String> = found.statements[0].reads.iter().map(ToString::to_string).collect();
/// assert_eq!(reads, ["t", "u"]);
/// assert_eq!(found.statements[0].writes[0].name, "t");
/// assert!(found.statements[0].is_complete());
/// assert!(found.predicate_sql(&dialect, true).all(|sql| sql.is_some()));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn query_facts(
    sql: &str,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<QueryFacts, SqlglotError> {
    query_facts_with(sql, dialect, schema, |_| false)
}

/// [`query_facts`] where the caller vouches for functions: `reads_no_tables` is asked about those
/// the parser does not know, by the name as written, with its schema if it has one. Where it says
/// `true`, the function does not make the statement incomplete. See [`function_matches`].
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::facts::{function_matches, query_facts_with};
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let sql = "SELECT udf_clean(a) FROM t";
/// let found = query_facts_with(sql, &dialect, |_, _, _| None, |name| {
///     function_matches(&["udf_*"], name)
/// })?;
/// assert!(found.statements[0].is_complete() && found.statements[0].columns[0].complete);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn query_facts_with(
    sql: &str,
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
    mut reads_no_tables: impl FnMut(&str) -> bool,
) -> Result<QueryFacts, SqlglotError> {
    let builtins = builtins(dialect);
    let mut known = |name: &str| function_matches(builtins, name) || reads_no_tables(name);
    if sql.len() > MAX_BYTES {
        return Err(SqlglotError::Other("the SQL text is too large".to_owned()));
    }
    // The parser's warnings quote the SQL
    quietly(|| {
        let executable = sql.contains("/*!") || sql.contains("/*M!");
        check_tokens(sql, dialect)?;
        let (mut ast, parsed) = dialect.parse(sql, ParserOptions::default())?;
        let mut statements = Vec::new();
        let mut total = 0;
        for statement in parsed.into_iter().flatten() {
            if !ast.is(statement, Kind::Semicolon) {
                total += check_size(&ast, statement)?;
                if total > MAX_TOTAL_WORK {
                    return Err(SqlglotError::Other("the script is too large".to_owned()));
                }
                let mut found = facts(
                    &mut ast,
                    statement,
                    dialect,
                    &mut schema,
                    &mut known,
                    &mut total,
                );
                if executable {
                    found.incomplete.push(Incomplete::ExecutableComment);
                    found.columns.iter_mut().for_each(|c| c.complete = false);
                }
                statements.push(found);
            }
        }
        // Nothing to carry the flag
        if executable && statements.is_empty() {
            return Err(SqlglotError::Other(
                "the SQL is a comment which the engine may run".to_owned(),
            ));
        }
        Ok(QueryFacts { ast, statements })
    })
}

/// What a `Table` node stands for.
enum Named {
    Table(Rc<TableRef>),
    /// A reference to the CTE with this body.
    Cte(NodeId),
}

/// The tables of one statement.
#[derive(Default)]
pub(crate) struct Tables {
    by_node: HashMap<NodeId, Named>,
    reads: BTreeSet<TableRef>,
    writes: BTreeSet<TableRef>,
    pub(crate) incomplete: Vec<Incomplete>,
    /// Where the reasons stand which only concern what reads that node.
    sites: HashSet<NodeId>,
    /// A reason concerns the statement as a whole.
    pub(crate) everywhere: bool,
    flagged: HashSet<Incomplete>,
}

impl Tables {
    pub(crate) fn flag(&mut self, why: Incomplete) {
        self.everywhere = true;
        self.note(why);
    }

    /// A reason which hides tables only from what reads `node`.
    fn flag_at(&mut self, node: NodeId, why: Incomplete) {
        self.sites.insert(node);
        self.note(why);
    }

    fn note(&mut self, why: Incomplete) {
        if self.flagged.insert(why.clone()) {
            self.incomplete.push(why);
        }
    }
}

/// A statement with normalized names, and the tables it names.
pub(crate) struct Prepared {
    pub(crate) statement: NodeId,
    pub(crate) kind: StatementKind,
    pub(crate) tables: Tables,
}

pub(crate) fn prepare(
    ast: &mut Ast,
    statement: NodeId,
    dialect: &Dialect,
    known: &mut dyn FnMut(&str) -> bool,
) -> Prepared {
    // A `/* case_sensitive */` meta comment in the SQL must not change the names reported
    let all: Vec<NodeId> = ast.walk(statement, true).collect();
    for node in all {
        ast[node].meta.remove("case_sensitive");
    }
    let statement = normalize_identifiers(ast, statement, dialect, false);
    let kind = statement_kind(ast, statement);
    // Before any rewrite of the tree, so that none can lose a table
    let aliased = ALIAS_TARGETS
        .iter()
        .any(|name| dialect.data.name.eq_ignore_ascii_case(name));
    let mut tables = tables(ast, statement, aliased, known);
    if kind == StatementKind::Other {
        let name = format!("{:?}", ast[statement].kind);
        tables.flag(Incomplete::Statement(name));
    }
    Prepared {
        statement,
        kind,
        tables,
    }
}

/// The functions of `dialect` which are known to read no tables.
pub(crate) fn builtins(dialect: &Dialect) -> &'static [&'static str] {
    match dialect.data.name.eq_ignore_ascii_case("databricks") {
        true => DATABRICKS_BUILTINS,
        false => &[],
    }
}

fn facts(
    ast: &mut Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    known: &mut dyn FnMut(&str) -> bool,
    total: &mut usize,
) -> StatementFacts {
    let Prepared {
        statement,
        kind,
        tables,
    } = prepare(ast, statement, dialect, known);
    let (columns, predicates) = columns(ast, statement, kind, dialect, schema, &tables, total);
    let complete = tables.incomplete.is_empty();
    StatementFacts {
        kind,
        reads: tables.reads.into_iter().collect(),
        writes: tables.writes.into_iter().collect(),
        columns: columns
            .into_iter()
            .map(|column| ColumnFacts {
                complete: column.complete && complete,
                ..column
            })
            .collect(),
        predicates,
        incomplete: tables.incomplete,
    }
}

fn statement_kind(ast: &Ast, statement: NodeId) -> StatementKind {
    let object = || matches!(ast.text(statement, "kind"), "TABLE" | "VIEW");
    match ast[statement].kind {
        Kind::Select
        | Kind::Union
        | Kind::Intersect
        | Kind::Except
        | Kind::Subquery
        | Kind::Values => StatementKind::Query,
        Kind::Insert | Kind::MultitableInserts => StatementKind::Insert,
        Kind::Update => StatementKind::Update,
        Kind::Delete => StatementKind::Delete,
        Kind::Merge => StatementKind::Merge,
        Kind::Create if object() => StatementKind::Create,
        Kind::Drop if object() => StatementKind::Drop,
        Kind::Alter if object() => StatementKind::Alter,
        Kind::TruncateTable => StatementKind::Truncate,
        _ => StatementKind::Other,
    }
}

/// The table a `Table` node names, or why it names none. `None` for a generator of rows.
fn table_ref(
    ast: &Ast,
    table: NodeId,
    known: &mut dyn FnMut(&str) -> bool,
) -> Result<Option<TableRef>, Incomplete> {
    let part = |key: &str| match ast.child(table, key) {
        None => Ok(None),
        Some(part) if ast.is(part, Kind::Identifier) => Ok(Some(ast.name(part).to_owned())),
        Some(_) => Err(Incomplete::DynamicTable),
    };
    let Some(this) = ast.child(table, "this") else {
        return Err(Incomplete::DynamicTable);
    };
    let name = match ast[this].kind {
        Kind::Identifier => {
            let quoted = ast.get(this, "quoted").truthy();
            let name = ast.name(this);
            if !quoted && MISREAD.iter().any(|word| name.eq_ignore_ascii_case(word)) {
                return Err(Incomplete::DynamicTable);
            }
            name.to_owned()
        }
        // More than three parts
        Kind::Dot => {
            let parts: Vec<&str> = ast
                .walk(this, true)
                .filter(|&node| ast.is(node, Kind::Identifier))
                .map(|node| ast.name(node))
                .collect();
            parts.join(".")
        }
        // With a schema it is a user's function, whatever its name
        Kind::GenerateSeries | Kind::Unnest | Kind::Explode | Kind::Posexplode
            if ast.child(table, "db").is_none() =>
        {
            return Ok(None);
        }
        _ if vouched(ast, this, known) => return Ok(None),
        _ if ast.is(this, Kind::Func) => {
            return Err(Incomplete::TableFunction(function_name(ast, this)));
        }
        _ => return Err(Incomplete::DynamicTable),
    };
    Ok(Some(TableRef {
        catalog: part("catalog")?,
        db: part("db")?,
        name,
    }))
}

fn function_name(ast: &Ast, function: NodeId) -> String {
    match ast[function].kind {
        Kind::Anonymous | Kind::AnonymousAggFunc => ast.name(function).to_owned(),
        kind => format!("{kind:?}"),
    }
}

/// The name of a call, with what qualifies it: `main.tools.f`.
fn called_as(ast: &Ast, function: NodeId) -> String {
    let mut parts = Vec::new();
    let mut at = function;
    while let Some(dot) = ast[at].parent.filter(|&p| ast.is(p, Kind::Dot))
        && ast.child(dot, "expression") == Some(at)
        && let Some(qualifier) = ast.child(dot, "this")
    {
        let identifiers = ast.walk(qualifier, true);
        let identifiers = identifiers.filter(|&n| ast.is(n, Kind::Identifier));
        parts.extend(identifiers.map(|n| ast.name(n).to_owned()));
        at = dot;
    }
    // A table function has its schema on the `Table` node around it
    if let Some(table) = ast[at].parent.filter(|&p| ast.is(p, Kind::Table))
        && ast.child(table, "this") == Some(at)
    {
        let qualifiers = ["catalog", "db"].iter();
        let qualifiers = qualifiers.filter_map(|key| ast.child(table, key));
        parts.splice(0..0, qualifiers.map(|n| ast.name(n).to_owned()));
    }
    parts.push(function_name(ast, function));
    parts.join(".")
}

/// Whether the caller vouches for a function the parser does not know, or one with a schema, which
/// is a user's too.
fn vouched(ast: &Ast, function: NodeId, known: &mut dyn FnMut(&str) -> bool) -> bool {
    let name = called_as(ast, function);
    let qualified = name != function_name(ast, function);
    let unknown = ast.is_any(function, &[Kind::Anonymous, Kind::AnonymousAggFunc]);
    (unknown || qualified && ast.is(function, Kind::Func)) && known(&name)
}

/// Whether `node`, which is in `body`, is in a step of a recursion rather than in its anchor.
fn in_recursive_step(ast: &Ast, node: NodeId, body: NodeId) -> bool {
    if !ast.is(body, Kind::SetOperation) {
        return false;
    }
    let mut anchor = body;
    while ast.is(anchor, Kind::SetOperation)
        && let Some(left) = ast.child(anchor, "this")
    {
        anchor = left;
    }
    let mut at = Some(node);
    while let Some(current) = at.filter(|&current| current != body) {
        if current == anchor {
            return false;
        }
        at = ast[current].parent;
    }
    true
}

/// The body of the CTE which the unqualified `name` at `node` refers to.
pub(crate) fn cte_of(ast: &Ast, node: NodeId, name: &str) -> Option<NodeId> {
    let (mut below, mut at) = (node, ast[node].parent);
    let mut inside = None;
    while let Some(current) = at {
        if ast.is(current, Kind::CTE) {
            inside = Some(current);
            let recursive = ast[current]
                .parent
                .is_some_and(|with| ast.get(with, "recursive").truthy());
            if let Some(body) = ast.child(current, "this")
                && recursive
                && ast.alias(current) == name
                && in_recursive_step(ast, node, body)
            {
                return Some(body);
            }
        } else {
            if let Some(with) = ast.child(current, "with_") {
                let ctes = nodes(ast, with, "expressions");
                // A CTE sees those before it
                let end = match ctes.iter().position(|&cte| Some(cte) == inside) {
                    Some(own) if below == with => own,
                    _ => ctes.len(),
                };
                let found = ctes[..end].iter().rev().find_map(|&cte| {
                    let body = ast.child(cte, "this")?;
                    // `(SELECT ...) AS x` of ClickHouse names a value, not a table
                    let rows = ast.is_any(body, &[Kind::Query, Kind::DML])
                        && !ast.get(cte, "scalar").truthy();
                    (rows && ast.alias(cte) == name).then_some(body)
                });
                if found.is_some() {
                    return found;
                }
            }
            if !ast.is(current, Kind::With) {
                inside = Some(current);
            }
        }
        below = current;
        at = ast[current].parent;
    }
    None
}

/// What an `UPDATE`, `DELETE` or `MERGE` can call by a name where it names its target: its
/// tables and derived tables, also those in parentheses, not those inside a query.
fn dml_sources(ast: &Ast, dml: NodeId) -> Vec<NodeId> {
    let query = |node| ast.is_any(node, &[Kind::Select, Kind::SetOperation]);
    let parts = ["this", "from_"]
        .iter()
        .filter_map(|key| ast.child(dml, key))
        .chain(nodes(ast, dml, "using"))
        .chain(ast.child(dml, "using"))
        .chain(nodes(ast, dml, "joins"));
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for part in parts {
        let named = ast
            .walk_pruned(part, true, query)
            .filter(|&n| ast.is_any(n, &[Kind::Table, Kind::Subquery]));
        for node in named {
            if seen.insert(node) {
                found.push(node);
            }
        }
    }
    found
}

fn tables(
    ast: &Ast,
    statement: NodeId,
    alias_targets: bool,
    known: &mut dyn FnMut(&str) -> bool,
) -> Tables {
    let mut found = Tables::default();
    let all: Vec<NodeId> = ast.walk(statement, true).collect();

    // Which nodes name what is written, and which only repeat an alias
    let mut written: HashSet<NodeId> = HashSet::new();
    let mut only_written: HashSet<NodeId> = HashSet::new();
    let mut aliases: HashSet<NodeId> = HashSet::new();
    for &node in &all {
        let target = |key: &str| {
            let this = ast.child(node, key)?;
            match ast.is(this, Kind::Schema) {
                true => ast.child(this, "this"),
                false => Some(this),
            }
        };
        match ast[node].kind {
            // The `INSERT` of a `MERGE` writes the target of the merge
            Kind::Insert if ast[node].parent.is_some_and(|p| ast.is(p, Kind::When)) => {}
            Kind::Insert => match target("this").filter(|&t| ast.is(t, Kind::Table)) {
                Some(table) => {
                    written.insert(table);
                    // `ON CONFLICT DO UPDATE` and `RETURNING` read the target
                    if !ast.get(node, "conflict").truthy() && !ast.get(node, "returning").truthy() {
                        only_written.insert(table);
                    }
                }
                None => found.flag(Incomplete::Files),
            },
            Kind::Create => match target("this").filter(|&t| ast.is(t, Kind::Table)) {
                Some(table) => {
                    written.insert(table);
                    only_written.insert(table);
                }
                // An index, a function or the like
                None => found.flag(Incomplete::Statement("Create".to_owned())),
            },
            Kind::Update | Kind::Delete | Kind::Merge => {
                let sources = dml_sources(ast, node);
                let mut targets: Vec<NodeId> = nodes(ast, node, "tables");
                if targets.is_empty() {
                    targets.extend(target("this"));
                    // `UPDATE a JOIN b SET ...` may write any of them
                    if ast.is(node, Kind::Update)
                        && let Some(this) = ast.child(node, "this")
                    {
                        let joins = nodes(ast, this, "joins").into_iter();
                        let joins = joins.chain(nodes(ast, node, "joins"));
                        targets.extend(joins.filter_map(|join| ast.child(join, "this")));
                    }
                }
                let mut by_alias: HashMap<&str, Vec<NodeId>> = HashMap::new();
                for &source in &sources {
                    by_alias.entry(ast.alias(source)).or_default().push(source);
                }
                for table in targets {
                    if !ast.is(table, Kind::Table) {
                        found.flag(Incomplete::DynamicTable);
                        continue;
                    }
                    let unqualified = ast.text(table, "db").is_empty();
                    // An alias of itself says nothing new
                    let renames = |source: NodeId| {
                        source != table
                            && (!ast.is(source, Kind::Table)
                                || ast.name(source) != ast.name(table)
                                || !ast.text(source, "db").is_empty())
                    };
                    let called: Vec<NodeId> = by_alias
                        .get(ast.name(table))
                        .filter(|_| unqualified)
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|&source| renames(source))
                        .collect();
                    if called.is_empty() {
                        written.insert(table);
                        continue;
                    }
                    match alias_targets {
                        true => aliases.insert(table),
                        false => written.insert(table),
                    };
                    for source in called {
                        match ast.is(source, Kind::Table) {
                            true => written.insert(source),
                            false => {
                                found.flag(Incomplete::DynamicTable);
                                false
                            }
                        };
                    }
                }
            }
            Kind::Drop | Kind::Alter | Kind::TruncateTable => {
                let tables = ast
                    .walk_pruned(node, true, |n| ast.is(n, Kind::Query))
                    .filter(|&n| ast.is(n, Kind::Table));
                for table in tables {
                    written.insert(table);
                    only_written.insert(table);
                }
            }
            Kind::Select => {
                if let Some(table) = ast.child(node, "into").and_then(|i| ast.child(i, "this")) {
                    written.insert(table);
                    only_written.insert(table);
                }
            }
            Kind::Copy | Kind::LoadData => {
                found.flag(Incomplete::Files);
                written.extend(target("this"));
            }
            // An external table: whose files these are is not known
            Kind::LocationProperty => found.flag(Incomplete::Files),
            Kind::Command => found.flag(Incomplete::Command),
            Kind::Anonymous | Kind::AnonymousAggFunc if !vouched(ast, node, known) => {
                found.flag_at(node, Incomplete::Function(function_name(ast, node)));
            }
            // `schema.upper(x)` is a user's function, whatever its name
            Kind::Dot => {
                if let Some(function) = ast.child(node, "expression")
                    && ast.is(function, Kind::Func)
                    && !vouched(ast, function, known)
                {
                    found.flag_at(function, Incomplete::Function(function_name(ast, function)));
                }
            }
            Kind::In if ast.get(node, "field").truthy() => found.flag_at(node, Incomplete::InName),
            Kind::ReadCSV
            | Kind::ReadParquet
            | Kind::VectorSearch
            | Kind::Predict
            | Kind::MLForecast
            | Kind::MLTranslate
            | Kind::FeaturesAtTime
            | Kind::GapFill
            | Kind::TableArgument
            // Hive's `TRANSFORM ... USING` runs a script
            | Kind::QueryTransform => {
                found.flag_at(node, Incomplete::TableFunction(function_name(ast, node)));
            }
            Kind::From | Kind::Join | Kind::Lateral => {
                let sources = [
                    Kind::Table,
                    Kind::Subquery,
                    Kind::Values,
                    Kind::Unnest,
                    Kind::Lateral,
                    Kind::Explode,
                    Kind::Posexplode,
                    Kind::Inline,
                    Kind::Final,
                    Kind::Stream,
                    Kind::Pivot,
                ];
                if let Some(source) = ast.child(node, "this")
                    && !ast.is_any(source, &sources)
                    && !vouched(ast, source, known)
                {
                    found.flag_at(source, Incomplete::TableFunction(function_name(ast, source)));
                }
            }
            _ => {}
        }
    }

    for &node in &all {
        if !ast.is(node, Kind::Table) || aliases.contains(&node) {
            continue;
        }
        // Hints and `FOR UPDATE OF` name the aliases of tables which are read anyway
        let mut above = ast[node].parent;
        while above.is_some_and(|a| !ast.is_any(a, &[Kind::Hint, Kind::Lock])) {
            above = above.and_then(|a| ast[a].parent);
        }
        if above.is_some() {
            continue;
        }
        let table = match table_ref(ast, node, known) {
            Ok(Some(table)) => table,
            Ok(None) => continue,
            Err(why) => {
                found.flag_at(node, why);
                continue;
            }
        };
        let cte = match table.db.is_none() {
            true => cte_of(ast, node, &table.name),
            false => None,
        };
        if written.contains(&node) {
            if cte.is_some() {
                found.flag(Incomplete::CteTarget(table.name.clone()));
            }
            found.writes.insert(table.clone());
            if !only_written.contains(&node) {
                found.reads.insert(table.clone());
            }
            found.by_node.insert(node, Named::Table(Rc::new(table)));
        } else if let Some(body) = cte {
            found.by_node.insert(node, Named::Cte(body));
        } else {
            found.reads.insert(table.clone());
            found.by_node.insert(node, Named::Table(Rc::new(table)));
        }
    }
    found
}

/// The output columns and predicates of a statement.
fn columns(
    ast: &mut Ast,
    statement: NodeId,
    kind: StatementKind,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    tables: &Tables,
    total: &mut usize,
) -> (Vec<ColumnFacts>, Vec<Predicate>) {
    let is_query = matches!(
        kind,
        StatementKind::Query | StatementKind::Insert | StatementKind::Create
    );
    let query = is_query
        .then(|| inner_query(ast, statement, dialect).ok())
        .flatten();
    // The tree the columns are resolved in, and where its predicates are looked for
    let (built, top) = match &query {
        Some((query, _)) => {
            let query = *query;
            let whole = query == statement;
            let qualified = qualify(ast, query, dialect);
            let top = match (&qualified, whole) {
                (Ok(qualified), true) => *qualified,
                _ => statement,
            };
            (qualified.and_then(|query| build_scope(ast, query)), top)
        }
        None => (build_scope(ast, statement), statement),
    };
    let failed = built.is_err();
    let (scopes, root) = match built {
        Ok(Some((scopes, root))) => (scopes, Some(root)),
        _ => (Default::default(), None),
    };
    let mut reader = Reader::new(ast, scopes, root, schema, dialect, tables);

    let mut columns = Vec::new();
    if let Some((query, names)) = query {
        match root {
            Some(root) => columns = reader.outputs(root),
            None => {
                let mut read = reader.reads(query).as_ref().clone();
                read.complete &= !failed;
                columns.push(read.column("*".to_owned()));
                columns[0].complete = false;
            }
        }
        if names.len() == columns.len() {
            for (column, name) in columns.iter_mut().zip(names) {
                column.name = name;
            }
        }
    }
    let predicates = reader.predicates(top);
    *total += reader.work + reader.graph.analysis.work + reader.resolved / SCAN;
    (columns, predicates)
}

#[derive(Clone)]
pub(crate) struct Read {
    pub(crate) tables: BTreeSet<Rc<TableRef>>,
    pub(crate) complete: bool,
}

impl Default for Read {
    fn default() -> Self {
        Self {
            tables: BTreeSet::new(),
            complete: true,
        }
    }
}

impl Read {
    fn add(&mut self, other: &Read) {
        self.tables.extend(other.tables.iter().cloned());
        self.complete &= other.complete;
    }

    /// The work of keeping a copy of the tables.
    pub(crate) fn size(&self) -> usize {
        let parts = |t: &Rc<TableRef>| {
            let parts = [&t.catalog, &t.db].into_iter().flatten();
            1 + size(&t.name) + parts.map(|part| size(part)).sum::<usize>()
        };
        self.tables.iter().map(parts).sum()
    }

    fn column(self, name: String) -> ColumnFacts {
        ColumnFacts {
            name,
            reads: self.tables.iter().map(|t| TableRef::clone(t)).collect(),
            complete: self.complete,
        }
    }
}

pub(crate) struct Reader<'a, 'l, 't> {
    pub(crate) graph: Graph<'a, 'l>,
    tables: &'t Tables,
    /// The scope each column stands in.
    owners: HashMap<NodeId, ScopeId>,
    /// What the subtree of a node reads; not all of it while the node is in `open`, where the
    /// number is that of the first node there which it leads back to.
    memo: HashMap<NodeId, (Rc<Read>, Option<usize>)>,
    /// The nodes being walked, and those which lead back to one of them.
    open: Vec<NodeId>,
    /// The first node of `open` which the current walk came to.
    back: usize,
    /// What each `UPDATE`, `DELETE` or `MERGE` can call by a name, by that name.
    dml: HashMap<NodeId, Rc<HashMap<String, Vec<NodeId>>>>,
    /// The scopes which have columns, by their queries.
    queries: HashMap<NodeId, ScopeId>,
    /// What resolving one column of a scope costs.
    costs: HashMap<ScopeId, usize>,
    work: usize,
    resolved: usize,
    /// Columns listed for predicates, which repeat those of the subqueries they hold.
    named: usize,
}

impl<'a, 'l, 't> Reader<'a, 'l, 't> {
    pub(crate) fn new(
        ast: &'a mut Ast,
        scopes: Scopes,
        root: Option<ScopeId>,
        schema: &'a mut Lookup<'l>,
        dialect: &'a Dialect,
        tables: &'t Tables,
    ) -> Self {
        let order = root.map(|root| scopes.traverse(root)).unwrap_or_default();
        let (mut owners, mut queries) = (HashMap::new(), HashMap::new());
        for &scope in &order {
            let query = scopes[scope].expression;
            queries.entry(query).or_insert(scope);
            for column in find_all_in_scope(ast, query, Kind::Column) {
                owners.entry(column).or_insert(scope);
            }
        }
        Self {
            graph: Graph::new(Analysis::new(ast, scopes, schema, dialect)),
            tables,
            owners,
            queries,
            memo: HashMap::new(),
            open: Vec::new(),
            back: usize::MAX,
            dml: HashMap::new(),
            costs: HashMap::new(),
            work: 0,
            resolved: 0,
            named: 0,
        }
    }

    /// Counts a column listed for a condition; `false` if there are too many.
    pub(crate) fn name_one(&mut self) -> bool {
        self.named += 1;
        self.named <= MAX_NODES
    }

    /// The relations `column` names, including any that may shadow it.
    pub(crate) fn resolved(&mut self, column: NodeId) -> Vec<Relation> {
        let Some(&scope) = self.owners.get(&column) else {
            return Vec::new();
        };
        let analysis = &mut self.graph.analysis;
        let identifiers = analysis.column_parts(column);
        let parts: Vec<String> = identifiers
            .into_iter()
            .map(|part| analysis.ast.name(part).to_owned())
            .collect();
        match analysis.resolve(scope, column, None, &parts) {
            Resolution::Relations { relations, .. } => relations,
            Resolution::Shadowed {
                relation, mut by, ..
            } => {
                by.push(relation);
                by
            }
            _ => Vec::new(),
        }
    }

    /// The physical column `column` is a plain rename of, through CTEs and derived tables.
    pub(crate) fn plain(&mut self, column: NodeId) -> Option<SourceColumn> {
        let &scope = self.owners.get(&column)?;
        self.charge(scope);
        if self.exhausted() {
            return None;
        }
        let analysis = &mut self.graph.analysis;
        let ast = &*analysis.ast;
        if ast
            .child(column, "this")
            .is_some_and(|this| ast.is(this, Kind::Star))
        {
            return None;
        }
        let query = analysis.scopes[scope].expression;
        let mut site = column;
        while let Some(parent) = ast[site].parent
            && parent != query
        {
            site = parent;
            self.resolved += 1;
        }
        if analysis.alias_in_clause(scope, column).is_some() {
            return None;
        }
        self.graph.plain(scope, Some(site), column)
    }

    fn add(&mut self, read: &mut Read, other: &Read) {
        self.work += 1 + other.tables.len() / 8;
        read.add(other);
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.work > MAX_WORK || self.resolved > MAX_RESOLVE_WORK || self.graph.analysis.exhausted()
    }

    /// Counts what resolving a column of `scope` scans: its relations and select list.
    pub(crate) fn charge(&mut self, scope: ScopeId) {
        let cost = match self.costs.get(&scope) {
            Some(&cost) => cost,
            None => {
                let analysis = &mut self.graph.analysis;
                let query = analysis.scopes[scope].expression;
                let mut cost = 1;
                for join in nodes(analysis.ast, query, "joins") {
                    cost += 1 + nodes(analysis.ast, join, "using").len();
                }
                cost += nodes(analysis.ast, query, "expressions").len();
                for relation in analysis.relations(scope).unwrap_or_default().iter() {
                    cost += 1 + analysis.columns(relation).names.len();
                }
                self.costs.insert(scope, cost);
                cost
            }
        };
        self.resolved += cost;
    }

    /// Every table the subtree of `node` reads, directly, through a CTE or through a column.
    fn reads(&mut self, node: NodeId) -> Rc<Read> {
        ferrosql_sql::helper::maybe_grow(|| {
            if let Some((found, open)) = self.memo.get(&node) {
                // In a cycle, such as a recursive CTE: the rest is being collected
                self.back = self.back.min(open.unwrap_or(usize::MAX));
                return Rc::clone(found);
            }
            let mut read = Read::default();
            if self.exhausted() {
                read.complete = false;
                return Rc::new(read);
            }
            let own = self.open.len();
            self.open.push(node);
            self.memo.insert(node, (Rc::default(), Some(own)));
            let around = std::mem::replace(&mut self.back, own);
            let ast = &*self.graph.analysis.ast;
            // What is joined to a relation in parentheses is not part of it
            let relation = ast.is_any(node, &[Kind::Table, Kind::Subquery]);
            let joined = |at: NodeId| {
                relation
                    && ast[at].parent == Some(node)
                    && ast[at].arg_key.as_deref() == Some("joins")
            };
            let below: Vec<NodeId> = ast.walk_pruned(node, true, joined).collect();
            for at in below {
                self.work += 1 + read.tables.len() / 64;
                if self.exhausted() {
                    read.complete = false;
                    break;
                }
                let tables = self.tables;
                read.complete &= !tables.sites.contains(&at);
                match tables.by_node.get(&at) {
                    Some(Named::Table(table)) => {
                        read.tables.insert(Rc::clone(table));
                    }
                    Some(Named::Cte(body)) => {
                        let found = self.reads(*body);
                        self.add(&mut read, &found);
                    }
                    None => {}
                }
                if self.graph.analysis.ast.is(at, Kind::Column) {
                    self.column(at, &mut read);
                }
                let (windows, defined) = named_windows(self.graph.analysis.ast, [at]);
                read.complete &= defined;
                for window in windows {
                    let found = self.reads(window);
                    self.add(&mut read, &found);
                }
            }
            read.complete &= !self.exhausted();
            let read = Rc::new(read);
            let back = self.back;
            self.back = around.min(back);
            if back < own {
                self.memo.insert(node, (Rc::clone(&read), Some(back)));
                return read;
            }
            // All of a cycle reads the same
            for node in self.open.drain(own..) {
                self.memo.insert(node, (Rc::clone(&read), None));
            }
            read
        })
    }

    /// Adds what the column reference `column` takes its value from.
    fn column(&mut self, column: NodeId, read: &mut Read) {
        let ast = &*self.graph.analysis.ast;
        let pivot = std::iter::successors(Some(column), |&at| ast[at].parent)
            .take_while(|&at| !ast.is(at, Kind::Query))
            .find(|&at| ast[at].arg_key.as_deref() == Some("pivots"));
        if let Some(source) = pivot.and_then(|pivot| ast[pivot].parent) {
            let found = self.reads(source);
            return self.add(read, &found);
        }
        let Some(&scope) = self.owners.get(&column) else {
            read.complete = false;
            return;
        };
        self.charge(scope);
        let analysis = &mut self.graph.analysis;
        let ast = &*analysis.ast;
        let star = ast
            .child(column, "this")
            .is_some_and(|this| ast.is(this, Kind::Star));
        if star {
            let qualifier: Vec<String> = analysis
                .star_qualifier(column)
                .into_iter()
                .map(str::to_owned)
                .collect();
            let parts: Vec<&str> = qualifier.iter().map(String::as_str).collect();
            let relations = analysis.relations_at(scope, column).unwrap_or_default();
            let matching: Vec<&Relation> = relations
                .iter()
                .filter(|relation| {
                    parts.is_empty()
                        || self
                            .graph
                            .analysis
                            .matches_qualifier(relation, &parts, column)
                })
                .collect();
            if matching.is_empty() {
                read.complete = false;
                let mut at = Some(scope);
                while let Some(s) = at {
                    self.relations_at(s, column, read);
                    at = self.graph.analysis.outer(s);
                }
                return;
            }
            if !parts.is_empty()
                && matching
                    .iter()
                    .skip(1)
                    .any(|relation| !self.graph.analysis.same_table(relation, matching[0]))
            {
                read.complete = false;
            }
            for relation in matching {
                self.relation(relation, read);
            }
            return;
        }
        let identifiers = analysis.column_parts(column);
        let parts: Vec<String> = identifiers
            .into_iter()
            .map(|part| analysis.ast.name(part).to_owned())
            .collect();
        // The projection which holds the column, if one does, may use an earlier alias
        let query = analysis.scopes[scope].expression;
        let mut site = Some(column);
        while let Some(at) = site
            && analysis.ast[at].parent != Some(query)
        {
            site = analysis.ast[at].parent;
            self.resolved += 1;
        }
        match analysis.resolve(scope, column, site, &parts) {
            Resolution::Relations {
                scope,
                relations,
                unsure,
                ..
            } => {
                for relation in &relations {
                    self.relation(relation, read);
                }
                if !unsure.is_empty() {
                    read.complete = false;
                    self.relations_at(scope, column, read);
                }
            }
            Resolution::Alias { projection, .. } => {
                let found = self.reads(projection);
                self.add(read, &found);
            }
            Resolution::Shadowed { relation, by, .. } => {
                read.complete = false;
                for inner in &by {
                    self.relation(inner, read);
                }
                self.relation(&relation, read);
            }
            Resolution::Unresolved(gap) => {
                read.complete = false;
                if let Unresolved::LateralAlias { projection, .. } = gap {
                    let aliased = nodes(self.graph.analysis.ast, query, "expressions")[projection];
                    let found = self.reads(aliased);
                    self.add(read, &found);
                }
                let mut at = Some(scope);
                while let Some(scope) = at {
                    self.relations_at(scope, column, read);
                    at = self.graph.analysis.outer(scope);
                }
            }
        }
    }

    fn all_relations(&mut self, scope: ScopeId, read: &mut Read) {
        let query = self.graph.analysis.scopes[scope].expression;
        self.relations_at(scope, query, read);
    }

    /// Adds every relation of `scope` which `at` sees.
    fn relations_at(&mut self, scope: ScopeId, at: NodeId, read: &mut Read) {
        match self.graph.analysis.relations_at(scope, at) {
            Ok(relations) => {
                for relation in relations.iter() {
                    self.relation(relation, read);
                }
            }
            Err(_) => read.complete = false,
        }
    }

    pub(crate) fn relation(&mut self, relation: &Relation, read: &mut Read) {
        let found = self.reads(relation.whole);
        self.add(read, &found);
        if let Source::Scope(child) = relation.source {
            let found = self.reads(self.graph.analysis.scopes[child].expression);
            self.add(read, &found);
        }
    }

    fn outputs(&mut self, root: ScopeId) -> Vec<ColumnFacts> {
        let outputs = self.graph.analysis.outputs(root);
        if self.exhausted() {
            // The list is cut short
            let read = Read {
                complete: false,
                ..Read::default()
            };
            return vec![read.column("*".to_owned())];
        }
        outputs
            .iter()
            .enumerate()
            .map(|(i, output)| {
                let read = self.output(root, i);
                // Many columns over many tables make a long list
                self.work += read.size();
                read.column(output.name.clone())
            })
            .collect()
    }

    fn output(&mut self, scope: ScopeId, index: usize) -> Read {
        ferrosql_sql::helper::maybe_grow(|| {
            let mut read = Read::default();
            let output = self.graph.analysis.outputs(scope)[index].clone();
            let query = self.graph.analysis.scopes[scope].expression;
            self.work += 1;
            if self.exhausted() {
                read.complete = false;
                return read;
            }
            match output.origin {
                Origin::Projection(projection) => {
                    let found = self.reads(projection);
                    self.add(&mut read, &found);
                    if reads_rows(self.graph.analysis.ast, projection) {
                        self.all_relations(scope, &mut read);
                    }
                }
                Origin::Star {
                    source,
                    column,
                    merged,
                } => {
                    let relations = self.graph.analysis.relations(scope).unwrap_or_default();
                    match relations.iter().find(|r| r.node == source) {
                        Some(relation) => self.relation(relation, &mut read),
                        None => read.complete = false,
                    }
                    if let Some(column) = column.filter(|_| merged) {
                        let (others, unsure) = self.graph.analysis.merged(scope, source, &column);
                        for other in &others {
                            self.relation(other, &mut read);
                        }
                        if !unsure.is_empty() {
                            read.complete = false;
                            self.all_relations(scope, &mut read);
                        }
                    }
                }
                Origin::Position { index, .. } => {
                    let operands = self.graph.analysis.scopes[scope]
                        .set_operation_scopes
                        .clone();
                    let widths: Vec<Option<usize>> = operands
                        .iter()
                        .map(|&operand| {
                            let outputs = self.graph.analysis.outputs(operand);
                            (!outputs.is_open()).then_some(outputs.len())
                        })
                        .collect();
                    if widths.iter().all(|w| w.is_some() && *w == widths[0]) {
                        for operand in operands {
                            let found = self.output(operand, index);
                            self.add(&mut read, &found);
                        }
                    } else {
                        let found = self.reads(query);
                        self.add(&mut read, &found);
                        read.complete = false;
                    }
                }
                Origin::Named => {
                    let operands = &self.graph.analysis.scopes[scope].set_operation_scopes;
                    for operand in operands.clone() {
                        let outputs = self.graph.analysis.outputs(operand);
                        if let Some(at) = outputs.iter().position(|o| o.name == output.name) {
                            let found = self.output(operand, at);
                            self.add(&mut read, &found);
                        }
                    }
                }
                Origin::Struct(_) | Origin::Ambiguous { .. } | Origin::Unsupported(_) => {
                    let found = self.reads(query);
                    self.add(&mut read, &found);
                    read.complete = false;
                }
            }
            read.complete &= !self.exhausted();
            read
        })
    }

    fn predicates(&mut self, top: NodeId) -> Vec<Predicate> {
        let ast = &*self.graph.analysis.ast;
        let mut found = Vec::new();
        for node in ast.walk(top, true) {
            let mut add = |clause, condition: Option<NodeId>| {
                if let Some(condition) = condition {
                    found.push((clause, condition, node));
                }
            };
            match ast[node].kind {
                Kind::Where => add(Clause::Where, ast.child(node, "this")),
                Kind::Having => add(Clause::Having, ast.child(node, "this")),
                Kind::Qualify => add(Clause::Qualify, ast.child(node, "this")),
                Kind::Join => {
                    add(Clause::On, ast.child(node, "on"));
                    add(Clause::On, ast.child(node, "match_condition"));
                    let using = ast.get(node, "using").truthy();
                    add(Clause::Using, using.then_some(node));
                }
                Kind::Merge => add(Clause::MergeOn, ast.child(node, "on")),
                Kind::When => add(Clause::When, ast.child(node, "condition")),
                // `INSERT ... REPLACE WHERE`
                Kind::Insert => add(Clause::Where, ast.child(node, "where")),
                _ => {}
            }
        }
        found
            .into_iter()
            .map(|(clause, node, holder)| {
                let columns = match clause {
                    Clause::Using => self.using_columns(holder),
                    _ => self.predicate_columns(node, holder),
                };
                Predicate {
                    clause,
                    node,
                    columns,
                }
            })
            .collect()
    }

    fn predicate_columns(&mut self, condition: NodeId, holder: NodeId) -> Vec<PredicateColumn> {
        let ast = &*self.graph.analysis.ast;
        let left = MAX_NODES.saturating_sub(self.named);
        let (windows, defined) = named_windows(ast, ast.walk(condition, true));
        let mut columns: Vec<NodeId> = std::iter::once(condition)
            .chain(windows)
            .flat_map(|part| ast.walk(part, true))
            .filter(|&node| ast.is(node, Kind::Column) && !excludes(ast, node))
            .take(left + 1)
            .collect();
        let cut = columns.len() > left;
        columns.truncate(left);
        self.named += columns.len();
        let mut found: Vec<PredicateColumn> = columns
            .into_iter()
            .map(|column| self.predicate_column(column, holder))
            .collect();
        found.extend(self.stars(condition).into_iter().map(|star| star.2));
        if cut || !defined {
            let what = match cut {
                true => "more columns than are listed",
                false => NO_WINDOW,
            };
            let what = what.to_owned();
            found.push(PredicateColumn {
                name: "*".to_owned(),
                sources: Vec::new(),
                unresolved: vec![Unresolved::Unsupported { what }],
            });
        }
        found
    }

    /// Each `*` in a call of a condition, as `hash(*)`: where it stands and what it takes.
    pub(crate) fn stars(&mut self, condition: NodeId) -> Vec<(NodeId, ScopeId, PredicateColumn)> {
        let ast = &*self.graph.analysis.ast;
        let (windows, _) = named_windows(ast, ast.walk(condition, true));
        let parts = std::iter::once(condition).chain(windows);
        let found = parts.flat_map(|part| ast.walk(part, true));
        let found = found.filter(|&n| is_call_star(ast, n));
        let found: Vec<(NodeId, ScopeId)> = found
            .filter_map(|star| {
                let mut above = std::iter::successors(ast[star].parent, |&at| ast[at].parent);
                let query = above.find(|&at| ast.is(at, Kind::Select))?;
                Some((star, *self.queries.get(&query)?))
            })
            .collect();
        found
            .into_iter()
            .map(|(star, scope)| {
                self.charge(scope);
                let (sources, unresolved) = self.graph.star_sources(scope, star);
                let name = "*".to_owned();
                let column = PredicateColumn {
                    name,
                    sources,
                    unresolved,
                };
                (star, scope, column)
            })
            .collect()
    }

    pub(crate) fn predicate_column(&mut self, column: NodeId, holder: NodeId) -> PredicateColumn {
        let identifiers = self.graph.analysis.column_parts(column);
        let ast = &*self.graph.analysis.ast;
        let parts: Vec<&str> = identifiers.iter().map(|&part| ast.name(part)).collect();
        let name = parts.join(".");
        // Nested subqueries repeat one another
        self.work += size(&name);
        let (mut sources, mut unresolved) = (Vec::new(), Vec::new());
        match self.owners.get(&column) {
            Some(&scope) => {
                self.charge(scope);
                if !self.exhausted() {
                    (sources, unresolved) = self.graph.column_sources(scope, column);
                }
            }
            None => unresolved.push(Unresolved::UnknownColumn {
                column: name.clone(),
            }),
        }
        if self.exhausted() {
            let what = "the query is too large".to_owned();
            unresolved.push(Unresolved::Unsupported { what });
        } else if sources.is_empty()
            && !unresolved.is_empty()
            && let Some(source) = self.dml_source(column, holder)
        {
            sources.push(source);
            unresolved.clear();
        }
        // Such as `HAVING y > 0` next to `sum(x) AS y`, over a table which may have a `y`
        if !sources.is_empty()
            && let Some(&scope) = self.owners.get(&column)
            && let Some((projection, true)) = self.graph.analysis.alias_in_clause(scope, column)
        {
            let tables = sources.drain(..).map(|source| {
                let parts = [source.catalog, source.db, Some(source.table)];
                parts.into_iter().flatten().collect::<Vec<_>>().join(".")
            });
            let mut candidates: Vec<String> = tables.collect();
            let mut read = Vec::new();
            let carried = self
                .graph
                .clause_alias(scope, projection, &mut candidates, &mut read);
            unresolved.push(Unresolved::LateralAlias {
                column: name.clone(),
                candidates,
                projection,
                sources: read,
            });
            unresolved.extend(carried);
        }
        PredicateColumn {
            name,
            sources,
            unresolved,
        }
    }

    /// A column of the target or a source of an `UPDATE`, `DELETE` or `MERGE`, where its
    /// qualifier, or their being one table only, says which.
    fn dml_source(&mut self, column: NodeId, holder: NodeId) -> Option<SourceColumn> {
        let ast = &*self.graph.analysis.ast;
        let mut dml = Some(holder);
        while let Some(at) = dml
            && !ast.is_any(at, &[Kind::Update, Kind::Delete, Kind::Merge])
        {
            dml = ast[at].parent;
        }
        let dml = dml?;
        let by_name = self.dml.entry(dml).or_insert_with(|| {
            let mut found: HashMap<String, Vec<NodeId>> = HashMap::new();
            for relation in dml_sources(ast, dml) {
                let name = ast.alias_or_name(relation).to_owned();
                found.entry(name).or_default().push(relation);
                // Every one of them, for a column without a qualifier
                found.entry(String::new()).or_default().push(relation);
            }
            Rc::new(found)
        });
        let db = ast.text(column, "db");
        let mut named = by_name
            .get(ast.text(column, "table"))?
            .iter()
            .filter(|&&relation| db.is_empty() || ast.text(relation, "db") == db);
        let (Some(&only), None) = (named.next(), named.next()) else {
            return None;
        };
        let Some(Named::Table(table)) = self.tables.by_node.get(&only) else {
            return None;
        };
        Some(SourceColumn {
            catalog: table.catalog.clone(),
            db: table.db.clone(),
            table: table.name.clone(),
            column: ast.name(column).to_owned(),
            fields: Vec::new(),
        })
    }

    /// The keys of `USING`, on both sides of the join.
    pub(crate) fn using_columns(&mut self, join: NodeId) -> Vec<PredicateColumn> {
        let ast = &*self.graph.analysis.ast;
        let keys: Vec<String> = nodes(ast, join, "using")
            .into_iter()
            .map(|key| ast.name(key).to_owned())
            .collect();
        // Parentheses may stand between
        let mut above = std::iter::successors(ast[join].parent, |&at| ast[at].parent);
        let scope = above.find_map(|query| self.queries.get(&query).copied());
        keys.into_iter()
            .map(|key| {
                let (sources, unresolved) = match scope {
                    Some(scope) if !self.exhausted() => {
                        self.charge(scope);
                        self.graph.named_sources(scope, join, &key)
                    }
                    _ => {
                        let column = key.clone();
                        (Vec::new(), vec![Unresolved::UnknownColumn { column }])
                    }
                };
                PredicateColumn {
                    name: key,
                    sources,
                    unresolved,
                }
            })
            .collect()
    }
}

/// Whether a projection takes rows rather than columns, as `count(*)` does.
fn reads_rows(ast: &Ast, projection: NodeId) -> bool {
    let mut counts = false;
    for node in find_all_in_scope(ast, projection, Kind::Expression) {
        if ast.is(node, Kind::Column) {
            return false;
        }
        counts |= ast.is_any(node, &[Kind::AggFunc, Kind::Window]);
        let bare = ast.is(node, Kind::Star)
            && (is_call_star(ast, node)
                || ast[node].parent.is_none_or(|p| !ast.is(p, Kind::Count)));
        if bare && node != projection {
            return true;
        }
    }
    counts
}
