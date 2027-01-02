//! Pushes WHERE and JOIN predicates down into the sources they filter.

use ferrosql_sql::ast::nodes;
use ferrosql_sql::trie::FastMap as HashMap;

use super::helpers::projection_has_aggregate;
use super::normalize::normalized;
use super::scope::{Dict, Scopes, Source, build_scope, expr_error, walk_in_scope};
use super::simplify::Simplifier;
use super::unnest_subqueries::truth;
use crate::ast::{Ast, Kind, NodeId};
use crate::dialects::Dialect;
use crate::dialects::GeneratorClass;
use crate::errors::SqlglotError;

type Res<T> = Result<T, SqlglotError>;
type Sources = Dict<(NodeId, Source)>;

struct AliasEntry {
    replacement: Option<NodeId>,
    unsafe_to_push: bool,
}

struct SelectInfo {
    has_blocking_window: bool,
    aliases: HashMap<String, AliasEntry>,
    is_scalar_aggregate: Option<bool>,
}

/// What the pushdown reads beside the tree.
struct Context<'a> {
    scopes: &'a Scopes,
    ref_count: &'a std::collections::HashMap<Source, usize>,
    simplifier: &'a Simplifier<'a>,
    cache: &'a std::cell::RefCell<HashMap<NodeId, SelectInfo>>,
}

/// Moves predicates into the FROM and JOIN clauses they filter.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::pushdown_predicates::pushdown_predicates;
///
/// let dialect = Dialect::get_or_raise("")?;
/// let sql = "SELECT y.a AS a FROM (SELECT x.a AS a FROM x AS x) AS y WHERE y.a = 1";
/// let (mut ast, root) = dialect.parse_one(sql, Default::default())?;
/// let root = pushdown_predicates(&mut ast, root, &dialect)?;
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT y.a AS a FROM (SELECT x.a AS a FROM x AS x WHERE x.a = 1) AS y WHERE TRUE");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/pushdown_predicates.py::pushdown_predicates
pub fn pushdown_predicates(ast: &mut Ast, expression: NodeId, dialect: &Dialect) -> Res<NodeId> {
    let Some((mut scopes, root)) = build_scope(ast, expression)? else {
        return Ok(expression);
    };
    // Athena, Presto and Trino don't support inner joins whose right side is an UNNEST
    let lineage = dialect.data.generator.lineage();
    let unnest_requires_cross_join = lineage.contains(&GeneratorClass::Presto);
    let ref_count = scopes.ref_count(ast, root)?;
    let mut simplifier = Simplifier::new(dialect, true);
    simplifier.moves_constants = false;
    let cache = std::cell::RefCell::new(HashMap::default());
    for scope in scopes.traverse(root).into_iter().rev() {
        let select = scopes[scope].expression;
        let where_ = ast.child(select, "where");
        let joins = nodes(ast, select, "joins");
        // Filtering join inputs can change which rows these joins pair or select.
        let is_pairing_join = |join: NodeId| {
            let method = ast.text(join, "method");
            let kind = ast.text(join, "kind");
            method.eq_ignore_ascii_case("ASOF")
                || method.eq_ignore_ascii_case("POSITIONAL")
                || kind.eq_ignore_ascii_case("ASOF")
                || kind.eq_ignore_ascii_case("ANY")
                || kind.eq_ignore_ascii_case("PASTE")
                || ast.get(join, "nearest").truthy()
        };
        let mut pairing = joins.iter().copied().any(is_pairing_join);
        if !pairing
            && let Some(from_this) = ast
                .child(select, "from_")
                .and_then(|f| ast.child(f, "this"))
            && ast.get(from_this, "joins").truthy()
        {
            pairing = has_nested_pairing_join(ast, from_this, &is_pairing_join);
        }
        if !pairing {
            for &join in &joins {
                if let Some(join_this) = ast.child(join, "this")
                    && ast.get(join_this, "joins").truthy()
                    && has_nested_pairing_join(ast, join_this, &is_pairing_join)
                {
                    pairing = true;
                    break;
                }
            }
        }
        if pairing {
            continue;
        }
        if let Some(where_) = where_ {
            let selected = scopes.ensure_selected_sources(ast, scope)?;
            let mut positions: HashMap<String, isize> = HashMap::default();
            // A RIGHT or FULL join can supply unmatched rows for everything to its left.
            let last_null_extending = joins
                .iter()
                .rposition(|&join| {
                    let side = ast.text(join, "side");
                    side.eq_ignore_ascii_case("RIGHT") || side.eq_ignore_ascii_case("FULL")
                })
                .map_or(-1, |at| at as isize);
            let mut allowed = true;
            let mut reachable = Sources::default();
            for (name, (node, source)) in &selected.0 {
                let Some(parent) = ast.find_ancestor(*node, &[Kind::Join, Kind::From]) else {
                    continue;
                };
                let direct = ast[parent].parent == Some(select);
                let position = if ast.is(parent, Kind::Join) {
                    if ast.is(*node, Kind::Unnest) && unnest_requires_cross_join {
                        allowed = false;
                        break;
                    }
                    ast[parent].index.filter(|_| direct).map(|at| at as isize)
                } else {
                    direct.then_some(-1)
                };
                // Only direct joins have a position in this select.
                let Some(position) = position else {
                    continue;
                };
                positions.insert(name.clone(), position);
                if position >= last_null_extending
                    && !has_nested_right_or_full_join(ast, ast.child(parent, "this"))
                {
                    reachable.set(name, (*node, *source));
                }
            }
            if allowed {
                let context = Context {
                    scopes: &scopes,
                    ref_count: &ref_count,
                    simplifier: &simplifier,
                    cache: &cache,
                };
                let condition = ast.child(where_, "this");
                pushdown(ast, &context, condition, &reachable, Some(&positions))?;
            }
        }
        // Joins only push down into themselves
        for join in joins {
            let on = ast.child(join, "on");
            let side = ast.text(join, "side");
            if on.is_none()
                || side.eq_ignore_ascii_case("RIGHT")
                || side.eq_ignore_ascii_case("FULL")
            {
                continue;
            }
            let name = ast.alias_or_name(join).to_owned();
            let selected = scopes.ensure_selected_sources(ast, scope)?;
            let Some(&entry) = selected.get(&name) else {
                continue;
            };
            let mut sources = Sources::default();
            sources.set(&name, entry);
            let context = Context {
                scopes: &scopes,
                ref_count: &ref_count,
                simplifier: &simplifier,
                cache: &cache,
            };
            pushdown(ast, &context, on, &sources, None)?;
        }
    }
    Ok(expression)
}

