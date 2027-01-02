//! What names mean in the scopes of a query.

use std::borrow::Borrow;
use std::collections::BTreeSet;
use std::rc::Rc;

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::{FastMap, FastSet};

use super::{
    Lookup, MAX_SAME, MAX_WORK, NO_ALIAS_IN_WHERE, SCAN, TableSchema, Unresolved, aggregates,
    over_window, size,
};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::blocks::all_joins;
use crate::dialects::{Dialect, NormalizationStrategy};
use crate::lineage::pivot_column_mapping;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::scope::{
    ScopeId, ScopeType, Scopes, Source, find_all_in_scope, is_derived_table,
};
use crate::parser::ParserOptions;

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
        /// The [`Relation::node`] it is over.
        source: NodeId,
        column: Option<String>,
        /// The key of a join which a bare `*` takes once, for both sides.
        merged: bool,
    },
    /// The same position of both operands of a set operation; `open` where that is a `*`.
    Position {
        index: usize,
        open: bool,
    },
    /// The outputs of one name of both operands of a `UNION BY NAME`.
    Named,
    /// `struct_column.*`, whose field names the types would tell.
    Struct(NodeId),
    /// A qualified `*` matching multiple distinct relations with the same qualifier.
    Ambiguous {
        sources: Vec<NodeId>,
        candidates: Vec<String>,
    },
    Unsupported(String),
}

impl Output {
    /// The work of keeping a copy.
    fn size(&self) -> usize {
        let source = match &self.origin {
            Origin::Star { .. } => 1 + size(&self.name),
            Origin::Ambiguous {
                sources,
                candidates,
            } => sources.len() + candidates.iter().map(|c| size(c)).sum::<usize>(),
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
                | Origin::Ambiguous { .. }
                | Origin::Unsupported(_)
        )
    }

    /// Whether it has a name, though where it stands may not be known.
    pub(crate) fn is_named(&self) -> bool {
        !self.is_open() || self.name != "*"
    }
}

/// The outputs of a query, in order.
#[derive(Default)]
pub(crate) struct Outputs {
    list: Vec<Output>,
    /// The positions of those which are open.
    pub(super) open: Vec<usize>,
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
    /// The outermost parentheses which are this relation, where `node` is what stands in them.
    pub(crate) whole: NodeId,
}

/// What each [`Filter`] of a scope does at a place, which is all that places differ by.
type View = Rc<Vec<[bool; 3]>>;

type KeysOf = (ScopeId, View, Option<NodeId>, String);

/// What `USING` and `NATURAL` joins merge into one column.
pub(crate) struct JoinKey {
    certain: Vec<Relation>,
    /// Those which may have the column.
    unsure: Vec<Relation>,
    /// What Spark would take the key from instead, should it have it.
    before: Vec<Relation>,
}

/// The columns a relation is known to have, and whether it may have more.
#[derive(Clone)]
pub(crate) struct Columns {
    pub(crate) names: Vec<String>,
    pub(crate) open: bool,
    /// How many of `names` stand before any `*`, so before all which is not known.
    placed: usize,
    /// The positions of `names`, sorted by name.
    sorted: Vec<usize>,
}

impl Columns {
    fn new(names: Vec<String>, open: bool, placed: usize) -> Self {
        let mut sorted: Vec<usize> = (0..names.len()).collect();
        sorted.sort_by(|&a, &b| names[a].cmp(&names[b]));
        Self {
            names,
            open,
            placed,
            sorted,
        }
    }

    /// The positions of `name`, in order.
    pub(super) fn find(&self, name: &str) -> &[usize] {
        let from = self.sorted.partition_point(|&i| *self.names[i] < *name);
        let found = &self.sorted[from..];
        &found[..found.partition_point(|&i| self.names[i] == name)]
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        !self.find(name).is_empty()
    }
}

/// What the select list of a scope names, by the positions of its projections.
#[derive(Default)]
pub(crate) struct SelectList {
    positions: FastMap<NodeId, usize>,
    /// The projections with an alias of that name.
    defined: FastMap<String, Vec<usize>>,
}

/// The relations visible at a `(scope, view)`, shared across lookups.
type SeenRelations = Result<Rc<Vec<Relation>>, Unresolved>;

/// The first projection which reads a column of each name, by the name and its qualifier.
type SelectListReads = FastMap<String, FastMap<String, usize>>;

