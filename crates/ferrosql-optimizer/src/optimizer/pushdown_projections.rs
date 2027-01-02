//! Prunes unused projections and CTEs while keeping every outermost output.

use super::journal::{Journal, record};
use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::{FastMap, FastSet};
use std::collections::{HashMap, VecDeque};

use super::helpers::{has_implicit_grouping, projection_has_aggregate};
use super::scope::{ScopeId, ScopeType, Scopes, Source, expr_error, traverse_scope, walk_in_scope};
use crate::ast::{Ast, Kind, NodeId};
use crate::errors::SqlglotError;
use crate::expressions::Name;

type Res<T> = Result<T, SqlglotError>;

/// A set of root outputs, stored as a growable bitset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bits(Vec<u64>);

impl Bits {
    fn with(bit: usize) -> Self {
        let mut words = vec![0; bit / 64 + 1];
        words[bit / 64] |= 1 << (bit % 64);
        Self(words)
    }

    /// The first `count` bits.
    fn first(count: usize) -> Self {
        let mut bits = Self::default();
        for bit in 0..count {
            bits.add(&Self::with(bit));
        }
        bits
    }

    /// The set as 64 bit words, lowest first.
    pub fn words(&self) -> &[u64] {
        &self.0
    }

    pub fn contains(&self, bit: usize) -> bool {
        self.0
            .get(bit / 64)
            .is_some_and(|word| word & (1 << (bit % 64)) != 0)
    }

    /// Whether `other` added a bit.
    fn add(&mut self, other: &Self) -> bool {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        let mut changed = false;
        for (word, new) in self.0.iter_mut().zip(&other.0) {
            changed |= *new & !*word != 0;
            *word |= *new;
        }
        changed
    }
}

/// Which root outputs reach each scope and output column through dependency edges.
// py: optimizer/pushdown_projections.py::ProjectionReachability
#[derive(Debug, Default)]
pub struct ProjectionReachability {
    /// The arena of the scopes, and the scopes in the order of `traverse_scope`.
    pub scopes: Scopes,
    pub order: Vec<ScopeId>,
    /// The root outputs that require each scope.
    pub live: HashMap<ScopeId, Bits>,
    /// Per output column of each scope, the root outputs that require it.
    pub selections: HashMap<ScopeId, Vec<Bits>>,
    /// Whether an empty projection list of a SELECT needs an aggregate placeholder.
    pub is_agg: HashMap<ScopeId, bool>,
    /// The GROUP BY ordinals of each SELECT and the projections they name.
    pub group_by_ordinals: HashMap<ScopeId, Vec<(NodeId, NodeId)>>,
    /// The output names of each set operation before either operand is pruned.
    pub set_names: HashMap<ScopeId, Vec<String>>,
}

/// The dependencies of a scope or of one output column.
// py: optimizer/pushdown_projections.py::DependencyNode
#[derive(Default)]
struct DependencyNode {
    required_by: Bits,
    dependencies: Vec<usize>,
}

/// The dependency graph while it is built.
struct Graph {
    nodes: Vec<DependencyNode>,
    scope_nodes: Vec<Option<usize>>,
    output_names: Vec<Vec<String>>,
    output_nodes: Vec<Vec<usize>>,
    /// Projection and scope expressions, mapped to the nodes which own their references.
    owners: FastMap<NodeId, usize>,
    /// Recursive references use a second scope for the same expression.
    by_expression: FastMap<NodeId, ScopeId>,
}

impl Graph {
    fn new(scope_count: usize) -> Self {
        Self {
            nodes: Vec::new(),
            scope_nodes: vec![None; scope_count],
            output_names: vec![Vec::new(); scope_count],
            output_nodes: vec![Vec::new(); scope_count],
            owners: FastMap::default(),
            by_expression: FastMap::default(),
        }
    }

    fn scope_node(&self, scope: ScopeId) -> Option<usize> {
        self.scope_nodes.get(scope.0).copied().flatten()
    }

    fn node(&mut self) -> usize {
        self.nodes.push(DependencyNode::default());
        self.nodes.len() - 1
    }

