//! A query taken apart block by block, one per `SELECT`: what it reads, how it joins, filters,
//! groups and projects, on the reader of [`crate::facts`].

use std::collections::{BTreeSet, HashMap, HashSet};

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::FastMap;

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::facts::{
    Incomplete, MAX_WRITTEN, PredicateColumn, Read, Reader, TableRef, builtins, function_matches,
    prepare, sql_of,
};
use crate::generator::GeneratorOptions;
use crate::log::quietly;
use crate::optimizer::scope::{ScopeId, ScopeType, Source, build_scope, find_all_in_scope};
pub use crate::partial_lineage::LineageOptions;
use crate::partial_lineage::{
    Lookup, MAX_BYTES, Relation, SCAN, SourceColumn, TableSchema, Unresolved, aggregates,
    check_size, excludes, inner_query, is_call_star, named_windows, one_statement, position,
    qualify, size,
};
use crate::redact::redact_node;

/// The bytes of all names put into one expression.
const MAX_RENDERED: usize = 4 * MAX_BYTES;

impl QueryBlocks {
    /// The SQL of nodes of the blocks, its literals `?` if `redact`. `None` where the dialect cannot
    /// write one, and once all that was written is too large: nested subqueries repeat one another.
    ///
    /// ```
    /// use ferrosql_core::blocks::query_blocks;
    /// use ferrosql_core::dialects::Dialect;
    ///
    /// let dialect = Dialect::get_or_raise("duckdb")?;
    /// let found = query_blocks("SELECT a FROM t WHERE a = 1", &dialect, |_, _, _| None)?;
    /// let mut sql = found.sql_writer(true);
    /// assert_eq!(sql(found.blocks[0].where_[0].node).as_deref(), Some("a = ?"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn sql_writer(&self, redact: bool) -> impl FnMut(NodeId) -> Option<String> + '_ {
        let mut budget = MAX_WRITTEN;
        move |node| {
            let size = self.ast.walk(node, true).take(budget + 1).count();
            let fits = size <= budget;
            budget = budget.saturating_sub(size);
            match (fits, redact) {
                (false, _) => None,
                (true, true) => redact_node(&self.ast, node, &self.dialect).ok(),
                (true, false) => sql_of(&self.ast, node, &self.dialect),
            }
        }
    }
}

/// The blocks of one query and the tree their nodes are in.
#[derive(Debug)]
#[non_exhaustive]
pub struct QueryBlocks {
    pub ast: Ast,
    /// In source order; outer blocks come before those inside them.
    pub blocks: Vec<Block>,
    /// The `SELECT`s of the statement which have no block, as the scope builder does not visit
    /// them: what they read and how is missing from `blocks`.
    pub left_out: Vec<NodeId>,
    /// As in [`crate::facts::StatementFacts::incomplete`]: empty when the tables are all the
    /// statement names.
    pub incomplete: Vec<Incomplete>,
    /// The columns which are a plain rename of one physical column.
    direct: HashMap<NodeId, SourceColumn>,
    dialect: Dialect,
}