/// What a column reference means.
pub(crate) enum Resolution {
    /// Columns of relations of a scope, each with the struct path below it. Several for the merged
    /// column of a `USING` join.
    Relations {
        scope: ScopeId,
        relations: Vec<Relation>,
        column: String,
        fields: Vec<String>,
        /// The names of others which the column may come from too.
        unsure: Vec<String>,
    },
    /// An earlier projection of the same select.
    Alias {
        projection: NodeId,
        name: String,
        fields: Vec<String>,
    },
    /// An outer relation which a closer scope's open relation(s) (or a same-scope known column)
    /// may shadow with a struct column in Spark/Databricks.
    Shadowed {
        relation: Relation,
        column: String,
        by: Vec<Relation>,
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

/// Tables by their possibly dotted names, as [`check_tables`](crate::check::check_tables) and
/// [`output_schema_tables`](crate::output_schema::output_schema_tables) take them. Built once, its
/// [`get`](Self::get) serves the `schema` of any number of calls, from any thread.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::partial_lineage::{NamedTables, TableSchema, partial_lineage};
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let columns = vec![("ID".to_owned(), None)];
/// let tables = NamedTables::new([("s.T", TableSchema { columns, complete: true })], &dialect);
/// let found = partial_lineage("SELECT id FROM t", &dialect, |c, d, n| tables.get(c, d, n))?;
/// assert_eq!(found.columns[0].sources[0].to_string(), "t.id");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct NamedTables<S = TableSchema>(FastMap<String, Vec<NamedTable<S>>>);

/// Catalog, db and schema of a table of one name.
type NamedTable<S> = (Option<String>, Option<String>, S);

impl<S: Borrow<TableSchema>> NamedTables<S> {
    /// The names are normalized by `dialect`, which is to be that of the queries.
    pub fn new<N: AsRef<str>>(tables: impl IntoIterator<Item = (N, S)>, dialect: &Dialect) -> Self {
        let mut by_name: FastMap<_, Vec<_>> = FastMap::default();
        for (written, schema) in tables {
            if let Some((catalog, db, name)) = written_name(written.as_ref(), dialect) {
                let found = by_name.entry(name).or_default();
                found.push((catalog, db, schema));
            }
        }
        Self(by_name)
    }

    /// A name matches as far as both sides give it. Where several tables match and none exactly,
    /// the columns are not known.
    pub fn get(&self, catalog: Option<&str>, db: Option<&str>, name: &str) -> Option<TableSchema> {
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
            (Some((.., schema)), _) | (None, [(.., schema)]) => Some(schema.borrow().clone()),
            (None, []) => None,
            (None, _) => Some(TableSchema::default()),
        }
    }
}

/// Folds the case of a standalone quoted column name identically to `normalize_identifier`.
fn normalize_quoted_column_name(name: &mut String, dialect: &Dialect) {
    use NormalizationStrategy as Strategy;
    let upper = match dialect.normalization_strategy {
        Strategy::CaseInsensitive | Strategy::CaseInsensitiveExceptTables => false,
        Strategy::CaseInsensitiveUppercase => true,
        _ => return,
    };
    if upper {
        if dialect.ascii_only_normalization || name.is_ascii() {
            name.make_ascii_uppercase();
        } else {
            *name = name.to_uppercase();
        }
    } else if dialect.ascii_only_normalization || name.is_ascii() {
        name.make_ascii_lowercase();
    } else {
        *name = name.to_lowercase();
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

const UNKNOWN_PIVOT_COLUMN: &str = "a PIVOT column whose source is not known";

/// What a `PIVOT` or `UNPIVOT` says by itself, found once for all its columns.
pub(crate) struct PivotFacts {
    /// Whether the names it adds are the engine's.
    sure: bool,
    /// The columns of its input which it reads, or why they are not known.
    used: Result<FastSet<String>, &'static str>,
    /// The names it adds.
    added: FastSet<String>,
    star: bool,
    unseen: bool,
    group: Option<FastSet<String>>,
    /// What each added column is made of.
    mapping: FastMap<String, Vec<NodeId>>,
}

/// The scopes of a query, and what names mean in them.
pub(crate) struct Analysis<'a, 'l> {
    pub(crate) ast: &'a mut Ast,
    pub(crate) scopes: Scopes,
    pub(crate) lookup: &'a mut Lookup<'l>,
    pub(crate) dialect: &'a Dialect,
    pub(crate) tables: FastMap<TableName, Rc<TableSchema>>,
    pub(crate) outputs: FastMap<ScopeId, Rc<Outputs>>,
    /// By the node of the relation.
    pub(crate) columns: FastMap<NodeId, Rc<Columns>>,
    pub(crate) work: usize,
    /// The tables `lookup` answered `None` for.
    pub(crate) unknown: FastSet<TableName>,
    /// The columns of the pivoted relations before their pivots.
    pub(crate) base: FastMap<NodeId, Rc<Columns>>,
    /// By the node of the operator.
    pub(crate) pivot_facts: FastMap<NodeId, Rc<PivotFacts>>,
    /// The `SEMI` and `ANTI` joins of each scope.
    pub(crate) filtering: FastMap<ScopeId, Rc<Vec<NodeId>>>,
    /// What [`Analysis::relations_at`] found, by scope and the join around the place.
    pub(crate) seen: FastMap<(ScopeId, View), SeenRelations>,
    pub(crate) select_lists: FastMap<ScopeId, Rc<SelectList>>,
    pub(crate) select_list_reads: FastMap<ScopeId, Rc<SelectListReads>>,
    /// The joins of each scope, and whether any is `NATURAL` or has `USING`.
    pub(crate) joins: FastMap<ScopeId, (Rc<Vec<NodeId>>, bool)>,
    pub(crate) views: FastMap<(ScopeId, NodeId), View>,
    /// By scope, view, the join whose key it is, and column.
    pub(crate) join_keys: FastMap<KeysOf, Rc<Vec<JoinKey>>>,
    /// [`Analysis::shape`] of each scope, and a number for each shape.
    pub(crate) shapes: FastMap<ScopeId, (usize, Rc<Shape>)>,
    pub(crate) shape_ids: FastMap<Rc<Shape>, usize>,
    /// [`Analysis::alike`] of each scope and set of outputs.
    pub(crate) alike: FastMap<(ScopeId, Vec<usize>), bool>,
    /// Take a query with an expression in its select list as having columns of unknown names, which
    /// each engine gives its own.
    pub(crate) opaque: bool,
    /// Look unqualified names up as if no source, at any depth, had unknown columns.
    pub(crate) closed_only: bool,
    /// On Spark/Databricks, treat open sibling relations in the same scope as potential struct
    /// shadows for qualified references whose column is not known on the target relation.
    pub(crate) strict_shadowing: bool,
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
            tables: FastMap::default(),
            outputs: FastMap::default(),
            columns: FastMap::default(),
            unknown: FastSet::default(),
            base: FastMap::default(),
            pivot_facts: FastMap::default(),
            filtering: FastMap::default(),
            seen: FastMap::default(),
            views: FastMap::default(),
            select_lists: FastMap::default(),
            select_list_reads: FastMap::default(),
            joins: FastMap::default(),
            join_keys: FastMap::default(),
            shapes: FastMap::default(),
            shape_ids: FastMap::default(),
            alike: FastMap::default(),
            opaque: false,
            closed_only: false,
            strict_shadowing: false,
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
        // Normalize each quoted column name directly, matching `normalize_identifier` on a
        // standalone quoted `Identifier` without building a scratch AST per table.
        for (column, _) in schema.iter_mut().flat_map(|schema| &mut schema.columns) {
            self.work += 1 + size(column);
            normalize_quoted_column_name(column, self.dialect);
        }
        let schema = Rc::new(schema.unwrap_or_default());
        self.tables.insert(name, Rc::clone(&schema));
        schema
    }

    /// Whether a source of `scope` has the column `name`; `None` if none is seen to but one may.
    pub(crate) fn listed(&mut self, scope: ScopeId, name: &str) -> Option<bool> {
        let mut open = false;
        for relation in self.relations(scope).ok()?.iter() {
            let columns = self.columns(relation);
            if columns.has(name) {
                return Some(true);
            }
            open |= columns.open;
        }
        (!open).then_some(false)
    }

    /// Whether the qualifier `name` of the column at `at` may mean `relation`.
    pub(crate) fn named(&self, relation: &Relation, name: &str, at: NodeId) -> bool {
        let by_db = self.ast[at].meta.get("by_db").truthy() && self.ast.text(at, "db").is_empty();
        relation.name == name
            || !by_db
                && self.ast.is(relation.whole, Kind::Table)
                && self.ast[relation.node].meta.get("unaliased").truthy()
                && self.ast.name(relation.node) == name
    }

    /// Whether the full qualifier `parts` (`[catalog, db, table]`) at `at` matches `relation`.
    pub(crate) fn matches_qualifier(
        &self,
        relation: &Relation,
        parts: &[&str],
        at: NodeId,
    ) -> bool {
        let Some((&name, prefix)) = parts.split_last() else {
            return false;
        };
        if !self.named(relation, name, at) {
            return false;
        }
        match relation.source {
            Source::Table(table) => {
                if prefix.len() > 2
                    || !prefix.is_empty() && !self.ast[relation.node].meta.get("unaliased").truthy()
                {
                    return false;
                }
                prefix
                    .iter()
                    .rev()
                    .zip(["db", "catalog"])
                    .all(|(&part, key)| self.ast.text(table, key) == part)
            }
            Source::Scope(_) => prefix.is_empty(),
        }
    }

    /// The non-empty qualifier parts (`[catalog, db, table]`) of a `Column` node.
    pub(crate) fn star_qualifier(&self, node: NodeId) -> Vec<&str> {
        if !self.ast.is(node, Kind::Column) {
            return Vec::new();
        }
        ["catalog", "db", "table"]
            .into_iter()
            .map(|key| self.ast.text(node, key))
            .filter(|part| !part.is_empty())
            .collect()
    }

    /// Whether `expr` refers to the same bare column `name` in `scope`: either unqualified, or
    /// qualified to the sole relation of a non-correlated scope.
    pub(crate) fn is_same_bare_column(&mut self, scope: ScopeId, expr: NodeId, name: &str) -> bool {
        if !self.ast.is(expr, Kind::Column) || self.ast.name(expr) != name {
            return false;
        }
        let parts: Vec<String> = self
            .star_qualifier(expr)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if parts.is_empty() {
            return true;
        }
        if self.outer(scope).is_some() {
            return false;
        }
        let Ok(relations) = self.relations(scope) else {
            return false;
        };
        let [only] = &relations[..] else {
            return false;
        };
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        self.matches_qualifier(only, &refs, expr)
    }

    /// The other sides of the `USING` and `NATURAL` joins whose key `column` a `*` takes from
    /// `source`: those which are certain, and the names of those which may be.
    pub(crate) fn merged(
        &mut self,
        scope: ScopeId,
        source: NodeId,
        column: &str,
    ) -> (Vec<Relation>, Vec<String>) {
        let query = self.scopes[scope].expression;
        let keys = self.join_keys(scope, query, column);
        let holds = |key: &&JoinKey| {
            let mut all = key.certain.iter().chain(&key.unsure);
            all.any(|r| r.node == source)
        };
        let mut keys = keys.iter().filter(holds);
        let Some(key) = keys.next() else {
            return Default::default();
        };
        let others = key.certain.iter().filter(|r| r.node != source);
        // A join around it which finds the column twice may merge this one
        let around = keys.flat_map(|key| &key.certain);
        let unsure = key.unsure.iter().chain(&key.before).chain(around);
        let unsure = unsure.map(|r| self.describe(r)).collect();
        (others.cloned().collect(), unsure)
    }

    /// The joins of `scope`, those in parentheses before the one around them, and whether any is
    /// `NATURAL` or has `USING`.
    fn joins_info(&mut self, scope: ScopeId) -> (Rc<Vec<NodeId>>, bool) {
        let query = self.scopes[scope].expression;
        let ast = &*self.ast;
        let entry = self.joins.entry(scope).or_insert_with(|| {
            let list = all_joins(ast, query);
            let merging = list.iter().any(|&join| {
                ast.join_method(join) == "NATURAL" || !ast.get(join, "using").items().is_empty()
            });
            (Rc::new(list), merging)
        });
        (Rc::clone(&entry.0), entry.1)
    }

    /// The joins of `scope`, those in parentheses before the one around them.
    fn joins(&mut self, scope: ScopeId) -> Rc<Vec<NodeId>> {
        self.joins_info(scope).0
    }

    /// What the `USING` and `NATURAL` joins which `at` sees merge into one `column`, those in
    /// parentheses too. Joins which share a side make one key. For a join itself, its own key.
    fn join_keys(&mut self, scope: ScopeId, at: NodeId, column: &str) -> Rc<Vec<JoinKey>> {
        let (joins, has_merging) = self.joins_info(scope);
        if !has_merging {
            return Rc::default();
        }
        let around = joins_around(self.ast, at);
        let own = self.ast.is(at, Kind::Join);
        let view = self.view(scope, at);
        let cached = |at: Option<NodeId>| (scope, Rc::clone(&view), at, column.to_owned());
        if let Some(found) = self.join_keys.get(&cached(own.then_some(at))) {
            return Rc::clone(found);
        }
        let ast = &*self.ast;
        let merges = |&join: &NodeId| {
            let using = nodes(ast, join, "using");
            (!ast.is_semi_or_anti_join(join) || around.contains(&join))
                && (ast.join_method(join) == "NATURAL"
                    || using.iter().any(|&key| ast.name(key) == column))
        };
        let joins: Vec<NodeId> = joins.iter().copied().filter(merges).collect();
        if joins.is_empty() {
            let empty = Rc::new(Vec::new());
            self.join_keys
                .insert(cached(own.then_some(at)), Rc::clone(&empty));
            return empty;
        }
        // The relations which may have the column, by what the joins are of and their position there
        let mut holders: FastMap<NodeId, (Positions, Vec<(usize, usize)>)> = FastMap::default();
        for &join in &joins {
            if let Some(holder) = ast[join].parent {
                holders.entry(holder).or_insert_with(|| {
                    let joins = nodes(ast, holder, "joins").into_iter().zip(0..);
                    (Rc::new(joins.collect()), Vec::new())
                });
            }
        }
        let spark = super::is_spark(self.dialect);
        let mut behind_star = FastSet::default();
        let mut relations = Vec::new();
        let joined = self.joined_at(scope, at).unwrap_or_default();
        for relation in joined.iter() {
            let columns = self.columns(relation);
            let listed = columns.has(column);
            if !listed && !columns.open {
                continue;
            }
            let above = std::iter::successors(Some(relation.node), |&at| self.ast[at].parent);
            let (mut steps, mut below) = (0, None);
            for holder in above {
                steps += 1;
                if let Some((positions, found)) = holders.get_mut(&holder) {
                    let of = below.map_or(0, |below| slot(self.ast, positions, below));
                    found.push((of, relations.len()));
                }
                below = Some(holder);
            }
            self.work += steps / SCAN;
            // The `*` before it may have one too
            if spark && columns.find(column).first() >= Some(&columns.placed) {
                behind_star.insert(relations.len());
            }
            relations.push((relation.clone(), listed));
        }
        for (_, found) in holders.values_mut() {
            found.sort_unstable();
        }
        if !self.spend(1 + (joins.len() + relations.len()) / SCAN) {
            return Rc::default();
        }
        // By the positions in `relations`, with the key each of them is in
        let mut keys: Vec<[BTreeSet<usize>; 3]> = Vec::new();
        let mut key_of: Vec<Option<usize>> = vec![None; relations.len()];
        let of = |found: &BTreeSet<usize>| found.iter().map(|&i| relations[i].0.clone()).collect();
        let named = |[certain, unsure, before]: &[BTreeSet<usize>; 3]| JoinKey {
            certain: of(certain),
            unsure: of(unsure),
            before: of(before),
        };
        for &join in &joins {
            let ast = &*self.ast;
            let place = ast[join].parent.and_then(|holder| holders.get(&holder));
            let Some((positions, found)) = place else {
                continue;
            };
            let Some(&at_join) = positions.get(&join) else {
                continue;
            };
            let end = |to: usize| found.partition_point(|&(of, _)| of <= to);
            let sides = [
                &found[..end(at_join)],
                &found[end(at_join)..end(at_join + 1)],
            ];
            let natural = ast.join_method(join) == "NATURAL";
            // Nothing to merge
            if natural && sides.iter().any(|side| side.is_empty()) {
                continue;
            }
            let mut merged: Option<usize> = None;
            for side in sides {
                let group = |&(_, i): &(usize, usize)| key_of[i].ok_or(i);
                let mut listed = side.iter().filter(|&&(_, i)| relations[i].1);
                let first = listed.next();
                // Of a column which a side has twice, Spark merges the first and keeps the other
                let twice = first.is_some_and(|first| listed.any(|at| group(at) != group(first)));
                // What an earlier join merged is all of it
                let first = first.or_else(|| side.iter().find(|at| key_of[at.1].is_some()));
                let earlier = first.and_then(|at| key_of[at.1]);
                let before = side.iter().filter(|at| {
                    behind_star.contains(&at.1)
                        || first.is_some_and(|first| {
                            spark
                                && at.0 <= first.0
                                && !relations[at.1].1
                                && group(at) != group(first)
                        })
                });
                let before: Vec<usize> = before.map(|&(_, i)| i).collect();
                let mut found = match earlier {
                    _ if twice => [
                        BTreeSet::new(),
                        side.iter().map(|&(_, i)| i).collect(),
                        BTreeSet::new(),
                    ],
                    Some(earlier) if merged.is_none() => {
                        merged = Some(earlier);
                        Default::default()
                    }
                    Some(earlier) => std::mem::take(&mut keys[earlier]),
                    None => {
                        let all = || side.iter().map(|&(_, i)| i);
                        let listed: BTreeSet<usize> = all().filter(|&i| relations[i].1).collect();
                        let none = BTreeSet::new();
                        match listed.is_empty() {
                            true if !natural && side.len() == 1 => [all().collect(), none, listed],
                            true => [none, all().collect(), listed],
                            false => [listed, none, BTreeSet::new()],
                        }
                    }
                };
                found[2].extend(before);
                let key = *merged.get_or_insert_with(|| {
                    keys.push(Default::default());
                    keys.len() - 1
                });
                if !twice {
                    for &i in found[0].iter().chain(&found[1]) {
                        key_of[i] = Some(key);
                    }
                }
                for (all, found) in keys[key].iter_mut().zip(found) {
                    all.extend(found);
                }
            }
            // All joins are asked for their keys, one after the other
            if let Some(key) = merged.filter(|_| own && self.view(scope, join) == view) {
                self.work += keys[key].iter().map(BTreeSet::len).sum::<usize>() / 8;
                let key = Rc::new(vec![named(&keys[key])]);
                self.join_keys.insert(cached(Some(join)), key);
            }
        }
        let keys = keys
            .iter()
            .filter(|[certain, unsure, _]| !certain.is_empty() || !unsure.is_empty());
        let keys = Rc::new(keys.map(named).collect());
        match own {
            true => Rc::clone(self.join_keys.entry(cached(Some(at))).or_default()),
            false => {
                self.join_keys.insert(cached(None), Rc::clone(&keys));
                keys
            }
        }
    }

    /// The relations the select list and the clauses of `scope` see.
    pub(crate) fn relations(&mut self, scope: ScopeId) -> Result<Rc<Vec<Relation>>, Unresolved> {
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
        let mut seen = FastSet::default();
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
        let mut wholes = FastSet::default();
        let own = &self.scopes[scope];
        let queries: FastMap<NodeId, ScopeId> = (own.derived_table_scopes.iter())
            .chain(&own.udtf_scopes)
            .map(|&child| (self.scopes[child].expression, child))
            .collect();
        for (name, node) in references {
            let whole = self.whole(scope, node);
            // A name inside the parentheses of a relation, whose own name comes first
            if !wholes.insert(whole) {
                continue;
            }
            // Sources are kept by name, so one of two of a name is lost there
            let ast = &*self.ast;
            let source = if ast.is(whole, Kind::Table) {
                let cte = self.scopes[scope].cte_sources.get(ast.name(node));
                let cte = cte.filter(|_| ast.text(node, "db").is_empty());
                Some(cte.copied().unwrap_or(Source::Table(node)))
            } else {
                let child = queries.get(&ast.unnest(node)).copied();
                let named = || self.scopes[scope].sources.get(&name).copied();
                child.map(Source::Scope).or_else(named)
            };
            let name = match ast[whole].meta.get(super::PIVOT_ALIAS) {
                Value::Str(alias) => alias.to_string(),
                _ => name,
            };
            if let Some(source) = source {
                found.push(Relation {
                    name,
                    node,
                    source,
                    whole,
                });
            }
        }
        Ok(found)
    }

    /// Only the innermost join around `at` matters, and whether `at` is in what it joins.
    fn view(&mut self, scope: ScopeId, at: NodeId) -> View {
        let joins = self.filtering_joins(scope);
        if joins.is_empty() {
            return View::default();
        }
        let ast = &*self.ast;
        let mut site = at;
        while !ast.is(site, Kind::Join)
            && let Some(above) = ast[site].parent
        {
            if ast.is(above, Kind::Join) && ast.child(above, "this") == Some(site) {
                break;
            }
            site = above;
        }
        let views = self.views.entry((scope, site));
        Rc::clone(views.or_insert_with(|| {
            self.work += joins.len() / 8;
            let filters = filters(ast, &joins, site);
            let view = filters
                .iter()
                .map(|f| [f.here, f.sees_filtered, f.condition]);
            Rc::new(view.collect())
        }))
    }

    /// The relations which `at`, a node of `scope` or of a query inside it, sees. The side a
    /// `SEMI` or `ANTI` join only filters by is seen by its own condition alone.
    pub(crate) fn relations_at(
        &mut self,
        scope: ScopeId,
        at: NodeId,
    ) -> Result<Rc<Vec<Relation>>, Unresolved> {
        let found = self.joined_at(scope, at)?;
        let later = self.later(scope, at);
        if later.is_empty() {
            return Ok(found);
        }
        let query = self.scopes[scope].expression;
        self.work += 1 + (found.len() + later.len()) / 8;
        let ast = &*self.ast;
        let filtered: Vec<Relation> = found
            .iter()
            .filter(|relation| {
                let mut above = std::iter::successors(Some(relation.node), |&at| ast[at].parent)
                    .take_while(|&at| at != query);
                let held = ast.child(relation.node, "this");
                !above.any(|at| later.contains(&at)) && !held.is_some_and(|at| later.contains(&at))
            })
            .cloned()
            .collect();
        Ok(Rc::new(filtered))
    }

    /// The generator of `scope` which holds `at`, and what stands after it: it sees neither.
    fn later(&mut self, scope: ScopeId, at: NodeId) -> FastSet<NodeId> {
        let mut found = FastSet::default();
        if self.scopes[scope].udtf_scopes.is_empty() {
            return found;
        }
        let ast = &*self.ast;
        let query = self.scopes[scope].expression;
        let above = std::iter::successors(Some(at), |&at| ast[at].parent);
        let path: Vec<NodeId> = above.take_while(|&at| at != query).collect();
        self.work += path.len() / SCAN;
        let key = |at: NodeId| ast[at].arg_key.as_deref();
        let source = |&at: &NodeId| matches!(key(at), Some("from_" | "joins" | "laterals"));
        let generator = path.iter().rposition(|&at| ast.is(at, Kind::UDTF));
        let Some(generator) = generator.filter(|_| path.last().is_some_and(source)) else {
            return found;
        };
        found.insert(path[generator]);
        for &below in &path[generator..] {
            let Some(holder) = ast[below].parent else {
                break;
            };
            for list in ["joins", "laterals"] {
                let all = nodes(ast, holder, list);
                let from = all.iter().position(|&n| n == below).map_or(0, |i| i + 1);
                if key(below) != Some("laterals") || list == "laterals" {
                    found.extend(&all[from..]);
                }
            }
        }
        found
    }

    /// [`Self::relations_at`] with what stands after a generator, for a column in one too.
    fn joined_at(&mut self, scope: ScopeId, at: NodeId) -> Result<Rc<Vec<Relation>>, Unresolved> {
        if self.exhausted() {
            return Err(too_much());
        }
        let joins = self.filtering_joins(scope);
        let view = self.view(scope, at);
        if let Some(found) = self.seen.get(&(scope, Rc::clone(&view))) {
            let found = found.clone();
            self.work += copied(found.iter().flat_map(|r| r.iter()).map(|r| r.name.as_str()));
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
        }
        let found = found.map(Rc::new);
        self.seen.insert((scope, view), found.clone());
        found
    }

    /// The [`Relation::whole`] of the reference `node` of `scope`.
    fn whole(&self, scope: ScopeId, node: NodeId) -> NodeId {
        let ast = &*self.ast;
        let query = self.scopes[scope].expression;
        let above = std::iter::successors(ast[node].parent, |&at| ast[at].parent)
            .take_while(|&at| at != query && ast.is(at, Kind::Subquery));
        let derived = above.filter(|&at| is_derived_table(ast, at));
        derived.last().unwrap_or(node)
    }

    /// The physical name of a table relation, its alias otherwise.
    pub(crate) fn describe(&self, relation: &Relation) -> String {
        match relation.source {
            Source::Table(table) => {
                let catalog = self.ast.text(table, "catalog");
                let db = self.ast.text(table, "db");
                let name = self.ast.name(table);
                if catalog.is_empty() && db.is_empty() {
                    return name.to_owned();
                }
                let mut out = String::with_capacity(catalog.len() + db.len() + name.len() + 2);
                for part in [catalog, db] {
                    if !part.is_empty() {
                        out.push_str(part);
                        out.push('.');
                    }
                }
                out.push_str(name);
                out
            }
            Source::Scope(_) => relation.name.clone(),
        }
    }

    pub(crate) fn columns(&mut self, relation: &Relation) -> Rc<Columns> {
        ferrosql_sql::helper::maybe_grow(|| {
            if let Some(found) = self.columns.get(&relation.whole) {
                return Rc::clone(found);
            }
            if self.exhausted() {
                return Rc::new(Columns::new(Vec::new(), true, 0));
            }
            let mut aliases: Vec<String> = match relation.source {
                Source::Table(_) => self
                    .ast
                    .alias_column_names(relation.node)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                Source::Scope(child) => self.scopes[child].outer_columns.clone(),
            };
            // `FROM cte AS r(b, a)` renames on top of the CTE's own list, by position too
            if matches!(relation.source, Source::Scope(_))
                && self.ast.is(relation.whole, Kind::Table)
            {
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
                && aliases.iter().enumerate().all(|(i, a)| {
                    a.strip_prefix("_col_").is_some_and(|rest| {
                        (rest == "0" || !rest.starts_with('0')) && rest.parse::<usize>() == Ok(i)
                    })
                })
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
                    let names = outputs.iter().filter(|output| output.is_named());
                    (
                        names.map(|output| output.name.clone()).collect::<Vec<_>>(),
                        open,
                    )
                }
            };
            if self.rewraps(relation) {
                (names, open, aliases) = (Vec::new(), true, Vec::new());
            }
            names.retain(|name| name != "*");
            // A column list renames by position
            let listed = aliases.len();
            for (i, alias) in aliases.into_iter().enumerate() {
                match names.get_mut(i) {
                    Some(name) => *name = alias,
                    None => names.push(alias),
                }
            }
            // Engines differ in whether `names` hold after a column list on a reference to a CTE
            if unnamed_values
                || self.opaque && self.refers_to_itself(relation.node)
                || self.opaque
                    && matches!(relation.source, Source::Scope(_))
                    && self.ast.is(relation.whole, Kind::Table)
                    && !self.ast.alias_column_names(relation.node).is_empty()
            {
                open = true;
            }
            let pivots = nodes(self.ast, relation.node, "pivots");
            let placed = match relation.source {
                Source::Scope(child) if open => {
                    let outputs = self.outputs(child);
                    outputs.iter().take_while(|o| !o.is_open()).count()
                }
                // The positions of an incomplete table are not known
                Source::Table(_) if open && !pivots.is_empty() => listed,
                _ => names.len(),
            };
            let placed = placed.min(names.len());
            let mut columns = Columns::new(names, open, placed);
            if !pivots.is_empty() {
                self.base.insert(relation.whole, Rc::new(columns.clone()));
            }
            for &pivot in &pivots {
                columns = self.pivoted(relation, pivot, columns);
            }
            // `check` must not rely on them
            columns.open |= self.opaque && !pivots.is_empty();
            self.work += columns.names.iter().map(|name| size(name)).sum::<usize>();
            let columns = Rc::new(columns);
            self.columns.insert(relation.whole, Rc::clone(&columns));
            columns
        })
    }

    /// The columns of `relation` before its pivots.
    pub(crate) fn base_columns(&mut self, relation: &Relation) -> Rc<Columns> {
        let columns = self.columns(relation);
        self.base.get(&relation.whole).map_or(columns, Rc::clone)
    }

    /// The columns before the pivots of `relation` which the column `name` after them is computed
    /// from.
    pub(crate) fn pivot_sources(
        &mut self,
        relation: &Relation,
        name: &str,
    ) -> Result<Vec<String>, &'static str> {
        let pivots = nodes(self.ast, relation.node, "pivots");
        let mut stages = vec![(*self.base_columns(relation)).clone()];
        for &pivot in &pivots[..pivots.len().saturating_sub(1)] {
            let before = stages[stages.len() - 1].clone();
            stages.push(self.pivoted(relation, pivot, before));
        }
        let mut wanted = vec![name.to_owned()];
        for (&pivot, before) in pivots.iter().zip(&stages).rev() {
            let mut found: Vec<String> = Vec::new();
            for name in &wanted {
                for source in self.pivot_step(relation, pivot, before, name)? {
                    if !found.contains(&source) {
                        found.push(source);
                    }
                }
            }
            wanted = found;
        }
        Ok(wanted)
    }