    fn depend(&mut self, node: usize, dependencies: &[usize]) {
        self.nodes[node]
            .dependencies
            .extend_from_slice(dependencies);
    }

    /// The node of a scope and then those of its outputs.
    fn whole(&self, scope: ScopeId) -> Vec<usize> {
        let mut nodes = self.scope_node(scope).into_iter().collect::<Vec<_>>();
        nodes.extend(&self.output_nodes[scope.0]);
        nodes
    }

    fn outputs_named(&self, scope: ScopeId, name: &str) -> Vec<usize> {
        self.output_names[scope.0]
            .iter()
            .zip(&self.output_nodes[scope.0])
            .filter(|(known, _)| *known == name)
            .map(|(_, &node)| node)
            .collect()
    }

    /// The node whose dependencies include the references of `node`.
    fn owner(&self, ast: &Ast, mut node: NodeId) -> Res<usize> {
        loop {
            if let Some(&owner) = self.owners.get(&node) {
                return Ok(owner);
            }
            node = ast[node]
                .parent
                .ok_or_else(|| SqlglotError::Value("AssertionError".to_owned()))?;
        }
    }

    fn source_scope(&self, scopes: &Scopes, source: ScopeId) -> ScopeId {
        self.by_expression[&scopes[source].expression]
    }
}

/// Removes unused projections and CTEs while preserving all outermost outputs. The expression
/// must be qualified, with projection stars expanded.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::pushdown_projections::pushdown_projections;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT y.a AS a FROM (SELECT x.a AS a, x.b AS b FROM x) AS y";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = pushdown_projections(&mut ast, root, None)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT y.a AS a FROM (SELECT x.a AS a FROM x) AS y");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/pushdown_projections.py::pushdown_projections
pub fn pushdown_projections(
    ast: &mut Ast,
    expression: NodeId,
    journal: Option<&mut Journal>,
) -> Res<NodeId> {
    pushdown_projections_with_scopes(ast, expression, journal, None)
}

pub(crate) fn pushdown_projections_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    journal: Option<&mut Journal>,
    prebuilt: Option<(Scopes, Vec<ScopeId>)>,
) -> Res<NodeId> {
    let reachability = match projection_reachability_with_scopes(ast, expression, true, prebuilt) {
        // The star stays and nothing is pruned
        Err(SqlglotError::Optimize(message))
            if message == STAR && is_star_over_series(ast, expression) =>
        {
            return Ok(expression);
        }
        found => found?,
    };
    prune_projections(ast, &reachability, 0, true, journal)?;
    Ok(expression)
}

const STAR: &str = "projection_reachability requires star-free selections";

/// Whether this is one `SELECT * FROM range(..)` with no other query in it: the columns are known,
/// and no rule adds a source which the `*` would pick up too.
fn is_star_over_series(ast: &Ast, expression: NodeId) -> bool {
    let series = |source: NodeId| {
        ast.child(source, "this").is_some_and(|table| {
            ast.is(table, Kind::Table)
                && ast
                    .child(table, "this")
                    .is_some_and(|this| ast.is(this, Kind::GenerateSeries))
        })
    };
    ast.is(expression, Kind::Select)
        && ast
            .walk(expression, true)
            .filter(|&node| ast.is(node, Kind::Query))
            .count()
            == 1
        && ast.child(expression, "from_").is_some_and(series)
        && nodes(ast, expression, "joins").into_iter().all(series)
}

fn optimize_error(message: &str) -> SqlglotError {
    SqlglotError::Optimize(message.to_owned())
}

fn selects(ast: &mut Ast, query: NodeId) -> Res<Vec<NodeId>> {
    ast.selects(query).map_err(expr_error)
}

/// Finds which scopes and projections each outermost output reaches, without changing the tree.
/// Bit `i` is output `i` of the outermost query; `whole_query` uses bit 0 for all outputs.
// py: optimizer/pushdown_projections.py::projection_reachability
pub fn projection_reachability(
    ast: &mut Ast,
    expression: NodeId,
    whole_query: bool,
) -> Res<ProjectionReachability> {
    projection_reachability_with_scopes(ast, expression, whole_query, None)
}