/// One `SELECT`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Block {
    pub node: NodeId,
    /// The name of the CTE or derived table it is the body, or an operand of. An unaliased
    /// derived table is named `_0` and so on.
    pub name: Option<String>,
    /// The query itself, or an operand of it.
    pub is_root: bool,
    /// The block in [`QueryBlocks::blocks`] around this one.
    pub parent: Option<usize>,
    /// Its position among the operands of a set operation.
    pub set_branch: Option<usize>,
    /// In `FROM` order, lateral views last.
    pub relations: Vec<BlockRelation>,
    pub joins: Vec<Join>,
    /// `WHERE`, split at the top level `AND`s; so are `having` and `qualify`.
    pub where_: Vec<Condition>,
    pub having: Vec<Condition>,
    pub qualify: Vec<Condition>,
    /// One per key, with ordinals, aliases and `ALL` replaced by the projected expression.
    pub group_by: Vec<NodeId>,
    /// `ROLLUP`, `CUBE`, `GROUPING SETS` or `WITH TOTALS`: `group_by` lists the keys of all sets.
    pub grouping_sets: bool,
    pub projections: Vec<Projection>,
    pub distinct: bool,
    pub limit: Option<NodeId>,
    pub has_windows: bool,
    pub lateral_views: bool,
    pub pivot: bool,
    /// What of this block could not be told.
    pub unresolved: Vec<Unresolved>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RelationKind {
    Table,
    Cte,
    Derived,
    /// A table function, `UNNEST`, `VALUES` or a lateral view.
    Other,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BlockRelation {
    pub alias: String,
    pub node: NodeId,
    pub kind: RelationKind,
    /// The physical tables behind it, sorted.
    pub tables: Vec<TableRef>,
    /// `false` if `tables` may lack one: by what this relation reads, or by the statement as a
    /// whole. A function which only the rest of the statement calls does not count.
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
    Semi,
    Anti,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Join {
    pub kind: JoinKind,
    pub node: NodeId,
    /// The right side, in [`Block::relations`].
    pub relation: Option<usize>,
    /// `ON` and `MATCH_CONDITION`, split at the top level `AND`s.
    pub on: Vec<Condition>,
    /// The keys of `USING`, each on both sides.
    pub using: Vec<PredicateColumn>,
}

/// One conjunct.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Condition {
    pub node: NodeId,
    /// The relations of this block it reads, also from its subqueries.
    pub relations: Vec<usize>,
    pub columns: Vec<ConditionColumn>,
    /// `false` if a column of it has an unknown source.
    pub complete: bool,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ConditionColumn {
    pub node: NodeId,
    pub column: PredicateColumn,
    /// A plain rename of exactly one physical column: what [`render_physical`] can write.
    pub direct: bool,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Projection {
    /// `*` for a star.
    pub name: String,
    /// The expression, without its alias.
    pub node: NodeId,
    /// Contains an aggregate which is not a window call.
    pub aggregate: bool,
    pub subquery: bool,
}

/// Why [`render_physical`] cannot write an expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotPhysical {
    /// The node is not an expression of the block.
    NotInBlock,
    /// A subquery, a comprehension, `IN name` or a `*` in a call, which name things that are not
    /// replaced.
    Unsupported,
    /// A column, as written, which is not a plain rename of one physical column, or which the
    /// callback has no name for.
    Column(String),
    /// The dialect cannot write the result.
    Unwritable,
    /// The names of the columns are too long, all together.
    TooLarge,
    /// The name of a column, as written, would mean the parameter of a lambda around it.
    Captured(String),
}

impl std::fmt::Display for NotPhysical {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInBlock => f.write_str("not an expression of the block"),
            Self::Unsupported => f.write_str("a subquery, comprehension, `IN name` or `*`"),
            Self::Column(name) => write!(f, "column '{name}' is not one physical column"),
            Self::Unwritable => f.write_str("the expression cannot be written"),
            Self::TooLarge => f.write_str("the names of the columns are too long"),
            Self::Captured(name) => write!(f, "column '{name}' would mean a lambda parameter"),
        }
    }
}

impl std::error::Error for NotPhysical {}

/// The SQL of the expression `node` of `found.blocks[block]` over physical columns: `name` gives
/// the text for each column, which is written as it is; struct fields are appended to it. The
/// comments of the query are left out. The parameters of lambdas are kept.
///
/// Fails, and never guesses, unless every column is a plain rename of exactly one physical column
/// through CTEs and derived tables.
///
/// ```
/// use ferrosql_core::blocks::{query_blocks, render_physical};
/// use ferrosql_core::dialects::Dialect;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let sql = "WITH c AS (SELECT k AS id, upper(n) AS u FROM s.a) \
///            SELECT 1 FROM c JOIN s.b b ON c.id = b.a_id WHERE c.u = 'x'";
/// let found = query_blocks(sql, &dialect, |_, _, _| None)?;
/// let root = &found.blocks[0];
/// let name = |c: &ferrosql_core::partial_lineage::SourceColumn| Some(format!("{}.{}", c.table, c.column));
/// let on = render_physical(&found, 0, root.joins[0].on[0].node, name)?;
/// assert_eq!(on, "a.k = b.a_id");
/// assert!(render_physical(&found, 0, root.where_[0].node, name).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn render_physical(
    found: &QueryBlocks,
    block: usize,
    node: NodeId,
    mut name: impl FnMut(&SourceColumn) -> Option<String>,
) -> Result<String, NotPhysical> {
    let ast = &found.ast;
    let block = found.blocks.get(block).ok_or(NotPhysical::NotInBlock)?;
    // Ids of another tree would index out of `ast`
    let mut above = std::iter::successors(ast.holds(node).then_some(node), |&at| ast[at].parent);
    if above.find(|&at| ast.is(at, Kind::Select)) != Some(block.node) {
        return Err(NotPhysical::NotInBlock);
    }
    let mut nodes = Vec::new();
    for at in ast.walk(node, true) {
        nodes.push(at);
        if ast.is_any(at, &[Kind::Table, Kind::Join, Kind::From]) {
            return Err(NotPhysical::NotInBlock);
        }
        if ast.is_any(at, &[Kind::Select, Kind::SetOperation, Kind::Comprehension])
            || ast.is(at, Kind::In) && ast.get(at, "field").truthy()
            || is_call_star(ast, at)
        {
            return Err(NotPhysical::Unsupported);
        }
    }
    let mut out = Ast::new();
    let mut root = out.copy_from(ast, node);
    let copied: Vec<NodeId> = out.walk(root, true).collect();
    let mut length = 0;
    let mut lambdas = Lambdas::new(ast, &nodes);
    for (&old, new) in nodes.iter().zip(copied) {
        if !ast.is(old, Kind::Column) || lambdas.is_parameter(old)? {
            continue;
        }
        let written = || NotPhysical::Column(written_without_comments(ast, old, &found.dialect));
        let source = found.direct.get(&old).ok_or_else(written)?;
        let mut text = name(source).ok_or_else(written)?;
        for field in &source.fields {
            let plain = field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !field.starts_with(|c: char| c.is_ascii_digit());
            let identifier = out.create(
                Kind::Identifier,
                [
                    ("this", Value::from(field.clone())),
                    ("quoted", Value::Bool(!plain)),
                ],
            );
            let field = sql_of(&out, identifier, &found.dialect).ok_or(NotPhysical::Unwritable)?;
            text.push('.');
            text.push_str(&field);
        }
        // One long name may stand for many short columns
        length += text.len();
        if length > MAX_RENDERED {
            return Err(NotPhysical::TooLarge);
        }
        if lambdas.captures(old, &text)? {
            return Err(NotPhysical::Captured(written_without_comments(
                ast,
                old,
                &found.dialect,
            )));
        }
        // Fields past the fourth part sit in `Dot`s around the column; replace the outermost one
        let mut target = new;
        while let Some(dot) = out[target].parent.filter(|&p| out.is(p, Kind::Dot))
            && out.child(dot, "this") == Some(target)
        {
            target = dot;
        }
        let var = out.create(Kind::Var, [("this", Value::from(text))]);
        match target == root {
            true => root = var,
            false => {
                out.replace(target, Value::Node(var));
            }
        }
    }
    found
        .dialect
        .generate_in_place(&mut out, root, no_comments())
        .map_err(|_| NotPhysical::Unwritable)
}