    fn pivot_facts(&mut self, relation: &Relation, pivot: NodeId) -> Rc<PivotFacts> {
        if let Some(found) = self.pivot_facts.get(&pivot) {
            return Rc::clone(found);
        }
        let ast = &*self.ast;
        let columns = ast.find_all(pivot, &[Kind::Column], true);
        let used: Result<FastSet<String>, _> = columns
            .into_iter()
            .map(|column| self.pivot_input(relation, column))
            .collect();
        let group = ast.child(pivot, "group").map(|group| {
            let kept = nodes(ast, group, "expressions").into_iter();
            let kept = kept.map(|column| {
                ast.is(column, Kind::Column)
                    .then(|| self.pivot_input(relation, column).ok())?
            });
            kept.collect::<Option<FastSet<String>>>()
                .unwrap_or_default()
        });
        let (_, added) = ast.pivot_columns(pivot);
        let mapping = pivot_column_mapping(ast, pivot).unwrap_or_default();
        let facts = Rc::new(PivotFacts {
            sure: sure_names(ast, pivot),
            used,
            added: added.into_iter().map(str::to_owned).collect(),
            star: takes_star(ast, pivot),
            unseen: unseen_values(ast, pivot),
            group,
            mapping: mapping.into_iter().collect(),
        });
        self.work += facts.added.len() + facts.mapping.len();
        self.pivot_facts.insert(pivot, Rc::clone(&facts));
        facts
    }

