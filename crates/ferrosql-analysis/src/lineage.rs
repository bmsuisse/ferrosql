//! The lineage of the output columns of a query, as a graph of the expressions they come from.

use ferrosql_sql::ast::nodes;
use std::collections::{HashMap, HashSet};

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::generator::GeneratorOptions;
use crate::helper::split_num_words;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::qualify;
use crate::optimizer::schema::MappingSchema;
use crate::optimizer::scope::{
    ScopeId, ScopeType, Scopes, Source, build_scope, expr_error, find_all_in_scope,
};
use crate::parser::ParserOptions;

type Res<T> = Result<T, SqlglotError>;

/// One step of the lineage of a column.
// py: lineage.py::Node
#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub expression: NodeId,
    pub source: NodeId,
    /// Indices into [`Lineage::nodes`].
    pub downstream: Vec<usize>,
    pub source_name: String,
    pub reference_node_name: String,
}

/// The lineage graph of a query. Nodes can be shared between columns.
#[derive(Debug)]
pub struct Lineage {
    /// The tree of every `expression` and `source`.
    pub ast: Ast,
    pub nodes: Vec<Node>,
    /// Each output column asked for, and its node.
    pub roots: Vec<(String, usize)>,
    /// The nodes, each listed after all of its downstream nodes.
    pub finished: Vec<usize>,
}

/// A [`Lineage`] whose tree the caller keeps.
#[derive(Debug)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub roots: Vec<(String, usize)>,
    pub finished: Vec<usize>,
}

impl Lineage {
    // py: lineage.py::Node.walk
    /// The nodes reachable from `root`, `root` first.
    pub fn walk(&self, root: usize) -> Vec<usize> {
        let mut visited = HashSet::new();
        let mut queue = vec![root];
        let mut found = Vec::new();
        while let Some(node) = queue.pop() {
            if visited.insert(node) {
                found.push(node);
                queue.extend(self.nodes[node].downstream.iter().rev());
            }
        }
        found
    }
}

/// A query of `sources`: SQL text, or a tree already parsed.
#[derive(Clone, Copy)]
pub enum Query<'a> {
    Sql(&'a str),
    Tree(&'a Ast, NodeId),
}

/// The arguments of `lineage`.
#[non_exhaustive]
pub struct Options<'a> {
    /// Queries to continue the lineage into, by table name.
    pub sources: &'a [(&'a str, Query<'a>)],
    /// Trim each select to the column it is followed for.
    pub trim_selects: bool,
    /// The query is already qualified, so qualification is skipped.
    pub qualified: bool,
    pub qualify: qualify::Options<'a>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            sources: &[],
            trim_selects: true,
            qualified: false,
            qualify: qualify::Options {
                validate_qualify_columns: false,
                identify: false,
                ..qualify::Options::default()
            },
        }
    }
}

/// The lineage graph of `column` of `sql`, or of every output column.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::lineage::{Options, lineage};
/// use ferrosql_core::optimizer::schema::MappingSchema;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let mut schema = MappingSchema::empty(dialect.clone())?;
/// let graph = lineage(Some("a"), "SELECT x.a AS a FROM x", &mut schema, &dialect, Options::default())?;
/// let names: Vec<_> = graph.walk(graph.roots[0].1).iter().map(|&n| graph.nodes[n].name.clone()).collect();
/// assert_eq!(names, ["a", "x.a"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: lineage.py::lineage
pub fn lineage(
    column: Option<&str>,
    sql: &str,
    schema: &mut MappingSchema,
    dialect: &Dialect,
    options: Options<'_>,
) -> Res<Lineage> {
    let (ast, expression) = dialect.parse_one(sql, ParserOptions::default())?;
    lineage_of(column, ast, expression, schema, dialect, options)
}

/// [`lineage`] of a tree already parsed.
pub fn lineage_of(
    column: Option<&str>,
    mut ast: Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    dialect: &Dialect,
    options: Options<'_>,
) -> Res<Lineage> {
    let graph = lineage_in(column, &mut ast, expression, schema, dialect, options)?;
    Ok(Lineage {
        ast,
        nodes: graph.nodes,
        roots: graph.roots,
        finished: graph.finished,
    })
}

/// [`lineage`] in the caller's tree, which it rewrites.
pub fn lineage_in(
    column: Option<&str>,
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    dialect: &Dialect,
    options: Options<'_>,
) -> Res<Graph> {
    let found = build(column, ast, expression, schema, dialect, options, None);
    Ok(found?.0)
}

/// [`lineage_in`] without the copies of `trim_selects`, for a caller which lets nobody at the tree
/// before it has made them: each node listed still has its whole query as `source`, and needs
/// [`trim_source`] of it and `expression`, in the order given.
#[doc(hidden)]
pub fn lineage_deferred(
    column: Option<&str>,
    ast: &mut Ast,
    expression: NodeId,
    schema: &mut MappingSchema,
    dialect: &Dialect,
    options: Options<'_>,
) -> Res<(Graph, Vec<usize>)> {
    let deferred = Some(Vec::new());
    build(column, ast, expression, schema, dialect, options, deferred)
}

