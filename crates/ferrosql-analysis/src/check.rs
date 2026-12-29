//! Validates a query against a schema before it runs, over the scopes of [`crate::partial_lineage`].
//! A name is only reported as wrong when the schema proves it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ferrosql_sql::ast::nodes;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::{ErrorDetail, ErrorLevel, SqlglotError};
use crate::helper::closest_match;
use crate::optimizer::scope::{ScopeId, ScopeType, Source, find_all_in_scope};
use crate::parser::ParserOptions;
use crate::partial_lineage::{
    Analysis, Lookup, MAX_BYTES, NamedTables, Relation, Resolution, TableSchema, Unresolved,
    check_size, check_tokens, inner_query, scopes_of, table_name,
};

const MAX_DIAGNOSTICS: usize = 100;
/// Names compared while resolving the columns of the query.
const MAX_CHECK_WORK: usize = 20_000_000;
/// Longer names get no suggestion, and only so many candidates are compared, in all.
const MAX_NAME: usize = 128;
const MAX_COMPARISONS: usize = 100_000;

/// Columns an engine has without the schema listing them, and functions without parentheses.
const PSEUDO_COLUMNS: &[&str] = &[
    "_metadata",
    "_partitiondate",
    "_partitiontime",
    "_rowid_",
    "_table_suffix",
    "cmax",
    "cmin",
    "ctid",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "grouping__id",
    "level",
    "localtime",
    "localtimestamp",
    "oid",
    "ora_rowscn",
    "rowid",
    "rownum",
    "session",
    "session_user",
    "sysdate",
    "systimestamp",
    "tableoid",
    "user",
    "utc_date",
    "utc_time",
    "utc_timestamp",
    "xmax",
    "xmin",
];

/// The formats which make `format.`path`` a file.
const FILE_FORMATS: &[&str] = &[
    "avro",
    "binaryfile",
    "csv",
    "delta",
    "json",
    "orc",
    "parquet",
    "text",
    "tsv",
];

fn is_pseudo(name: &str) -> bool {
    PSEUDO_COLUMNS
        .iter()
        .any(|pseudo| pseudo.eq_ignore_ascii_case(name))
}

/// Engines differ in which names ignore case, so this is no proof of a wrong name.
fn has_in_another_case(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Catalog views and functions every engine brings, which no schema lists.
fn is_system(catalog: Option<&str>, db: Option<&str>, name: &str) -> bool {
    let schemas = [
        "account_usage",
        "global_temp",
        "information_schema",
        "pg_catalog",
        "sys",
        "system",
    ];
    let mut parts = [catalog, db].into_iter().flatten();
    parts.any(|part| schemas.iter().any(|s| s.eq_ignore_ascii_case(part)))
        || ["duckdb_", "pg_", "pragma_", "sqlite_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || ["dual", "syscolumns", "sysindexes", "sysobjects"]
            .iter()
            .any(|view| name.eq_ignore_ascii_case(view))
        // T-SQL: the system databases
        || catalog.is_some_and(|c| ["master", "msdb"].iter().any(|d| d.eq_ignore_ascii_case(c)))
        // BigQuery: a wildcard over many tables
        || name.ends_with('*')
}

/// A source which is no table and no query, such as `(PIVOT ..)` or `(DESCRIBE t)`: neither its
/// name nor its columns are known.
fn is_other_source(ast: &Ast, node: NodeId) -> bool {
    let queries = [Kind::Select, Kind::SetOperation, Kind::Subquery];
    ast.is(node, Kind::Subquery)
        && ast
            .child(node, "this")
            .is_some_and(|body| match ast.is(body, Kind::Table) {
                // `(SHOW TABLES)` is read as a table with an alias
                true => ast.name(body).eq_ignore_ascii_case("show"),
                false => !ast.is_any(body, &queries),
            })
}

/// What a [`Diagnostic`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticKind {
    SyntaxError,
    /// A table the schema does not know, or a qualifier which names nothing in scope.
    UnknownTable,
    UnknownColumn,
    AmbiguousColumn,
    /// A hint, not an error: `x.nope` where the table `x` is fully known and has no `nope`, but
    /// which may read the field `nope` of a column `x` of a source with unknown columns.
    UnknownColumnHint,
    /// Not an error: something was not checked.
    Unchecked,
}

impl DiagnosticKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SyntaxError => "syntax_error",
            Self::UnknownTable => "unknown_table",
            Self::UnknownColumn => "unknown_column",
            Self::AmbiguousColumn => "ambiguous_column",
            Self::UnknownColumnHint => "unknown_column_hint",
            Self::Unchecked => "unchecked",
        }
    }
}