    /// The column of the input of a pivot which `column` in it names.
    fn pivot_input(&self, relation: &Relation, column: NodeId) -> Result<String, &'static str> {
        let ast = &*self.ast;
        let parts = self.column_parts(column);
        let mut parts: Vec<&str> = parts.into_iter().map(|part| ast.name(part)).collect();
        if parts.len() == 2 && parts[0] == ast.alias_or_name(relation.node) {
            parts.remove(0);
        }
        match parts[..] {
            [only] => Ok(only.to_owned()),
            _ => Err(UNKNOWN_PIVOT_COLUMN),
        }
    }

    /// [`Self::pivot_sources`] through one operator.
    fn pivot_step(
        &mut self,
        relation: &Relation,
        pivot: NodeId,
        before: &Columns,
        name: &str,
    ) -> Result<Vec<String>, &'static str> {
        if name == "*" {
            return Err("columns of a PIVOT which depend on the data or an unknown schema");
        }
        let facts = self.pivot_facts(relation, pivot);
        if facts.unseen {
            return Err("an UNPIVOT of columns which an expression chooses");
        }
        let used = facts.used.as_ref().map_err(|&why| why)?;
        let ast = &*self.ast;
        let unpivot = ast.unpivot(pivot);
        let star = facts.star;
        let mut name = name.to_owned();
        let renamed = ast.alias_column_names(pivot);
        if !renamed.is_empty() {
            if before.open || !facts.sure || star {
                return Err("a column list over a PIVOT whose columns are not all known");
            }
            let kept = before.names.iter().filter(|n| !used.contains(*n));
            let old: Vec<&str> = (kept.map(String::as_str))
                .chain(ast.pivot_columns(pivot).1)
                .collect();
            match renamed.iter().position(|&new| new == name) {
                Some(i) => name = (*old.get(i).ok_or(UNKNOWN_PIVOT_COLUMN)?).to_owned(),
                // The list gives this one another name
                None if old.iter().take(renamed.len()).any(|&o| o == name) => {
                    return Err(UNKNOWN_PIVOT_COLUMN);
                }
                None => {}
            }
        }
        let name = name.as_str();
        // What the operator does not read passes; of `COLUMNS(*)`, what it excludes
        let passes = used.contains(name) == star;
        // A name of the operator's own tells which value and aggregate it is made of
        if facts.added.contains(name) {
            if !facts.sure {
                return Err("an output name of a PIVOT which the engine gives");
            }
            if before.has(name) && passes {
                return Err("an output name of a PIVOT which is also a column of its input");
            }
            let fields = nodes(ast, pivot, "fields");
            let names = |f: &NodeId| ast.child(*f, "this").is_some_and(|t| ast.name(t) == name);
            // The column which names the unpivoted ones reads none of them
            if unpivot && fields.iter().any(names) {
                return Ok(Vec::new());
            }
            if star {
                if before.open || facts.added.len() != 2 {
                    return Err("the columns of UNPIVOT COLUMNS(..) are not all known");
                }
                let taken = before.names.iter().filter(|n| !used.contains(*n));
                return Ok(taken.cloned().collect());
            }
            let found = facts.mapping.get(name).ok_or(UNKNOWN_PIVOT_COLUMN)?;
            let mut sources = found.clone();
            if !unpivot {
                // The pivoted column decides which rows a value takes
                for &field in &fields {
                    if let Some(this) = ast.child(field, "this") {
                        sources.extend(ast.find_all(this, &[Kind::Column], true));
                    }
                }
            }
            // An unpivoted value comes from a column
            if unpivot && sources.is_empty() {
                return Err(UNKNOWN_PIVOT_COLUMN);
            }
            return sources
                .into_iter()
                .map(|column| self.pivot_input(relation, column))
                .collect();
        }
        // `GROUP BY` names what stays
        if let Some(group) = &facts.group {
            return match group.contains(name) {
                true => Ok(vec![name.to_owned()]),
                false => Err(UNKNOWN_PIVOT_COLUMN),
            };
        }
        if !passes {
            return Err(UNKNOWN_PIVOT_COLUMN);
        }
        match before.has(name) || facts.sure || star {
            true => Ok(vec![name.to_owned()]),
            false => Err("an output name of a PIVOT which depends on the data"),
        }
    }

    /// The columns of `relation` after its `pivot`, by those before it.
    fn pivoted(&self, relation: &Relation, pivot: NodeId, before: Columns) -> Columns {
        let ast = &*self.ast;
        let (mut names, mut open, mut placed) = (before.names, before.open, before.placed);
        if unseen_values(ast, pivot) {
            return Columns::new(Vec::new(), true, 0);
        }
        // `GROUP BY` names what stays
        let group = ast.child(pivot, "group").map(|group| {
            let kept = nodes(ast, group, "expressions").into_iter();
            let kept = kept.map(|column| {
                ast.is(column, Kind::Column)
                    .then(|| self.pivot_input(relation, column).ok())?
                    .filter(|name| open || names.contains(name))
            });
            kept.collect::<Option<Vec<String>>>()
        });
        if matches!(group, Some(None)) {
            return Columns::new(Vec::new(), true, 0);
        }
        let taken: Vec<String>;
        let mut used = FastSet::default();
        for column in ast.find_all(pivot, &[Kind::Column], true) {
            let parts = self.column_parts(column);
            let mut parts: Vec<&str> = parts.into_iter().map(|part| ast.name(part)).collect();
            if parts.len() == 2 && parts[0] == ast.alias_or_name(relation.node) {
                parts.remove(0);
            }
            // Which part is the column is not known
            if parts.len() > 1 {
                (open, placed) = (true, 0);
            }
            used.extend(parts);
        }
        // `ON COLUMNS(* EXCLUDE (id))` takes all but the excluded ones
        if takes_star(ast, pivot) {
            if open {
                let kept = used.iter().map(|&name| name.to_owned()).collect();
                return Columns::new(kept, true, 0);
            }
            taken = (names.iter().filter(|n| !used.contains(n.as_str())))
                .cloned()
                .collect();
            used = taken.iter().map(String::as_str).collect();
        }
        // Which of two of a name it uses up is not known
        let mut seen = FastSet::default();
        if (names.iter()).any(|name| used.contains(name.as_str()) && !seen.insert(name)) {
            (open, placed) = (true, 0);
        }
        placed -= names[..placed]
            .iter()
            .filter(|n| used.contains(n.as_str()))
            .count();
        names.retain(|name| !used.contains(name.as_str()));
        if let Some(Some(kept)) = group {
            (names, open) = (kept, false);
        }
        if !open {
            placed = names.len();
        }
        let fields = nodes(ast, pivot, "fields").into_iter();
        let values: Vec<NodeId> = fields
            .flat_map(|field| nodes(ast, field, "expressions"))
            .collect();
        let minus = |of: NodeId| {
            ast.is(of, Kind::Neg)
                && (ast.child(of, "this")).is_some_and(|of| ast.is(of, Kind::Literal))
        };
        let (_, added) = ast.pivot_columns(pivot);
        let one = added.len() == values.len();
        if ast.unpivot(pivot) {
            names.extend(added.into_iter().map(str::to_owned));
        } else {
            open |= !sure_names(ast, pivot);
            if !nodes(ast, pivot, "columns").is_empty() {
                // A value without any name of its own is not one which can be asked for
                let named = added
                    .iter()
                    .enumerate()
                    .filter(|(_, name)| !name.is_empty());
                names.extend(named.map(|(i, name)| {
                    let stripped = one
                        && minus(values[i])
                        && ast
                            .child(values[i], "this")
                            .is_some_and(|n| ast.name(n) == *name);
                    match stripped {
                        true => format!("-{name}"),
                        false => (*name).to_owned(),
                    }
                }));
            }
        }
        let renamed = ast.alias_column_names(pivot);
        // Past a `*`, which ones it renames is not known
        if open && renamed.len() > placed {
            names.truncate(placed);
        }
        for (i, new) in renamed.into_iter().enumerate() {
            match names.get_mut(i) {
                Some(name) => new.clone_into(name),
                None => names.push(new.to_owned()),
            }
        }
        if !open {
            placed = names.len();
        }
        Columns::new(names, open, placed)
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
            found.positions.reserve(projections.len());
            for (at, projection) in projections.into_iter().enumerate() {
                found.positions.insert(projection, at);
                if ast.is(projection, Kind::Aliases) {
                    for alias in nodes(ast, projection, "expressions") {
                        found
                            .defined
                            .entry(ast.name(alias).to_owned())
                            .or_default()
                            .push(at);
                    }
                } else if ast.is(projection, Kind::Alias) {
                    found
                        .defined
                        .entry(ast.alias(projection).to_owned())
                        .or_default()
                        .push(at);
                }
            }
        }
        let found = Rc::new(found);
        self.select_lists.insert(scope, Rc::clone(&found));
        found
    }

    fn select_list_reads(&mut self, scope: ScopeId) -> Rc<SelectListReads> {
        if let Some(found) = self.select_list_reads.get(&scope) {
            return Rc::clone(found);
        }
        let ast = &*self.ast;
        let query = self.scopes[scope].expression;
        let mut read: SelectListReads = FastMap::default();
        if ast.is(query, Kind::Select) {
            let projections = nodes(ast, query, "expressions");
            let binds = |n| ast.is_any(n, &[Kind::Lambda, Kind::Comprehension]);
            for (at, projection) in projections.into_iter().enumerate() {
                let unbound: FastSet<NodeId> = ast.walk_pruned(projection, true, binds).collect();
                for column in find_all_in_scope(ast, projection, Kind::Column) {
                    if unbound.contains(&column) {
                        let name = read.entry(ast.name(column).to_owned());
                        let qualifier = ast.text(column, "table").to_owned();
                        name.or_default().entry(qualifier).or_insert(at);
                    }
                }
            }
        }
        let read = Rc::new(read);
        self.select_list_reads.insert(scope, Rc::clone(&read));
        read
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
        if !self.ast.is(query, Kind::Select)
            || !self.ast.text(column, "table").is_empty()
            || !self.ast.text(column, "db").is_empty()
            || !self.ast.text(column, "catalog").is_empty()
        {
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
        let matching: Vec<(usize, NodeId)> = nodes(ast, query, "expressions")
            .into_iter()
            .enumerate()
            .filter(|&(_, p)| ast.alias(p) == name)
            .collect();
        let named: Vec<(usize, NodeId)> = matching
            .into_iter()
            .filter(|&(_, p)| {
                let of = self.ast.unalias(p);
                !self.is_same_bare_column(scope, of, &name)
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
        let reads = self.select_list_reads(scope);
        let proven = reads.get(name).is_some_and(|read| {
            let mut qualifiers = std::iter::once("").chain(open.iter().map(|r| r.name.as_str()));
            qualifiers.any(|qualifier| read.get(qualifier).is_some_and(|&at| at <= first))
        });
        Some((closest, proven))
    }

    pub(crate) fn same_table(&self, one: &Relation, other: &Relation) -> bool {
        match (one.source, other.source) {
            (Source::Table(one), Source::Table(other)) => {
                table_name(self.ast, one) == table_name(self.ast, other)
            }
            _ => false,
        }
    }

    /// What the column `parts` means in `scope`. `at` is where it stands, `site` the projection
    /// which holds it.
    pub(crate) fn resolve(
        &mut self,
        scope: ScopeId,
        at: NodeId,
        site: Option<NodeId>,
        parts: &[String],
    ) -> Resolution {
        if !self.spend(1) {
            return Resolution::Unresolved(too_much());
        }
        // A qualifier names a relation of this scope, or of an outer one
        let mut missing = None;
        // One without a schema may lack the column, which then is of an outer one of that name
        let mut open: Option<(Relation, Resolution)> = None;
        // Closer scopes' open relations that may have a struct column `parts[0]` in Spark
        let mut inner_open: Vec<Relation> = Vec::new();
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
                let refs: Vec<&str> = parts[..split].iter().map(String::as_str).collect();
                let mut matching = relations
                    .iter()
                    .filter(|relation| self.matches_qualifier(relation, &refs, at));
                let found = matching.next();
                // Two tables of one name; which of two uses of one table is meant is all the same
                if let Some(first) = found
                    && let Some(second) = matching.find(|r| !self.same_table(r, first))
                {
                    return Resolution::Unresolved(Unresolved::Ambiguous {
                        column: parts[split].clone(),
                        candidates: vec![self.describe(first), self.describe(second)],
                    });
                }
                if let Some(relation) = found {
                    let columns = self.columns(relation);
                    let listed = columns.open || columns.has(&parts[split]);
                    // Of two, a join hides the first, and the name means the other
                    let same = columns.find(&parts[split]);
                    let two = !same.is_empty()
                        && (columns.open || same.len() > 1)
                        && self.hides(of, relation.node, &parts[split])
                        && matches!(relation.source, Source::Scope(child)
                            if columns.open || !self.alike(child, same));
                    let resolution = Resolution::Relations {
                        scope: of,
                        relations: vec![relation.clone()],
                        column: parts[split].clone(),
                        fields: parts[split + 1..].to_vec(),
                        unsure: two.then(|| self.describe(relation)).into_iter().collect(),
                    };
                    // A field of a column comes before a key which a join hides
                    if self.hides(of, relation.node, &parts[split]) {
                        let prefix = &parts[split - 1];
                        if let Some(field) = relations.iter().find(|r| self.columns(r).has(prefix))
                        {
                            return Resolution::Unresolved(Unresolved::Ambiguous {
                                column: parts[split].clone(),
                                candidates: vec![self.describe(relation), self.describe(field)],
                            });
                        }
                    }
                    if let Some((inner, _)) = &open
                        && listed
                        && !self.same_table(inner, relation)
                    {
                        return Resolution::Unresolved(Unresolved::Ambiguous {
                            column: parts[split].clone(),
                            candidates: vec![self.describe(inner), self.describe(relation)],
                        });
                    }
                    let mut by = if listed {
                        std::mem::take(&mut inner_open)
                    } else {
                        Vec::new()
                    };
                    if super::is_spark(self.dialect)
                        && !self.closed_only
                        && columns.open
                        && !columns.has(&parts[split])
                    {
                        let siblings = relations.iter().filter(|r| {
                            (split == 1 && self.columns(r).has(&parts[0]))
                                || (self.strict_shadowing
                                    && r.node != relation.node
                                    && self.columns(r).open)
                        });
                        by.extend(siblings.cloned());
                    }
                    if !by.is_empty() {
                        return Resolution::Shadowed {
                            relation: relation.clone(),
                            column: parts[split].clone(),
                            by,
                        };
                    }
                    if columns.has(&parts[split]) {
                        return resolution;
                    }
                    if columns.open {
                        open.get_or_insert((relation.clone(), resolution));
                        break;
                    }
                    missing.get_or_insert(resolution);
                }
            }
            let next = self.outer(of);
            if parts.len() > 1 && super::is_spark(self.dialect) {
                // A field of a column of this scope comes before an outer relation
                if relations.iter().any(|r| self.columns(r).has(&parts[0])) {
                    break;
                }
                // An open relation of this scope may have a struct column `parts[0]`
                if next.is_some() && !self.closed_only && open.is_none() {
                    for r in relations.iter() {
                        if self.columns(r).open {
                            inner_open.push(r.clone());
                        }
                    }
                }
            }
            current = next;
        }
        if let Some((_, resolution)) = open {
            return resolution;
        }
        let Some((column, fields)) = parts.split_first() else {
            return Resolution::Unresolved(Unresolved::Unsupported {
                what: "a column without a name".to_owned(),
            });
        };
        let found = self.unqualified(scope, at, site, column, fields);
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

    /// Whether Spark may hide the `column` of a relation, as the key of a join which takes the
    /// other side's.
    fn hides(&mut self, scope: ScopeId, relation: NodeId, column: &str) -> bool {
        if !super::is_spark(self.dialect) {
            return false;
        }
        let (joins, has_merging) = self.joins_info(scope);
        self.work += joins.len() / 8;
        if !has_merging {
            return false;
        }
        let ast = &*self.ast;
        joins.iter().any(|&join| {
            let mut using = nodes(ast, join, "using").into_iter();
            (ast.join_method(join) == "NATURAL" || using.any(|key| ast.name(key) == column))
                && (matches!(ast.side(join).as_str(), "RIGHT" | "FULL")
                    || within(ast, relation, join))
        })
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

    fn unqualified(
        &mut self,
        scope: ScopeId,
        at: NodeId,
        site: Option<NodeId>,
        column: &str,
        fields: &[String],
    ) -> Resolution {
        ferrosql_sql::helper::maybe_grow(|| {
            let relations = match self.relations_at(scope, at) {
                Ok(relations) => relations,
                Err(error) => return Resolution::Unresolved(error),
            };
            self.work += relations.len() / 4;
            let mut hits = Vec::new();
            let mut open = Vec::new();
            for relation in relations.iter() {
                let columns = self.columns(relation);
                if self.closed_only && columns.open {
                    continue;
                }
                if columns.has(column) {
                    hits.push(relation.clone());
                } else if columns.open {
                    open.push(relation.clone());
                }
            }

            let query = self.scopes[scope].expression;
            let (all_joins, has_merging) = self.joins_info(scope);
            self.work += all_joins.len() / 8;
            let (natural, using) = if has_merging {
                let ast = &*self.ast;
                let filtered: Vec<NodeId>;
                let joins: &[NodeId] = if all_joins
                    .iter()
                    .any(|&join| ast.is_semi_or_anti_join(join))
                {
                    let around = joins_around(ast, at);
                    filtered = all_joins
                        .iter()
                        .copied()
                        .filter(|join| !ast.is_semi_or_anti_join(*join) || around.contains(join))
                        .collect();
                    &filtered
                } else {
                    &all_joins
                };
                let natural = joins.iter().any(|&j| self.ast.join_method(j) == "NATURAL");
                let using = joins.iter().any(|&join| {
                    let keys = nodes(self.ast, join, "using");
                    self.work += 1 + keys.len() / SCAN;
                    keys.iter().any(|&key| self.ast.name(key) == column)
                });
                (natural, using)
            } else {
                (false, false)
            };
            // The joins themselves say which sides have the column
            let (mut certain, mut unsure) = (Vec::new(), Vec::new());
            // The key of a join, which is only looked up for it
            let own = self.ast.is(at, Kind::Join);
            let keys = if using || natural {
                self.join_keys(scope, at, column)
            } else {
                Rc::default()
            };
            let seen: FastSet<NodeId> = hits.iter().chain(&open).map(|r| r.node).collect();
            let in_seen = |r: &&Relation| seen.contains(&r.node);
            if own {
                for key in keys.iter() {
                    certain.extend(key.certain.iter().filter(in_seen).cloned());
                    unsure.extend(key.unsure.iter().filter(in_seen).cloned());
                    // A name would be ambiguous then
                    let before = key.before.iter().filter(|_| own);
                    unsure.extend(before.filter(in_seen).cloned());
                }
            }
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
            let found = |relations, unsure| Resolution::Relations {
                scope,
                relations,
                column: column.to_owned(),
                fields: fields.to_vec(),
                unsure,
            };
            let ambiguous = |candidates| {
                Resolution::Unresolved(Unresolved::Ambiguous {
                    column: column.to_owned(),
                    candidates,
                })
            };

            if own && (using || natural) && !hits.is_empty() {
                if !certain.is_empty() {
                    hits.clear();
                }
                let known: FastSet<NodeId> = hits.iter().map(|hit| hit.node).collect();
                certain.retain(|r| !known.contains(&r.node));
                hits.append(&mut certain);
                let unsure = candidates(self, &unsure);
                return found(hits, unsure);
            }
            if !own && (using || natural) {
                if !hits.is_empty() {
                    let mut active_keys: Vec<usize> = Vec::new();
                    let mut unmerged_hits = 0usize;
                    let mut merged_nodes: FastSet<NodeId> = FastSet::default();
                    let key_views: Vec<(Vec<Relation>, Vec<Relation>)> = keys
                        .iter()
                        .map(|key| {
                            let c: Vec<Relation> =
                                key.certain.iter().filter(in_seen).cloned().collect();
                            let u: Vec<Relation> =
                                key.unsure.iter().filter(in_seen).cloned().collect();
                            (c, u)
                        })
                        .collect();
                    for (idx, (c, u)) in key_views.iter().enumerate() {
                        let has_hit = hits
                            .iter()
                            .any(|h| c.iter().chain(u).any(|r| r.node == h.node));
                        if has_hit || !c.is_empty() {
                            active_keys.push(idx);
                        }
                        for r in c.iter().chain(u) {
                            merged_nodes.insert(r.node);
                        }
                    }
                    for h in &hits {
                        if !merged_nodes.contains(&h.node) {
                            unmerged_hits += 1;
                        }
                    }
                    if active_keys.len() == 1 && unmerged_hits == 0 {
                        let (c, u) = &key_views[active_keys[0]];
                        let known: FastSet<NodeId> = hits.iter().map(|hit| hit.node).collect();
                        hits.extend(c.iter().filter(|r| !known.contains(&r.node)).cloned());
                        let unsure = candidates(self, u);
                        return found(hits, unsure);
                    } else if active_keys.is_empty() && unmerged_hits == 1 {
                        return found(hits, Vec::new());
                    } else {
                        let known: FastSet<NodeId> = hits.iter().map(|hit| hit.node).collect();
                        let mut all = hits;
                        let mut added: FastSet<NodeId> = known;
                        for &idx in &active_keys {
                            for r in &key_views[idx].0 {
                                if added.insert(r.node) {
                                    all.push(r.clone());
                                }
                            }
                        }
                        return ambiguous(candidates(self, &all));
                    }
                }
            } else {
                match hits.len() {
                    1 => return found(hits, Vec::new()),
                    0 => {}
                    _ => return ambiguous(candidates(self, &hits)),
                }
            }
            let alias = self
                .lateral_alias(scope, site, column, &open)
                .filter(|&(index, _)| {
                    let query = self.scopes[scope].expression;
                    let projection = self.ast.expressions(query)[index].as_node();
                    !projection.is_some_and(|projection| self.not_the_alias(at, projection))
                });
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
            if !own && (using || natural) {
                let certain_keys: Vec<(Vec<Relation>, Vec<Relation>)> = keys
                    .iter()
                    .filter_map(|key| {
                        let c: Vec<Relation> =
                            key.certain.iter().filter(in_seen).cloned().collect();
                        if c.is_empty() {
                            return None;
                        }
                        let u: Vec<Relation> = key.unsure.iter().filter(in_seen).cloned().collect();
                        Some((c, u))
                    })
                    .collect();
                if certain_keys.len() == 1 {
                    let (c, u) = certain_keys.into_iter().next().unwrap_or_default();
                    let unsure = candidates(self, &u);
                    return found(c, unsure);
                } else if certain_keys.len() > 1 {
                    let mut all = Vec::new();
                    let mut seen_nodes: FastSet<NodeId> = FastSet::default();
                    for (c, _) in certain_keys {
                        for r in c {
                            if seen_nodes.insert(r.node) {
                                all.push(r);
                            }
                        }
                    }
                    return ambiguous(candidates(self, &all));
                }
            } else if !certain.is_empty() {
                let unsure = candidates(self, &unsure);
                return found(certain, unsure);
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
                    self.unqualified(outer, at, None, column, fields)
                }
                (0, None) => Resolution::Unresolved(Unresolved::UnknownColumn {
                    column: column.to_owned(),
                }),
                (1, None) => found(open, Vec::new()),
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
        })
    }

    /// The column an output passes on unchanged, by its relations. Spark takes outputs of one
    /// name which are the same column as one; an alias or a struct field makes a new one.
    fn passed_on(&mut self, scope: ScopeId, index: usize) -> Option<(Vec<NodeId>, String)> {
        ferrosql_sql::helper::maybe_grow(|| {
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
                    match self.resolve(scope, projection, Some(projection), &parts) {
                        Resolution::Relations {
                            relations,
                            column,
                            fields,
                            unsure,
                            ..
                        } if fields.is_empty() && unsure.is_empty() => {
                            Some((relations.iter().map(|r| r.node).collect(), column))
                        }
                        _ => None,
                    }
                }
                Origin::Star {
                    source,
                    column: Some(column),
                    ..
                } => {
                    let relations = self.relations(scope).ok()?;
                    let relation = relations.iter().find(|r| r.node == source)?;
                    Some((vec![relation.node], column))
                }
                Origin::Position { index, .. } => {
                    let left = *self.scopes[scope].set_operation_scopes.first()?;
                    self.passed_on(left, index)
                }
                _ => None,
            }
        })
    }

    /// Whether the outputs are all one column. Only a few are compared.
    pub(super) fn one_column(&mut self, scope: ScopeId, indexes: &[usize]) -> bool {
        let Some((&first, rest)) = indexes.split_first().filter(|_| indexes.len() <= MAX_SAME)
        else {
            return false;
        };
        let first = self.passed_on(scope, first);
        first.is_some() && rest.iter().all(|&i| self.passed_on(scope, i) == first)
    }

    /// Whether output `index`, from a `*`, is another of the relation's columns than its name says:
    /// a name means the first of two, but a `*` has both.
    pub(super) fn is_another(&mut self, scope: ScopeId, index: usize, relation: &Relation) -> bool {
        let outputs = self.outputs(scope);
        let name = &outputs[index].name;
        let columns = self.columns(relation);
        let same = columns.find(name);
        self.work += index / SCAN;
        let origin = &outputs[index].origin;
        let source = |o: &Output| match o.origin {
            Origin::Star { source, .. } => Some(source),
            _ => None,
        };
        let first = |o: &&Output| o.name == *name && source(o) == Some(relation.node);
        let again = matches!(origin, Origin::Star { .. })
            && same.len() > 1
            && outputs.iter().take(index).any(|o| first(&o));
        again
            && match relation.source {
                Source::Scope(child) if self.scopes[child].scope_type == ScopeType::Udtf => false,
                Source::Scope(child) => columns.open || !self.alike(child, same),
                Source::Table(_) => true,
            }
    }

    /// Whether the outputs have the same sources, in each query of a set operation.
    fn alike(&mut self, scope: ScopeId, indexes: &[usize]) -> bool {
        ferrosql_sql::helper::maybe_grow(|| {
            let key = (scope, indexes.to_vec());
            self.work += indexes.len() / SCAN;
            if let Some(&found) = self.alike.get(&key) {
                return found;
            }
            let found = self.are_alike(scope, indexes);
            self.alike.insert(key, found);
            found
        })
    }

    fn are_alike(&mut self, scope: ScopeId, indexes: &[usize]) -> bool {
        let outputs = self.outputs(scope);
        if !self.spend(1) || outputs.is_open() || indexes.iter().any(|&i| i >= outputs.len()) {
            return false;
        }
        let operands = self.scopes[scope].set_operation_scopes.clone();
        if !operands.is_empty() {
            return operands.iter().all(|&operand| self.alike(operand, indexes));
        }
        if !self.one_column(scope, indexes) {
            return false;
        }
        let relations = self.relations(scope).unwrap_or_default();
        let last = indexes.iter().rev().find_map(|&i| match outputs[i].origin {
            Origin::Star { source, .. } => Some((i, source)),
            _ => None,
        });
        let last = last.and_then(|(i, of)| Some((i, relations.iter().find(|r| r.node == of)?)));
        last.is_none_or(|(i, relation)| !self.is_another(scope, i, relation))
    }

    pub(crate) fn outputs(&mut self, scope: ScopeId) -> Rc<Outputs> {
        ferrosql_sql::helper::maybe_grow(|| {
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
        })
    }

    /// Whether parentheses around the query of a relation add joins or a `PIVOT` to it. The scopes
    /// go straight to that query, so its columns are not those of the relation.
    pub(crate) fn rewraps(&self, relation: &Relation) -> bool {
        let ast = &*self.ast;
        let Source::Scope(child) = relation.source else {
            return false;
        };
        let inner = self.scopes[child].expression;
        let above = std::iter::successors(ast[inner].parent, |&at| ast[at].parent);
        let parentheses: Vec<NodeId> = above.take_while(|&at| ast.is(at, Kind::Subquery)).collect();
        // The outermost derived table is the relation: joins on it are its neighbours
        let own = parentheses
            .iter()
            .rposition(|&at| is_derived_table(ast, at));
        parentheses[..own.unwrap_or(parentheses.len())]
            .iter()
            .any(|&at| ast.get(at, "joins").truthy() || ast.get(at, "pivots").truthy())
    }

    fn set_outputs(&mut self, scope: ScopeId) -> Vec<Output> {
        let query = self.scopes[scope].expression;
        let operands = self.scopes[scope].set_operation_scopes.clone();
        let by_name = self.ast.get(query, "by_name").truthy();
        if by_name && let Some(outputs) = self.outputs_by_name(query, &operands) {
            return outputs;
        }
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

    /// The columns of a plain `UNION BY NAME`: those of the left operand, then the others of the
    /// right one. `None` where the names of an operand are not all known and different.
    fn outputs_by_name(&mut self, query: NodeId, operands: &[ScopeId]) -> Option<Vec<Output>> {
        let plain = ["side", "kind", "on"]
            .iter()
            .all(|key| !self.ast.get(query, key).truthy());
        if !plain || !self.ast.is(query, Kind::Union) {
            return None;
        }
        let mut found = Vec::new();
        let mut known = FastSet::default();
        for &operand in operands {
            let outputs = self.outputs(operand);
            if outputs.is_open()
                || self.names_expressions(operand)
                || !self.spend(outputs.iter().map(Output::size).sum())
            {
                return None;
            }
            let mut own = FastSet::default();
            for output in outputs.iter() {
                if !own.insert(output.name.as_str()) {
                    return None;
                }
                if known.insert(output.name.clone()) {
                    found.push(Output {
                        name: output.name.clone(),
                        origin: Origin::Named,
                    });
                }
            }
        }
        Some(found)
    }

    /// The [`Shape`] of a query, with its number. Operands of a set operation with the same shape
    /// line up column by column.
    pub(super) fn shape(&mut self, scope: ScopeId) -> (usize, Rc<Shape>) {
        ferrosql_sql::helper::maybe_grow(|| {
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
                let token = match &outputs[at].origin {
                    Origin::Star { source, .. } => {
                        self.work += relations.len() / SCAN;
                        let Some(relation) = relations.iter().find(|r| r.node == *source) else {
                            continue;
                        };
                        match relation.source {
                            Source::Table(_) => self.describe(relation),
                            // A derived table has the layout of what its own stars are over
                            Source::Scope(child) => {
                                let (_, inner) = self.shape(child);
                                // This doubles at each level too
                                let length = inner.iter().flatten().map(String::len).sum::<usize>();
                                if !self.spend((length + inner.len()) / SCAN) {
                                    break;
                                }
                                let inner =
                                    inner.iter().map(|token| token.as_deref().unwrap_or(""));
                                inner.collect::<Vec<_>>().join(",")
                            }
                        }
                    }
                    Origin::Ambiguous { candidates, .. } => {
                        format!("?ambiguous:{}", candidates.join(","))
                    }
                    _ => continue,
                };
                self.work += size(&token);
                shape[at] = Some(token);
            }
            let shape = Rc::new(shape);
            let next = self.shape_ids.len();
            let id = *self.shape_ids.entry(Rc::clone(&shape)).or_insert(next);
            self.shapes.insert(scope, (id, Rc::clone(&shape)));
            (id, shape)
        })
    }

    /// The last key of a JSON path, which names an unaliased `variant:path`.
    fn json_key(&self, extract: NodeId) -> Option<String> {
        let path = self.ast.child(extract, "expression")?;
        let last = *nodes(self.ast, path, "expressions").last()?;
        match self.ast.get(last, "this") {
            Value::Str(key) => Some(key.to_string()),
            _ => None,
        }
    }

    /// The qualifiers and names of `* EXCEPT (..)`.
    pub(super) fn excluded(&self, star: NodeId) -> FastSet<(String, String)> {
        ["except_", "except"]
            .iter()
            .flat_map(|key| nodes(self.ast, star, key))
            .map(|column| {
                let table = self.ast.text(column, "table").to_owned();
                (table, self.ast.name(column).to_owned())
            })
            .collect()
    }

    /// Whether `except` names, with a qualifier, a column which a join of `scope` may merge.
    pub(super) fn excludes_a_joined_column(
        &self,
        scope: ScopeId,
        except: &FastSet<(String, String)>,
    ) -> bool {
        let query = self.scopes[scope].expression;
        let mut pending: Vec<NodeId> = self.ast.child(query, "from_").into_iter().collect();
        pending.extend(nodes(self.ast, query, "joins").iter().copied());
        // Joins inside parentheses merge columns too, also once rewritten as a subquery
        let mut joins = Vec::new();
        while let Some(at) = pending.pop() {
            if self.ast.is(at, Kind::Join) {
                joins.push(at);
            }
            pending.extend(nodes(self.ast, at, "joins").iter().copied());
            pending.extend(self.ast.child(at, "from_"));
            pending.extend(self.ast.child(at, "this"));
        }
        except.iter().any(|(of, name)| {
            !of.is_empty()
                && joins.iter().any(|&join| {
                    self.ast.join_method(join) == "NATURAL"
                        || nodes(self.ast, join, "using")
                            .iter()
                            .any(|&key| self.ast.name(key) == name)
                })
        })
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
        let except = self.excluded(star);
        let mut relations = match self.relations(scope) {
            Ok(relations) => relations,
            Err(error) => {
                outputs.push(unsupported(&error.to_string()));
                return;
            }
        };
        let qualifier: Vec<String> = self
            .star_qualifier(projection)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if !qualifier.is_empty() {
            let parts: Vec<&str> = qualifier.iter().map(String::as_str).collect();
            let mut filtered: Vec<Relation> = relations
                .iter()
                .filter(|relation| self.matches_qualifier(relation, &parts, projection))
                .cloned()
                .collect();
            if filtered.is_empty() {
                outputs.push(Output {
                    name: "*".to_owned(),
                    origin: Origin::Struct(projection),
                });
                return;
            }
            if filtered
                .iter()
                .skip(1)
                .any(|r| !self.same_table(r, &filtered[0]))
            {
                let sources = filtered.iter().map(|r| r.node).collect();
                let candidates = filtered.iter().map(|r| self.describe(r)).collect();
                outputs.push(Output {
                    name: "*".to_owned(),
                    origin: Origin::Ambiguous {
                        sources,
                        candidates,
                    },
                });
                return;
            }
            filtered.truncate(1);
            relations = Rc::new(filtered);
        }
        let query = self.scopes[scope].expression;
        let joins = nodes(self.ast, query, "joins").into_iter();
        let merged: FastSet<String> = joins
            .filter(|&join| !self.ast.is_semi_or_anti_join(join))
            .flat_map(|join| nodes(self.ast, join, "using"))
            .map(|key| self.ast.name(key).to_owned())
            .collect();
        // The columns which one before them stands for, by the relation
        let mut taken: FastSet<(NodeId, String)> = FastSet::default();
        let bare = qualifier.is_empty();
        let joins = self.joins(scope);
        let natural_join = joins
            .iter()
            .any(|&join| self.ast.join_method(join) == "NATURAL");
        let using = joins.iter().flat_map(|&j| nodes(self.ast, j, "using"));
        let using: FastSet<String> = using.map(|k| self.ast.name(k).to_owned()).collect();
        if self.excludes_a_joined_column(scope, &except) {
            // Spark drops the merged column with its left side, DuckDB takes the right one's
            let natural = nodes(self.ast, query, "joins")
                .iter()
                .any(|&join| self.ast.join_method(join) == "NATURAL");
            let dialect = self.dialect.data.name.to_ascii_lowercase();
            let spark = super::is_spark(self.dialect);
            for (of, name) in except.iter().filter(|(of, _)| !of.is_empty()) {
                let left = relations.iter().find(|r| self.columns(r).has(name));
                let left = left.filter(|left| left.name == *of).map(|left| left.node);
                // A join inside parentheses merges the column out of reach of `merged`
                let nested = !merged.contains(name)
                    && self.excludes_a_joined_column(
                        scope,
                        &FastSet::from_iter([(of.clone(), name.clone())]),
                    );
                if natural
                    || nested
                    || merged.contains(name) && !(left.is_some() && (spark || dialect == "duckdb"))
                {
                    outputs.push(unsupported(super::EXCEPT_JOINED));
                    return;
                }
                if spark
                    && merged.contains(name)
                    && let Some(left) = left
                {
                    let (others, _) = self.merged(scope, left, name);
                    taken.extend(others.iter().map(|r| (r.node, name.clone())));
                }
            }
        }
        let start = outputs.len();
        for relation in relations.iter() {
            let columns = self.columns(relation);
            let star = |column: Option<String>| Output {
                name: column.clone().unwrap_or_else(|| "*".to_owned()),
                origin: Origin::Star {
                    source: relation.node,
                    merged: bare
                        && column
                            .as_ref()
                            .is_some_and(|c| natural_join || using.contains(c)),
                    column,
                },
            };
            // The positions of an incomplete table are not known
            let listed = !(columns.open && matches!(relation.source, Source::Table(_)))
                || !nodes(self.ast, relation.node, "pivots").is_empty();
            let names = columns.names.iter().filter(|_| listed).map(Some);
            let mut names: Vec<Option<&String>> = names.collect();
            if columns.open {
                names.insert(columns.placed.min(names.len()), None);
            }
            for name in names {
                let Some(name) = name else {
                    let output = star(None);
                    if !self.spend(output.size()) {
                        return;
                    }
                    outputs.push(output);
                    continue;
                };
                let excluded = except
                    .iter()
                    .any(|(of, n)| n == name && (of.is_empty() || *of == relation.name));
                if excluded || bare && taken.contains(&(relation.node, name.clone())) {
                    continue;
                }
                if bare && (natural_join || using.contains(name)) {
                    let (others, _) = self.merged(scope, relation.node, name);
                    taken.extend(others.iter().map(|r| (r.node, name.clone())));
                }
                let output = star(Some(name.clone()));
                // A `*` over self joins of CTEs doubles at each level
                if !self.spend(output.size()) {
                    return;
                }
                outputs.push(output);
            }
        }
        if !bare && super::is_spark(self.dialect) && outputs.len() > start {
            self.hidden_first(scope, &mut outputs[start..]);
        }
        let postgres = self.dialect.data.name.eq_ignore_ascii_case("postgres");
        if bare && (postgres || super::is_spark(self.dialect)) {
            self.keys_first(scope, &mut outputs[start..]);
        }
    }

    /// Orders the columns of `r.*` as Spark does: first the keys which joins hide, those of the
    /// outermost first, then the others as they stand in a bare `*`.
    fn hidden_first(&mut self, scope: ScopeId, outputs: &mut [Output]) {
        let source = |o: &Output| match o.origin {
            Origin::Star { source, .. } => Some(source),
            _ => None,
        };
        let Some(relation) = source(&outputs[0]) else {
            return;
        };
        let one = outputs.iter().all(|o| source(o) == Some(relation));
        // What no other relation has is no key
        let mut others = Vec::new();
        for other in self.all_relations(scope).unwrap_or_default() {
            if other.node != relation {
                others.push(self.columns(&other));
            }
        }
        let shared: Vec<bool> = outputs
            .iter()
            .map(|o| others.iter().any(|c| c.open || c.has(&o.name)))
            .collect();
        self.work += outputs.len() * others.len() / SCAN;
        let mut hidden: Vec<usize> = Vec::new();
        let mut shown: Vec<usize> = (0..outputs.len()).collect();
        let mut holders = FastMap::default();
        let mut seen_key_join = false;
        for &join in self.joins(scope).iter() {
            let natural = self.ast.join_method(join) == "NATURAL";
            let using = nodes(self.ast, join, "using");
            if !natural && using.is_empty() {
                continue;
            }
            let prior_key_join = seen_key_join;
            seen_key_join = true;
            if !self.spend(1 + outputs.len() / SCAN) || !one {
                return unordered(outputs);
            }
            let Some((holder, positions, own)) = place(self.ast, join, &mut holders) else {
                continue;
            };
            let left = match position(self.ast, holder, &positions, relation) {
                Some(at) if at <= own + 1 => at <= own,
                _ => continue,
            };
            // Which are keys is not known then: the positions after a `*` are not relied on
            if outputs.iter().any(Output::is_open) {
                return ferrosql_sql::helper::stable_partition(outputs, Output::is_open);
            }
            let using = using.iter().map(|&key| self.ast.name(key).to_owned());
            let names: Vec<String> = match natural {
                true => {
                    let shared = shown.iter().filter(|&&i| shared[i]);
                    shared.map(|&i| outputs[i].name.clone()).collect()
                }
                false => using.collect(),
            };
            // A key which both sides may have twice is twice in `r.*`
            let mut sides = [Vec::new(), Vec::new()];
            for other in self.relations_at(scope, join).unwrap_or_default().iter() {
                let at = position(self.ast, holder, &positions, other.node);
                if natural && at <= Some(own + 1) {
                    let query = matches!(other.source, Source::Scope(_));
                    sides[usize::from(at <= Some(own))].push((self.columns(other), query));
                }
            }
            self.work += names.len() * (sides[0].len() + sides[1].len()) / 8;
            let twice = |name: &str| {
                let of = |(columns, query): &(Rc<Columns>, bool)| match columns.open {
                    true => 1 + usize::from(*query),
                    false => columns.find(name).len(),
                };
                (sides.iter()).all(|side| side.iter().map(of).sum::<usize>() > 1)
            };
            if names.iter().any(|name| twice(name)) {
                return unordered(outputs);
            }
            let mut keys = Vec::new();
            for name in names {
                let found: Vec<usize> = shown
                    .iter()
                    .copied()
                    .filter(|&i| outputs[i].name == name)
                    .collect();
                let key = self.join_keys(scope, join, &name);
                let (Some(key), Some(&at)) = (key.first(), found.first()) else {
                    continue;
                };
                if found.len() > 1 || !key.unsure.is_empty() || !key.before.is_empty() {
                    return unordered(outputs);
                }
                if key.certain.iter().any(|r| r.node == relation) {
                    keys.push(at);
                }
            }
            // They are in the order of the left side
            if natural && !left && keys.len() > 1 {
                let left_closed = sides[1].iter().all(|(c, _)| !c.open);
                if !left_closed || (sides[1].len() > 1 && prior_key_join) {
                    return unordered(outputs);
                }
                let left_names: Vec<&str> = sides[1]
                    .iter()
                    .flat_map(|(c, _)| c.names.iter().map(String::as_str))
                    .collect();
                let mut ordered_keys: Vec<(usize, usize)> = Vec::with_capacity(keys.len());
                for at in keys {
                    let name = outputs[at].name.as_str();
                    let mut matches = left_names.iter().enumerate().filter(|&(_, &n)| n == name);
                    let (Some((pos, _)), None) = (matches.next(), matches.next()) else {
                        return unordered(outputs);
                    };
                    ordered_keys.push((pos, at));
                }
                ferrosql_sql::helper::insertion_sort_by(&mut ordered_keys, |a, b| a.0.cmp(&b.0));
                keys = ordered_keys.into_iter().map(|(_, at)| at).collect();
            }
            shown.retain(|at| !keys.contains(at));
            let kept = match self.ast.side(join).as_str() {
                "RIGHT" => !left,
                "FULL" => false,
                _ => left,
            };
            let before = if kept { &mut shown } else { &mut hidden };
            before.splice(0..0, keys);
        }
        hidden.append(&mut shown);
        let ordered: Vec<Output> = hidden.into_iter().map(|at| outputs[at].clone()).collect();
        outputs.clone_from_slice(&ordered);
    }

    /// Orders the columns of a bare `*` as Spark and Postgres do: each `USING` or `NATURAL` join
    /// puts its keys before all others of its sides.
    fn keys_first(&mut self, scope: ScopeId, outputs: &mut [Output]) {
        let mut holders = FastMap::default();
        for &join in self.joins(scope).iter() {
            let natural = self.ast.join_method(join) == "NATURAL";
            let using = nodes(self.ast, join, "using").into_iter();
            let using: FastMap<String, usize> = using
                .map(|k| self.ast.name(k).to_owned())
                .zip(0..)
                .collect();
            if !natural && using.is_empty() {
                continue;
            }
            // With what it only filters by, whose keys go first too
            let Ok(relations) = self.relations_at(scope, join) else {
                return unordered(outputs);
            };
            if !self.spend(1 + (outputs.len() + relations.len()) / SCAN) {
                return;
            }
            let Some((holder, positions, own)) = place(self.ast, join, &mut holders) else {
                continue;
            };
            let mut right = FastSet::default();
            let mut twice = false;
            for relation in relations.iter() {
                let at = position(self.ast, holder, &positions, relation.node);
                let columns = self.columns(relation);
                if natural && at == Some(own + 1) {
                    right.extend(columns.names.iter().cloned());
                }
                let mut keys = using.keys().chain(&right);
                twice |= at <= Some(own + 1) && keys.any(|key| columns.find(key).len() > 1);
            }
            let of = |ast: &Ast, output: &Output| match &output.origin {
                Origin::Star { source, .. } => position(ast, holder, &positions, *source),
                _ => None,
            };
            let inside = |output: &Output| of(self.ast, output).is_some_and(|at| at <= own + 1);
            let Some(first) = outputs.iter().position(inside) else {
                continue;
            };
            let last = outputs.iter().rposition(inside).unwrap_or(first);
            let sides = &mut outputs[first..=last];
            let left = |o: &Output| of(self.ast, o).is_some_and(|at| at <= own);
            let mut seen = FastSet::default();
            let again = |o: &Output| {
                (using.contains_key(&o.name) || right.contains(&o.name))
                    && inside(o)
                    && !seen.insert((left(o), o.name.clone()))
            };
            if twice || sides.iter().any(again) {
                return unordered(outputs);
            }
            // A `*` before a key on its side may have it too, and that one would be merged
            let mut stars = [false; 2];
            let behind = sides.iter().filter(|o| inside(o)).any(|o| {
                let star = &mut stars[usize::from(left(o))];
                *star |= o.is_open();
                *star && using.contains_key(&o.name)
            });
            if !natural && !behind {
                let default = using.len();
                ferrosql_sql::helper::insertion_sort_by(sides, |a, b| {
                    using
                        .get(&a.name)
                        .unwrap_or(&default)
                        .cmp(using.get(&b.name).unwrap_or(&default))
                });
                continue;
            }
            // Which are keys is not known then: the positions after a `*` are not relied on
            if sides.iter().any(Output::is_open) {
                ferrosql_sql::helper::stable_partition(sides, Output::is_open);
                continue;
            }
            ferrosql_sql::helper::stable_partition(sides, |o| right.contains(&o.name) && left(o));
        }
    }
}