fn no_comments() -> GeneratorOptions {
    let mut options = GeneratorOptions::default();
    options.comments = false;
    options
}

fn written_without_comments(ast: &Ast, node: NodeId, dialect: &Dialect) -> String {
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, node);
    let written = dialect.generate_in_place(&mut copy, root, no_comments());
    written.unwrap_or_default()
}

/// Steps taken to look up the parameters around the columns of one expression.
const MAX_LOOKUPS: usize = 1_000_000;

/// The parameters of the lambdas in an expression.
struct Lambdas<'a> {
    ast: &'a Ast,
    /// By lambda: the names as written, by their lowercase.
    parameters: HashMap<NodeId, HashMap<String, &'a str>>,
    steps: usize,
}

impl<'a> Lambdas<'a> {
    fn new(ast: &'a Ast, expression: &[NodeId]) -> Self {
        let lambdas = expression.iter().filter(|&&n| ast.is(n, Kind::Lambda));
        let parameters = lambdas
            .map(|&lambda| {
                let names = nodes(ast, lambda, "expressions").into_iter();
                let names = names.map(|p| (ast.name(p).to_lowercase(), ast.name(p)));
                (lambda, names.collect())
            })
            .collect();
        Self {
            ast,
            parameters,
            steps: 0,
        }
    }

    /// The parameter around `column` which `name` could mean, as it is written.
    fn around(&mut self, column: NodeId, name: &str) -> Result<Option<&'a str>, NotPhysical> {
        if self.parameters.is_empty() {
            return Ok(None);
        }
        let name = name.to_lowercase();
        let mut at = Some(column);
        while let Some(node) = at {
            self.steps += 1;
            if self.steps > MAX_LOOKUPS {
                return Err(NotPhysical::TooLarge);
            }
            if let Some(found) = self
                .parameters
                .get(&node)
                .and_then(|names| names.get(&name))
            {
                return Ok(Some(found));
            }
            at = self.ast[node].parent;
        }
        Ok(None)
    }

    /// Whether `column` reads a parameter. One which differs in case only is not told apart.
    fn is_parameter(&mut self, column: NodeId) -> Result<bool, NotPhysical> {
        let parts = self.ast.parts(column).unwrap_or_default();
        let Some(&first) = parts.first() else {
            return Ok(false);
        };
        let first = self.ast.name(first);
        match self.around(column, first)? {
            Some(parameter) if parameter == first => Ok(true),
            Some(_) => Err(NotPhysical::Captured(first.to_owned())),
            None => Ok(false),
        }
    }

    /// Whether a name in `text`, not one after a `.`, is that of a parameter around `column`.
    fn captures(&mut self, column: NodeId, text: &str) -> Result<bool, NotPhysical> {
        if self.parameters.is_empty() {
            return Ok(false);
        }
        let part = |c: char| c.is_alphanumeric() || c == '_';
        let mut rest = text;
        while let Some(start) = rest.find(part) {
            let (before, word) = rest.split_at(start);
            let end = word.find(|c| !part(c)).unwrap_or(word.len());
            let quoted = ['"', '`', '[', ']', ' '];
            if !before.trim_end_matches(quoted).ends_with('.')
                && self.around(column, &word[..end])?.is_some()
            {
                return Ok(true);
            }
            rest = &word[end..];
        }
        Ok(false)
    }
}