pub(crate) fn projection_reachability_with_scopes(
    ast: &mut Ast,
    expression: NodeId,
    whole_query: bool,
    prebuilt: Option<(Scopes, Vec<ScopeId>)>,
) -> Res<ProjectionReachability> {
    if !whole_query && !ast.is(expression, Kind::Query) {
        return Err(optimize_error("projection_reachability requires a query"));
    }
    let (mut scopes, order) = match prebuilt {
        Some(pair) => pair,
        None => traverse_scope(ast, expression)?,
    };
    if order.is_empty() {
        if whole_query {
            return Ok(ProjectionReachability::default());
        }
        return Err(optimize_error(
            "projection_reachability requires a query scope",
        ));
    }

    // A single SELECT retaining all outputs needs no dependency graph.
    if whole_query
        && let [scope] = order[..]
        && ast.is(scopes[scope].expression, Kind::Select)
    {
        let query = scopes[scope].expression;
        if ast.is_star(query) {
            return Err(optimize_error(STAR));
        }
        let windows = nodes(ast, query, "windows");
        let projections = selects(ast, query)?;
        let count = projections.len();
        let is_agg = projections
            .into_iter()
            .any(|s| projection_has_aggregate(ast, s, &windows, None));
        let ordinals = group_by_ordinal_refs(ast, query)?;
        return Ok(ProjectionReachability {
            live: HashMap::from([(scope, Bits::with(0))]),
            selections: HashMap::from([(scope, vec![Bits::with(0); count])]),
            is_agg: HashMap::from([(scope, is_agg)]),
            group_by_ordinals: HashMap::from([(scope, ordinals)]),
            set_names: HashMap::new(),
            scopes,
            order,
        });
    }

    let scope_count = order.iter().map(|s| s.0 + 1).max().unwrap_or(0);
    let mut graph = Graph::new(scope_count);
    let mut is_agg = HashMap::new();
    let mut group_by_ordinals = HashMap::new();

    // Register every node before connecting scopes: correlated and recursive references
    // can point outside the descendants already visited.
    for &scope in &order {
        register(ast, &scopes, &mut graph, scope)?;
    }

    for &scope in &order {
        let query = scopes[scope].expression;
        let Some(scope_node) = graph.scope_node(scope) else {
            continue;
        };
        let outputs = graph.output_nodes[scope.0].clone();
        let order_by = ast.child(query, "order");
        let mut keep_all = ast.get(query, "distinct").truthy()
            || ast.is_any(query, &[Kind::Intersect, Kind::Except])
            || is_self_referencing_cte(ast, query)
            || !ast.is_any(query, &[Kind::Select, Kind::SetOperation]);

        // The containing expression requires the subquery's scope node and all its outputs.
        for &child in &scopes[scope].subquery_scopes {
            let anchor = ast[scopes[child].expression]
                .parent
                .ok_or_else(|| SqlglotError::Value("AssertionError".to_owned()))?;
            let owner = graph.owner(ast, anchor)?;
            let needed = graph.whole(child);
            graph.depend(owner, &needed);
        }
        // A wrapper such as (SELECT ...) LIMIT 1 exposes its inner query's outputs.
        if ast.is(query, Kind::Subquery) {
            for &child in &scopes[scope].derived_table_scopes {
                let needed = graph.whole(child);
                graph.depend(scope_node, &needed);
            }
        }
        if ast.is(query, Kind::SetOperation) {
            keep_all |= connect_set_operation(ast, &scopes, &mut graph, scope)?;
        }
        if keep_all {
            graph.depend(scope_node, &outputs);
        } else if let Some(order_by) = order_by {
            // Keeping the prefix preserves positions referenced by ORDER BY ordinals.
            let mut max = 0;
            for ordered in nodes(ast, order_by, "expressions") {
                if let Some(this) = ast.child(ordered, "this")
                    && ast.is(this, Kind::Literal)
                    && ast.is_int(this)
                {
                    let value = ast.text(this, "this").parse::<i64>().unwrap_or(i64::MAX);
                    max = max.max(value);
                }
            }
            let prefix = usize::try_from(max).unwrap_or(0).min(outputs.len());
            graph.depend(scope_node, &outputs[..prefix]);
        }
        let scoped = !ast.is(query, Kind::Select);
        for name in output_column_refs(ast, query, scoped) {
            let named = graph.outputs_named(scope, &name);
            graph.depend(scope_node, &named);
        }
        let columns = scopes[scope].outer_columns.len().min(outputs.len());
        graph.depend(scope_node, &outputs[..columns]);

        if ast.is(query, Kind::Select) {
            let ordinals = group_by_ordinal_refs(ast, query)?;
            let aggregated = connect_select(ast, &mut graph, scope, query, &ordinals)?;
            is_agg.insert(scope, aggregated);
            group_by_ordinals.insert(scope, ordinals);
        }
        connect_sources(ast, &mut scopes, &mut graph, scope)?;
    }

    // DML/DDL can have several independent queries and CTEs referenced outside any query.
    let roots: Vec<ScopeId> = match ast.is(expression, Kind::Query) {
        true => order.last().copied().into_iter().collect(),
        false => order
            .iter()
            .copied()
            .filter(|&scope| {
                scopes[scope]
                    .parent
                    .is_none_or(|parent| graph.scope_node(parent).is_none())
            })
            .collect(),
    };
    let mut pending = VecDeque::new();
    let mut live = HashMap::new();
    let mut selections = HashMap::new();
    if whole_query {
        let mut required = vec![false; graph.nodes.len()];
        let mut queued = vec![false; graph.nodes.len()];
        for root in roots {
            let Some(scope_node) = graph.scope_node(root) else {
                continue;
            };
            required[scope_node] = true;
            queued[scope_node] = true;
            pending.push_back(scope_node);
            for &output in &graph.output_nodes[root.0] {
                required[output] = true;
                queued[output] = true;
                pending.push_back(output);
            }
        }
        while let Some(node) = pending.pop_front() {
            queued[node] = false;
            for &dependency in &graph.nodes[node].dependencies {
                if dependency != node && !required[dependency] {
                    required[dependency] = true;
                    if !queued[dependency] {
                        queued[dependency] = true;
                        pending.push_back(dependency);
                    }
                }
            }
        }
        let one = Bits::with(0);
        for &scope in &order {
            let Some(scope_node) = graph.scope_node(scope) else {
                continue;
            };
            live.insert(
                scope,
                if required[scope_node] {
                    one.clone()
                } else {
                    Bits::default()
                },
            );
            let outputs = graph.output_nodes[scope.0]
                .iter()
                .map(|&node| {
                    if required[node] {
                        one.clone()
                    } else {
                        Bits::default()
                    }
                })
                .collect();
            selections.insert(scope, outputs);
        }
    } else {
        for root in roots {
            let Some(scope_node) = graph.scope_node(root) else {
                continue;
            };
            let outputs = &graph.output_nodes[root.0];
            let all = Bits::first(outputs.len());
            pending.push_back(scope_node);
            for (i, &output) in outputs.iter().enumerate() {
                graph.nodes[output].required_by = Bits::with(i);
                pending.push_back(output);
            }
            graph.nodes[scope_node].required_by = all;
        }
        let mut queued = vec![false; graph.nodes.len()];
        for &node in &pending {
            queued[node] = true;
        }
        while let Some(node) = pending.pop_front() {
            queued[node] = false;
            let len = graph.nodes[node].dependencies.len();
            for i in 0..len {
                let dependency = graph.nodes[node].dependencies[i];
                if dependency == node {
                    continue;
                }
                let (req, dep) = if node < dependency {
                    let (lo, hi) = graph.nodes.split_at_mut(dependency);
                    (&lo[node].required_by, &mut hi[0].required_by)
                } else {
                    let (lo, hi) = graph.nodes.split_at_mut(node);
                    (&hi[0].required_by, &mut lo[dependency].required_by)
                };
                if dep.add(req) && !queued[dependency] {
                    queued[dependency] = true;
                    pending.push_back(dependency);
                }
            }
        }
        for &scope in &order {
            let Some(scope_node) = graph.scope_node(scope) else {
                continue;
            };
            live.insert(
                scope,
                std::mem::take(&mut graph.nodes[scope_node].required_by),
            );
            let outputs = graph.output_nodes[scope.0]
                .iter()
                .map(|&node| std::mem::take(&mut graph.nodes[node].required_by))
                .collect();
            selections.insert(scope, outputs);
        }
    }
    let mut set_names = HashMap::new();
    for &scope in &order {
        let query = scopes[scope].expression;
        if ast.is(query, Kind::SetOperation) {
            set_names.insert(scope, ast.named_selects(query).map_err(expr_error)?);
        }
    }
    Ok(ProjectionReachability {
        scopes,
        order,
        live,
        selections,
        is_agg,
        group_by_ordinals,
        set_names,
    })
}