/// One finding about a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    /// Bytes of the SQL text. All of it when no narrower place is known.
    pub span: Range<usize>,
    pub message: String,
    /// Names close to the unknown one, or the tables an ambiguous column could be of.
    pub suggestions: Vec<String>,
}

impl Diagnostic {
    pub fn is_error(&self) -> bool {
        !matches!(
            self.kind,
            DiagnosticKind::Unchecked | DiagnosticKind::UnknownColumnHint
        )
    }
}

/// Every problem of `sql`, one query or a `CREATE ... AS` / `INSERT` of one, in text order.
///
/// `schema` gets normalized table names; `None` means the table does not exist, and
/// `TableSchema::default()` means it exists with unknown columns.
///
/// ```
/// use ferrosql_core::check::{DiagnosticKind, check};
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::partial_lineage::TableSchema;
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let found = check("SELECT prise FROM items", &dialect, &[], |_, _, _| {
///     Some(TableSchema {
///         columns: vec![("price".to_owned(), None)],
///         complete: true,
///     })
/// });
/// assert_eq!(found[0].kind, DiagnosticKind::UnknownColumn);
/// assert_eq!(found[0].span, 7..12);
/// assert_eq!(found[0].suggestions, ["price"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn check(
    sql: &str,
    dialect: &Dialect,
    tables: &[String],
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Vec<Diagnostic> {
    let mut report = Report::new(sql);
    if let Some((mut ast, statement)) = parse(sql, dialect, &mut report) {
        check_statement(
            &mut ast,
            statement,
            dialect,
            tables,
            &mut schema,
            &mut report,
        );
    }
    report.finish()
}

/// [`check`] against a list of tables by their possibly dotted names, such as `main.sales.orders`.
///
/// A name matches as far as both sides give it: `orders` finds `sales.orders` and the other way
/// round. Where several tables match, nothing is checked against them.
///
/// ```
/// use ferrosql_core::check::check_tables;
/// use ferrosql_core::dialects::Dialect;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let tables = [("sales.orders".to_owned(), Default::default())];
/// assert!(check_tables("SELECT anything FROM orders", &dialect, &tables).is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn check_tables(
    sql: &str,
    dialect: &Dialect,
    tables: &[(String, TableSchema)],
) -> Vec<Diagnostic> {
    let by_name = NamedTables::new(tables.iter().map(|(n, s)| (n, s)), dialect);
    let names: Vec<String> = tables.iter().map(|(name, _)| name.clone()).collect();
    check(sql, dialect, &names, |catalog, db, name| {
        by_name.get(catalog, db, name)
    })
}

struct Report<'s> {
    sql: &'s str,
    /// The byte offset of each character, which the positions of the parser count.
    offsets: Vec<usize>,
    found: Vec<Diagnostic>,
    /// Apart, so that hints never take the place of an error.
    hints: Vec<Diagnostic>,
    seen: HashSet<(DiagnosticKind, usize, usize)>,
    omitted: bool,
}

impl<'s> Report<'s> {
    fn new(sql: &'s str) -> Self {
        Self {
            sql,
            offsets: Vec::new(),
            found: Vec::new(),
            hints: Vec::new(),
            seen: HashSet::new(),
            omitted: false,
        }
    }

    fn bytes(&mut self, start: usize, end: usize) -> Range<usize> {
        if self.offsets.is_empty() {
            self.offsets = self.sql.char_indices().map(|(at, _)| at).collect();
        }
        let byte = |at: usize| self.offsets.get(at).copied().unwrap_or(self.sql.len());
        byte(start)..byte(end.max(start))
    }

    /// From the first to the last of the identifiers which the parser placed.
    fn span(&mut self, ast: &Ast, identifiers: &[NodeId]) -> Range<usize> {
        let position = |id: NodeId, key| match ast[id].meta.get(key) {
            Value::Int(at) => usize::try_from(*at).ok(),
            _ => None,
        };
        let start = identifiers.iter().filter_map(|&id| position(id, "start"));
        let end = identifiers.iter().filter_map(|&id| position(id, "end"));
        match (start.min(), end.max()) {
            (Some(start), Some(end)) => self.bytes(start, end + 1),
            _ => 0..self.sql.len(),
        }
    }

    fn push(&mut self, kind: DiagnosticKind, span: Range<usize>, message: String) {
        self.suggest(kind, span, message, Vec::new());
    }