fn unordered(outputs: &mut [Output]) {
    for output in outputs {
        output.origin = Origin::Unsupported("the order of the columns of a `*`".to_owned());
    }
}

pub(super) fn not_followed() -> Unresolved {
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

/// The joins whose conditions or sources hold `node`.
fn joins_around(ast: &Ast, node: NodeId) -> FastSet<NodeId> {
    let above = std::iter::successors(Some(node), |&at| ast[at].parent);
    above.filter(|&at| ast.is(at, Kind::Join)).collect()
}

/// Where `node` stands among the sources of `holder`: 0 for the first, `i + 1` in the join at `i`,
/// past them all in a lateral view.
pub(crate) fn position(
    ast: &Ast,
    holder: NodeId,
    joins: &FastMap<NodeId, usize>,
    node: NodeId,
) -> Option<usize> {
    let mut below = node;
    while below != holder {
        let parent = ast[below].parent?;
        if parent == holder {
            return Some(slot(ast, joins, below));
        }
        below = parent;
    }
    Some(0)
}

/// The [`position`] of `below`, a child of the holder.
fn slot(ast: &Ast, joins: &FastMap<NodeId, usize>, below: NodeId) -> usize {
    match ast.is(below, Kind::Lateral) {
        true => joins.len() + 1,
        false => joins.get(&below).map_or(0, |i| i + 1),
    }
}

type Positions = Rc<FastMap<NodeId, usize>>;

/// What `join` is of, with the positions of all its joins and that of `join`.
fn place(
    ast: &Ast,
    join: NodeId,
    holders: &mut FastMap<NodeId, Positions>,
) -> Option<(NodeId, Positions, usize)> {
    let holder = ast[join].parent?;
    let positions = holders.entry(holder).or_insert_with(|| {
        let joins = nodes(ast, holder, "joins");
        Rc::new(joins.into_iter().zip(0..).collect())
    });
    let own = *positions.get(&join)?;
    Some((holder, Rc::clone(positions), own))
}

/// What a `SEMI` or `ANTI` join hides from a place.
struct Filter {
    /// What the join is of, with the positions of all its joins.
    holder: NodeId,
    joins: Positions,
    /// The position of the join itself.
    own: usize,
    right: bool,
    /// The place is in the join.
    here: bool,
    /// The place sees the side which only filters.
    sees_filtered: bool,
    /// The place is in the condition, which sees nothing that is joined later.
    condition: bool,
}

fn filters(ast: &Ast, filtering: &[NodeId], at: NodeId) -> Vec<Filter> {
    let around = joins_around(ast, at);
    let mut holders: FastMap<NodeId, (Positions, Option<usize>)> = FastMap::default();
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
            here,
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
    let above = std::iter::successors(Some(relation), |&at| ast[at].parent);
    let below: FastMap<NodeId, NodeId> =
        above.filter_map(|at| Some((ast[at].parent?, at))).collect();
    filters.iter().all(|filter| {
        let of = match below.get(&filter.holder) {
            Some(&below) => slot(ast, &filter.joins, below),
            None if relation == filter.holder => 0,
            None => return true,
        };
        let filters = match filter.right {
            true => of <= filter.own,
            false => of == filter.own + 1,
        };
        !(filters && !filter.sees_filtered || filter.condition && of > filter.own + 1)
    })
}

/// Whether the names a `PIVOT` adds are those its text says. Engines have their own names for
/// other values than literals and names, and for several aggregates without an alias.
fn sure_names(ast: &Ast, pivot: NodeId) -> bool {
    if ast.unpivot(pivot) {
        return true;
    }
    let aggregates = nodes(ast, pivot, "expressions");
    let fields = nodes(ast, pivot, "fields").into_iter();
    let values: Vec<NodeId> = fields
        .flat_map(|field| nodes(ast, field, "expressions"))
        .collect();
    let named = |of: &NodeId| !ast.alias(*of).is_empty();
    let columns = nodes(ast, pivot, "columns");
    let minus = |of: NodeId| {
        ast.is(of, Kind::Neg) && (ast.child(of, "this")).is_some_and(|of| ast.is(of, Kind::Literal))
    };
    let one = ast.pivot_columns(pivot).1.len() == values.len();
    // T-SQL's `IN ([2025])` names the columns
    let written = |v: NodeId| ast.is(v, Kind::Literal) || ast.is(v, Kind::Column);
    !columns.is_empty()
        && values
            .iter()
            .all(|v| written(*v) || named(v) || one && minus(*v))
        && (aggregates.len() < 2 || aggregates.iter().all(named))
}

/// Whether an `UNPIVOT` chooses columns by an expression, other than `COLUMNS(* EXCLUDE (..))`.
fn unseen_values(ast: &Ast, pivot: NodeId) -> bool {
    fn listed(ast: &Ast, node: NodeId) -> bool {
        ferrosql_sql::helper::maybe_grow(|| {
            let this = || {
                ast.child(node, "this")
                    .is_some_and(|this| listed(ast, this))
            };
            match ast[node].kind {
                Kind::Column | Kind::Identifier => true,
                Kind::Tuple => nodes(ast, node, "expressions")
                    .iter()
                    .all(|&e| listed(ast, e)),
                Kind::PivotAlias | Kind::Alias | Kind::Columns => this(),
                Kind::Star => ["replace", "rename", "ilike"]
                    .iter()
                    .all(|&arg| !ast.get(node, arg).truthy()),
                _ => false,
            }
        })
    }
    ast.unpivot(pivot)
        && nodes(ast, pivot, "fields")
            .iter()
            .flat_map(|&field| nodes(ast, field, "expressions"))
            .any(|value| !listed(ast, value))
}

/// Whether an `UNPIVOT` takes its columns by a `*`, as `COLUMNS(* EXCLUDE (id))` does.
fn takes_star(ast: &Ast, pivot: NodeId) -> bool {
    let fields = nodes(ast, pivot, "fields");
    ast.unpivot(pivot)
        && fields
            .iter()
            .any(|&f| ast.find(f, &[Kind::Star], true).is_some())
}