/// Makes the nodes of one scope.
fn register(ast: &mut Ast, scopes: &Scopes, graph: &mut Graph, scope: ScopeId) -> Res<()> {
    let query = scopes[scope].expression;
    if ast.is(query, Kind::Select) && ast.is_star(query) {
        return Err(optimize_error(STAR));
    }
    graph.by_expression.insert(query, scope);
    let scope_node = graph.node();
    graph.scope_nodes[scope.0] = Some(scope_node);
    graph.owners.insert(query, scope_node);

    let names = if ast.is(query, Kind::SetOperation) {
        let [left, right] = scopes[scope].set_operation_scopes[..] else {
            return Err(optimize_error("set operation without two operands"));
        };
        let mut names = graph.output_names[left.0].clone();
        if ast.get(query, "by_name").truthy() {
            names.extend(graph.output_names[right.0].iter().cloned());
            let mut seen = FastSet::default();
            names.retain(|name| seen.insert(name.clone()));
        }
        names
    } else {
        selects(ast, query)?
            .into_iter()
            .map(|s| ast.alias_or_name(s).to_owned())
            .collect()
    };
    let outputs: Vec<usize> = names.iter().map(|_| graph.node()).collect();
    for &output in &outputs {
        graph.depend(output, &[scope_node]);
    }
    if ast.is(query, Kind::Select) {
        for (s, &output) in selects(ast, query)?.into_iter().zip(&outputs) {
            graph.owners.insert(s, output);
        }
    }
    graph.output_names[scope.0] = names;
    graph.output_nodes[scope.0] = outputs;
    Ok(())
}