    fn suggest(
        &mut self,
        kind: DiagnosticKind,
        span: Range<usize>,
        message: String,
        suggestions: Vec<String>,
    ) {
        if !self.seen.insert((kind, span.start, span.end)) {
            return;
        }
        let hint = kind == DiagnosticKind::UnknownColumnHint;
        let list = match hint {
            true => &mut self.hints,
            false => &mut self.found,
        };
        if list.len() >= MAX_DIAGNOSTICS {
            self.omitted |= !hint;
        } else {
            list.push(Diagnostic {
                kind,
                span,
                message,
                suggestions,
            });
        }
    }

    fn unchecked(&mut self, message: impl Into<String>) {
        let span = 0..self.sql.len();
        self.push(DiagnosticKind::Unchecked, span, message.into());
    }

    fn finish(mut self) -> Vec<Diagnostic> {
        self.hints.truncate(MAX_DIAGNOSTICS - self.found.len());
        self.found.append(&mut self.hints);
        self.found.sort_by_key(|d| (d.span.start, d.span.end));
        if self.omitted {
            self.found.push(Diagnostic {
                kind: DiagnosticKind::Unchecked,
                span: 0..self.sql.len(),
                message: "further diagnostics are omitted".to_owned(),
                suggestions: Vec::new(),
            });
        }
        self.found
    }
}

/// The one statement of `sql`, or what is wrong with its syntax.
fn parse(sql: &str, dialect: &Dialect, report: &mut Report) -> Option<(Ast, NodeId)> {
    if sql.len() > MAX_BYTES {
        report.unchecked("the SQL text is too large");
        return None;
    }
    if check_tokens(sql, dialect).is_err() {
        report.unchecked("the SQL text is too large");
        return None;
    }
    let mut options = ParserOptions::default();
    options.error_level = ErrorLevel::Raise;
    match dialect.parse(sql, options) {
        Ok((ast, statements)) => {
            let mut statements = statements.into_iter().flatten();
            let statements = (statements.next(), statements.next());
            match statements {
                (Some(only), None) => return Some((ast, only)),
                (None, _) => report.unchecked("there is no statement"),
                _ => report.unchecked("more than one statement"),
            }
        }
        Err(SqlglotError::Parse(error)) if !error.is_recursion() => {
            for detail in &error.errors {
                let span = syntax_span(report, detail);
                let message = detail.description.clone().unwrap_or_default();
                report.push(DiagnosticKind::SyntaxError, span, message);
            }
            if error.errors.is_empty() {
                let span = 0..sql.len();
                report.push(DiagnosticKind::SyntaxError, span, error.message);
            }
        }
        Err(SqlglotError::Token(error)) => {
            // The tokenizer only says where it gave up
            let at = error.end.and_then(|at| usize::try_from(at).ok());
            let span = at.map_or(0..sql.len(), |at| report.bytes(at, sql.len()));
            report.push(DiagnosticKind::SyntaxError, span, error.message);
        }
        Err(error) => report.unchecked(error.to_string()),
    }
    None
}

/// `col` is the column of the last character of the highlighted token.
fn syntax_span(report: &mut Report, detail: &ErrorDetail) -> Range<usize> {
    let line = detail.line.and_then(|line| usize::try_from(line).ok());
    let col = detail.col.and_then(|col| usize::try_from(col).ok());
    let (Some(line), Some(col)) = (line, col) else {
        return 0..report.sql.len();
    };
    let width = detail.highlight.as_deref().map_or(0, |h| h.chars().count());
    let before = report.sql.split('\n').take(line.saturating_sub(1));
    let line_start: usize = before.map(|line| line.chars().count() + 1).sum();
    let end = line_start + col;
    report.bytes(end.saturating_sub(width), end)
}