/// The blocks of the one statement of `sql`, a query or a `CREATE ... AS` / `INSERT` of one.
/// Fails like [`crate::partial_lineage::partial_lineage`], and also if the scopes of the query
/// cannot be built. `schema` is as there.
///
/// ```
/// use ferrosql_core::blocks::{JoinKind, query_blocks};
/// use ferrosql_core::dialects::Dialect;
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let sql = "SELECT a.k, count(*) FROM a LEFT JOIN b ON a.k = b.k AND b.x > 0 GROUP BY 1";
/// let found = query_blocks(sql, &dialect, |_, _, _| None)?;
/// let block = &found.blocks[0];
/// assert_eq!(block.joins[0].kind, JoinKind::Left);
/// assert_eq!(block.joins[0].on[1].relations, [1]);
/// assert_eq!(block.group_by, [block.projections[0].node]);
/// assert!(block.projections[1].aggregate);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn query_blocks(
    sql: &str,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<QueryBlocks, SqlglotError> {
    query_blocks_with(sql, dialect, schema, LineageOptions::default())
}

/// [`query_blocks`] with explicit [`LineageOptions`].
pub fn query_blocks_with(
    sql: &str,
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
    options: LineageOptions,
) -> Result<QueryBlocks, SqlglotError> {
    // The parser's warnings quote the SQL
    quietly(|| {
        let (ast, statement) = one_statement(sql, dialect)?;
        let executable = sql.contains("/*!") || sql.contains("/*M!");
        blocks_of(ast, statement, dialect, &mut schema, executable, options)
    })
}

/// [`query_blocks`] of a statement already parsed, as
/// [`partial_lineage_of`](crate::partial_lineage::partial_lineage_of). The limit on the SQL text is
/// the caller's.
///
/// ```
/// use ferrosql_core::blocks::query_blocks_of;
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::parser::ParserOptions;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let (ast, statements) = dialect.parse("USE s; SELECT a FROM t", ParserOptions::default())?;
/// let last = statements.into_iter().flatten().last().ok_or("no statement")?;
/// let found = query_blocks_of(ast, last, &dialect, |_, _, _| None)?;
/// assert_eq!(found.blocks.len(), 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn query_blocks_of(
    ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<QueryBlocks, SqlglotError> {
    query_blocks_of_with(ast, statement, dialect, schema, LineageOptions::default())
}

/// [`query_blocks_of`] with explicit [`LineageOptions`].
pub fn query_blocks_of_with(
    ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
    options: LineageOptions,
) -> Result<QueryBlocks, SqlglotError> {
    if !ast.holds(statement) {
        return Err(SqlglotError::Other(
            "the statement is not of this tree".to_owned(),
        ));
    }
    // Without the text, only the comments which the parser kept tell
    let executable = ast.walk(statement, true).any(|node| {
        let comments = &ast[node].comments;
        comments
            .iter()
            .any(|c| c.starts_with('!') || c.starts_with("M!"))
    });
    quietly(|| blocks_of(ast, statement, dialect, &mut schema, executable, options))
}

fn blocks_of(
    mut ast: Ast,
    statement: NodeId,
    dialect: &Dialect,
    schema: &mut Lookup<'_>,
    executable: bool,
    options: LineageOptions,
) -> Result<QueryBlocks, SqlglotError> {
    check_size(&ast, statement)?;
    let mut prepared = prepare(&mut ast, statement, dialect, &mut |name| {
        function_matches(builtins(dialect), name)
    });
    if executable {
        prepared.tables.flag(Incomplete::ExecutableComment);
    }
    let (query, _) = inner_query(&mut ast, prepared.statement, dialect)?;
    let query = qualify(&mut ast, query, dialect)?;
    let Some((scopes, root)) = build_scope(&mut ast, query)? else {
        return Err(SqlglotError::Other("a query without a scope".to_owned()));
    };
    let by_select: HashMap<NodeId, ScopeId> = scopes
        .traverse(root)
        .into_iter()
        .map(|scope| (scopes[scope].expression, scope))
        .collect();
    let mut reader = Reader::new(
        &mut ast,
        scopes,
        Some(root),
        schema,
        dialect,
        &prepared.tables,
    );
    reader.graph.analysis.strict_shadowing = options.strict_shadowing;
    let complete = !prepared.tables.everywhere;
    let mut builder = Builder::new(&mut reader, query, complete);
    let blocks = builder.blocks(&by_select);
    let found: HashSet<NodeId> = blocks.iter().map(|block| block.node).collect();
    let direct = builder.direct;
    let left_out = ast
        .walk(prepared.statement, false)
        .filter(|&n| ast.is(n, Kind::Select) && !found.contains(&n))
        .collect();
    Ok(QueryBlocks {
        ast,
        blocks,
        left_out,
        incomplete: prepared.tables.incomplete,
        direct,
        dialect: dialect.clone(),
    })
}