/// Matches the outputs of a set operation to those of its operands, both ways. Returns whether
/// every output has to be kept.
fn connect_set_operation(
    ast: &mut Ast,
    scopes: &Scopes,
    graph: &mut Graph,
    scope: ScopeId,
) -> Res<bool> {
    let query = scopes[scope].expression;
    let [left, right] = scopes[scope].set_operation_scopes[..] else {
        return Err(optimize_error("set operation without two operands"));
    };
    let (Some(scope_node), Some(left_node), Some(right_node)) = (
        graph.scope_node(scope),
        graph.scope_node(left),
        graph.scope_node(right),
    ) else {
        return Err(optimize_error("set operation scope not registered"));
    };
    let branches = [left_node, right_node];
    graph.depend(scope_node, &branches);
    let by_name = ast.get(query, "by_name").truthy();
    // Special modes need other column matching
    let keep_all = ast.get(query, "kind").truthy()
        || ast.get(query, "side").truthy()
        || (by_name && !scopes[scope].outer_columns.is_empty());

    if !by_name && graph.output_nodes[left.0].len() != graph.output_nodes[right.0].len() {
        let base = crate::dialects::Dialect::get_or_raise("")?;
        let sql = base.generate(ast, query, Default::default())?;
        return Err(SqlglotError::Optimize(format!(
            "Invalid set operation due to column mismatch: {sql}."
        )));
    }
    let outputs = graph.output_nodes[scope.0].clone();
    for branch in [left, right] {
        for (i, output) in graph.output_nodes[branch.0].clone().into_iter().enumerate() {
            let targets = match by_name {
                true => graph.outputs_named(scope, &graph.output_names[branch.0][i]),
                false => outputs.get(i).copied().into_iter().collect(),
            };
            for target in targets {
                graph.depend(target, &[output]);
                graph.depend(output, &[target]);
            }
        }
    }
    Ok(keep_all)
}