fn check_statement(
    ast: &mut Ast,
    statement: NodeId,
    dialect: &Dialect,
    tables: &[String],
    schema: &mut Lookup<'_>,
    report: &mut Report,
) {
    if ast.walk(statement, true).any(|n| is_other_source(ast, n)) {
        return;
    }
    // `WITH d AS (DELETE .. RETURNING ..)`, a `PIVOT` or a value: tables of unknown columns
    let opaque: Vec<String> = ast
        .walk(statement, true)
        .filter(|&n| {
            ast.is(n, Kind::CTE)
                && ast.child(n, "this").is_some_and(|body| {
                    !ast.is_any(body, &[Kind::Select, Kind::SetOperation, Kind::Subquery])
                })
        })
        .map(|n| ast.alias(n).to_owned())
        .collect();
    let mut schema = |catalog: Option<&str>, db: Option<&str>, name: &str| {
        let written = opaque.iter().any(|cte| cte.eq_ignore_ascii_case(name));
        match written && catalog.is_none() && db.is_none() {
            true => Some(TableSchema::default()),
            false => schema(catalog, db, name),
        }
    };
    let unsure = !opaque.is_empty() || has_unsure_columns(ast, statement, dialect, report.sql);
    let built = check_size(ast, statement)
        .and_then(|_| inner_query(ast, statement, dialect))
        .and_then(|(query, _)| scopes_of(ast, query, dialect));
    let (scopes, root) = match built {
        Ok(Some(built)) => built,
        Ok(None) => return report.unchecked("a query without a scope"),
        Err(SqlglotError::Other(message)) if message.ends_with("sql must be a query") => {
            return report.unchecked("only queries are checked");
        }
        Err(SqlglotError::Other(message)) if message.ends_with("is too large") => {
            return report.unchecked("the syntax tree is too large");
        }
        Err(error) => return report.unchecked(error.to_string()),
    };
    let order = scopes.traverse(root);
    let analysis = Analysis {
        opaque: true,
        ..Analysis::new(ast, scopes, &mut schema, dialect)
    };
    let mut checker = Checker {
        analysis,
        report,
        tables,
        aliases: HashMap::new(),
        costs: HashMap::new(),
        comparisons: 0,
        work: 0,
    };
    for scope in order {
        checker.tables_of(scope);
        checker.columns_of(scope);
        // A `*` expanded in part would make its missing columns look unknown
        if checker.analysis.exhausted() {
            let found = &mut checker.report.found;
            found.retain(|d| d.kind == DiagnosticKind::UnknownTable);
            checker.report.hints.clear();
        } else if checker.work <= MAX_CHECK_WORK {
            continue;
        }
        return checker.report.unchecked("the query is too large");
    }
    if unsure {
        let found = &mut checker.report.found;
        // a missing table is still one, a qualifier which names nothing may not be
        found.retain(|d| d.message.starts_with("unknown table"));
        checker.report.hints.clear();
    }
}

/// Whether the query holds what brings or renames columns in a way which is not followed, so
/// that no finding about a column is proof.
fn has_unsure_columns(ast: &Ast, statement: NodeId, dialect: &Dialect, sql: &str) -> bool {
    // BigQuery reads the fields of an unnested struct as columns
    let unnest = dialect.data.name.eq_ignore_ascii_case("bigquery");
    sql.contains("|>")
        || ast.walk(statement, true).any(|n| {
            ast.is_any(
                n,
                &[
                    Kind::MatchRecognize,
                    Kind::RecursiveWithSearch,
                    Kind::ModelAttribute,
                    // Snowflake reads `PRIOR a` in a projection as an alias
                    Kind::Connect,
                ],
            ) || unnest && ast.is(n, Kind::Unnest)
                // `FOR UPDATE OF t` names a table a second time
                || ast.is(n, Kind::Lock) && !nodes(ast, n, "expressions").is_empty()
                // the body of a function reads its parameters
                || ast.is(n, Kind::Create)
                    && ["FUNCTION", "MACRO"]
                        .iter()
                        .any(|kind| ast.text(n, "kind").ends_with(kind))
                // the columns of `VALUES` without names differ between engines
                || ast.is(n, Kind::Values)
                    && ast
                        .child(n, "alias")
                        .is_none_or(|alias| nodes(ast, alias, "columns").is_empty())
        })
}

struct Checker<'a, 'l, 'r, 's> {
    analysis: Analysis<'a, 'l>,
    report: &'r mut Report<'s>,
    tables: &'a [String],
    /// The names the projections of a scope give, and whether by an alias.
    aliases: HashMap<ScopeId, HashMap<String, bool>>,
    /// What resolving one column of a scope costs.
    costs: HashMap<ScopeId, usize>,
    comparisons: usize,
    /// Names looked through, apart from what [`Analysis`] counts.
    work: usize,
}

/// Where a column reference stands.
#[derive(Default)]
struct Site {
    /// Not a name to look up, or one this cannot follow.
    skip: bool,
    /// In a lateral view or `UNNEST`, whose own names do not count.
    generator: bool,
    /// In a clause which can name a projection.
    clause: bool,
    /// The join whose condition holds it.
    join: Option<NodeId>,
}

impl Checker<'_, '_, '_, '_> {
    fn tables_of(&mut self, scope: ScopeId) {
        let relations = match self.analysis.relations(scope) {
            Ok(relations) => relations,
            Err(error) => return self.report.unchecked(error.to_string()),
        };
        // Also what only filters, which is not seen everywhere
        let relations = match self.analysis.filtering_joins(scope).is_empty() {
            true => relations,
            false => std::rc::Rc::new(self.analysis.all_relations(scope).unwrap_or_default()),
        };
        for (i, relation) in relations.iter().enumerate() {
            if let Source::Table(table) = relation.source {
                self.table(scope, table, &relations[..i]);
            }
        }
    }