fn build(
    column: Option<&str>,
    ast: &mut Ast,
    mut expression: NodeId,
    schema: &mut MappingSchema,
    dialect: &Dialect,
    options: Options<'_>,
    deferred: Option<Vec<usize>>,
) -> Res<(Graph, Vec<usize>)> {
    if !options.sources.is_empty() {
        let mut sources = Vec::new();
        for &(name, query) in options.sources {
            let table = source_table(ast, schema, name)?;
            let name = normalize_table_name(ast, table, dialect)?;
            let query = match query {
                Query::Sql(sql) => {
                    let (other, root) = dialect.parse_one(sql, ParserOptions::default())?;
                    ast.copy_from(&other, root)
                }
                Query::Tree(other, root) => ast.copy_from(other, root),
            };
            sources.push((name, query));
        }
        expression = expand(ast, expression, &sources, dialect, 0)?;
    }
    let fail = |message: &str| SqlglotError::Other(message.to_owned());
    let reused = if !options.qualified {
        let (expr, scopes) = ferrosql_sql::optimizer::qualify::qualify_with_scopes(
            ast,
            expression,
            dialect,
            schema,
            options.qualify,
        )?;
        expression = expr;
        scopes
    } else {
        None
    };
    let (scopes, root) = match reused {
        Some(found) => found,
        None => build_scope(ast, expression)?
            .ok_or_else(|| fail("Cannot build lineage, sql must be SELECT"))?,
    };
    let selectable = scopes[root].expression;
    if !ast.is(selectable, Kind::Selectable) {
        return Err(fail("Cannot build lineage, sql must be a query"));
    }
    let projections = output_projections(ast, selectable)?;
    let names: Vec<String> = match column {
        Some(column) => {
            let identifier = schema.parse_column(ast, column)?;
            let identifier = normalize_identifiers(ast, identifier, dialect, false);
            let name = ast.name(identifier).to_owned();
            if !projections
                .iter()
                .any(|&select| ast.alias_or_name(select) == name)
            {
                return Err(SqlglotError::Other(format!(
                    "Cannot find column '{name}' in query."
                )));
            }
            vec![name]
        }
        None => {
            let mut names = Vec::new();
            for select in projections {
                let name = ast.alias_or_name(select).to_owned();
                if name.is_empty() {
                    let sql = dialect.generate(ast, select, GeneratorOptions::default())?;
                    return Err(SqlglotError::Other(format!(
                        "Cannot fetch lineage for unnamed projection: {sql}."
                    )));
                }
                names.push(name);
            }
            names
        }
    };
    let mut builder = Builder {
        ast,
        scopes,
        schema,
        dialect,
        trim_selects: options.trim_selects,
        nodes: Vec::new(),
        finished: Vec::new(),
        cache: HashMap::new(),
        deferred,
    };
    let mut roots = Vec::new();
    for name in names {
        let step = Step::new(Column::Name(name.clone()), root);
        let node = to_node(&mut builder, step)?;
        match roots.iter_mut().find(|(known, _)| *known == name) {
            Some((_, old)) => *old = node,
            None => roots.push((name, node)),
        }
    }
    let graph = Graph {
        nodes: builder.nodes,
        roots,
        finished: builder.finished,
    };
    Ok((graph, builder.deferred.unwrap_or_default()))
}

/// The case normalized name of a table, without quotes.
// py: expressions/builders.py::normalize_table_name
fn normalize_table_name(ast: &mut Ast, table: NodeId, dialect: &Dialect) -> Res<String> {
    let copy = ast.copy(table);
    let table = normalize_identifiers(ast, copy, dialect, false);
    let parts = ast.parts(table).map_err(expr_error)?;
    let names: Vec<&str> = parts.into_iter().map(|part| ast.name(part)).collect();
    Ok(names.join("."))
}

/// The table a source is named after; a dotted name which does not parse is split at the dots.
// py: expressions/builders.py::to_table
fn source_table(ast: &mut Ast, schema: &MappingSchema, name: &str) -> Res<NodeId> {
    let error = match schema.parse_table(name) {
        Ok((other, root)) => return Ok(ast.copy_from(&other, root)),
        Err(error) => error,
    };
    let words = split_num_words(name, ".", 3, true).unwrap_or_default();
    match words[..] {
        [catalog, db, table]
            if matches!(error, SqlglotError::Parse(_))
                && table.is_some_and(|table| !table.is_empty()) =>
        {
            let [table, db, catalog] = [table, db, catalog].map(|word| word.map(Name::Str));
            ast.table_(table, db, catalog, None, None)
                .map_err(expr_error)
        }
        _ => Err(error),
    }
}

/// Replaces every table named in `sources` by a subquery of its query.
// py: expressions/builders.py::expand
fn expand(
    ast: &mut Ast,
    expression: NodeId,
    sources: &[(String, NodeId)],
    dialect: &Dialect,
    depth: usize,
) -> Res<NodeId> {
    // A source which contains itself would otherwise recurse forever.
    if depth > 100 {
        return Err(SqlglotError::Value(
            "maximum recursion depth exceeded".to_owned(),
        ));
    }
    let mut failed = None;
    let result = ast.transform(expression, |ast, node| {
        if !ast.is(node, Kind::Table) {
            return node.into();
        }
        match expand_table(ast, node, sources, dialect, depth) {
            Ok(replaced) => replaced.into(),
            Err(error) => {
                failed = Some(error);
                node.into()
            }
        }
    });
    match failed {
        Some(error) => Err(error),
        None => Ok(result.as_node().unwrap_or(expression)),
    }
}