/// The joins of a `SELECT`, those in parentheses before the one around them.
pub(crate) fn all_joins(ast: &Ast, select: NodeId) -> Vec<NodeId> {
    fn add(ast: &Ast, source: NodeId, found: &mut Vec<NodeId>) {
        // An aliased query in parentheses has a block of its own
        if ast.is(source, Kind::Subquery)
            && ast.alias(source).is_empty()
            && let Some(this) = ast.child(source, "this")
        {
            add(ast, this, found);
        }
        if ast.is_any(source, &[Kind::Table, Kind::Subquery]) {
            for join in nodes(ast, source, "joins") {
                if let Some(this) = ast.child(join, "this") {
                    add(ast, this, found);
                }
                found.push(join);
            }
        }
    }
    let mut found = Vec::new();
    let from = ast.child(select, "from_");
    if let Some(first) = from.and_then(|from| ast.child(from, "this")) {
        add(ast, first, &mut found);
    }
    for join in nodes(ast, select, "joins") {
        if let Some(this) = ast.child(join, "this") {
            add(ast, this, &mut found);
        }
        found.push(join);
    }
    found
}

/// Whether a relation has joins inside its parentheses which are in no block.
fn hides_joins(ast: &Ast, relation: NodeId) -> bool {
    ast.is(relation, Kind::Subquery)
        && ast.child(relation, "this").is_some_and(|this| {
            ast.walk_pruned(this, true, |n| {
                ast.is(n, Kind::Query) && !ast.is(n, Kind::Subquery)
            })
            .any(|n| ast.is(n, Kind::Join))
        })
}

fn unsupported(what: impl Into<String>) -> Unresolved {
    Unresolved::Unsupported { what: what.into() }
}

struct Builder<'r, 'a, 'l, 't> {
    reader: &'r mut Reader<'a, 'l, 't>,
    query: NodeId,
    /// Nothing about the statement as a whole hides a table.
    complete: bool,
    direct: HashMap<NodeId, SourceColumn>,
    /// The operands of each set operation, with their positions.
    operands: HashMap<NodeId, HashMap<NodeId, usize>>,
}

impl<'r, 'a, 'l, 't> Builder<'r, 'a, 'l, 't> {
    fn new(reader: &'r mut Reader<'a, 'l, 't>, query: NodeId, complete: bool) -> Self {
        Self {
            reader,
            query,
            complete,
            direct: HashMap::new(),
            operands: HashMap::new(),
        }
    }

    fn ast(&self) -> &Ast {
        self.reader.graph.analysis.ast
    }

    /// Counts what is kept; `false` if that is too much.
    fn spend(&mut self, work: usize) -> bool {
        self.reader.graph.analysis.spend(work)
    }

    fn blocks(&mut self, scopes: &HashMap<NodeId, ScopeId>) -> Vec<Block> {
        let top = self.query;
        let selects: Vec<(NodeId, ScopeId)> = self
            .ast()
            .walk(top, false)
            .filter(|&n| self.ast().is(n, Kind::Select))
            .filter_map(|n| Some((n, *scopes.get(&n)?)))
            .collect();
        // Before the blocks, which say which columns of theirs are direct
        let columns: Vec<NodeId> = self
            .ast()
            .walk(top, true)
            .filter(|&n| self.ast().is(n, Kind::Column))
            .collect();
        for column in columns {
            if let Some(source) = self.reader.plain(column)
                && self.spend(source.size())
            {
                self.direct.insert(column, source);
            }
        }
        let numbers: HashMap<NodeId, usize> = selects
            .iter()
            .enumerate()
            .map(|(i, &(n, _))| (n, i))
            .collect();
        selects
            .into_iter()
            .map(|(select, scope)| self.block(select, scope, &numbers))
            .collect()
    }