    fn table(&mut self, scope: ScopeId, table: NodeId, earlier: &[Relation]) {
        let this = self.analysis.ast.child(table, "this");
        if !this.is_some_and(|this| self.analysis.ast.is(this, Kind::Identifier)) {
            return;
        }
        // Nothing more would be listed, so spare the suggestions
        if self.report.omitted {
            return;
        }
        self.analysis.table_schema(table);
        let name = table_name(self.analysis.ast, table);
        if !self.analysis.unknown.contains(&name) {
            return;
        }
        let (catalog, db, base) = name;
        let file = base.contains(['/', '\\', '.'])
            || FILE_FORMATS.contains(&base.as_str())
            || db.as_deref().is_some_and(|db| {
                FILE_FORMATS.contains(&db)
                    && this.is_some_and(|this| self.analysis.ast.get(this, "quoted").truthy())
            });
        // `FROM t, t.items` reads an array of an earlier source
        let first = catalog.as_ref().or(db.as_ref());
        let nested = first.is_some_and(|first| {
            earlier.iter().any(|r| r.name == *first) || self.outer_has(scope, first)
        });
        if file || nested || is_system(catalog.as_deref(), db.as_deref(), &base) {
            return;
        }
        let parts = ["catalog", "db", "this"].map(|key| self.analysis.ast.child(table, key));
        let parts: Vec<NodeId> = parts.into_iter().flatten().collect();
        let names = parts.iter().map(|&part| self.analysis.ast.name(part));
        let written = names.collect::<Vec<_>>().join(".");
        let span = self.report.span(self.analysis.ast, &parts);
        let mut candidates = self.tables.to_vec();
        candidates.extend(self.cte_names(scope));
        let suggestions = self.closest(&written, candidates);
        let message = format!("unknown table '{written}'");
        self.report
            .suggest(DiagnosticKind::UnknownTable, span, message, suggestions);
    }

    fn cte_names(&self, scope: ScopeId) -> Vec<String> {
        let sources = self.analysis.scopes[scope].sources.0.iter();
        sources
            .filter(|(_, source)| matches!(source, Source::Scope(_)))
            .map(|(name, _)| name.to_string())
            .collect()
    }

    fn outer_has(&mut self, scope: ScopeId, name: &str) -> bool {
        let mut at = self.analysis.scopes[scope].parent;
        while let Some(outer) = at {
            let relations = self.analysis.relations(outer).unwrap_or_default();
            if relations.iter().any(|r| r.name == name) {
                return true;
            }
            at = self.analysis.scopes[outer].parent;
        }
        false
    }

    fn columns_of(&mut self, scope: ScopeId) {
        let query = self.analysis.scopes[scope].expression;
        if !self.analysis.ast.is(query, Kind::Select)
            || self.analysis.scopes[scope].scope_type == ScopeType::Udtf
        {
            return;
        }
        for column in find_all_in_scope(self.analysis.ast, query, Kind::Column) {
            self.work += self.cost(scope);
            if self.work > MAX_CHECK_WORK || self.analysis.exhausted() {
                return;
            }
            self.column(scope, column);
        }
        self.lateral_view_columns(scope);
    }

    /// What a `LATERAL VIEW` reads through the name of a source. Its other names are not followed.
    fn lateral_view_columns(&mut self, scope: ScopeId) {
        let query = self.analysis.scopes[scope].expression;
        for lateral in nodes(self.analysis.ast, query, "laterals") {
            if !self.analysis.ast.get(lateral, "view").truthy() {
                continue;
            }
            for column in find_all_in_scope(self.analysis.ast, lateral, Kind::Column) {
                self.work += self.cost(scope);
                if self.work > MAX_CHECK_WORK || self.analysis.exhausted() {
                    return;
                }
                let parts = self.analysis.column_parts(column);
                let Some(&first) = parts.first().filter(|_| parts.len() > 1) else {
                    continue;
                };
                let qualifier = self.analysis.ast.name(first).to_owned();
                let relations = self.analysis.relations(scope).unwrap_or_default();
                let of_a_source = relations.iter().any(|r| {
                    r.name == qualifier
                        && !matches!(r.source, Source::Scope(child)
                            if self.analysis.scopes[child].scope_type == ScopeType::Udtf)
                });
                if of_a_source {
                    self.column(scope, column);
                }
            }
        }
    }