fn expand_table(
    ast: &mut Ast,
    node: NodeId,
    sources: &[(String, NodeId)],
    dialect: &Dialect,
    depth: usize,
) -> Res<NodeId> {
    ferrosql_sql::helper::maybe_grow(|| {
        let name = normalize_table_name(ast, node, dialect)?;
        let Some(&(_, source)) = sources.iter().rev().find(|(known, _)| *known == name) else {
            return Ok(node);
        };
        let alias = match ast.alias(node) {
            "" => name.clone(),
            alias => alias.to_owned(),
        };
        let subquery = ast
            .subquery(source, Some(Name::Str(&alias)), true)
            .map_err(expr_error)?;
        ast[subquery].comments = vec![format!("source: {name}")];
        expand(ast, subquery, sources, dialect, depth + 1)
    })
}

/// A column by name, or by position in a branch of a set operation.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Column {
    Name(String),
    Index(usize),
}

impl std::fmt::Display for Column {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(name) => f.write_str(name),
            Self::Index(index) => write!(f, "{index}"),
        }
    }
}

/// The arguments of one `to_node` call.
#[derive(Clone)]
struct Step {
    column: Column,
    scope: ScopeId,
    scope_name: Option<String>,
    upstream: Option<usize>,
    source_name: Option<String>,
    reference_node_name: Option<String>,
}

impl Step {
    fn new(column: Column, scope: ScopeId) -> Self {
        Self {
            column,
            scope,
            scope_name: None,
            upstream: None,
            source_name: None,
            reference_node_name: None,
        }
    }
}

type CacheKey = (
    Column,
    ScopeId,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Output name to source columns, in insertion order.
type Mapping = Vec<(String, Vec<NodeId>)>;

fn find<'a, T>(entries: &'a [(String, T)], name: &str) -> Option<&'a T> {
    let found = entries.iter().find(|(key, _)| key == name);
    found.map(|(_, value)| value)
}

fn entry<'a, T: Default>(entries: &'a mut Vec<(String, T)>, name: &str) -> &'a mut T {
    let at = entries.iter().position(|(key, _)| key == name);
    let at = at.unwrap_or_else(|| {
        entries.push((name.to_owned(), T::default()));
        entries.len() - 1
    });
    &mut entries[at].1
}

struct Builder<'a> {
    ast: &'a mut Ast,
    scopes: Scopes,
    schema: &'a mut MappingSchema,
    dialect: &'a Dialect,
    trim_selects: bool,
    nodes: Vec<Node>,
    finished: Vec<usize>,
    cache: HashMap<CacheKey, usize>,
    /// See [`lineage_deferred`]; `None` copies at once.
    deferred: Option<Vec<usize>>,
}

/// What the columns of one select are followed through.
struct Context {
    node: usize,
    step: Step,
    reference_node_name: Option<String>,
    source_names: Vec<(String, String)>,
    pivots: Vec<NodeId>,
    renames: Vec<(String, String)>,
    mapping: Mapping,
}