// py: optimizer/pushdown_predicates.py::_has_nested_right_or_full_join
fn has_nested_right_or_full_join(ast: &Ast, mut source: Option<NodeId>) -> bool {
    // Parenthesized joins attach to the leftmost table or a wrapper, not the outer SELECT.
    while let Some(node) =
        source.filter(|node| ast.is_any(*node, &[Kind::Subquery, Kind::Table, Kind::Final]))
    {
        let nested = nodes(ast, node, "joins").into_iter().any(|join| {
            let side = ast.text(join, "side");
            side.eq_ignore_ascii_case("RIGHT") || side.eq_ignore_ascii_case("FULL")
        });
        if nested {
            return true;
        }
        source = ast.child(node, "this");
    }
    false
}

fn has_nested_pairing_join(ast: &Ast, root: NodeId, is_pairing: &impl Fn(NodeId) -> bool) -> bool {
    for node in walk_in_scope(ast, root) {
        if ast.is(node, Kind::Join) && is_pairing(node) {
            return true;
        }
    }
    false
}

// py: optimizer/pushdown_predicates.py::pushdown
fn pushdown(
    ast: &mut Ast,
    context: &Context<'_>,
    condition: Option<NodeId>,
    sources: &Sources,
    positions: Option<&HashMap<String, isize>>,
) -> Res<()> {
    let Some(condition) = condition else {
        return Ok(());
    };
    let simple = context.simplifier.simplify(ast, condition, false, false)?;
    ast.replace(condition, simple);
    let cnf_like = normalized(ast, simple, false) || !normalized(ast, simple, true);
    let connector = if cnf_like { Kind::And } else { Kind::Or };
    let predicates: Vec<NodeId> = match ast.is(simple, connector) {
        true => ast.flatten(simple, true).collect(),
        false => vec![simple],
    };
    match cnf_like {
        true => pushdown_cnf(ast, context, &predicates, sources, positions),
        false => pushdown_dnf(ast, context, &predicates, sources, positions),
    }
}

/// Whether every table other than `name` which `predicate` reads precedes `name`.
fn precedes(
    ast: &Ast,
    predicate: NodeId,
    name: &str,
    positions: &HashMap<String, isize>,
) -> Res<bool> {
    let this = positions
        .get(name)
        .ok_or_else(|| SqlglotError::Value(format!("'{name}'")))?;
    Ok(ast
        .column_table_names(predicate, name)
        .iter()
        .all(|table| positions.get(*table).is_some_and(|at| at < this)))
}