/// The dependencies of a SELECT on its own projections. Returns whether it aggregates.
fn connect_select(
    ast: &mut Ast,
    graph: &mut Graph,
    scope: ScopeId,
    query: NodeId,
    ordinals: &[(NodeId, NodeId)],
) -> Res<bool> {
    let windows = nodes(ast, query, "windows");
    let implicit = has_implicit_grouping(ast, query);
    let Some(scope_node) = graph.scope_node(scope) else {
        return Ok(false);
    };
    let outputs = graph.output_nodes[scope.0].clone();
    let mut first_aggregate = None;
    let mut non_aggregates = Vec::new();
    let mut has_grouping_key = false;

    for (selection, output) in selects(ast, query)?.into_iter().zip(outputs) {
        let (aggregate, has_column, has_srf) = projection_properties(ast, selection, &windows);
        if aggregate {
            first_aggregate = first_aggregate.or(Some(output));
        } else {
            non_aggregates.push(output);
        }
        has_grouping_key |= implicit && !aggregate && has_column;
        if ordinals.iter().any(|(_, s)| *s == selection) || (implicit && !aggregate) || has_srf {
            graph.depend(scope_node, &[output]);
        }
    }
    if let Some(first) = first_aggregate
        && (!ast.get(query, "group").truthy() || (implicit && !has_grouping_key))
    {
        // Keeping a constant while dropping the last aggregate would turn one row into one per
        // input row. An empty projection list uses MAX(1) when pruning instead.
        for output in non_aggregates {
            graph.depend(output, &[first]);
        }
    }
    Ok(first_aggregate.is_some())
}

/// The dependencies of a scope on the sources it reads.
fn connect_sources(
    ast: &mut Ast,
    scopes: &mut Scopes,
    graph: &mut Graph,
    scope: ScopeId,
) -> Res<()> {
    let Some(scope_node) = graph.scope_node(scope) else {
        return Ok(());
    };
    for (name, reference) in scopes.references(ast, scope) {
        let Some(&Source::Scope(source)) = scopes[scope].sources.get(&name) else {
            continue;
        };
        let source = graph.source_scope(scopes, source);
        if let Some(source_node) = graph.scope_node(source) {
            graph.depend(scope_node, &[source_node]);
        }
        let outputs = graph.output_nodes[source.0].clone();
        let query = scopes[source].expression;
        let first = selects(ast, query)?.first().copied();
        let all = scopes
            .collected(ast, scope)
            .semi_anti_join_tables
            .contains(&name)
            || scopes.collected(ast, scope).scans_all_subscope_columns
            || !scopes.ensure_pivots(ast, scope).is_empty()
            || first.is_some_and(|first| ast.is(first, Kind::QueryTransform));
        if all {
            graph.depend(scope_node, &outputs);
        }
        // Column alias lists bind by position, so keep every projection they name.
        let named = ast.alias_column_names(reference).len().min(outputs.len());
        graph.depend(scope_node, &outputs[..named]);
    }

    // A function can read every column of its input CTE.
    for (table, source) in scopes.table_argument_sources(ast, scope) {
        if let Source::Scope(source) = source {
            let needed = graph.whole(graph.source_scope(scopes, source));
            let owner = graph.owner(ast, table)?;
            graph.depend(owner, &needed);
        }
    }

    for column in scopes.columns(ast, scope)? {
        let table = ast.text(column, "table");
        let key = if table.is_empty() {
            ast.name(column)
        } else {
            table
        };
        if let Some(&Source::Scope(source)) = scopes[scope].sources.get(key) {
            let source = graph.source_scope(scopes, source);
            let needed = match table.is_empty() {
                true => graph.output_nodes[source.0].clone(),
                false => graph.outputs_named(source, ast.name(column)),
            };
            let owner = graph.owner(ast, column)?;
            graph.depend(owner, &needed);
        }
    }

    for column in scopes.collected(ast, scope).table_columns.clone() {
        if let Some(&Source::Scope(source)) = scopes[scope].sources.get(ast.name(column)) {
            let source = graph.source_scope(scopes, source);
            let needed = graph.output_nodes[source.0].clone();
            let owner = graph.owner(ast, column)?;
            graph.depend(owner, &needed);
        }
    }
    Ok(())
}