impl Builder<'_> {
    fn push(&mut self, name: String, expression: NodeId, source: NodeId, step: &Step) -> usize {
        self.nodes.push(Node {
            name,
            expression,
            source,
            downstream: Vec::new(),
            source_name: step.source_name.clone().unwrap_or_default(),
            reference_node_name: step.reference_node_name.clone().unwrap_or_default(),
        });
        self.nodes.len() - 1
    }

    /// Makes the deferred copies, before something they must not show.
    fn flush(&mut self) -> Res<()> {
        for node in self.deferred.iter_mut().flat_map(|nodes| nodes.drain(..)) {
            let node = &mut self.nodes[node];
            node.source = trim_source(self.ast, node.source, node.expression)?;
        }
        Ok(())
    }

    fn link(&mut self, from: Option<usize>, to: usize) {
        if let Some(from) = from {
            self.nodes[from].downstream.push(to);
        }
    }

    /// A leaf under `node`, whose expression is also its source.
    fn leaf(&mut self, node: usize, name: String, expression: NodeId) {
        let step = Step::new(Column::Index(0), ScopeId(0));
        let leaf = self.push(name, expression, expression, &step);
        self.link(Some(node), leaf);
        self.finished.push(leaf);
    }

    fn sql_without_comments(&mut self, node: NodeId) -> Res<String> {
        let base = Dialect::get_or_raise("")?;
        let mut options = GeneratorOptions::default();
        options.comments = false;
        base.generate(self.ast, node, options)
    }

    fn selects(&mut self, query: NodeId) -> Res<Vec<NodeId>> {
        output_projections(self.ast, query)
    }

    fn set_operation(&mut self, step: Step, key: CacheKey, select: NodeId) -> Res<usize> {
        let query = self.scopes[step.scope].expression;
        let created = step.upstream.is_none();
        let upstream = match step.upstream {
            Some(upstream) => upstream,
            None => {
                let name = self.ast[query].kind.info().name.to_uppercase();
                let plain = Step::new(Column::Index(0), step.scope);
                self.push(name, select, query, &plain)
            }
        };
        let by_name = self.ast.get(query, "by_name").truthy();
        let column = match &step.column {
            // Operands matched by name are followed by it (sqlglot #9605)
            Column::Name(name) if by_name => Column::Name(name.clone()),
            Column::Index(index) => {
                let named = self.selects(query)?.get(*index).copied();
                match named.filter(|&s| by_name && !self.ast.is_star(s)) {
                    Some(select) => Column::Name(self.ast.alias_or_name(select).to_owned()),
                    None => Column::Index(*index),
                }
            }
            Column::Name(name) => {
                let found = self
                    .selects(query)?
                    .iter()
                    .position(|&s| self.ast.alias_or_name(s) == name || self.ast.is_star(s));
                match found {
                    Some(index) => Column::Index(index),
                    None => {
                        // The base dialect's SQL, for the error message.
                        let sql = Dialect::get_or_raise("")?.generate(
                            self.ast,
                            query,
                            GeneratorOptions::default(),
                        )?;
                        return Err(SqlglotError::Value(format!(
                            "Could not find {name} in {sql}"
                        )));
                    }
                }
            }
        };
        let operands = self.scopes[step.scope].set_operation_scopes.clone();
        for (side, scope) in operands.into_iter().enumerate() {
            let mut followed = column.clone();
            if let Column::Name(name) = &column {
                let operand = self.scopes[scope].expression;
                let outputs = output_projections(self.ast, operand)?;
                let has = |&s: &NodeId| self.ast.alias_or_name(s) == name || self.ast.is_star(s);
                if !outputs.iter().any(has) {
                    // The operand fills the column with NULL. sqlglot's tests pin an error where
                    // the query asked about has a right operand which is also too narrow.
                    let position = self
                        .selects(query)?
                        .iter()
                        .position(|&s| self.ast.alias_or_name(s) == name);
                    match position.filter(|&at| created && side > 0 && at >= outputs.len()) {
                        Some(at) => followed = Column::Index(at),
                        None => continue,
                    }
                }
            }
            to_node(
                self,
                Step {
                    column: followed,
                    scope,
                    scope_name: None,
                    upstream: Some(upstream),
                    source_name: step.source_name.clone(),
                    reference_node_name: step.reference_node_name.clone(),
                },
            )?;
        }
        if created {
            self.finished.push(upstream);
            self.cache.insert(key, upstream);
        }
        Ok(upstream)
    }

    fn follow_subqueries(&mut self, node: usize, scope: ScopeId, select: NodeId) -> Res<()> {
        if self.scopes[scope].subquery_scopes.is_empty() {
            return Ok(());
        }
        let subquery_scopes: HashMap<NodeId, ScopeId> = self.scopes[scope]
            .subquery_scopes
            .iter()
            .map(|&child| (self.scopes[child].expression, child))
            .collect();
        for subquery in find_all_in_scope(self.ast, select, Kind::Query) {
            if !self
                .ast
                .is_any(subquery, &[Kind::Select, Kind::SetOperation])
            {
                continue;
            }
            // A subquery without a scope is skipped.
            let Some(&child) = subquery_scopes.get(&subquery) else {
                continue;
            };
            for name in self.ast.named_selects(subquery).map_err(expr_error)? {
                let mut step = Step::new(Column::Name(name), child);
                step.upstream = Some(node);
                to_node(self, step)?;
            }
        }
        Ok(())
    }

    /// The columns which went into `select`, without structural duplicates.
    fn source_columns(&self, select: NodeId, source: NodeId) -> Vec<NodeId> {
        let mut found = find_all_in_scope(self.ast, select, Kind::Column);
        // A UDTF also reads the columns which generate its table
        if self.ast.is(source, Kind::UDTF) {
            found.extend(self.ast.find_all(source, &[Kind::Column], true));
        }
        let mut columns: Vec<NodeId> = Vec::new();
        for column in found {
            if !columns.iter().any(|&known| self.ast.eq(known, column)) {
                columns.push(column);
            }
        }
        columns
    }

    fn context(&mut self, node: usize, step: Step, source: NodeId) -> Res<Context> {
        let mut source_names: Vec<(String, String)> = Vec::new();
        if self.ast.is(source, Kind::UDTF) {
            let sources = &self.scopes[step.scope].sources.0;
            for (_, src) in sources {
                if let Source::Scope(scope) = src
                    && self.scopes[*scope].scope_type == ScopeType::DerivedTable
                    && let Some(table) = self.ast[self.scopes[*scope].expression].parent
                {
                    let Some(comment) = self.ast[table].comments.first() else {
                        continue;
                    };
                    if comment.starts_with("source: ") {
                        let name = comment.split_whitespace().nth(1).unwrap_or_default();
                        let name = name.to_owned();
                        *entry(&mut source_names, self.ast.alias(table)) = name;
                    }
                }
            }
        } else {
            let collected = self.scopes.collected(self.ast, step.scope);
            for &table in &collected.derived_tables {
                let Some(comment) = self.ast[table].comments.first() else {
                    continue;
                };
                if comment.starts_with("source: ") {
                    let name = comment.split_whitespace().nth(1).unwrap_or_default();
                    let name = name.to_owned();
                    *entry(&mut source_names, self.ast.alias(table)) = name;
                }
            }
        }
        let mut pivots = self.scopes.pivots(self.ast, step.scope);
        // Pivots only form a chain when they all hang off the same source
        if let (Some(&first), Some(&last)) = (pivots.first(), pivots.last())
            && self.ast[first].parent != self.ast[last].parent
        {
            pivots.clear();
        }
        let (renames, mapping) = match pivots.is_empty() {
            true => (Vec::new(), Vec::new()),
            false => self.pivot_chain_mapping(&pivots, step.scope)?,
        };
        Ok(Context {
            node,
            reference_node_name: step.reference_node_name.clone(),
            step,
            source_names,
            pivots,
            renames,
            mapping,
        })
    }

    fn follow_columns(&mut self, mut context: Context, columns: Vec<NodeId>) -> Res<()> {
        let scope = context.step.scope;
        for column in columns {
            let mut table = self.ast.text(column, "table").to_owned();
            let mut source = self.scopes[scope].sources.get(&table).copied();
            // A column which could not be qualified belongs to the only named source
            if source.is_none() && table.is_empty() {
                let mut named = self.scopes[scope]
                    .sources
                    .0
                    .iter()
                    .filter(|(name, _)| !name.is_empty());
                if let (Some((name, only)), None) = (named.next(), named.next()) {
                    (table, source) = (name.clone(), Some(*only));
                    let identifier = self
                        .ast
                        .to_identifier(Name::Str(&table), None, true)
                        .map_err(expr_error)?;
                    self.flush()?;
                    self.ast.set(column, "table", identifier);
                }
            }
            if let Some(Source::Scope(child)) = source {
                let kind = self.scopes[child].scope_type;
                context.reference_node_name = None;
                if kind == ScopeType::DerivedTable && find(&context.source_names, &table).is_none()
                {
                    context.reference_node_name = Some(table.clone());
                } else if kind == ScopeType::Cte {
                    let selected = self.scopes.selected_sources(self.ast, scope)?;
                    context.reference_node_name = selected
                        .get(&table)
                        .map(|&(node, _)| self.ast.name(node).to_owned());
                }
                let name = self.ast.name(column).to_owned();
                self.follow(&context, name, child, &table)?;
                continue;
            }
            let pivot =
                context.pivots.last().copied().filter(|&pivot| {
                    self.ast.alias_or_name(pivot) == self.ast.text(column, "table")
                });
            match pivot {
                Some(pivot) => self.follow_pivot(&mut context, column, pivot)?,
                None => {
                    // Without a source the lineage is unknown.
                    let expression = match source {
                        Some(Source::Table(table)) => table,
                        _ => self.ast.create(Kind::Placeholder, []),
                    };
                    let name = self.sql_without_comments(column)?;
                    self.leaf(context.node, name, expression);
                }
            }
        }
        Ok(())
    }

    /// Recurses into the scope a column comes from.
    fn follow(&mut self, context: &Context, name: String, scope: ScopeId, table: &str) -> Res<()> {
        let source_name = find(&context.source_names, table)
            .filter(|name| !name.is_empty())
            .cloned()
            .or_else(|| context.step.source_name.clone());
        to_node(
            self,
            Step {
                column: Column::Name(name),
                scope,
                scope_name: Some(table.to_owned()),
                upstream: Some(context.node),
                source_name,
                reference_node_name: context.reference_node_name.clone(),
            },
        )?;
        Ok(())
    }

    fn column(&mut self, name: Name, table: Option<&str>) -> Res<NodeId> {
        let table = table.map(Name::Str);
        self.ast
            .column(name, [table, None, None], &[], None, true)
            .map_err(expr_error)
    }

    fn follow_pivot(&mut self, context: &mut Context, column: NodeId, pivot: NodeId) -> Res<()> {
        let scope = context.step.scope;
        let parent = self.ast[pivot].parent;
        let parent_name = parent.map(|parent| self.ast.alias_or_name(parent).to_owned());
        let name = self.ast.name(column).to_owned();
        let downstream = match find(&context.mapping, &name) {
            Some(columns) => columns.clone(),
            // Not in the pivot, so an implicit column of the pivoted source
            None => {
                let renamed = find(&context.renames, &name).cloned();
                let this = self.ast.child(column, "this");
                let name = match (&renamed, this) {
                    (Some(renamed), _) => Name::Str(renamed),
                    (None, Some(this)) => Name::Node(this),
                    (None, None) => Name::Str(""),
                };
                vec![self.column(name, parent_name.as_deref())?]
            }
        };
        for mut column in downstream {
            if self.ast.text(column, "table").is_empty()
                && let Some(this) = self.ast.child(column, "this")
            {
                // Some dialects don't qualify the IN list columns of the pivoted source
                column = self.column(Name::Node(this), parent_name.as_deref())?;
            }
            let table = self.ast.text(column, "table").to_owned();
            let mut source = self.scopes[scope].sources.get(&table).copied();
            if let Some(Source::Table(found)) = source
                && self.ast.text(found, "db").is_empty()
            {
                // A pivoted CTE reference maps to the raw table: recover the CTE's scope
                let cte = self.scopes[scope].cte_sources.get(self.ast.name(found));
                source = cte.copied().or(source);
            }
            if let Some(Source::Scope(child)) = source {
                let name = self.ast.name(column).to_owned();
                self.follow(context, name, child, &table)?;
            } else {
                let expression = match source {
                    Some(Source::Table(table)) => table,
                    _ => self.ast.create(Kind::Placeholder, []),
                };
                let name = self.sql_without_comments(column)?;
                self.leaf(context.node, name, expression);
            }
        }
        Ok(())
    }

    /// The columns the first operator of a chain sees. Empty when they can't be determined.
    // py: lineage.py::_pre_pivot_columns
    fn pre_pivot_columns(&mut self, pivot: NodeId, scope: ScopeId) -> Res<Vec<String>> {
        let Some(parent) = self.ast[pivot].parent else {
            return Ok(Vec::new());
        };
        let mut columns = Vec::new();
        let inner = self.ast.child(parent, "this");
        if self.ast.is(parent, Kind::DerivedTable)
            && let Some(query) = inner.filter(|q| self.ast.is(*q, Kind::Query))
        {
            columns = self.ast.named_selects(query).map_err(expr_error)?;
        } else if self.ast.is(parent, Kind::Table) {
            let cte = match self.ast.text(parent, "db").is_empty() {
                true => self.scopes[scope].cte_sources.get(self.ast.name(parent)),
                false => None,
            };
            let query = match cte {
                Some(&Source::Scope(cte)) => Some(self.scopes[cte].expression),
                _ => None,
            };
            columns = match query.filter(|q| self.ast.is(*q, Kind::Query)) {
                Some(query) => self.ast.named_selects(query).map_err(expr_error)?,
                None => self.schema.column_names(self.ast, parent, true)?,
            };
        }
        if columns.iter().any(|column| column == "*") {
            columns.clear();
        }
        Ok(columns)
    }

    /// Folds a chain of (UN)PIVOT operators into one view of its output: the renames from
    /// alias column lists, and the source columns of each output.
    // py: lineage.py::_pivot_chain_mapping
    fn pivot_chain_mapping(
        &mut self,
        pivots: &[NodeId],
        scope: ScopeId,
    ) -> Res<(Vec<(String, String)>, Mapping)> {
        let mut available = self.pre_pivot_columns(pivots[0], scope)?;
        let mut renames: Vec<(String, String)> = Vec::new();
        let mut mapping: Mapping = Vec::new();

        for &pivot in pivots {
            let names: Vec<&str> = available.iter().map(String::as_str).collect();
            // Renames are positional over the whole output, so they need the input columns
            let aliased = !self.ast.alias_column_names(pivot).is_empty() && !available.is_empty();
            let step_renames = match aliased {
                true => self.ast.output_columns(pivot, &names),
                false => Vec::new(),
            };
            let mut step_mapping = pivot_column_mapping(self.ast, pivot)?;
            if !step_renames.is_empty() {
                step_mapping = step_renames
                    .iter()
                    .filter_map(|(post, pre)| {
                        find(&step_mapping, pre).map(|columns| (post.clone(), columns.clone()))
                    })
                    .collect();
            }

            // Consumed columns may come from an earlier operator: resolve through the fold
            let mut composed: Mapping = Vec::new();
            for (output, columns) in &step_mapping {
                let mut resolved = Vec::new();
                for &column in columns {
                    let name = self.ast.name(column).to_owned();
                    if let Some(earlier) = find(&mapping, &name) {
                        resolved.extend(earlier.iter().copied());
                    } else if let Some(renamed) = find(&renames, &name) {
                        resolved.push(self.column(Name::Str(renamed), None)?);
                    } else {
                        resolved.push(column);
                    }
                }
                *entry(&mut composed, output) = resolved;
            }
            // What an earlier operator produced and this one didn't consume passes through
            let consumed: HashSet<&str> = step_mapping
                .iter()
                .flat_map(|(_, columns)| columns)
                .map(|&column| self.ast.name(column))
                .collect();
            for (output, columns) in &mapping {
                if consumed.contains(output.as_str()) {
                    continue;
                }
                let renamed = step_renames.iter().rev().find(|(_, pre)| pre == output);
                let output = renamed.map_or(output, |(post, _)| post);
                if find(&composed, output).is_none() {
                    composed.push((output.clone(), columns.clone()));
                }
            }
            if !step_renames.is_empty() {
                renames = step_renames
                    .iter()
                    .map(|(post, pre)| {
                        let original = find(&renames, pre).unwrap_or(pre);
                        (post.clone(), original.clone())
                    })
                    .collect();
            }
            mapping = composed;
            if !available.is_empty() {
                let names: Vec<&str> = available.iter().map(String::as_str).collect();
                let outputs = self.ast.output_columns(pivot, &names);
                available = outputs.into_iter().map(|(post, _)| post).collect();
            }
        }
        Ok((renames, mapping))
    }
}