/// `replace_aliases` of `predicate`, then `having` or `where` of `select`.
fn filter(ast: &mut Ast, context: &Context<'_>, select: NodeId, predicate: NodeId) -> Res<()> {
    ensure_select_info(ast, context, select)?;
    let inner = replace_aliases_cached(ast, context, select, predicate)?;
    let cached_agg = context
        .cache
        .borrow()
        .get(&select)
        .and_then(|info| info.is_scalar_aggregate);
    let scalar = match cached_agg {
        Some(scalar) => scalar,
        None => {
            let scalar = is_scalar_aggregate(ast, select)?;
            if let Some(info) = context.cache.borrow_mut().get_mut(&select) {
                info.is_scalar_aggregate = Some(scalar);
            }
            scalar
        }
    };
    if scalar {
        ast.having(select, &[inner], true, false)?;
    } else {
        ast.where_(select, &[inner], true, false)?;
    }
    Ok(())
}

/// Predicates in CNF like form can each be replaced in the parent.
// py: optimizer/pushdown_predicates.py::pushdown_cnf
fn pushdown_cnf(
    ast: &mut Ast,
    context: &Context<'_>,
    predicates: &[NodeId],
    sources: &Sources,
    positions: Option<&HashMap<String, isize>>,
) -> Res<()> {
    for &predicate in predicates {
        for (name, node) in nodes_for_predicate(ast, context, predicate, sources)? {
            if ast.is(node, Kind::Join)
                && let Some(positions) = positions
                // Only push if every other referenced source precedes this join.
                && precedes(ast, predicate, &name, positions)?
            {
                let replacement = truth(ast);
                ast.replace(predicate, replacement);
                ast.on(node, &[predicate], true, false)?;
                break;
            }
            if ast.is(node, Kind::Select) {
                let replacement = truth(ast);
                ast.replace(predicate, replacement);
                filter(ast, context, node, predicate)?;
            }
        }
    }
    Ok(())
}

/// Predicates in DNF form: only the conditions of every block move down, and they stay where
/// they are too.
// py: optimizer/pushdown_predicates.py::pushdown_dnf
fn pushdown_dnf(
    ast: &mut Ast,
    context: &Context<'_>,
    predicates: &[NodeId],
    sources: &Sources,
    positions: Option<&HashMap<String, isize>>,
) -> Res<()> {
    let mut tables: Vec<String> = Vec::new();
    for (i, &predicate) in predicates.iter().enumerate() {
        let found = ast.column_table_names(predicate, "");
        if i == 0 {
            tables = found.into_iter().map(str::to_owned).collect();
        } else {
            tables.retain(|table| found.contains(&table.as_str()));
        }
        if tables.is_empty() {
            break;
        }
    }
    tables.sort();
    if tables.is_empty() {
        return Ok(());
    }
    let mut pred_nodes: Vec<Vec<(String, NodeId)>> = Vec::with_capacity(predicates.len());
    for &predicate in predicates {
        pred_nodes.push(nodes_for_predicate(ast, context, predicate, sources)?);
    }
    for table in tables {
        let mut table_node = None;
        let mut condition = None;
        let mut incomplete = false;
        for (&predicate, found) in predicates.iter().zip(&pred_nodes) {
            // An arm that can't be pushed would leave an incomplete OR: skip this table
            let Some(&(_, node)) = found.iter().find(|(name, _)| *name == table) else {
                incomplete = true;
                break;
            };
            table_node = Some(node);
            condition = Some(match condition {
                Some(condition) => ast.or_(&[condition, predicate], true, true)?,
                None => predicate,
            });
        }
        let (Some(node), Some(predicate), false) = (table_node, condition, incomplete) else {
            continue;
        };
        if ast.is(node, Kind::Join) {
            if let Some(positions) = positions
                && !precedes(ast, predicate, &table, positions)?
            {
                continue;
            }
            ast.on(node, &[predicate], true, false)?;
        } else if ast.is(node, Kind::Select) {
            filter(ast, context, node, predicate)?;
        }
    }
    Ok(())
}