/// Prunes the analyzed tree to the scopes and projections which root output `root` reaches.
// py: optimizer/pushdown_projections.py::prune_projections
pub fn prune_projections(
    ast: &mut Ast,
    reachability: &ProjectionReachability,
    root: usize,
    remove_ctes: bool,
    mut journal: Option<&mut Journal>,
) -> Res<()> {
    let scopes = &reachability.scopes;
    // Visit parents before their children when removing unused CTEs.
    for &scope in reachability.order.iter().rev() {
        let expression = scopes[scope].expression;
        if !reachability.live[&scope].contains(root) {
            if remove_ctes
                && scopes[scope].scope_type == ScopeType::Cte
                && let Some(cte) = ast[expression].parent
                && ast.is(cte, Kind::CTE)
            {
                let with = ast[cte].parent;
                if let (Some(journal), Some(with)) = (journal.as_deref_mut(), with) {
                    record(journal, ast, with, "expressions");
                }
                ast.pop(cte);
                if let Some(with) = with
                    && ast.expressions(with).is_empty()
                {
                    let parent = ast[with].parent;
                    if let (Some(journal), Some(parent)) = (journal.as_deref_mut(), parent) {
                        record(journal, ast, parent, "with_");
                    }
                    ast.pop(with);
                }
            }
            continue;
        }
        if !ast.is(expression, Kind::Select) {
            continue;
        }
        let current = selects(ast, expression)?;
        let mut subset: Vec<NodeId> = current
            .iter()
            .zip(&reachability.selections[&scope])
            .filter(|(_, roots)| roots.contains(root))
            .map(|(&selection, _)| selection)
            .collect();
        if subset.len() == current.len() {
            continue;
        }
        let ordinals = &reachability.group_by_ordinals[&scope];
        if subset.is_empty() {
            let is_agg = reachability.is_agg[&scope];
            let placeholder = default_selection(ast, is_agg)?;
            let mut ancestor = scope;
            while scopes[ancestor].scope_type == ScopeType::SetOperation
                && let Some(parent) = scopes[ancestor].parent
            {
                ancestor = parent;
                let retained = reachability.set_names.get(&ancestor).and_then(|names| {
                    names
                        .iter()
                        .zip(&reachability.selections[&ancestor])
                        .find(|(_, roots)| roots.contains(root))
                });
                if let Some((name, _)) = retained {
                    // An empty BY NAME arm must contribute NULL under an existing output name.
                    let mut value = ast.create(Kind::Null, []);
                    if is_agg {
                        value = ast.create(Kind::Max, [("this", value.into())]);
                    }
                    ast.set(placeholder, "this", value);
                    let name = ast.to_identifier(Name::Str(name), Some(true), true)?;
                    ast.set(placeholder, "alias", name);
                    break;
                }
            }
            subset = vec![placeholder];
        }
        if let Some(journal) = journal.as_deref_mut() {
            record(journal, ast, expression, "expressions");
        }
        if ordinals.is_empty() {
            ast.set(expression, "expressions", subset);
        } else {
            ast.set(expression, "expressions", subset.clone());
            for &(literal, old) in ordinals {
                if let Some(at) = subset.iter().position(|&s| s == old) {
                    let position = (at + 1).to_string();
                    if ast.text(literal, "this") != position {
                        if let Some(journal) = journal.as_deref_mut() {
                            record(journal, ast, literal, "this");
                        }
                        ast.set(literal, "this", position);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Whether a projection aggregates rows, reads columns, or holds a set returning function.
// py: optimizer/pushdown_projections.py::_projection_properties
fn projection_properties(
    ast: &mut Ast,
    selection: NodeId,
    windows: &[NodeId],
) -> (bool, bool, bool) {
    let returning = [Kind::Anonymous, Kind::UDTF, Kind::ExplodingGenerateSeries];
    let (mut aggregate_or_window, mut has_column, mut has_srf) = (false, false, false);
    for node in walk_in_scope(ast, selection) {
        aggregate_or_window |= ast.is_any(node, &[Kind::AggFunc, Kind::Window]);
        has_column |= ast.is(node, Kind::Column);
        has_srf |= ast.is_any(node, &returning);
    }
    let aggregate = aggregate_or_window && projection_has_aggregate(ast, selection, windows, None);
    (aggregate, has_column, has_srf)
}

// py: optimizer/pushdown_projections.py::_output_column_refs
fn output_column_refs(ast: &Ast, expression: NodeId, scoped: bool) -> Vec<String> {
    let mut refs: Vec<String> = Vec::new();
    for arg in ["order", "sort", "distribute", "cluster"] {
        let Some(node) = ast.child(expression, arg) else {
            continue;
        };
        let found: Vec<NodeId> = match scoped {
            true => walk_in_scope(ast, node),
            false => ast.walk(node, true).collect(),
        };
        for column in found {
            if ast.is(column, Kind::Column) && ast.text(column, "table").is_empty() {
                let name = ast.name(column).to_owned();
                if !refs.contains(&name) {
                    refs.push(name);
                }
            }
        }
    }
    refs
}

// py: optimizer/pushdown_projections.py::_is_self_referencing_cte
fn is_self_referencing_cte(ast: &Ast, query: NodeId) -> bool {
    let Some(cte) = ast[query].parent.filter(|cte| ast.is(*cte, Kind::CTE)) else {
        return false;
    };
    ast[cte]
        .parent
        .is_some_and(|with| ast.is(with, Kind::With) && ast.get(with, "recursive").truthy())
        && ast
            .find_all(query, &[Kind::Table], true)
            .any(|table| ast.text(table, "db").is_empty() && ast.name(table) == ast.alias(cte))
}

/// The selection to use if the selection list is empty.
// py: optimizer/pushdown_projections.py::default_selection
pub fn default_selection(ast: &mut Ast, is_agg: bool) -> Res<NodeId> {
    let mut value = ast.number("1");
    if is_agg {
        value = ast.create(Kind::Max, [("this", value.into())]);
    }
    Ok(ast.alias_(value, Some(Name::Str("_")), None, None, true)?)
}

/// Maps each GROUP BY integer ordinal to its projection, nested grouping constructs included.
// py: optimizer/pushdown_projections.py::_group_by_ordinal_refs
fn group_by_ordinal_refs(ast: &mut Ast, select: NodeId) -> Res<Vec<(NodeId, NodeId)>> {
    let Some(group) = ast.child(select, "group") else {
        return Ok(Vec::new());
    };
    let projections = selects(ast, select)?;
    let constructs = [
        Kind::Cube,
        Kind::GroupingSets,
        Kind::Paren,
        Kind::Rollup,
        Kind::Tuple,
    ];
    let mut refs = Vec::new();
    let mut stack: Vec<NodeId> = ast.iter_expressions(group).rev().collect();
    while let Some(node) = stack.pop() {
        if ast.is_any(node, &constructs) {
            stack.extend(ast.iter_expressions(node).rev());
        } else if ast.is_int(node) && ast.is(node, Kind::Literal) {
            let position = ast.text(node, "this").parse::<usize>().ok();
            let projection = position.and_then(|p| projections.get(p.checked_sub(1)?));
            if let Some(&projection) = projection {
                refs.push((node, projection));
            }
        }
    }
    Ok(refs)
}