/// The source columns of each (UN)PIVOT output column.
// py: lineage.py::_pivot_column_mapping
pub(crate) fn pivot_column_mapping(ast: &Ast, pivot: NodeId) -> Res<Mapping> {
    let mut mapping: Mapping = Vec::new();
    let expressions = nodes(ast, pivot, "expressions");

    if ast.unpivot(pivot) {
        // Each value column derives positionally from the IN entries, the name column
        // from all of them
        let values: Vec<String> = expressions
            .iter()
            .flat_map(|&e| ast.find_all(e, &[Kind::Identifier], true))
            .map(|identifier| ast.name(identifier).to_owned())
            .collect();
        for value in &values {
            entry(&mut mapping, value).clear();
        }
        for field in nodes(ast, pivot, "fields") {
            if !ast.is(field, Kind::In) {
                continue;
            }
            let this = ast.child(field, "this");
            let name = this.map_or("", |this| ast.name(this));
            entry(&mut mapping, name);
            for part in nodes(ast, field, "expressions") {
                let columns: Vec<NodeId> = ast.find_all(part, &[Kind::Column], true).collect();
                entry(&mut mapping, name).extend(&columns);
                if columns.len() == values.len() {
                    for (value, &column) in values.iter().zip(&columns) {
                        entry(&mut mapping, value).push(column);
                    }
                } else {
                    for value in &values {
                        entry(&mut mapping, value).extend(&columns);
                    }
                }
            }
        }
        return Ok(mapping);
    }

    // One output column per aggregation and category: `SUM(v) AS s, MAX(p)` over 'a', 'b'
    // makes a_s, a, b_s, b
    if ast.get(pivot, "columns").is_none() && !expressions.is_empty() {
        return Err(SqlglotError::Value("'columns'".to_owned()));
    }
    let outputs = nodes(ast, pivot, "columns");
    let count = expressions.len().max(1);
    for (i, &aggregate) in expressions.iter().enumerate() {
        let columns: Vec<NodeId> = ast.find_all(aggregate, &[Kind::Column], true).collect();
        for &output in outputs.iter().skip(i).step_by(count) {
            *entry(&mut mapping, ast.name(output)) = columns.clone();
        }
    }
    Ok(mapping)
}