// py: optimizer/pushdown_predicates.py::nodes_for_predicate
fn nodes_for_predicate(
    ast: &mut Ast,
    context: &Context<'_>,
    predicate: NodeId,
    sources: &Sources,
) -> Res<Vec<(String, NodeId)>> {
    let mut found: Vec<(String, NodeId)> = Vec::new();
    let columns: Vec<NodeId> = ast.find_all(predicate, &[Kind::Column], true).collect();
    let mut single_table: Option<&str> = None;
    let mut multi = false;
    for &column in &columns {
        let table = ast.text(column, "table");
        if table.is_empty() {
            continue;
        }
        match single_table {
            None => single_table = Some(table),
            Some(prev) if prev == table => {}
            Some(_) => {
                multi = true;
                break;
            }
        }
    }
    let tables: Vec<String> = if multi {
        let mut all: Vec<String> = columns
            .iter()
            .map(|&column| ast.text(column, "table").to_owned())
            .filter(|table| !table.is_empty())
            .collect();
        all.sort();
        all.dedup();
        all
    } else if let Some(only) = single_table {
        vec![only.to_owned()]
    } else {
        Vec::new()
    };
    let where_condition = ast
        .find_ancestor(predicate, &[Kind::Join, Kind::Where])
        .is_some_and(|node| ast.is(node, Kind::Where));
    for table in &tables {
        let Some(&(node, source)) = sources.get(table) else {
            continue;
        };
        let mut node = Some(node);
        // In a WHERE, push into the root join or from
        if where_condition {
            node = node.and_then(|node| ast.find_ancestor(node, &[Kind::Join, Kind::From]));
        }
        // A node can reference a CTE which should be pushed down
        if node.is_some_and(|node| ast.is(node, Kind::From))
            && let Source::Scope(scope) = source
        {
            let Some(parent) = context.scopes[scope].parent else {
                return Err(SqlglotError::Value("Source node has no parent".to_owned()));
            };
            let with = ast.child(context.scopes[parent].expression, "with_");
            if with.is_some_and(|with| ast.recursive(with)) {
                return Ok(Vec::new());
            }
            node = Some(context.scopes[scope].expression);
        }
        if let Some(join) = node.filter(|node| ast.is(*node, Kind::Join)) {
            let side = ast.text(join, "side");
            if side.is_empty() {
                found.push((table.clone(), join));
            } else {
                // A right join preserves its own source, so a WHERE predicate on it can only
                // be pushed into that source
                let Source::Scope(scope) = source else {
                    return Ok(Vec::new());
                };
                if !side.eq_ignore_ascii_case("RIGHT") {
                    return Ok(Vec::new());
                }
                node = Some(context.scopes[scope].expression);
            }
        }
        let Some(select) = node.filter(|node| ast.is(*node, Kind::Select) && tables.len() == 1)
        else {
            continue;
        };
        let distinct_on = ast
            .child(select, "distinct")
            .is_some_and(|distinct| ast.get(distinct, "on").truthy());
        // Not into selects referenced in several places, nor past clauses which select rows
        if !ast.get(select, "group").truthy()
            && context.ref_count.get(&source).copied().unwrap_or(0) < 2
            && !ast.get(select, "limit").truthy()
            && !ast.get(select, "offset").truthy()
            && !ast.get(select, "qualify").truthy()
            && !distinct_on
            && !captures(ast, select, predicate, table)?
            && projections_allow_pushdown(ast, context, select, &columns)?
        {
            match found.iter_mut().find(|(name, _)| name == table) {
                Some(entry) => entry.1 = select,
                None => found.push((table.clone(), select)),
            }
        }
    }
    Ok(found)
}

/// Whether a subquery of `predicate` would capture a name once `predicate` moves into `select`:
/// it declares `table` or a table `select` reads, or it has an unqualified column (sqlglot #9712).
fn captures(ast: &mut Ast, select: NodeId, predicate: NodeId, table: &str) -> Res<bool> {
    if ast.find(predicate, &[Kind::Query], true).is_none() {
        return Ok(false);
    }
    let mut read: Vec<String> = vec![table.to_owned()];
    for projection in ast.selects(select).map_err(expr_error)? {
        let columns = ast.find_all(projection, &[Kind::Column], true);
        read.extend(columns.map(|column| ast.text(column, "table").to_owned()));
    }
    let shadows = ast.walk(predicate, true).any(|node| {
        (ast.is(node, Kind::Table) || ast.is(node, Kind::TableAlias))
            && read.iter().any(|name| name == ast.alias_or_name(node))
    });
    let unqualified = ast.find_all(predicate, &[Kind::Query], true).any(|query| {
        ast.find_all(query, &[Kind::Column], true)
            .any(|column| ast.text(column, "table").is_empty())
    });
    Ok(shadows || unqualified)
}