    fn block(&mut self, select: NodeId, scope: ScopeId, numbers: &HashMap<NodeId, usize>) -> Block {
        let ast = self.ast();
        let parent = std::iter::successors(ast[select].parent, |&at| ast[at].parent)
            .find_map(|at| numbers.get(&at).copied());
        let mut top = select;
        while top != self.query
            && let Some(above) = ast[top].parent
            && (ast.is(above, Kind::SetOperation)
                || ast.is(above, Kind::Subquery)
                    && ast[above]
                        .parent
                        .is_some_and(|p| ast.is(p, Kind::SetOperation)))
        {
            top = above;
        }
        let set_branch = (top != select).then(|| {
            let ast = &*self.reader.graph.analysis.ast;
            let found = self.operands.entry(top);
            let found = found.or_insert_with(|| operands(ast, top));
            found.get(&select).copied()
        });
        let set_branch = set_branch.flatten();
        let ast = self.ast();
        let named = ast[top]
            .parent
            .filter(|&p| ast.is_any(p, &[Kind::CTE, Kind::Subquery]))
            .filter(|&p| !ast.alias(p).is_empty());
        // Every operand has a copy
        let length = named.map_or(0, |p| size(ast.alias(p)));
        let name = named
            .filter(|_| self.spend(length))
            .map(|p| self.ast().alias(p).to_owned());
        let ast = self.ast();
        let mut block = Block {
            node: select,
            name,
            is_root: top == self.query,
            parent,
            set_branch,
            relations: Vec::new(),
            joins: Vec::new(),
            where_: Vec::new(),
            having: Vec::new(),
            qualify: Vec::new(),
            group_by: Vec::new(),
            grouping_sets: false,
            projections: Vec::new(),
            distinct: ast.get(select, "distinct").truthy(),
            limit: ast.child(select, "limit"),
            has_windows: !find_all_in_scope(ast, select, Kind::Window).is_empty(),
            lateral_views: !nodes(ast, select, "laterals").is_empty(),
            pivot: false,
            unresolved: Vec::new(),
        };
        let relations = self.relations(scope, &mut block);
        self.joins(scope, &relations, &mut block);
        let numbers = relations.iter().map(|r| r.node).zip(0..).collect();
        for (key, clause) in [("where", 0), ("having", 1), ("qualify", 2)] {
            let Some(this) = self
                .ast()
                .child(select, key)
                .and_then(|c| self.ast().child(c, "this"))
            else {
                continue;
            };
            let found = self.conditions(this, scope, &numbers);
            match clause {
                0 => block.where_ = found,
                1 => block.having = found,
                _ => block.qualify = found,
            }
        }
        block.projections = self.projections(select);
        self.group_by(scope, &mut block);
        if self.reader.exhausted() {
            block.unresolved.push(unsupported("the query is too large"));
        }
        block
    }

    fn relations(&mut self, scope: ScopeId, block: &mut Block) -> Vec<Relation> {
        let mut relations = match self.reader.graph.analysis.all_relations(scope) {
            Ok(relations) => relations,
            Err(error) => {
                block.unresolved.push(error);
                return Vec::new();
            }
        };
        let ast = self.ast();
        let joins = nodes(ast, block.node, "joins")
            .into_iter()
            .zip(0..)
            .collect();
        relations.sort_by_cached_key(|r| position(ast, block.node, &joins, r.node));
        for relation in &relations {
            self.reader.charge(scope);
            let mut read = Read::default();
            self.reader.relation(relation, &mut read);
            if !self.spend(read.size()) {
                read = Read::default();
                read.complete = false;
            }
            let ast = self.ast();
            let kind = match relation.source {
                Source::Table(table)
                    if ast
                        .child(table, "this")
                        .is_some_and(|this| ast.is(this, Kind::Identifier)) =>
                {
                    RelationKind::Table
                }
                Source::Scope(_) if ast.is(relation.whole, Kind::Table) => RelationKind::Cte,
                Source::Scope(child)
                    if self.reader.graph.analysis.scopes[child].scope_type
                        == ScopeType::DerivedTable =>
                {
                    RelationKind::Derived
                }
                _ => RelationKind::Other,
            };
            block.pivot |= !nodes(self.ast(), relation.node, "pivots").is_empty();
            if hides_joins(self.ast(), relation.whole) {
                let what = "joins in the parentheses of a relation, which are not listed";
                block.unresolved.push(unsupported(what));
            }
            block.relations.push(BlockRelation {
                alias: relation.name.clone(),
                node: relation.node,
                kind,
                tables: read.tables.iter().map(|t| TableRef::clone(t)).collect(),
                complete: read.complete && self.complete,
            });
        }
        relations
    }