/// The projections which name the columns of `query`: those of the leftmost operand of a set
/// operation, and where it or a set operation below matches `BY NAME`, the others of its right
/// operand.
fn output_projections(ast: &mut Ast, query: NodeId) -> Res<Vec<NodeId>> {
    ferrosql_sql::helper::maybe_grow(|| {
        let query = ast.unnest(query);
        if !ast.is(query, Kind::SetOperation) {
            return ast.selects(query).map_err(expr_error);
        }
        let (Some(left), Some(right)) = (ast.child(query, "this"), ast.child(query, "expression"))
        else {
            return ast.selects(query).map_err(expr_error);
        };
        let mut found = output_projections(ast, left)?;
        if !ast.get(query, "by_name").truthy() {
            return Ok(found);
        }
        let right = output_projections(ast, right)?;
        let mut names: HashSet<&str> = found.iter().map(|&s| ast.alias_or_name(s)).collect();
        let more: Vec<_> = right
            .into_iter()
            .filter(|&select| names.insert(ast.alias_or_name(select)))
            .collect();
        found.extend(more);
        Ok(found)
    })
}

// py: lineage.py::to_node
fn to_node(builder: &mut Builder<'_>, mut step: Step) -> Res<usize> {
    ferrosql_sql::helper::maybe_grow(|| {
        let expression = builder.scopes[step.scope].expression;
        if builder.ast.is(expression, Kind::Subquery) {
            // A parenthesized query exposes the projections of its inner derived table.
            let inner = builder.ast.unnest(expression);
            let children = &builder.scopes[step.scope].derived_table_scopes;
            if let Some(&child) = children
                .iter()
                .find(|child| builder.scopes[**child].expression == inner)
            {
                step.scope = child;
            }
        }
        let key = (
            step.column.clone(),
            step.scope,
            step.scope_name.clone(),
            step.source_name.clone(),
            step.reference_node_name.clone(),
        );
        if let Some(&cached) = builder.cache.get(&key) {
            builder.link(step.upstream, cached);
            return Ok(cached);
        }

        // The select clause the column comes from: a named one, or a `*`.
        let query = builder.scopes[step.scope].expression;
        let projections = builder.selects(query)?;
        let select = match &step.column {
            Column::Index(index) => match projections.get(*index) {
                Some(&select) => select,
                None => {
                    let options = GeneratorOptions::default();
                    let sql = builder.dialect.generate(builder.ast, query, options)?;
                    return Err(SqlglotError::Other(format!(
                        "Cannot find column's source with index {index} in query: {sql}"
                    )));
                }
            },
            Column::Name(name) => {
                let found = projections
                    .iter()
                    .copied()
                    .find(|&s| builder.ast.alias_or_name(s) == name);
                match found {
                    Some(select) => select,
                    None if builder.ast.is_star(query) => builder.ast.create(Kind::Star, []),
                    None => query,
                }
            }
        };

        if builder.ast.is(query, Kind::SetOperation) {
            return builder.set_operation(step, key, select);
        }

        let trim = builder.trim_selects && builder.ast.is(query, Kind::Select);
        // A select which is the query itself ends up inside its copy, which therefore can't wait
        let defer = trim && builder.deferred.is_some() && select != query;
        let source = if trim && !defer {
            builder.flush()?;
            trim_source(builder.ast, query, select)?
        } else {
            query
        };
        let name = match &step.scope_name {
            Some(scope) if !scope.is_empty() => format!("{scope}.{}", step.column),
            _ => step.column.to_string(),
        };
        let node = builder.push(name, select, source, &step);
        if defer && let Some(nodes) = &mut builder.deferred {
            nodes.push(node);
        }
        builder.link(step.upstream, node);
        builder.follow_subqueries(node, step.scope, select)?;

        // A star takes every source of the scope
        if builder.ast.is(select, Kind::Star) {
            for (_, source) in builder.scopes[step.scope].sources.0.clone() {
                let expression = match source {
                    Source::Scope(scope) => builder.scopes[scope].expression,
                    Source::Table(table) => table,
                };
                let name = builder.sql_without_comments(select)?;
                builder.leaf(node, name, expression);
            }
        }

        let columns = builder.source_columns(select, source);
        let context = builder.context(node, step, source)?;
        builder.follow_columns(context, columns)?;
        builder.cache.insert(key, node);
        builder.finished.push(node);
        Ok(node)
    })
}

