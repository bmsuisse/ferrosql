//! Validating a query against a schema before it runs. Not part of sqlglot.
//!
//! Over the scopes and name resolution of [`crate::partial_lineage`]. A name is only reported as
//! wrong when the schema proves it: whatever depends on an unknown or incomplete table or on a
//! construct which is not followed passes.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ferrosql_sql::ast::nodes;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::{ErrorDetail, ErrorLevel, SqlglotError};
use crate::helper::closest_match;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::qualify_tables::{self, qualify_tables};
use crate::optimizer::scope::{ScopeId, ScopeType, Source, build_scope, find_all_in_scope};
use crate::parser::ParserOptions;
use crate::partial_lineage::{
    Analysis, Lookup, MAX_BYTES, MAX_WORK, Relation, Resolution, TableSchema, Unresolved,
    check_size, inner_query,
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
    "ctid",
    "current_catalog",
    "current_date",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "grouping__id",
    "level",
    "localtime",
    "localtimestamp",
    "oid",
    "rowid",
    "rownum",
    "session_user",
    "sysdate",
    "systimestamp",
    "tableoid",
    "user",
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
    let schemas = ["information_schema", "pg_catalog", "system", "global_temp"];
    let mut parts = [catalog, db].into_iter().flatten();
    parts.any(|part| schemas.iter().any(|s| s.eq_ignore_ascii_case(part)))
        || ["duckdb_", "pragma_", "sqlite_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// What a [`Diagnostic`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
/// `schema` is asked for the tables of the query by their normalized names. `None` means the table
/// does not exist; for one which does but whose columns you do not know, return
/// `TableSchema::default()`. `tables` are names to suggest for an unknown table, and may be empty.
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

/// Catalog, db and name, as far as given.
type Parts = [Option<String>; 3];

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
    let mut by_name: HashMap<String, Vec<(Parts, &TableSchema)>> = HashMap::new();
    for (written, schema) in tables {
        if let Some([catalog, db, Some(name)]) = table_parts(written, dialect) {
            let parts = [catalog, db, None];
            by_name.entry(name).or_default().push((parts, schema));
        }
    }
    let names: Vec<String> = tables.iter().map(|(name, _)| name.clone()).collect();
    check(sql, dialect, &names, |catalog, db, name| {
        let asked = [catalog, db];
        let found = by_name.get(name)?.iter().filter(|(parts, _)| {
            let mut pairs = asked.iter().zip(parts);
            pairs.all(|(a, b)| a.is_none() || b.is_none() || *a == b.as_deref())
        });
        let found: Vec<_> = found.collect();
        let exact = found.iter().find(|(parts, _)| {
            let mut pairs = asked.iter().zip(parts);
            pairs.all(|(a, b)| *a == b.as_deref())
        });
        match (exact, found.as_slice()) {
            (Some((_, schema)), _) | (None, [(_, schema)]) => Some((*schema).clone()),
            (None, []) => None,
            (None, _) => Some(TableSchema::default()),
        }
    })
}

/// A table name, normalized as those of a query are.
fn table_parts(written: &str, dialect: &Dialect) -> Option<Parts> {
    let parsed = dialect.parse_into(Kind::Table, written, ParserOptions::default());
    let parsed = parsed.ok().and_then(|(ast, table)| {
        let table = table.into_iter().next().flatten()?;
        Some((ast, table))
    });
    let Some((mut ast, table)) = parsed else {
        // Such as `my-project.sales.orders`, written without quotes
        let mut parts = written.rsplit('.').map(str::to_lowercase);
        let [name, db, catalog] = std::array::from_fn(|_| parts.next());
        return Some([catalog, db, name]);
    };
    let table = normalize_identifiers(&mut ast, table, dialect, false);
    Some(["catalog", "db", "this"].map(|key| {
        let part = ast.text(table, key);
        (!part.is_empty()).then(|| part.to_owned())
    }))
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

    /// The bytes of the characters `start..end`.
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
    let options = ParserOptions {
        error_level: ErrorLevel::Raise,
        ..ParserOptions::default()
    };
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
    let built = check_size(ast, statement)
        .and_then(|()| inner_query(ast, statement))
        .and_then(|(query, _)| {
            let query = normalize_identifiers(ast, query, dialect, false);
            let query = qualify_tables(ast, query, dialect, qualify_tables::Options::default())?;
            build_scope(ast, query)
        });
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
        ast,
        scopes,
        lookup: schema,
        dialect,
        tables: HashMap::new(),
        outputs: HashMap::new(),
        columns: HashMap::new(),
        unknown: HashSet::new(),
        opaque: true,
        closed_only: false,
        work: 0,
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
        if checker.analysis.work > MAX_WORK {
            let found = &mut checker.report.found;
            found.retain(|d| d.kind == DiagnosticKind::UnknownTable);
            checker.report.hints.clear();
        } else if checker.work <= MAX_CHECK_WORK {
            continue;
        }
        return checker.report.unchecked("the query is too large");
    }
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
        for (i, relation) in relations.iter().enumerate() {
            if let Source::Table(table) = relation.source {
                self.table(scope, table, &relations[..i]);
            }
        }
        // `selected_sources` leaves out what only filters
        for table in self.filtering_joins(scope) {
            let cte = self.analysis.ast.text(table, "db").is_empty()
                && self
                    .cte_names(scope)
                    .iter()
                    .any(|name| name == self.analysis.ast.name(table));
            if self.analysis.ast.is(table, Kind::Table) && !cte {
                self.table(scope, table, &relations);
            }
        }
    }

    /// What the `SEMI` and `ANTI` joins of a scope join.
    fn filtering_joins(&self, scope: ScopeId) -> Vec<NodeId> {
        let ast = &*self.analysis.ast;
        nodes(ast, self.analysis.scopes[scope].expression, "joins")
            .into_iter()
            .filter(|&join| matches!(ast.text(join, "kind"), "SEMI" | "ANTI"))
            .filter_map(|join| ast.child(join, "this"))
            .collect()
    }

    fn table(&mut self, scope: ScopeId, table: NodeId, earlier: &[Relation]) {
        let this = self.analysis.ast.child(table, "this");
        if !this.is_some_and(|this| self.analysis.ast.is(this, Kind::Identifier)) {
            return;
        }
        self.analysis.table_schema(table);
        let name = self.analysis.table_name(table);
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
            if self.work > MAX_CHECK_WORK || self.analysis.work > MAX_WORK {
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
                if self.work > MAX_CHECK_WORK || self.analysis.work > MAX_WORK {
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
            for relation in self.analysis.relations(current).unwrap_or_default() {
                cost += 1 + self.analysis.columns(&relation).names.len();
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
            if ast.is_any(parent, &[Kind::Star, Kind::Pivot]) {
                site.skip = true;
            } else if ast.is_any(parent, &[Kind::Lambda, Kind::Comprehension]) {
                // Its parameters are not columns
                let parameters = ["expressions", "expression", "this"];
                site.skip |= parameters.iter().any(|key| {
                    let found = ast.child(parent, key).into_iter();
                    let found = found.chain(nodes(ast, parent, key));
                    found
                        .into_iter()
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
            for relation in self.analysis.relations(outer).unwrap_or_default() {
                if relation.source == Source::Scope(at) {
                    continue;
                }
                let columns = self.analysis.columns(&relation);
                if parts.contains(&relation.name)
                    || columns.open
                    || columns.names.contains(&parts[0])
                {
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
        // `t.$1` is a column by position
        let positional = |part: &String| part.chars().all(|c| c.is_ascii_digit());
        if parts.iter().any(positional) || self.filtered(scope, &site, &parts) {
            return;
        }
        if star
            && let Ok(relations) = self.analysis.relations(scope)
            && relations.iter().any(|r| parts.last() == Some(&r.name))
        {
            return;
        }
        match self.analysis.resolve(scope, None, &[], &parts) {
            Resolution::Relations {
                relations,
                column,
                fields,
                ..
            } => {
                let mut names = Vec::new();
                for relation in &relations {
                    let columns = self.analysis.columns(relation);
                    if columns.open || columns.names.contains(&column) {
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
                let found = self.owners(scope, &site, first);
                if found.len() < 2 || (site.clause && self.is_output(scope, first, true)) {
                    self.hint(scope, &identifiers, &parts);
                    return;
                }
                let span = self.report.span(self.analysis.ast, &identifiers);
                let found: Vec<String> = found.iter().map(|r| self.analysis.describe(r)).collect();
                let message = format!("column '{first}' is ambiguous between {}", found.join(", "));
                self.report
                    .suggest(DiagnosticKind::AmbiguousColumn, span, message, found);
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
        let resolution = self.analysis.resolve(scope, None, &[], parts);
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
            if columns.open || columns.names.contains(&column) {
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
    fn owners(&mut self, scope: ScopeId, site: &Site, column: &str) -> Vec<Relation> {
        let query = self.analysis.scopes[scope].expression;
        let joins = nodes(self.analysis.ast, query, "joins");
        let ast = &*self.analysis.ast;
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
        let mut relations = self.analysis.relations(scope).unwrap_or_default();
        let ast = &*self.analysis.ast;
        if relations
            .iter()
            .any(|r| !nodes(ast, r.node, "pivots").is_empty())
        {
            return Vec::new();
        }
        relations.retain(|r| {
            !later.contains(&r.node) && self.analysis.columns(r).names.iter().any(|n| n == column)
        });
        relations
    }

    /// Whether `parts` may be of a `SEMI` or `ANTI` joined table, whose columns are not followed.
    fn filtered(&mut self, scope: ScopeId, site: &Site, parts: &[String]) -> bool {
        let mut at = Some(scope);
        while let Some(current) = at {
            let joins = self.filtering_joins(current);
            let ast = &*self.analysis.ast;
            let named = joins.iter().any(|&table| {
                let name = ast.alias_or_name(table);
                parts.iter().any(|part| part == name)
            });
            let unqualified = parts.len() == 1 && site.join.is_some() && !joins.is_empty();
            if named || unqualified {
                return true;
            }
            at = self.analysis.scopes[current].parent;
        }
        false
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
            for relation in self.analysis.relations(current).unwrap_or_default() {
                match columns {
                    true => names.extend(self.analysis.columns(&relation).names.iter().cloned()),
                    false => names.push(relation.name),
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