fn ensure_select_info(ast: &mut Ast, context: &Context<'_>, select: NodeId) -> Res<()> {
    if context.cache.borrow().contains_key(&select) {
        return Ok(());
    }
    let windowed = [
        Kind::Window,
        Kind::Anonymous,
        Kind::UDTF,
        Kind::ExplodingGenerateSeries,
    ];
    let volatile = [Kind::Rand, Kind::Randn, Kind::Uuid];
    let mut has_blocking_window = false;
    let mut aliases: HashMap<String, AliasEntry> = HashMap::default();
    for projection in ast.selects(select).map_err(expr_error)? {
        let is_alias = ast.is(projection, Kind::Alias);
        let replacement = if is_alias {
            ast.child(projection, "this")
        } else {
            Some(projection)
        };
        let is_plain_col = replacement.is_some_and(|r| ast[r].kind == Kind::Column);
        let is_volatile = if is_plain_col {
            false
        } else {
            let nodes = walk_in_scope(ast, projection);
            if nodes.iter().any(|&node| ast.is_any(node, &windowed)) {
                has_blocking_window = true;
                break;
            }
            ast.find(projection, &volatile, true).is_some()
        };
        let name = if is_alias {
            ast.alias(projection).to_owned()
        } else {
            ast.name(projection).to_owned()
        };
        match aliases.get_mut(&name) {
            Some(entry) => {
                if let Some(target) = replacement {
                    entry.replacement = Some(target);
                }
                entry.unsafe_to_push = true;
            }
            None => {
                aliases.insert(
                    name,
                    AliasEntry {
                        replacement,
                        unsafe_to_push: is_volatile,
                    },
                );
            }
        }
    }
    if !has_blocking_window {
        // A window in ORDER BY ranks the rows before the filter, which decides what LIMIT keeps.
        let ranked = [Kind::Window, Kind::UDTF, Kind::ExplodingGenerateSeries];
        has_blocking_window = ast.child(select, "order").is_some_and(|order| {
            let nodes = walk_in_scope(ast, order);
            nodes.iter().any(|&node| ast.is_any(node, &ranked))
        });
    }
    context.cache.borrow_mut().insert(
        select,
        SelectInfo {
            has_blocking_window,
            aliases,
            is_scalar_aggregate: None,
        },
    );
    Ok(())
}

// py: optimizer/pushdown_predicates.py::_projections_allow_pushdown
fn projections_allow_pushdown(
    ast: &mut Ast,
    context: &Context<'_>,
    select: NodeId,
    columns: &[NodeId],
) -> Res<bool> {
    ensure_select_info(ast, context, select)?;
    let cache = context.cache.borrow();
    let Some(info) = cache.get(&select) else {
        return Ok(false);
    };
    if info.has_blocking_window {
        return Ok(false);
    }
    Ok(!columns.iter().any(|&column| {
        info.aliases
            .get(ast.name(column))
            .is_some_and(|entry| entry.unsafe_to_push)
    }))
}

// py: optimizer/pushdown_predicates.py::_is_scalar_aggregate
fn is_scalar_aggregate(ast: &mut Ast, select: NodeId) -> Res<bool> {
    if ast.get(select, "having").truthy() {
        return Ok(true);
    }
    let windows = nodes(ast, select, "windows");
    for projection in ast.selects(select).map_err(expr_error)? {
        if ast[projection].kind == Kind::Column
            || (ast[projection].kind == Kind::Alias
                && ast
                    .child(projection, "this")
                    .is_some_and(|t| ast[t].kind == Kind::Column))
        {
            continue;
        }
        if projection_has_aggregate(ast, projection, &windows, None) {
            return Ok(true);
        }
    }
    Ok(match ast.child(select, "order") {
        Some(order) => projection_has_aggregate(ast, order, &windows, None),
        None => false,
    })
}

// py: optimizer/pushdown_predicates.py::replace_aliases
fn replace_aliases_cached(
    ast: &mut Ast,
    context: &Context<'_>,
    source: NodeId,
    predicate: NodeId,
) -> Res<NodeId> {
    let operators = [Kind::Binary, Kind::Unary, Kind::Predicate];
    let copy = ast.copy(predicate);
    let cache = context.cache.borrow();
    let Some(info) = cache.get(&source) else {
        return Ok(copy);
    };
    let result = ast.transform(copy, |ast, node| {
        if !ast.is(node, Kind::Column) {
            return node.into();
        }
        let Some(&aliased) = info
            .aliases
            .get(ast.name(node))
            .and_then(|entry| entry.replacement.as_ref())
        else {
            return node.into();
        };
        let mut replaced = ast.copy(aliased);
        if ast.is_any(replaced, &operators)
            && ast[node]
                .parent
                .is_some_and(|parent| ast.is_any(parent, &operators))
        {
            replaced = ast.paren(replaced, false);
        }
        replaced.into()
    });
    result
        .as_node()
        .ok_or_else(|| SqlglotError::Value("predicate was removed".to_owned()))
}