/// The `source` of a step through the select `query`: a copy of it which projects `select` alone.
#[doc(hidden)]
pub fn trim_source(ast: &mut Ast, query: NodeId, select: NodeId) -> Res<NodeId> {
    // The projections are moved out first, since copying them at every step is quadratic in the
    // width of the select.
    let projections = take_expressions(ast, query);
    let source = ast.copy(query);
    if let Some(Value::List(list)) = ast[query].args.get_mut("expressions") {
        *list = projections;
    }
    let trimmed = ast.query_select(source, &[select], false, false);
    trimmed.map_err(expr_error)
}

/// Empties the `expressions` list of `query`, keeping its position among the args.
fn take_expressions(ast: &mut Ast, query: NodeId) -> Vec<Value> {
    match ast[query].args.get_mut("expressions") {
        Some(Value::List(list)) => std::mem::take(list),
        _ => Vec::new(),
    }
}

// py: lineage.py::Node.to_html
/// The `label`, `title` and `group` of a node in [`graph_html`]. Marks `expression` inside
/// the tree of `source` with `<b>` tags.
pub fn html_node(
    ast: &mut Ast,
    name: &str,
    expression: NodeId,
    source: NodeId,
    dialect: &Dialect,
) -> Res<(String, String, u8)> {
    if ast.is(expression, Kind::Table) {
        let base = Dialect::get_or_raise("")?;
        let this = match ast.child(expression, "this") {
            Some(this) => base.generate(ast, this, GeneratorOptions::default())?,
            None => "None".to_owned(),
        };
        let title = format!("<pre>SELECT {name} FROM {this}</pre>");
        return Ok((format!("FROM {this}"), title, 1));
    }
    let pretty = || {
        let mut options = GeneratorOptions::default();
        options.pretty = true;
        options
    };
    let label = dialect.generate(ast, expression, pretty())?;
    let tagged = ast.transform(source, |ast, node| {
        if node != expression {
            return node.into();
        }
        // A single var token holding the bold label.
        let tag = ast.push(Kind::Var);
        ast.set(tag, "this", Value::from(format!("<b>{label}</b>")));
        tag.into()
    });
    let tagged = tagged.as_node().unwrap_or(source);
    let title = dialect.generate(ast, tagged, pretty())?;
    Ok((label, format!("<pre>{title}</pre>"), 0))
}