    fn joins(&mut self, scope: ScopeId, relations: &[Relation], block: &mut Block) {
        let joins = all_joins(self.ast(), block.node);
        let positions: FastMap<NodeId, usize> = joins.iter().copied().zip(0..).collect();
        // The relations of each position: 0 is `FROM`, `i + 1` is `joins[i]`
        let mut at_position = vec![Vec::new(); joins.len() + 2];
        let numbers: FastMap<NodeId, usize> = relations.iter().map(|r| r.node).zip(0..).collect();
        for (at, relation) in relations.iter().enumerate() {
            let ast = self.ast();
            let above = std::iter::successors(Some(relation.node), |&at| ast[at].parent);
            let joined = above
                .take_while(|&at| at != block.node)
                .find_map(|at| positions.get(&at))
                .map(|i| i + 1);
            let found = joined.or_else(|| position(ast, block.node, &positions, relation.node));
            if let Some(found) = found {
                at_position[found].push(at);
            }
        }
        for (i, &join) in joins.iter().enumerate() {
            let ast = self.ast();
            let side = ast.side(join);
            let kind = ast.text(join, "kind").to_ascii_uppercase();
            let on: Vec<NodeId> = ["on", "match_condition"]
                .iter()
                .filter_map(|key| ast.child(join, key))
                .collect();
            let using = ast.get(join, "using").truthy();
            let natural = ast.join_method(join) == "NATURAL";
            let kind = match (kind.as_str(), side.as_str()) {
                ("SEMI", _) => JoinKind::Semi,
                ("ANTI", _) => JoinKind::Anti,
                ("CROSS", _) => JoinKind::Cross,
                (_, "LEFT") => JoinKind::Left,
                (_, "RIGHT") => JoinKind::Right,
                (_, "FULL") => JoinKind::Full,
                ("", _) if on.is_empty() && !using && !natural => JoinKind::Cross,
                _ => JoinKind::Inner,
            };
            if natural {
                block.unresolved.push(unsupported("a NATURAL join"));
            }
            let right = &at_position[i + 1];
            // `a JOIN (b JOIN c)`: the right side is more than the first relation of it
            let ast = self.ast();
            let this = ast.child(join, "this");
            let nested = this.is_some_and(|this| {
                ast.walk(this, true)
                    .take_while(|&at| ast.is_any(at, &[Kind::Subquery, Kind::Table]))
                    .any(|at| !nodes(ast, at, "joins").is_empty())
            });
            if right.len() != 1 || nested {
                block
                    .unresolved
                    .push(unsupported("a join whose right side is not one relation"));
            }
            let mut conditions = Vec::new();
            for condition in on {
                conditions.extend(self.conditions(condition, scope, &numbers));
            }
            let using = match using {
                true => self.reader.using_columns(join),
                false => Vec::new(),
            };
            block.joins.push(Join {
                kind,
                node: join,
                relation: right.first().copied(),
                on: conditions,
                using,
            });
        }
    }

    fn conditions(
        &mut self,
        condition: NodeId,
        scope: ScopeId,
        relations: &FastMap<NodeId, usize>,
    ) -> Vec<Condition> {
        conjuncts(self.ast(), condition)
            .into_iter()
            .map(|node| {
                let mut read = BTreeSet::new();
                let mut columns = Vec::new();
                let mut complete = !self.reader.exhausted();
                let mut found = Vec::new();
                if complete {
                    let ast = self.ast();
                    let mut nodes = 0;
                    let (windows, defined) = named_windows(ast, ast.walk(node, true));
                    complete &= defined;
                    let parts = std::iter::once(node).chain(windows);
                    let below = parts.flat_map(|part| ast.walk(part, true));
                    let below = below.inspect(|_| nodes += 1);
                    let columns = below.filter(|&n| ast.is(n, Kind::Column) && !excludes(ast, n));
                    found.extend(columns);
                    // Those of nested subqueries are walked at each level
                    self.spend(nodes / SCAN);
                }
                for column in found {
                    if self.reader.exhausted() || !self.reader.name_one() {
                        complete = false;
                        break;
                    }
                    let found = self.reader.predicate_column(column, node);
                    complete &= found.unresolved.is_empty();
                    read.extend(
                        self.reader
                            .resolved(column)
                            .iter()
                            .filter_map(|s| relations.get(&s.node)),
                    );
                    columns.push(ConditionColumn {
                        node: column,
                        column: found,
                        direct: self.direct.contains_key(&column),
                    });
                }
                for (star, of, column) in self.reader.stars(node) {
                    complete &= column.unresolved.is_empty();
                    if of == scope {
                        read.extend(relations.values());
                    }
                    columns.push(ConditionColumn {
                        node: star,
                        column,
                        direct: false,
                    });
                }
                self.spend(read.len() / 8);
                Condition {
                    node,
                    relations: read.into_iter().collect(),
                    columns,
                    complete,
                }
            })
            .collect()
    }

    fn projections(&mut self, select: NodeId) -> Vec<Projection> {
        let ast = self.ast();
        nodes(ast, select, "expressions")
            .into_iter()
            .map(|projection| {
                let node = ast.unalias(projection);
                let star = ast.is(node, Kind::Star)
                    || ast.is(node, Kind::Column)
                        && ast
                            .child(node, "this")
                            .is_some_and(|t| ast.is(t, Kind::Star));
                let name = match star {
                    true => "*".to_owned(),
                    false => ast.alias_or_name(projection).to_owned(),
                };
                Projection {
                    name,
                    node,
                    aggregate: aggregates(ast, node),
                    subquery: ast
                        .walk(node, true)
                        .any(|n| ast.is_any(n, &[Kind::Select, Kind::SetOperation])),
                }
            })
            .collect()
    }