    /// The names looked through to resolve a column of `scope`.
    fn cost(&mut self, scope: ScopeId) -> usize {
        if let Some(&cost) = self.costs.get(&scope) {
            return cost;
        }
        let mut cost = 1;
        let mut at = Some(scope);
        while let Some(current) = at {
            let query = self.analysis.scopes[current].expression;
            cost += nodes(self.analysis.ast, query, "joins").len();
            for relation in self.analysis.relations(current).unwrap_or_default().iter() {
                cost += 1 + self.analysis.columns(relation).names.len();
            }
            if cost > MAX_CHECK_WORK {
                break;
            }
            at = self.analysis.scopes[current].parent;
        }
        self.costs.insert(scope, cost);
        cost
    }

    fn site(&mut self, scope: ScopeId, column: NodeId) -> Site {
        let ast = &*self.analysis.ast;
        let query = self.analysis.scopes[scope].expression;
        let name = ast.name(column);
        let mut site = Site::default();
        let mut at = column;
        while let Some(parent) = ast[at].parent.filter(|_| at != query) {
            self.work += 1;
            let identifier = ast.is(parent, Kind::Anonymous)
                && ast.text(parent, "this").eq_ignore_ascii_case("identifier");
            // `IDENTIFIER(x)` takes a variable or parameter
            // `NEXT VALUE FOR s.seq` names a sequence
            if identifier || ast.is_any(parent, &[Kind::Star, Kind::Pivot, Kind::NextValueFor]) {
                site.skip = true;
            } else if ast.is_any(parent, &[Kind::Lambda, Kind::Comprehension]) {
                // Its parameters are not columns
                let parameters = ["expressions", "expression", "this"];
                site.skip |= parameters.iter().any(|key| {
                    let found = ast.child(parent, key).into_iter();
                    let listed = nodes(ast, parent, key);
                    // They are listed again for every column
                    self.work += listed.len();
                    found
                        .chain(listed)
                        .any(|p| !ast.is(p, Kind::Column) && ast.name(p) == name)
                });
                site.skip |= ast.is(parent, Kind::Comprehension);
            } else if ast.is_any(parent, &[Kind::Lateral, Kind::Unnest]) {
                site.generator = true;
            } else if ast.is_any(
                parent,
                &[
                    Kind::Where,
                    Kind::Group,
                    Kind::Having,
                    Kind::Qualify,
                    Kind::Order,
                    Kind::Cluster,
                    Kind::Distribute,
                    Kind::Sort,
                ],
            ) {
                site.clause = true;
            } else if ast.is(parent, Kind::Join) {
                site.join = Some(parent);
            }
            at = parent;
        }
        site
    }

    /// Whether a projection of `scope` or of a query around it gives the name: by an alias, or
    /// with `any` also by being a column of that name.
    fn is_output(&mut self, scope: ScopeId, name: &str, any: bool) -> bool {
        let mut at = Some(scope);
        while let Some(current) = at {
            let ast = &*self.analysis.ast;
            let scopes = &self.analysis.scopes;
            let query = scopes[current].expression;
            let names = self.aliases.entry(current).or_insert_with(|| {
                let mut names: HashMap<String, bool> = HashMap::new();
                let listed = &scopes[current].outer_columns;
                names.extend(listed.iter().map(|name| (name.to_string(), true)));
                if !ast.is(query, Kind::Select) {
                    return names;
                }
                for projection in nodes(ast, query, "expressions") {
                    if ast.is(projection, Kind::Aliases) {
                        for alias in nodes(ast, projection, "expressions") {
                            names.insert(ast.name(alias).to_owned(), true);
                        }
                    }
                    let aliased = ast.is(projection, Kind::Alias);
                    let name = ast.alias_or_name(projection).to_owned();
                    *names.entry(name).or_default() |= aliased;
                }
                names
            });
            if names.get(name).is_some_and(|&aliased| any || aliased) {
                return true;
            }
            at = self.analysis.scopes[current].parent;
        }
        false
    }

    /// Whether a query around `scope` could give `parts` a meaning: engines let a subquery see
    /// more than the standard does.
    fn seen_outside(&mut self, scope: ScopeId, parts: &[String]) -> bool {
        let mut at = scope;
        while let Some(outer) = self.analysis.scopes[at].parent {
            for relation in self.analysis.relations(outer).unwrap_or_default().iter() {
                if relation.source == Source::Scope(at) {
                    continue;
                }
                let columns = self.analysis.columns(relation);
                if parts.contains(&relation.name) || columns.open || columns.has(&parts[0]) {
                    return true;
                }
            }
            at = outer;
        }
        false
    }