/// The HTML page of the lineage graph, from its nodes, edges and vis.js options as JSON.
/// `imports` loads vis.js.
// py: lineage.py::GraphHTML.__str__
pub fn graph_html(nodes: &str, edges: &str, options: &str, imports: bool) -> String {
    let imports = match imports {
        true => VIS_IMPORTS,
        false => "",
    };
    format!(
        r#"<div>
  <div id="sqlglot-lineage"></div>
  {imports}
  <script type="text/javascript">
    var nodes = new vis.DataSet({nodes})
    nodes.forEach(row => row["title"] = new DOMParser().parseFromString(row["title"], "text/html").body.childNodes[0])

    new vis.Network(
        document.getElementById("sqlglot-lineage"),
        {{
            nodes: nodes,
            edges: new vis.DataSet({edges})
        }},
        {options},
    )
  </script>
</div>"#
    )
}

const VIS_IMPORTS: &str = r#"<script type="text/javascript" src="https://unpkg.com/vis-data@latest/peer/umd/vis-data.min.js"></script>
  <script type="text/javascript" src="https://unpkg.com/vis-network@latest/peer/umd/vis-network.min.js"></script>
  <link rel="stylesheet" type="text/css" href="https://unpkg.com/vis-network/styles/vis-network.min.css" />"#;