    fn group_by(&mut self, scope: ScopeId, block: &mut Block) {
        let ast = self.ast();
        let Some(group) = ast.child(block.node, "group") else {
            return;
        };
        let sets = ["rollup", "cube", "grouping_sets"];
        block.grouping_sets = sets.iter().any(|key| !nodes(ast, group, key).is_empty())
            || ast.get(group, "totals").truthy();
        if ast.get(group, "all").truthy() {
            let keys = block.projections.iter().filter(|p| !p.aggregate);
            block.group_by = keys.map(|p| p.node).collect();
            return;
        }
        let mut stack: Vec<NodeId> = ["expressions", "rollup", "cube", "grouping_sets"]
            .iter()
            .flat_map(|key| nodes(ast, group, key))
            .collect();
        stack.reverse();
        // A `*` shifts the positions after it
        let star = block.projections.iter().position(|p| p.name == "*");
        let known = star.unwrap_or(block.projections.len());
        let mut aliases = HashMap::new();
        for p in nodes(ast, block.node, "expressions") {
            if ast.is(p, Kind::Alias) {
                let name = ast.alias(p).to_owned();
                aliases.entry(name).or_insert_with(|| ast.unalias(p));
            }
        }
        let mut keys = Vec::new();
        while let Some(key) = stack.pop() {
            let ast = self.ast();
            let grouping = [Kind::Rollup, Kind::Cube, Kind::GroupingSets, Kind::Tuple];
            if ast.is_any(key, &grouping) {
                block.grouping_sets |= !ast.is(key, Kind::Tuple);
                stack.extend(nodes(ast, key, "expressions").into_iter().rev());
            } else if ast.is(key, Kind::Paren)
                && let Some(inner) = ast.child(key, "this")
            {
                stack.push(inner);
            } else {
                keys.push(self.group_key(scope, key, known, &aliases, block));
            }
        }
        block.group_by = keys;
    }

    /// What a `GROUP BY` key stands for. The positions of the first `known` projections are known.
    fn group_key(
        &mut self,
        scope: ScopeId,
        key: NodeId,
        known: usize,
        aliases: &HashMap<String, NodeId>,
        block: &mut Block,
    ) -> NodeId {
        let ast = self.ast();
        if ast.is(key, Kind::Literal) && !ast.get(key, "is_string").truthy() {
            let ordinal = ast.name(key).parse::<usize>().ok();
            let at = ordinal.and_then(|n| n.checked_sub(1));
            if let Some(at) = at.filter(|&at| at < known)
                && let Some(projection) = block.projections.get(at)
            {
                return projection.node;
            }
            let what = "a GROUP BY position which is not known";
            block.unresolved.push(unsupported(what));
            return key;
        }
        if !ast.is(key, Kind::Column)
            || !ast.text(key, "table").is_empty()
            || !ast.text(key, "db").is_empty()
            || !ast.text(key, "catalog").is_empty()
        {
            return key;
        }
        let name = ast.name(key);
        let Some(&aliased) = aliases.get(name) else {
            return key;
        };
        let name = name.to_owned();
        // The alias is that column
        if self
            .reader
            .graph
            .analysis
            .is_same_bare_column(scope, aliased, &name)
        {
            return aliased;
        }
        match self.reader.graph.analysis.listed(scope, &name) {
            // A column of a source goes before an alias
            Some(true) => key,
            Some(false) => aliased,
            None => {
                let what = format!("'{name}' is a projection alias or a column of a source");
                block.unresolved.push(unsupported(what));
                key
            }
        }
    }
}

/// The operands of the top level `AND`s.
fn conjuncts(ast: &Ast, condition: NodeId) -> Vec<NodeId> {
    let mut stack = vec![condition];
    let mut found = Vec::new();
    while let Some(node) = stack.pop() {
        let mut inner = node;
        while ast.is(inner, Kind::Paren)
            && let Some(this) = ast.child(inner, "this")
        {
            inner = this;
        }
        match ast.is(inner, Kind::And) {
            true => {
                let sides = ["expression", "this"].iter();
                stack.extend(sides.filter_map(|key| ast.child(inner, key)));
            }
            false => found.push(node),
        }
    }
    found
}

/// The queries which are operands of the set operation `top`, with their positions.
fn operands(ast: &Ast, top: NodeId) -> HashMap<NodeId, usize> {
    let mut found = HashMap::new();
    // Those of a set operation in double parentheses are counted, but belong to that one
    let mut stack = vec![(top, true)];
    let mut index = 0;
    while let Some((node, own)) = stack.pop() {
        if ast.is(node, Kind::SetOperation) {
            let sides = ["expression", "this"].iter();
            stack.extend(sides.filter_map(|key| Some((ast.child(node, key)?, own))));
        } else if ast.is(node, Kind::Subquery)
            && let Some(this) = ast.child(node, "this")
        {
            let parent = ast[node].parent;
            let direct = parent.is_some_and(|p| ast.is(p, Kind::SetOperation));
            stack.push((this, own && direct));
        } else {
            if own {
                found.insert(node, index);
            }
            index += 1;
        }
    }
    found
}