    fn column(&mut self, scope: ScopeId, column: NodeId) {
        // Nothing more would be listed, so spare the suggestions
        if self.report.omitted {
            return;
        }
        let site = self.site(scope, column);
        if site.skip {
            return;
        }
        let mut identifiers = self.analysis.column_parts(column);
        let star = identifiers
            .last()
            .is_some_and(|&last| self.analysis.ast.is(last, Kind::Star));
        if star {
            identifiers.pop();
        }
        let parts: Vec<String> = identifiers
            .iter()
            .map(|&part| self.analysis.ast.name(part).to_owned())
            .collect();
        let Some(first) = parts.first() else {
            return;
        };
        // `t.$1` is a column by position, `$identity` and `metadata$row_id` ones the engine knows
        let positional = |part: &String| {
            part.starts_with('$')
                || part.to_ascii_lowercase().starts_with("metadata$")
                || part.chars().all(|c| c.is_ascii_digit())
        };
        // `seq.NEXTVAL` names a sequence
        let sequence = parts.len() > 1
            && parts.last().is_some_and(|last| {
                last.eq_ignore_ascii_case("nextval") || last.eq_ignore_ascii_case("currval")
            });
        // the column which `GROUP BY window(..)` and `session_window(..)` make
        let window = parts.first().is_some_and(|first| {
            first.eq_ignore_ascii_case("window") || first.eq_ignore_ascii_case("session_window")
        });
        if window || sequence || parts.iter().any(positional) {
            return;
        }
        if star
            && let Ok(relations) = self.analysis.relations_at(scope, column)
            && {
                let q: Vec<&str> = parts.iter().map(String::as_str).collect();
                relations
                    .iter()
                    .any(|r| self.analysis.matches_qualifier(r, &q, column))
            }
        {
            return;
        }
        match self.analysis.resolve(scope, column, None, &parts) {
            Resolution::Relations {
                relations,
                column,
                fields,
                ..
            } => {
                let mut names = Vec::new();
                for relation in &relations {
                    let columns = self.analysis.columns(relation);
                    if columns.open || columns.has(&column) {
                        // Taken as a column and its field, though it was written `x.nope`
                        if fields.len() + 1 == parts.len() {
                            self.hint(scope, &identifiers, &parts);
                        }
                        return;
                    }
                    names.extend(columns.names.iter().cloned());
                }
                // The qualifier's relation lacks the column
                let at = parts.len() - fields.len() - 1;
                if is_pseudo(&column) || has_in_another_case(&names, &column) {
                    return;
                }
                let span = self.report.span(self.analysis.ast, &identifiers[at..=at]);
                let table: Vec<String> = relations
                    .iter()
                    .map(|r| self.analysis.describe(r))
                    .collect();
                let message = format!("unknown column '{column}' in {}", table.join(", "));
                let suggestions = self.closest(&column, names);
                self.report
                    .suggest(DiagnosticKind::UnknownColumn, span, message, suggestions);
            }
            Resolution::Unresolved(Unresolved::UnknownColumn { .. }) => {
                if parts.iter().any(|part| self.is_output(scope, part, false))
                    || is_pseudo(first)
                    || self.is_relation(scope, first)
                    || self.seen_outside(scope, &parts)
                {
                    return;
                }
                if parts.len() > 1 || star {
                    let qualifier = &identifiers[..identifiers.len() - usize::from(!star)];
                    let span = self.report.span(self.analysis.ast, qualifier);
                    let written = parts[..qualifier.len()].join(".");
                    let names = self.names_in_scope(scope, false);
                    let suggestions = self.closest(&written, names);
                    let message = format!("no table or column '{written}' in scope");
                    self.report
                        .suggest(DiagnosticKind::UnknownTable, span, message, suggestions);
                } else {
                    let span = self.report.span(self.analysis.ast, &identifiers);
                    let names = self.names_in_scope(scope, true);
                    if has_in_another_case(&names, first) {
                        return;
                    }
                    let suggestions = self.closest(first, names);
                    let message = format!("unknown column '{first}'");
                    self.report
                        .suggest(DiagnosticKind::UnknownColumn, span, message, suggestions);
                }
            }
            Resolution::Unresolved(Unresolved::Ambiguous { .. }) => {
                let found = self.owners(scope, &site, column, first);
                if found.len() < 2 || (site.clause && self.is_output(scope, first, true)) {
                    self.hint(scope, &identifiers, &parts);
                    return;
                }
                let span = self.report.span(self.analysis.ast, &identifiers);
                let tables: Vec<String> = found.iter().map(|r| self.analysis.describe(r)).collect();
                // One table read twice is told apart by its aliases
                let twice = |table| tables.iter().filter(|&other| other == table).count() > 1;
                let found: Vec<String> = tables
                    .iter()
                    .zip(&found)
                    .map(|(table, r)| if twice(table) { &r.name } else { table }.clone())
                    .collect();
                let message = format!("column '{first}' is ambiguous between {}", found.join(", "));
                self.report
                    .suggest(DiagnosticKind::AmbiguousColumn, span, message, found);
            }
            Resolution::Shadowed { .. } => {
                self.hint(scope, &identifiers, &parts);
            }
            _ => {}
        }
    }

    /// Where only a source of unknown columns keeps `x.nope` from being an unknown column: what
    /// the name means without those sources.
    fn hint(&mut self, scope: ScopeId, identifiers: &[NodeId], parts: &[String]) {
        if parts.len() < 2 || self.is_output(scope, &parts[0], false) {
            return;
        }
        self.analysis.closed_only = true;
        let resolution = self.analysis.resolve(scope, identifiers[0], None, parts);
        self.analysis.closed_only = false;
        let Resolution::Relations {
            relations,
            column,
            fields,
            ..
        } = resolution
        else {
            return;
        };
        let mut names = Vec::new();
        for relation in &relations {
            let columns = self.analysis.columns(relation);
            if columns.open || columns.has(&column) {
                return;
            }
            names.extend(columns.names.iter().cloned());
        }
        if is_pseudo(&column) || has_in_another_case(&names, &column) {
            return;
        }
        let at = parts.len() - fields.len() - 1;
        let span = self.report.span(self.analysis.ast, &identifiers[at..=at]);
        let table: Vec<String> = relations
            .iter()
            .map(|r| self.analysis.describe(r))
            .collect();
        let message = format!(
            "'{column}' is not a column of {}; this is only right if '{}' is a column of a source \
             with unknown columns",
            table.join(", "),
            parts[0]
        );
        let suggestions = self.closest(&column, names);
        self.report.suggest(
            DiagnosticKind::UnknownColumnHint,
            span,
            message,
            suggestions,
        );
    }

    /// The relations which are proven to have the column, where nothing merges them.
    fn owners(&mut self, scope: ScopeId, site: &Site, at: NodeId, column: &str) -> Vec<Relation> {
        let query = self.analysis.scopes[scope].expression;
        let joins = nodes(self.analysis.ast, query, "joins");
        let ast = &*self.analysis.ast;
        // DuckDB takes a key of a semi or anti join for one column too
        let merges = joins.iter().any(|&join| {
            ast.join_method(join) == "NATURAL"
                || nodes(ast, join, "using")
                    .iter()
                    .any(|&key| ast.name(key) == column)
        });
        if merges || site.generator {
            return Vec::new();
        }
        // A join condition does not see what is joined later
        let later: Vec<NodeId> = match joins.iter().position(|&j| Some(j) == site.join) {
            Some(at) => joins[at + 1..]
                .iter()
                .filter_map(|&join| ast.child(join, "this"))
                .collect(),
            None => Vec::new(),
        };
        // An outer query's relations may not be visible here
        let relations = self.analysis.relations_at(scope, at).unwrap_or_default();
        let ast = &*self.analysis.ast;
        if relations
            .iter()
            .any(|r| !nodes(ast, r.node, "pivots").is_empty())
        {
            return Vec::new();
        }
        relations
            .iter()
            .filter(|r| !later.contains(&r.node) && self.analysis.columns(r).has(column))
            .cloned()
            .collect()
    }

    /// A relation's own name stands for its whole row.
    fn is_relation(&mut self, scope: ScopeId, name: &str) -> bool {
        let relations = self.analysis.relations(scope).unwrap_or_default();
        relations.iter().any(|r| r.name == name) || self.outer_has(scope, name)
    }

    fn names_in_scope(&mut self, scope: ScopeId, columns: bool) -> Vec<String> {
        let mut names = Vec::new();
        let mut at = Some(scope);
        while let Some(current) = at
            && names.len() < MAX_COMPARISONS
        {
            for relation in self.analysis.relations(current).unwrap_or_default().iter() {
                match columns {
                    true => names.extend(self.analysis.columns(relation).names.iter().cloned()),
                    false => names.push(relation.name.clone()),
                }
            }
            at = self.analysis.outer(current);
        }
        names
    }

    /// Up to three candidates close to `word`, the closest first.
    fn closest(&mut self, word: &str, mut candidates: Vec<String>) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        candidates.retain(|c| c.len() <= MAX_NAME && c != "*");
        candidates.sort();
        candidates.dedup();
        while word.len() <= MAX_NAME && found.len() < 3 {
            self.comparisons += candidates.len();
            if self.comparisons > MAX_COMPARISONS {
                break;
            }
            let Some(best) = closest_match(word, &candidates).map(str::to_owned) else {
                break;
            };
            candidates.retain(|c| *c != best);
            found.push(best);
        }
        found
    }
}
