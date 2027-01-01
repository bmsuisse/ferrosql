//! Tree rewrites that dialects and generators use.
//! A transform rewrites the tree and returns the node that takes the place of its input.
//! [`preprocess`] chains them into a `TRANSFORMS` entry.

use crate::ast::nodes;
use crate::ast::{Ast, DType, Kind, NodeId, Value, Walk};
use crate::dialects::helpers::{self, TEMPORAL_TYPES, maybe_parse};
use crate::dialects::{Dialect, Entry, GeneratorClass};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, JoinOptions, Name};
use crate::generator::{Generator, Sql, SqlFn};
use crate::helper::{find_new_name, name_sequence};
use crate::optimizer::normalize::{MAX_DISTANCE, normalize, normalized};
use crate::optimizer::scope::traverse_scope;
pub use crate::optimizer::scope::{find_all_in_scope, find_in_scope, source_names, walk_in_scope};
use crate::parser::ParserOptions;
use std::collections::{HashSet, VecDeque};

type Res<T = NodeId> = Result<T, SqlglotError>;

/// One step of a `preprocess` chain.
pub type Transform = fn(&mut Ast, NodeId) -> Res;

// py: transforms.py::preprocess
/// Runs `transforms` in order and generates the result with `generator`.
pub fn preprocess(
    g: &mut Generator,
    id: NodeId,
    transforms: &[Transform],
    generator: Option<SqlFn>,
) -> Sql {
    ferrosql_base::helper::maybe_grow(|| {
        let original = g.ast[id].kind;
        let mut expression = id;
        for transform in transforms {
            match transform(&mut g.ast, expression) {
                Ok(next) => expression = next,
                Err(SqlglotError::Unsupported(message)) => {
                    g.unsupported(&message)?;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if g.ast[expression].meta.contains_key(UNMOVED_ORDER) {
            g.unsupported(
                "ORDER BY and LIMIT stay before the filter of the emulated QUALIFY or DISTINCT ON",
            )?;
        }
        if let Some(generator) = generator {
            return generator(g, expression);
        }
        if let Some(sql) = g.method_sql(expression) {
            return sql;
        }
        let kind = g.ast[expression].kind;
        let entry = g.class.entry(|flags| flags.transforms, &kind);
        let info = kind.info();
        if matches!(entry, None | Some(Entry::Null)) {
            return Err(SqlglotError::Value(format!(
                "Unsupported expression type {}.",
                info.name
            )));
        }
        if kind != original {
            return g.dispatch(expression);
        }
        if g.ast.is(expression, Kind::Func) {
            return g.function_fallback_sql(expression);
        }
        Err(SqlglotError::Value(format!(
            "Expr type {} requires a _sql method in order to be transformed.",
            info.name
        )))
    })
}

/// The `TRANSFORMS` entries built from this module's transforms alone; a dialect's own entry wins.
pub(crate) fn composed(class: GeneratorClass, kind: Kind) -> Option<SqlFn> {
    use GeneratorClass as C;
    macro_rules! chain {
        ($($transform:expr),+) => {{
            let sql: SqlFn = |g, id| preprocess(g, id, &[$($transform),+], None);
            sql
        }};
    }
    Some(match (class, kind) {
        // py: generators/databricks.py::DatabricksGenerator.TRANSFORMS
        (C::Databricks, Kind::Select) => chain!(eliminate_distinct_on, any_to_exists),
        // py: generators/drill.py::DrillGenerator.TRANSFORMS
        // py: generators/teradata.py::TeradataGenerator.TRANSFORMS
        (C::Drill | C::Teradata, Kind::Select) => {
            chain!(eliminate_distinct_on, eliminate_semi_and_anti_joins)
        }
        // py: generators/hive.py::HiveGenerator.TRANSFORMS
        (C::Hive, Kind::Select) => chain!(
            eliminate_qualify,
            eliminate_distinct_on,
            |ast, id| unnest_to_explode(ast, id, false),
            any_to_exists
        ),
        // py: generators/mysql.py::MySQLGenerator.TRANSFORMS
        (C::MySQL, Kind::Select) => chain!(
            eliminate_distinct_on,
            eliminate_semi_and_anti_joins,
            eliminate_qualify,
            eliminate_full_outer_join,
            unnest_generate_date_array_using_recursive_cte
        ),
        // py: generators/postgres.py::PostgresGenerator.TRANSFORMS
        (C::Postgres, Kind::Select) => {
            chain!(eliminate_semi_and_anti_joins, eliminate_qualify)
        }
        // py: generators/redshift.py::RedshiftGenerator.TRANSFORMS
        (C::Redshift, Kind::Select) => chain!(
            |ast, id| eliminate_window_clause(ast, id, None),
            eliminate_distinct_on,
            eliminate_semi_and_anti_joins,
            unqualify_unnest,
            unnest_generate_date_array_using_recursive_cte
        ),
        // py: generators/spark2.py::Spark2Generator.TRANSFORMS
        (C::Spark2, Kind::Select) => chain!(
            eliminate_qualify,
            eliminate_distinct_on,
            |ast, id| unnest_to_explode(ast, id, true),
            any_to_exists
        ),
        // py: generators/tsql.py::TSQLGenerator.TRANSFORMS
        (C::TSQL, Kind::Select) => chain!(
            eliminate_distinct_on,
            eliminate_semi_and_anti_joins,
            eliminate_qualify,
            unnest_generate_date_array_using_recursive_cte
        ),
        _ => return None,
    })
}

fn literal(ast: &mut Ast, number: i64) -> NodeId {
    ast.number(&number.to_string())
}

fn column(ast: &mut Ast, name: &str) -> NodeId {
    let this = ast.identifier(name, None);
    make!(ast, Kind::Column, this)
}

fn qualified(ast: &mut Ast, col: Name, table: Name) -> Res {
    Ok(ast.column(col, [Some(table), None, None], &[], None, true)?)
}

fn binop(ast: &mut Ast, left: NodeId, kind: Kind, right: NodeId) -> NodeId {
    ast.binop(left, kind, &Convert::Node(right), false)
}

fn select(ast: &mut Ast, expressions: &[NodeId]) -> Res {
    let select = make!(ast, Kind::Select);
    Ok(ast.query_select(select, expressions, true, false)?)
}

fn alias(ast: &mut Ast, expression: NodeId, name: &str) -> Res {
    Ok(ast.alias_(expression, Some(Name::Str(name)), None, None, true)?)
}

fn table_alias(ast: &mut Ast, expression: NodeId, name: &str, columns: &[Name]) -> Res {
    Ok(ast.alias_(expression, Some(Name::Str(name)), Some(columns), None, true)?)
}

fn cast(ast: &mut Ast, expression: NodeId, to: DType) -> Res {
    let cast = ast.cast(expression, &Value::DType(to), &[], true)?;
    if let Some(to) = ast.child(cast, "to") {
        ast.set(to, "nested", false);
    }
    Ok(cast)
}

fn cross_join(ast: &mut Ast, query: NodeId, expression: NodeId) -> Res {
    let join = JoinOptions::default();
    Ok(ast.join(query, expression, join, true, false)?)
}

/// Joins `source` to the query, or selects from it when there is no FROM yet.
fn add_source(ast: &mut Ast, query: NodeId, source: NodeId) -> Res<()> {
    if ast.get(query, "from_").truthy() {
        cross_join(ast, query, source)?;
    } else {
        ast.from_(query, source, false);
    }
    Ok(())
}

fn named_table(ast: &mut Ast, name: &str) -> NodeId {
    let this = ast.identifier(name, None);
    make!(ast, Kind::Table, this)
}

// py: transforms.py::unnest_generate_date_array_using_recursive_cte
pub fn unnest_generate_date_array_using_recursive_cte(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let mut recursive_ctes = Vec::new();
    let unnests: Vec<_> = ast.find_all(expression, &[Kind::Unnest], true).collect();
    for unnest in unnests {
        let in_source = ast[unnest]
            .parent
            .is_some_and(|parent| ast.is_any(parent, &[Kind::From, Kind::Join]));
        let [Value::Node(dates)] = *ast.expressions(unnest) else {
            continue;
        };
        if !in_source || !ast.is(dates, Kind::GenerateDateArray) {
            continue;
        }
        let (Some(start), Some(end), Some(step)) = (
            ast.child(dates, "start"),
            ast.child(dates, "end"),
            ast.child(dates, "step"),
        ) else {
            continue;
        };
        if !ast.is(step, Kind::Interval) {
            continue;
        }
        let table = ast
            .child(unnest, "alias")
            .filter(|alias| ast.is(*alias, Kind::TableAlias));
        let column_name = match table {
            Some(alias) => {
                let first = ast.get(alias, "columns").items().first();
                let first = first
                    .and_then(Value::as_node)
                    .ok_or_else(|| SqlglotError::Value("list index out of range".to_owned()))?;
                Name::Node(first)
            }
            None => Name::Str("date_value"),
        };
        let start = cast(ast, start, DType::DATE)?;
        let amount = ast.name(step).to_owned();
        let amount = ast.number(&amount);
        let unit = ast.get(step, "unit").clone();
        let date = match column_name {
            Name::Str(name) => column(ast, name),
            // an alias column stays the identifier it is
            Name::Node(id) => ast.copy(id),
        };
        let date_add = make!(ast, Kind::DateAdd, this = date, expression = amount, unit);
        let cast_date_add = cast(ast, date_add, DType::DATE)?;
        let count = recursive_ctes.len();
        let cte_name = match count {
            0 => "_generated_dates".to_owned(),
            _ => format!("_generated_dates_{count}"),
        };
        let first = ast.alias_(start, Some(column_name), None, None, true)?;
        let base_query = select(ast, &[first])?;
        let recursive_query = select(ast, &[cast_date_add])?;
        let source = named_table(ast, &cte_name);
        ast.from_(recursive_query, source, false);
        let limit = cast(ast, end, DType::DATE)?;
        let condition = binop(ast, cast_date_add, Kind::LTE, limit);
        ast.where_(recursive_query, &[condition], true, false)?;
        let cte_query =
            ast.set_operation(Kind::Union, &[base_query, recursive_query], false, true)?;
        let date = match column_name {
            Name::Str(name) => column(ast, name),
            // an alias column stays the identifier it is
            Name::Node(id) => ast.copy(id),
        };
        let generated = select(ast, &[date])?;
        let source = named_table(ast, &cte_name);
        ast.from_(generated, source, false);
        let subquery = ast.subquery(generated, Some(Name::Str(&cte_name)), true)?;
        ast.replace(unnest, subquery);
        let cte = make!(ast, Kind::CTE, this = cte_query);
        recursive_ctes.push(table_alias(ast, cte, &cte_name, &[column_name])?);
    }
    if !recursive_ctes.is_empty() {
        let with = match ast.child(expression, "with_") {
            Some(with) => with,
            None => make!(ast, Kind::With),
        };
        ast.set(with, "recursive", true);
        recursive_ctes.extend(nodes(ast, with, "expressions"));
        ast.set(with, "expressions", recursive_ctes);
        ast.set(expression, "with_", with);
    }
    Ok(expression)
}

/// Unnests GENERATE_SERIES or SEQUENCE table references.
// py: transforms.py::unnest_generate_series
pub fn unnest_generate_series(ast: &mut Ast, expression: NodeId) -> Res {
    let this = ast.child(expression, "this");
    let Some(this) = this.filter(|this| ast.is(*this, Kind::GenerateSeries)) else {
        return Ok(expression);
    };
    if !ast.is(expression, Kind::Table) {
        return Ok(expression);
    }
    let unnest = make!(ast, Kind::Unnest, expressions = vec![this]);
    // `range(3) AS t(i)` names its column; sqlglot drops `i` (docs/fixes.md)
    if let Some(alias) = ast.child(expression, "alias")
        && ast.get(alias, "columns").items().len() == 1
        && !reads_column(ast, expression, ast.alias(expression))
    {
        ast.set(unnest, "alias", alias);
        return Ok(unnest);
    }
    let name = ast.alias(expression).to_owned();
    if name.is_empty() {
        return Ok(unnest);
    }
    let columns = [Name::Str(&name)];
    Ok(ast.alias_(unnest, Some(Name::Str("_u")), Some(&columns), None, false)?)
}

/// Whether the statement around `id` reads a column `name`: PostgreSQL's `g` for `AS g(i)`.
fn reads_column(ast: &Ast, mut id: NodeId, name: &str) -> bool {
    while let Some(parent) = ast[id].parent {
        id = parent;
    }
    // `optimize` turns a whole-row read into a `TableColumn`
    ast.walk(id, true).any(|node| {
        (ast.is(node, Kind::Column) || ast.is(node, Kind::TableColumn))
            && ast.name(node).eq_ignore_ascii_case(name)
    })
}

/// Converts SELECT DISTINCT ON into a subquery with a window function.
// py: transforms.py::eliminate_distinct_on
pub fn eliminate_distinct_on(ast: &mut Ast, expression: NodeId) -> Res {
    let distinct = ast.child(expression, "distinct");
    let on = distinct.and_then(|distinct| ast.child(distinct, "on"));
    let (Some(distinct), Some(on)) = (distinct, on) else {
        return Ok(expression);
    };
    if !ast.is(expression, Kind::Select) || !ast.is(on, Kind::Tuple) {
        return Ok(expression);
    }
    // `QUALIFY` filters the rows of which `DISTINCT ON` picks one: a query around it picks
    // a window cannot hold another: where a key is or names one, a query below computes it
    let outputs = nodes(ast, expression, "expressions");
    let mut keys = nodes(ast, on, "expressions");
    if let Some(order) = ast.child(expression, "order") {
        let ordered = nodes(ast, order, "expressions").into_iter();
        keys.extend(ordered.filter_map(|ordered| ast.child(ordered, "this")));
    }
    // under a star the hidden sort columns of that query would come out, so not there
    let windowed = !outputs.iter().any(|&output| ast.is_star(output))
        && keys.into_iter().any(|key| {
            let read = output_read(ast, key, &outputs);
            ast.find(read, &[Kind::Window], true).is_some()
        });
    if windowed || ast.get(expression, "qualify").truthy() {
        let selects = nodes(ast, expression, "expressions");
        let selects = named_outputs(ast, &selects, String::new())?;
        let outer = select(ast, &selects)?;
        let outputs = nodes(ast, expression, "expressions");
        ast.pop(distinct);
        ast.set(outer, "distinct", distinct);
        if order_outside(ast, expression, outer, &outputs, true)?
            && let Some(order) = ast.child(expression, "order")
        {
            ast.pop(order);
        }
        let subquery = ast.subquery(expression, Some(Name::Str("_t")), false)?;
        ast.from_(outer, subquery, false);
        return eliminate_distinct_on(ast, outer);
    }
    let window_alias = find_new_name(&ast.named_selects(expression)?, "_row_number");
    ast.pop(distinct);
    let outputs = nodes(ast, expression, "expressions");
    let on_keys = nodes(ast, on, "expressions");
    // A sort by a key of `DISTINCT ON` is a sort of the result, which no test of sqlglot's leaves out
    let grouped = ast.child(expression, "order").is_some_and(|order| {
        nodes(ast, order, "expressions").into_iter().any(|ordered| {
            ast.child(ordered, "this")
                .is_some_and(|key| on_keys.iter().any(|&on| ast.eq(on, key)))
        })
    });
    let distinct_cols: Vec<_> = on_keys
        .iter()
        .map(|&key| output_read(ast, key, &outputs))
        .collect();
    let row_number = make!(ast, Kind::RowNumber);
    let window = make!(
        ast,
        Kind::Window,
        this = row_number,
        partition_by = distinct_cols.clone()
    );
    if ast.child(expression, "order").is_none() {
        let copies: Vec<_> = distinct_cols.iter().map(|c| ast.copy(*c)).collect();
        let order = make!(ast, Kind::Order, expressions = copies);
        ast.set(window, "order", order);
    }
    let window = alias(ast, window, &window_alias)?;
    // `alias` may have copied the node
    let sorted = ast.child(window, "this").unwrap_or(window);
    ast.query_select(expression, &[window], true, false)?;

    let selects = nodes(ast, expression, "expressions");
    let selects = &selects[..selects.len().saturating_sub(1)];
    let new_selects = named_outputs(ast, selects, window_alias.clone())?;
    let outer = select(ast, &new_selects)?;
    let outputs = nodes(ast, expression, "expressions");
    let outputs = &outputs[..outputs.len().saturating_sub(1)];
    // The window alone orders nothing. sqlglot leaves it at that over a table and for columns
    // (its tests); anything else is sorted outside even without a limit
    let computed = grouped
        || !reads_table(ast, expression)
        || ast.child(expression, "order").is_some_and(|order| {
            nodes(ast, order, "expressions").into_iter().any(|ordered| {
                ast.child(ordered, "this")
                    .is_some_and(|key| !ast.is(key, Kind::Column))
            })
        });
    order_outside(ast, expression, outer, outputs, computed)?;
    // The order also picks the row of each group
    if let Some(order) = ast.child(expression, "order") {
        ast.pop(order);
        for ordered in nodes(ast, order, "expressions") {
            if let Some(key) = ast.child(ordered, "this") {
                let read = output_read(ast, key, outputs);
                if read != key {
                    ast.replace(key, read);
                }
            }
        }
        ast.set(sorted, "order", order);
    }
    let subquery = ast.subquery(expression, Some(Name::Str("_t")), false)?;
    ast.from_(outer, subquery, false);
    let number = column(ast, &window_alias);
    let condition = ast.binop(number, Kind::EQ, &Convert::Number("1"), false);
    Ok(ast.where_(outer, &[condition], true, false)?)
}

/// Names each of the projections `items`, apart from `taken`, and returns what a query around
/// theirs selects: those names, or `*`.
fn named_outputs(ast: &mut Ast, items: &[NodeId], taken: String) -> Res<Vec<NodeId>> {
    // Aliases on the projections let the outer query reference them safely
    let mut outer = Vec::new();
    let mut taken = vec![taken];
    for &item in items {
        if ast.is_star(item) {
            return Ok(vec![make!(ast, Kind::Star)]);
        }
        let mut item = item;
        if !ast.is(item, Kind::Alias) {
            let base = match ast.output_name(item) {
                "" => "_col",
                name => name,
            };
            let name = find_new_name(&taken, base);
            // The names a query around another selects are bare identifiers
            let identifier = match ast.is(item, Kind::Column) {
                true => ast.child(item, "this"),
                false => ast.is(item, Kind::Identifier).then_some(item),
            };
            let quoted = identifier.and_then(|this| match ast.get(this, "quoted") {
                Value::Bool(quoted) => Some(*quoted),
                _ => None,
            });
            let aliased = ast.alias_(item, Some(Name::Str(&name)), None, quoted, true)?;
            ast.replace(item, aliased);
            item = aliased;
        }
        taken.push(ast.output_name(item).to_owned());
        outer.extend(ast.child(item, "alias"));
    }
    Ok(outer)
}

/// Converts QUALIFY into a subquery filtered equivalently.
// py: transforms.py::eliminate_qualify
pub fn eliminate_qualify(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) || !ast.get(expression, "qualify").truthy() {
        return Ok(expression);
    }
    let parent = ast[expression].parent;
    if let Some(parent) = parent.filter(|parent| ast.is(*parent, Kind::Insert))
        && ast[parent]
            .parent
            .is_some_and(|outer| ast.is(outer, Kind::MultitableInserts))
    {
        return Err(SqlglotError::Unsupported(
            "QUALIFY is not supported in a FROM-first multi-table INSERT branch".to_owned(),
        ));
    }

    let mut taken = ast.named_selects(expression)?;
    for item in nodes(ast, expression, "expressions") {
        if ast.alias_or_name(item).is_empty() {
            let name = find_new_name(&taken, "_c");
            let aliased = alias(ast, item, &name)?;
            ast.replace(item, aliased);
            taken.push(name);
        }
    }

    // py: transforms.py::eliminate_qualify._select_alias_or_name
    let mut outer_selects = Vec::new();
    for item in nodes(ast, expression, "expressions") {
        let name = ast.alias_or_name(item).to_owned();
        let identifier = match ast.get(item, "alias").truthy() {
            true => ast.child(item, "alias"),
            false => ast.child(item, "this"),
        };
        outer_selects.push(match identifier.filter(|i| ast.is(*i, Kind::Identifier)) {
            Some(identifier) => {
                let quoted = ast.get(identifier, "quoted").truthy();
                let this = ast.identifier(&name, Some(quoted));
                make!(ast, Kind::Column, this)
            }
            None => {
                let base = Dialect::get_or_raise("")?;
                let (other, roots) =
                    base.parse_into(Kind::Expr, &name, ParserOptions::default())?;
                match roots.first().copied().flatten() {
                    Some(root) => ast.copy_from(&other, root),
                    None => maybe_parse(ast, &name)?,
                }
            }
        });
    }
    let outer = select(ast, &outer_selects)?;
    let outputs = nodes(ast, expression, "expressions");

    let Some(qualify) = ast.child(expression, "qualify") else {
        return Ok(expression);
    };
    ast.pop(qualify);
    let Some(mut filters) = ast.child(qualify, "this") else {
        return Ok(expression);
    };
    let mut by_alias: Vec<(String, NodeId)> = Vec::new();
    let items = nodes(ast, expression, "expressions");
    for &item in &items {
        // A name which another projection reads is a table's column, which wins over the alias
        let column = |&other: &NodeId| other != item && reads(ast, other, ast.alias(item));
        if ast.is(item, Kind::Alias)
            && let Some(this) = ast.child(item, "this")
            && !items.iter().any(column)
        {
            by_alias.push((ast.alias(item).to_owned(), this));
        }
    }

    let kinds: &[Kind] = match ast.is_star(expression) {
        true => &[Kind::Window],
        false => &[Kind::Window, Kind::Column],
    };
    let candidates: Vec<_> = ast.find_all(filters, kinds, true).collect();
    let mut taken: HashSet<String> = ast.named_selects(expression)?.into_iter().collect();
    let mut next_suffix = 1;
    for candidate in candidates {
        if ast.is(candidate, Kind::Window) {
            if !by_alias.is_empty() {
                let columns: Vec<_> = ast.find_all(candidate, &[Kind::Column], true).collect();
                // A qualified column is never an alias
                for item in columns {
                    if !ast.text(item, "table").is_empty() {
                        continue;
                    }
                    let name = ast.name(item);
                    if let Some(&(_, expr)) = by_alias.iter().rev().find(|(n, _)| n == name) {
                        ast.replace(item, expr);
                    }
                }
            }
            // As `find_new_name`; names are only added, so the search resumes where it stopped
            let mut name = "_w".to_owned();
            while taken.contains(&name) {
                next_suffix += 1;
                name = format!("_w_{next_suffix}");
            }
            taken.insert(name.clone());
            let aliased = alias(ast, candidate, &name)?;
            ast.query_select(expression, &[aliased], true, false)?;
            let replacement = column(ast, &name);
            if ast[candidate]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::Qualify))
            {
                filters = replacement;
            } else {
                ast.replace(candidate, replacement);
            }
        } else {
            let name = ast.name(candidate).to_owned();
            if !taken.contains(&name) && ast.find_ancestor(candidate, &[Kind::Window]).is_none() {
                taken.insert(name);
                let copy = ast.copy(candidate);
                ast.query_select(expression, &[copy], true, false)?;
            }
        }
    }

    // `DISTINCT` too applies after the filter
    if let Some(distinct) = ast.child(expression, "distinct") {
        ast.pop(distinct);
        ast.set(outer, "distinct", distinct);
    }
    if order_outside(ast, expression, outer, &outputs, false)?
        && let Some(order) = ast.child(expression, "order")
    {
        ast.pop(order);
    }

    let subquery = ast.subquery(expression, Some(Name::Str("_t")), false)?;
    ast.from_(outer, subquery, false);
    Ok(ast.where_(outer, &[filters], true, false)?)
}

/// The position of the column of `outputs` which `key` names, as an output name or a number.
fn output_named(ast: &Ast, key: NodeId, outputs: &[NodeId]) -> Option<usize> {
    if ast.is_int(key) {
        // `*` hides how many columns come before
        let star = |&item: &NodeId| ast.is_star(ast.unalias(item));
        let position = ast.name(key).parse::<usize>().ok()?.checked_sub(1)?;
        return (position < outputs.len() && !outputs.iter().any(star)).then_some(position);
    }
    if !ast.is(key, Kind::Column) || !ast.text(key, "table").is_empty() {
        return None;
    }
    let position = |exact| {
        outputs
            .iter()
            .position(|&item| named(ast, item, key, exact))
    };
    // An exact name wins over one which differs in case
    position(true).or_else(|| position(false))
}

/// Whether the name of a projection or a column is quoted.
fn is_quoted(ast: &Ast, item: NodeId) -> bool {
    // What a query around another selects is a bare identifier
    let identifier = match ast.is(item, Kind::Identifier) {
        true => Some(item),
        false => ast.child(item, "alias").or_else(|| ast.child(item, "this")),
    };
    identifier.is_some_and(|name| ast.get(name, "quoted").truthy())
}

/// Whether the projection `item` and the column `key` go by one name: quoted ones exactly, unquoted
/// ones in any case. The generator does not know the source dialect, so a quoted and an unquoted
/// name are one only where the quoted one is in lower case (PostgreSQL, DuckDB, Spark).
fn named(ast: &Ast, item: NodeId, key: NodeId, exact: bool) -> bool {
    let (name, key_quoted) = (is_quoted(ast, item), is_quoted(ast, key));
    let (item, key) = (ast.alias_or_name(item), ast.name(key));
    let folds = name == key_quoted
        || !(if name { item } else { key })
            .bytes()
            .any(|byte| byte.is_ascii_uppercase());
    match exact {
        true => item == key && folds,
        false => !(name && key_quoted) && folds && item.eq_ignore_ascii_case(key),
    }
}

/// What a sort or `DISTINCT ON` key reads inside the query: its own projection where it names
/// one, which a window cannot see.
fn output_read(ast: &mut Ast, key: NodeId, outputs: &[NodeId]) -> NodeId {
    let Some(at) = output_named(ast, key, outputs) else {
        return key;
    };
    let projection = ast.unalias(outputs[at]);
    let same = ast.is(projection, Kind::Column) && named(ast, projection, key, false);
    if same { key } else { ast.copy(projection) }
}

/// The meta key of an emulation whose `ORDER BY` stays inside, where it no longer holds: with a
/// limit, or under a `DISTINCT` which moved out.
const UNMOVED_ORDER: &str = "unmoved_order";

/// Puts `ORDER BY`, `LIMIT` and `OFFSET` of the query `inner` on `outer`, which wraps it: they
/// apply after the filter of `QUALIFY` and `DISTINCT ON` (sqlglot #9129). `outputs` are the
/// projections `outer` selects. Every sort key is placed before anything changes: if one cannot be
/// read outside, `ORDER BY`, `LIMIT` and `OFFSET` stay in `inner`, as in sqlglot. Returns whether
/// the order moved; the one of `inner` is left to the caller.
fn order_outside(
    ast: &mut Ast,
    inner: NodeId,
    outer: NodeId,
    outputs: &[NodeId],
    must: bool,
) -> Result<bool, SqlglotError> {
    let cut = ["limit", "offset"]
        .iter()
        .any(|key| ast.child(inner, key).is_some());
    let distinct = ast.child(outer, "distinct");
    let on = distinct.and_then(|distinct| ast.child(distinct, "on"));
    let on = on.map_or_else(Vec::new, |on| nodes(ast, on, "expressions"));
    let order = ast.child(inner, "order");
    let sorted = order.map_or_else(Vec::new, |order| nodes(ast, order, "expressions"));
    let must = must || cut || distinct.is_some();
    let star = outputs.iter().any(|&item| ast.is_star(ast.unalias(item)));
    let all = returns_all(ast, inner, outputs, must);

    // Each key as `outer` reads it, or `None` for a helper column computed in `inner`
    let mut keys = Vec::new();
    let sort_keys = sorted
        .iter()
        .filter_map(|&ordered| ast.child(ordered, "this"));
    for key in on.iter().copied().chain(sort_keys.collect::<Vec<_>>()) {
        let found = match output_column(ast, key, outputs) {
            Some(found) => Some(found),
            None => unqualified(ast, inner, key, outputs, all),
        };
        // `DISTINCT ON` compares its keys alone, so a helper does no harm there. Else it would
        // change what `DISTINCT` compares, or show under `*`, which only a limit is worth. It
        // cannot read a name which may be an alias alone
        let helper = !on.is_empty()
            || distinct.is_none() && (!star || cut) && !may_read_alias(ast, key, outputs);
        if found.is_none() && !(must && helper) {
            if cut || distinct.is_some() && on.is_empty() {
                ast[outer].meta.insert(UNMOVED_ORDER.into(), true);
            }
            return Ok(false);
        }
        keys.push((key, found));
    }
    let mut ordered_outside = Vec::new();
    for (i, (key, found)) in keys.into_iter().enumerate() {
        let found = match found {
            Some(found) => found,
            None => hidden_column(ast, inner, key)?,
        };
        match i.checked_sub(on.len()) {
            None => {
                ast.replace(key, found);
            }
            Some(at) => {
                let outside = ast.copy(sorted[at]);
                if let Some(this) = ast.child(outside, "this") {
                    ast.replace(this, found);
                }
                ordered_outside.push(outside);
            }
        }
    }
    for key in ["limit", "offset"] {
        if let Some(node) = ast.child(inner, key) {
            ast.pop(node);
            ast.set(outer, key, node);
        }
    }
    if ordered_outside.is_empty() {
        return Ok(false);
    }
    let order = make!(ast, Kind::Order, expressions = ordered_outside);
    ast.set(outer, "order", order);
    Ok(true)
}

/// `key` without its qualifiers, where the query around `inner` sees all it reads under the same
/// names: among its `outputs`, or with `all` as a column of the only source.
fn unqualified(
    ast: &mut Ast,
    inner: NodeId,
    key: NodeId,
    outputs: &[NodeId],
    all: bool,
) -> Option<NodeId> {
    let kinds = [Kind::AggFunc, Kind::Window, Kind::Query];
    if ast.find(key, &kinds, true).is_some() {
        return None;
    }
    let source = ast
        .child(inner, "from_")
        .and_then(|from| ast.child(from, "this"));
    let joined = ast.get(inner, "joins").truthy() || ast.get(inner, "laterals").truthy();
    // Spelled alike too: Snowflake finds no `"b"` by the name `b`
    let same = |item: NodeId, column: NodeId| {
        let quoted = is_quoted(ast, item);
        quoted == is_quoted(ast, column) && named(ast, item, column, quoted)
    };
    let shown = |column: NodeId| {
        let table = ast.text(column, "table");
        let of = |read: &str| table.is_empty() || table.eq_ignore_ascii_case(read);
        match all {
            true => !joined && source.is_some_and(|source| of(ast.alias_or_name(source))),
            false => outputs.iter().any(|&item| {
                let read = ast.unalias(item);
                ast.is_any(read, &[Kind::Column, Kind::Identifier])
                    && same(item, column)
                    && same(read, column)
                    && of(ast.text(read, "table"))
            }),
        }
    };
    if !ast.find_all(key, &[Kind::Column], true).all(shown) {
        return None;
    }
    let copy = ast.copy(key);
    let columns: Vec<_> = ast.find_all(copy, &[Kind::Column], true).collect();
    for column in columns {
        for part in ["table", "db", "catalog"] {
            ast.set(column, part, Value::None);
        }
    }
    Some(copy)
}

/// `key` as a query around the one selecting `outputs` reads it, where it is one of them: a
/// position, `ALL`, an output's name or its expression.
fn output_column(ast: &mut Ast, key: NodeId, outputs: &[NodeId]) -> Option<NodeId> {
    let all = ast.is(key, Kind::Column)
        && !is_quoted(ast, key)
        && ast.name(key).eq_ignore_ascii_case("all");
    let position = ast.is_int(key) || (all && ast.text(key, "table").is_empty());
    let at = output_named(ast, key, outputs).or_else(|| {
        let same = |&item: &NodeId| ast.eq(ast.unalias(item), key);
        outputs.iter().position(same).filter(|_| !position)
    });
    // Under `*` a position stays one; elsewhere the name lets the target place the NULLs
    let Some(at) = at else {
        return position.then(|| ast.copy(key));
    };
    let item = outputs[at];
    let name = ast.alias_or_name(item).to_owned();
    let this = ast.identifier(&name, Some(is_quoted(ast, item)));
    Some(make!(ast, Kind::Column, this))
}

fn reads_table(ast: &Ast, query: NodeId) -> bool {
    ast.child(query, "from_")
        .and_then(|from| ast.child(from, "this"))
        .is_some_and(|source| ast.is(source, Kind::Table))
}

/// Whether `outputs` is a `*` which returns every column. Over a table sqlglot leaves the order of
/// such a query inside, where no limit asks for more (its tests).
fn returns_all(ast: &Ast, inner: NodeId, outputs: &[NodeId], must: bool) -> bool {
    let [item] = outputs else {
        return false;
    };
    ast.is(*item, Kind::Star)
        && ["except_", "replace", "rename"]
            .iter()
            .all(|key| !ast.get(*item, key).truthy())
        && (must || !reads_table(ast, inner))
}

/// Whether `key` names an output which is no column of that name: a table's column or the alias.
fn may_read_alias(ast: &Ast, key: NodeId, outputs: &[NodeId]) -> bool {
    ast.find_all(key, &[Kind::Column], true)
        .filter(|&read| ast.text(read, "table").is_empty())
        .any(|read| {
            let name = ast.name(read);
            outputs.iter().any(|&item| {
                let read = ast.unalias(item);
                ast.alias_or_name(item).eq_ignore_ascii_case(name)
                    && !ast.is(read, Kind::Identifier)
                    && !reads(ast, read, name)
            })
        })
}

fn reads(ast: &Ast, node: NodeId, name: &str) -> bool {
    ast.find_all(node, &[Kind::Column], true)
        .any(|column| ast.name(column).eq_ignore_ascii_case(name))
}

/// A column of `inner` holding `key`, added for the query around it to read.
fn hidden_column(ast: &mut Ast, inner: NodeId, key: NodeId) -> Res {
    let held = nodes(ast, inner, "expressions")
        .into_iter()
        .find(|&item| ast.is(item, Kind::Alias) && ast.eq(ast.unalias(item), key));
    if let Some(item) = held {
        let name = ast.alias(item).to_owned();
        return Ok(column(ast, &name));
    }
    let name = find_new_name(&ast.named_selects(inner)?, "_order");
    let copy = ast.copy(key);
    let hidden = alias(ast, copy, &name)?;
    ast.query_select(inner, &[hidden], true, false)?;
    Ok(column(ast, &name))
}

/// Removes the precision from parameterized types.
// py: transforms.py::remove_precision_parameterized_types
pub fn remove_precision_parameterized_types(ast: &mut Ast, expression: NodeId) -> Res {
    let types: Vec<_> = ast.find_all(expression, &[Kind::DataType], true).collect();
    for node in types {
        let mut kept = nodes(ast, node, "expressions");
        kept.retain(|e| !ast.is(*e, Kind::DataTypeParam));
        ast.set(node, "expressions", kept);
    }
    Ok(expression)
}

/// Exposes zero based offsets from UNNEST WITH ORDINALITY.
// py: transforms.py::unnest_with_offset
pub fn unnest_with_offset(
    ast: &mut Ast,
    expression: NodeId,
    require_alias: bool,
    input_columns: Option<(&str, &str)>,
) -> Res<Option<NodeId>> {
    let offset = ast.child(expression, "offset");
    let table = ast.child(expression, "alias");
    let columns = table.map_or_else(Vec::new, |table| nodes(ast, table, "columns"));
    let (Some(offset), Some(table), [first]) = (offset, table, columns.as_slice()) else {
        return Ok(None);
    };
    let zero_based = matches!(
        ast.get(expression, "offset_base"),
        Value::Int(0) | Value::Bool(false)
    );
    if !zero_based
        || !ast.is(offset, Kind::Identifier)
        || ast.expressions(expression).len() != 1
        || ast.get(expression, "explode_array").truthy()
    {
        return Ok(None);
    }
    let expressions = ast.get(expression, "expressions").clone();
    let mut unnest = make!(ast, Kind::Unnest, expressions, offset = true);
    if let Some((value, ordinality)) = input_columns {
        let columns = [Name::Str(value), Name::Str(ordinality)];
        unnest = ast.alias_(unnest, Some(Name::Str("_u")), Some(&columns), None, false)?;
    }
    let (value_name, ordinality_name) = input_columns.unwrap_or(("unnest", "ordinality"));
    let value = column(ast, value_name);
    let value = ast.alias_(value, Some(Name::Node(*first)), None, None, true)?;
    let comments = ast[table].comments.clone();
    ast.add_comments(value, &comments, false);
    let ordinality = column(ast, ordinality_name);
    let ordinality = ast.binop(ordinality, Kind::Sub, &Convert::Number("1"), false);
    let ordinality = ast.alias_(ordinality, Some(Name::Node(offset)), None, None, true)?;
    let query = select(ast, &[value, ordinality])?;
    ast.from_(query, unnest, false);
    let name = ast.child(table, "this").or(require_alias.then_some(*first));
    Ok(Some(ast.subquery(query, name.map(Name::Node), false)?))
}

/// Removes references to unnest table aliases.
// py: transforms.py::unqualify_unnest
pub fn unqualify_unnest(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let aliases: Vec<String> = find_all_in_scope(ast, expression, Kind::Unnest)
        .into_iter()
        .filter(|unnest| {
            let parent = ast[*unnest].parent;
            parent.is_some_and(|parent| ast.is_any(parent, &[Kind::From, Kind::Join]))
        })
        .map(|unnest| ast.alias(unnest).to_owned())
        .collect();
    if aliases.is_empty() {
        return Ok(expression);
    }
    let columns: Vec<_> = ast.find_all(expression, &[Kind::Column], true).collect();
    for column in columns {
        let Some(&leftmost) = ast.parts(column)?.first() else {
            continue;
        };
        let name = ast.this(leftmost).as_str();
        if ast[leftmost].arg_key.as_deref() != Some("this")
            && name.is_some_and(|name| aliases.iter().any(|alias| alias == name))
        {
            ast.pop(leftmost);
        }
    }
    Ok(expression)
}

fn zip_exprs(ast: &mut Ast, unnest: NodeId, exprs: Vec<NodeId>, zip: bool) -> Res<Vec<NodeId>> {
    if exprs.len() <= 1 {
        return Ok(exprs);
    }
    if !zip {
        return Err(SqlglotError::Unsupported(
            "Cannot transpile UNNEST with multiple input arrays".to_owned(),
        ));
    }
    let zipped = make!(
        ast,
        Kind::Anonymous,
        this = "ARRAYS_ZIP",
        expressions = exprs
    );
    ast.set(unnest, "expressions", vec![zipped]);
    Ok(vec![zipped])
}

fn udtf_type(ast: &Ast, unnest: NodeId, has_multi_expr: bool) -> Kind {
    match () {
        _ if ast.get(unnest, "offset").truthy() => Kind::Posexplode,
        _ if has_multi_expr => Kind::Inline,
        _ => Kind::Explode,
    }
}

/// Puts the offset column in front of the alias columns.
fn with_offset(ast: &mut Ast, unnest: NodeId, columns: &mut Vec<NodeId>) {
    if ast.get(unnest, "offset").truthy() {
        let offset = ast
            .child(unnest, "offset")
            .filter(|offset| ast.is(*offset, Kind::Identifier));
        let offset = offset.unwrap_or_else(|| ast.identifier("pos", None));
        columns.insert(0, offset);
    }
}

fn lateral_alias(ast: &mut Ast, table: NodeId, columns: &[NodeId]) -> NodeId {
    let this = ast.get(table, "this").clone();
    let columns = Value::from(columns.to_vec());
    make!(ast, Kind::TableAlias, this, columns)
}

/// Converts cross join unnest into lateral view explode.
// py: transforms.py::unnest_to_explode
pub fn unnest_to_explode(ast: &mut Ast, expression: NodeId, using_arrays_zip: bool) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let source = ast
        .child(expression, "from_")
        .and_then(|from| ast.child(from, "this"));
    if let Some(unnest) = source.filter(|source| ast.is(*source, Kind::Unnest)) {
        let table = ast.child(unnest, "alias");
        let exprs = nodes(ast, unnest, "expressions");
        let has_multi_expr = exprs.len() > 1;
        let exprs = zip_exprs(ast, unnest, exprs, using_arrays_zip)?;
        let this = *exprs
            .first()
            .ok_or_else(|| SqlglotError::Value("not enough values to unpack".to_owned()))?;
        let mut columns = table.map_or_else(Vec::new, |table| nodes(ast, table, "columns"));
        with_offset(ast, unnest, &mut columns);
        let kind = udtf_type(ast, unnest, has_multi_expr);
        let udtf = make!(ast, kind, this);
        let alias = table.map(|table| lateral_alias(ast, table, &columns));
        let replacement = make!(ast, Kind::Table, this = udtf, alias);
        ast.replace(unnest, replacement);
    }

    for join in nodes(ast, expression, "joins") {
        let Some(join_expr) = ast.child(join, "this") else {
            continue;
        };
        let is_lateral = ast.is(join_expr, Kind::Lateral);
        let unnest = match is_lateral {
            true => ast.child(join_expr, "this"),
            false => Some(join_expr),
        };
        let Some(unnest) = unnest.filter(|unnest| ast.is(*unnest, Kind::Unnest)) else {
            continue;
        };
        let owner = if is_lateral { join_expr } else { unnest };
        let Some(table) = ast.child(owner, "alias") else {
            return Err(SqlglotError::Unsupported(
                "CROSS JOIN UNNEST to LATERAL VIEW EXPLODE transformation requires an alias"
                    .to_owned(),
            ));
        };
        let exprs = nodes(ast, unnest, "expressions");
        let has_multi_expr = exprs.len() > 1;
        let exprs = zip_exprs(ast, unnest, exprs, using_arrays_zip)?;
        if let Some(Value::List(joins)) = ast[expression].args.get_mut("joins") {
            joins.retain(|item| item.as_node() != Some(join));
        }
        let mut columns = nodes(ast, table, "columns");
        if !has_multi_expr && !matches!(columns.len(), 1 | 2) {
            return Err(SqlglotError::Unsupported(
                "CROSS JOIN UNNEST to LATERAL VIEW EXPLODE transformation requires explicit \
                 column aliases"
                    .to_owned(),
            ));
        }
        with_offset(ast, unnest, &mut columns);
        for (&e, _) in exprs.iter().zip(0..columns.len()) {
            let kind = udtf_type(ast, unnest, has_multi_expr);
            let udtf = make!(ast, kind, this = e);
            let alias = lateral_alias(ast, table, &columns);
            let lateral = make!(ast, Kind::Lateral, this = udtf, view = true, alias);
            ast.append(expression, "laterals", lateral);
        }
    }
    Ok(expression)
}

/// A pos or explode alias: a name not yet built, or an existing identifier.
enum AliasName {
    Node(NodeId),
    New(String),
}

impl AliasName {
    fn name(&self) -> Name<'_> {
        match self {
            AliasName::Node(id) => Name::Node(*id),
            AliasName::New(name) => Name::Str(name),
        }
    }
}

fn new_name(names: &mut Vec<String>, base: &str) -> String {
    let name = find_new_name(names, base);
    names.push(name.clone());
    name
}

fn pos_matches(ast: &mut Ast, series: (&str, NodeId), pos: &AliasName, unnest: &str) -> Res {
    let left = qualified(ast, Name::Str(series.0), Name::Node(series.1))?;
    let right = qualified(ast, pos.name(), Name::Str(unnest))?;
    Ok(binop(ast, left, Kind::EQ, right))
}

/// Converts explode and posexplode projections into unnests.
// py: transforms.py::explode_projection_to_unnest
pub fn explode_projection_to_unnest(
    ast: &mut Ast,
    expression: NodeId,
    index_offset: i64,
    unnest_map: bool,
) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let mut taken_select_names = ast.named_selects(expression)?;
    let mut taken_source_names = source_names(ast, expression);

    let mut arrays: Vec<NodeId> = Vec::new();
    let series_alias = new_name(&mut taken_select_names, "pos");
    let start = literal(ast, index_offset);
    let generate = make!(ast, Kind::GenerateSeries, start);
    let unnest = make!(ast, Kind::Unnest, expressions = vec![generate]);
    let source = new_name(&mut taken_source_names, "_u");
    let series = table_alias(ast, unnest, &source, &[Name::Str(&series_alias)])?;

    for item in nodes(ast, expression, "expressions") {
        let Some(mut explode) = find_in_scope(ast, item, Kind::Explode) else {
            continue;
        };
        if unnest_map
            && ast[explode].kind == Kind::Explode
            && let Some(array) = ast.child(explode, "this")
            && ast.is_type(array, &[DType::MAP])
            && (item == explode || ast.is(item, Kind::Aliases))
        {
            let (key, value) = match ast.is(item, Kind::Aliases) {
                true => match nodes(ast, item, "expressions")[..] {
                    [key, value] => (AliasName::Node(key), AliasName::Node(value)),
                    _ => {
                        return Err(SqlglotError::Value(
                            "not enough values to unpack".to_owned(),
                        ));
                    }
                },
                false => (
                    AliasName::New(new_name(&mut taken_select_names, "key")),
                    AliasName::New(new_name(&mut taken_select_names, "value")),
                ),
            };
            let map_source = new_name(&mut taken_source_names, "_u");
            let [key_select, value_select] = [&key, &value].map(|name| {
                let column = qualified(ast, name.name(), Name::Str(&map_source))?;
                Ok::<_, SqlglotError>(ast.alias_(column, Some(name.name()), None, None, true)?)
            });
            let (key_select, value_select) = (key_select?, value_select?);
            ast.replace(item, key_select);
            let mut expressions = nodes(ast, expression, "expressions");
            if let Some(at) = expressions.iter().position(|e| *e == key_select) {
                expressions.insert(at + 1, value_select);
            }
            ast.set(expression, "expressions", expressions);
            let copy = ast.copy(array);
            let unnest = make!(ast, Kind::Unnest, expressions = vec![copy]);
            let unnest = table_alias(ast, unnest, &map_source, &[key.name(), value.name()])?;
            add_source(ast, expression, unnest)?;
            continue;
        }

        let mut pos_alias = None;
        let mut explode_alias = None;
        let aliased = if ast.is(item, Kind::Alias) {
            explode_alias = ast.child(item, "alias").map(AliasName::Node);
            item
        } else if ast.is(item, Kind::Aliases) {
            let names = nodes(ast, item, "expressions");
            pos_alias = names.first().copied().map(AliasName::Node);
            explode_alias = names.get(1).copied().map(AliasName::Node);
            let Some(this) = ast.child(item, "this") else {
                continue;
            };
            let aliased = ast.alias_(this, Some(Name::Str("")), None, None, false)?;
            ast.replace(item, aliased);
            aliased
        } else {
            let aliased = alias(ast, item, "")?;
            ast.replace(item, aliased);
            explode = find_in_scope(ast, aliased, Kind::Explode)
                .ok_or_else(|| SqlglotError::Value("explode not found".to_owned()))?;
            aliased
        };

        let is_posexplode = ast.is(explode, Kind::Posexplode);
        let Some(mut explode_arg) = ast.child(explode, "this") else {
            continue;
        };
        if ast.is(explode, Kind::ExplodeOuter) {
            let bracket = ast.getitem(explode_arg, &[Convert::Number("0")]);
            ast.set(bracket, "safe", true);
            ast.set(bracket, "offset", true);
            let empty = make!(ast, Kind::Array);
            let coalesce = make!(
                ast,
                Kind::Coalesce,
                this = explode_arg,
                expressions = vec![empty]
            );
            let size = make!(ast, Kind::ArraySize, this = coalesce);
            let condition = ast.binop(size, Kind::EQ, &Convert::Number("0"), false);
            let array = make!(ast, Kind::Array, expressions = vec![bracket]);
            explode_arg = make!(
                ast,
                Kind::If,
                this = condition,
                true = array,
                false = explode_arg
            );
        }

        // Keeps [POS]EXPLODE's argument from being used as a new selection
        if ast.is(explode_arg, Kind::Column) {
            taken_select_names.push(ast.output_name(explode_arg).to_owned());
        }
        let unnest_source = new_name(&mut taken_source_names, "_u");
        let explode_alias = match explode_alias {
            Some(name) => name,
            None => {
                let name = AliasName::New(new_name(&mut taken_select_names, "col"));
                if is_posexplode {
                    pos_alias = Some(AliasName::New(new_name(&mut taken_select_names, "pos")));
                }
                name
            }
        };
        let pos_alias = match pos_alias {
            Some(name) => name,
            None => AliasName::New(new_name(&mut taken_select_names, "pos")),
        };

        let identifier = ast.to_identifier(explode_alias.name(), None, true)?;
        ast.set(aliased, "alias", identifier);

        let Some(series_table) = ast
            .child(series, "alias")
            .and_then(|alias| ast.child(alias, "this"))
        else {
            continue;
        };
        let series_column = (series_alias.as_str(), series_table);
        let condition = pos_matches(ast, series_column, &pos_alias, &unnest_source)?;
        let value = qualified(ast, explode_alias.name(), Name::Str(&unnest_source))?;
        let replacement = make!(ast, Kind::If, this = condition, true = value);
        ast.replace(explode, replacement);

        if is_posexplode {
            let condition = pos_matches(ast, series_column, &pos_alias, &unnest_source)?;
            let position = qualified(ast, pos_alias.name(), Name::Str(&unnest_source))?;
            let when = make!(ast, Kind::If, this = condition, true = position);
            let when = ast.alias_(when, Some(pos_alias.name()), None, None, true)?;
            let mut expressions = nodes(ast, expression, "expressions");
            if let Some(at) = expressions.iter().position(|e| *e == aliased) {
                expressions.insert(at + 1, when);
            }
            ast.set(expression, "expressions", expressions);
        }

        if arrays.is_empty() {
            add_source(ast, expression, series)?;
        }

        let copy = ast.copy(explode_arg);
        let mut size = make!(ast, Kind::ArraySize, this = copy);
        arrays.push(size);

        // trino doesn't support left join unnest with on conditions
        let copy = ast.copy(explode_arg);
        let offset = ast.to_identifier(pos_alias.name(), None, true)?;
        let unnest = make!(ast, Kind::Unnest, expressions = vec![copy], offset);
        let unnest = table_alias(ast, unnest, &unnest_source, &[explode_alias.name()])?;
        cross_join(ast, expression, unnest)?;

        if index_offset != 1 {
            size = ast.binop(size, Kind::Sub, &Convert::Number("1"), false);
        }

        let equal = pos_matches(ast, series_column, &pos_alias, &unnest_source)?;
        let series_ref = qualified(ast, Name::Str(series_column.0), Name::Node(series_table))?;
        let greater = binop(ast, series_ref, Kind::GT, size);
        let position = qualified(ast, pos_alias.name(), Name::Str(&unnest_source))?;
        let at_end = binop(ast, position, Kind::EQ, size);
        let past_end = ast.and_(&[greater, at_end], true, true)?;
        let condition = ast.or_(&[equal, past_end], true, true)?;
        ast.where_(expression, &[condition], true, false)?;
    }

    if let Some((&first, rest)) = arrays.split_first() {
        let mut end = make!(
            ast,
            Kind::Greatest,
            this = first,
            expressions = rest.to_vec(),
            ignore_nulls = false
        );
        if index_offset != 1 {
            let difference = (1 - index_offset).to_string();
            end = ast.binop(end, Kind::Sub, &Convert::Number(&difference), false);
        }
        if let Some(generate) = ast.expressions(series).first().and_then(Value::as_node) {
            ast.set(generate, "end", end);
        }
    }
    Ok(expression)
}

fn is_percentile(ast: &Ast, id: NodeId) -> bool {
    ast.is_any(id, &[Kind::PercentileCont, Kind::PercentileDisc])
}

/// Transforms percentiles by adding a WITHIN GROUP clause to them.
// py: transforms.py::add_within_group_for_percentiles
pub fn add_within_group_for_percentiles(ast: &mut Ast, expression: NodeId) -> Res {
    let parent = ast[expression].parent;
    if !is_percentile(ast, expression)
        || parent.is_some_and(|parent| ast.is(parent, Kind::WithinGroup))
        || !ast.expression(expression).truthy()
    {
        return Ok(expression);
    }
    let (Some(column), Some(quantile)) = (
        ast.child(expression, "this"),
        ast.child(expression, "expression"),
    ) else {
        return Ok(expression);
    };
    ast.pop(column);
    ast.pop(quantile);
    ast.set(expression, "this", quantile);
    let ordered = make!(ast, Kind::Ordered, this = column);
    let order = make!(ast, Kind::Order, expressions = vec![ordered]);
    Ok(make!(
        ast,
        Kind::WithinGroup,
        this = expression,
        expression = order
    ))
}

/// Transforms percentiles by getting rid of their WITHIN GROUP clause.
// py: transforms.py::remove_within_group_for_percentiles
pub fn remove_within_group_for_percentiles(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::WithinGroup) {
        return Ok(expression);
    }
    let this = ast.child(expression, "this");
    let order = ast.child(expression, "expression");
    let (Some(this), Some(order)) = (this, order) else {
        return Ok(expression);
    };
    if !is_percentile(ast, this) || !ast.is(order, Kind::Order) {
        return Ok(expression);
    }
    let quantile = ast.get(this, "this").clone();
    let ordered = ast.find(expression, &[Kind::Ordered], true);
    let input = ordered.map_or(Value::None, |ordered| ast.get(ordered, "this").clone());
    let approx = make!(ast, Kind::ApproxQuantile, this = input, quantile);
    ast.replace(expression, approx);
    Ok(approx)
}

/// Uses projection names to define the columns of recursive CTEs.
// py: transforms.py::add_recursive_cte_column_names
pub fn add_recursive_cte_column_names(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::With) || !ast.recursive(expression) {
        return Ok(expression);
    }
    let mut next_name = name_sequence("_c_");
    for cte in nodes(ast, expression, "expressions") {
        let Some(table) = ast.child(cte, "alias") else {
            continue;
        };
        if ast.get(table, "columns").truthy() {
            continue;
        }
        let Some(mut query) = ast.child(cte, "this") else {
            continue;
        };
        if ast.is(query, Kind::SetOperation)
            && let Some(this) = ast.child(query, "this")
        {
            query = this;
        }
        let mut columns = Vec::new();
        for item in ast.selects(query)? {
            let name = match ast.alias_or_name(item) {
                "" => next_name(),
                name => name.to_owned(),
            };
            columns.push(ast.identifier(&name, None));
        }
        ast.set(table, "columns", columns);
    }
    Ok(expression)
}

/// Pushes the column names of a CTE or subquery alias down to the projections of its query.
// py: transforms.py::pushdown_alias_column_names
pub fn pushdown_alias_column_names(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is_any(expression, &[Kind::CTE, Kind::Subquery]) {
        return Ok(expression);
    }
    let names: Vec<String> = ast
        .alias_column_names(expression)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let Some(query) = ast.child(expression, "this") else {
        return Ok(expression);
    };
    if names.is_empty() || !ast.is(query, Kind::Query) {
        return Ok(expression);
    }
    if ast.is_star(query) {
        return Err(SqlglotError::Unsupported(
            "Can't push down alias column names for star queries. Run the query through the \
             optimizer or use 'qualify' to expand the star projections first."
                .to_owned(),
        ));
    }
    if let Some(table) = ast.child(expression, "alias") {
        ast.set(table, "columns", Value::None);
    }
    let items = ast.selects(query)?;
    // A sort or `DISTINCT ON` key which is an old name of a column follows it
    let order = ast.child(query, "order");
    let sorted = order.map_or_else(Vec::new, |order| nodes(ast, order, "expressions"));
    let on = ast
        .child(query, "distinct")
        .and_then(|distinct| ast.child(distinct, "on"));
    let keys: Vec<NodeId> = sorted
        .into_iter()
        .filter_map(|ordered| ast.child(ordered, "this"))
        .chain(on.map_or_else(Vec::new, |on| nodes(ast, on, "expressions")))
        .filter(|&key| ast.is(key, Kind::Column) && ast.text(key, "table").is_empty())
        .collect();
    let renamed: Vec<_> = keys
        .into_iter()
        .filter_map(|key| Some((key, output_named(ast, key, &items)?)))
        .filter_map(|(key, at)| Some((key, names.get(at)?)))
        .collect();
    for (key, name) in renamed {
        let renamed = column(ast, name);
        ast.replace(key, renamed);
    }
    for (name, item) in names.iter().zip(items) {
        let inner = ast.unalias(item);
        let aliased = alias(ast, inner, name)?;
        ast.replace(item, aliased);
    }
    Ok(expression)
}

/// Replaces 'epoch' in casts by the equivalent date literal.
// py: transforms.py::epoch_cast_to_ts
pub fn epoch_cast_to_ts(ast: &mut Ast, expression: NodeId) -> Res {
    if ast.is_any(expression, &[Kind::Cast, Kind::TryCast])
        && ast.name(expression).to_lowercase() == "epoch"
        && let Some(to) = ast.child(expression, "to")
        && let Some(dtype) = ast.this(to).as_dtype()
        && TEMPORAL_TYPES.contains(&dtype)
        && let Some(this) = ast.child(expression, "this")
    {
        let literal = ast.string("1970-01-01 00:00:00");
        ast.replace(this, literal);
    }
    Ok(expression)
}

/// Converts SEMI and ANTI joins into EXISTS.
// py: transforms.py::eliminate_semi_and_anti_joins
pub fn eliminate_semi_and_anti_joins(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    for join in nodes(ast, expression, "joins") {
        let kind = ast.kind_name(join).unwrap_or_default();
        let Some(on) = ast.child(join, "on") else {
            continue;
        };
        if kind != "SEMI" && kind != "ANTI" {
            continue;
        }
        let one = maybe_parse(ast, "1")?;
        let subquery = select(ast, &[one])?;
        let Some(this) = ast.child(join, "this") else {
            return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
        };
        let source = ast.copy(this);
        ast.from_(subquery, source, false);
        ast.where_(subquery, &[on], true, false)?;
        let mut exists = make!(ast, Kind::Exists, this = subquery);
        if kind == "ANTI" {
            exists = ast.not_(exists, false);
        }
        ast.pop(join);
        ast.where_(expression, &[exists], true, false)?;
    }
    Ok(expression)
}

/// Converts a query with one FULL OUTER join into a union of LEFT and RIGHT OUTER joins.
// py: transforms.py::eliminate_full_outer_join
pub fn eliminate_full_outer_join(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let joins = nodes(ast, expression, "joins");
    let full: Vec<_> = (0..joins.len())
        .filter(|&i| ast.side(joins[i]) == "FULL")
        .collect();
    let [index] = full[..] else {
        return Ok(expression);
    };
    let copy = ast.copy(expression);
    let join = joins[index];
    let Some(from) = ast.child(expression, "from_") else {
        return Ok(expression);
    };
    let tables = [from, join].map(|node| ast.alias_or_name(node).to_owned());
    let on = match ast.child(join, "on") {
        Some(on) => on,
        None => {
            let mut conditions = Vec::new();
            for using in nodes(ast, join, "using") {
                let [left, right] = [&tables[0], &tables[1]]
                    .map(|table| qualified(ast, Name::Node(using), Name::Str(table)));
                let (left, right) = (left?, right?);
                conditions.push(binop(ast, left, Kind::EQ, right));
            }
            ast.and_(&conditions, true, true)?
        }
    };
    ast.set(join, "side", "left");
    let one = maybe_parse(ast, "1")?;
    let anti = select(ast, &[one])?;
    let source = ast.copy(from);
    ast.set(anti, "from_", source);
    let condition = ast.copy(on);
    ast.where_(anti, &[condition], true, false)?;
    if let Some(&join) = nodes(ast, copy, "joins").get(index) {
        ast.set(join, "side", "right");
    }
    let exists = make!(ast, Kind::Exists, this = anti);
    let not = ast.not_(exists, true);
    let copy = ast.where_(copy, &[not], true, true)?;
    let union = ast.set_operation(Kind::Union, &[expression, copy], false, false)?;
    for arg in ["with_", "order", "limit", "offset"] {
        let value = ast.get(expression, arg).clone();
        if value.truthy() {
            ast.set(expression, arg, Value::None);
            ast.set(copy, arg, Value::None);
            ast.set(union, arg, value);
        }
    }
    Ok(union)
}

/// Moves all CTEs to the top level.
// py: transforms.py::move_ctes_to_top_level
pub fn move_ctes_to_top_level(ast: &mut Ast, expression: NodeId) -> Res {
    // Hoisting two CTEs of one name would rebind references to it, so they all stay nested
    let mut names = HashSet::new();
    if ast
        .find_all(expression, &[Kind::CTE], true)
        .any(|cte| !names.insert(ast.alias_or_name(cte).to_lowercase()))
    {
        return Ok(expression);
    }
    let mut top = ast.child(expression, "with_");
    // As `find_all`, resumed after each move
    let mut walk = Walk::new(expression, true);
    while let Some(inner) = walk.next(ast) {
        if !ast.is(inner, Kind::With) || ast[inner].parent == Some(expression) {
            continue;
        }
        let Some(top) = top else {
            ast.pop(inner);
            ast.set(expression, "with_", inner);
            top = Some(inner);
            continue;
        };
        if ast.recursive(inner) {
            ast.set(top, "recursive", true);
        }
        let parent_cte = ast.find_ancestor(inner, &[Kind::CTE]);
        ast.pop(inner);
        let mut list = nodes(ast, top, "expressions");
        let inner_list = nodes(ast, inner, "expressions");
        // The inner `WITH` goes, and its comments stay (docs/fixes.md)
        let comments = ast.pop_comments(inner);
        if let Some(&first) = inner_list.first() {
            ast.add_comments(first, &comments, false);
        }
        let at = match parent_cte {
            Some(cte) => list.iter().position(|e| *e == cte).ok_or_else(|| {
                SqlglotError::Value("CTE is not in the top level WITH".to_owned())
            })?,
            None => list.len(),
        };
        list.splice(at..at, inner_list);
        ast.set(top, "expressions", list);
    }
    Ok(expression)
}

/// Converts numeric values and boolean casts in conditions into explicit comparisons.
// py: transforms.py::ensure_bools
pub fn ensure_bools(ast: &mut Ast, expression: NodeId) -> Res {
    // breadth first over the live tree: the children are read after the node was rewritten
    let mut queue = VecDeque::from([expression]);
    while let Some(node) = queue.pop_front() {
        // py: optimizer/canonicalize.py::ensure_bools
        let parent_case = ast[node].parent.filter(|p| ast.is(*p, Kind::Case));
        let keys: &[&str] = match () {
            _ if ast.is(node, Kind::Connector) => &["this", "expression"],
            _ if ast.is(node, Kind::Not) => &["this"],
            _ if ast.is(node, Kind::If)
                && !parent_case.is_some_and(|case| ast.this(case).truthy()) =>
            {
                &["this"]
            }
            _ if ast.is_any(node, &[Kind::Where, Kind::Having]) => &["this"],
            _ => &[],
        };
        for key in keys {
            if let Some(child) = ast.child(node, key) {
                ensure_bool(ast, child)?;
            }
        }
        queue.extend(ast.iter_expressions(node));
    }
    Ok(expression)
}

// py: transforms.py::ensure_bools._ensure_bool
fn ensure_bool(ast: &mut Ast, node: NodeId) -> Res<()> {
    let untyped_column = ast.is(node, Kind::Column) && ast.type_of(node).is_none();
    let convert = ast.is_number(node)
        || (ast.is(node, Kind::Cast) && ast.is_type(node, &[DType::BOOLEAN]))
        || (!ast.is(node, Kind::SubqueryPredicate)
            && (ast.is_type(node, &[DType::UNKNOWN]) || ast.is_type(node, helpers::NUMERIC_TYPES)))
        || untyped_column;
    if convert {
        let comparison = ast.binop(node, Kind::NEQ, &Convert::Number("0"), false);
        ast.replace(node, comparison);
    }
    Ok(())
}

// py: transforms.py::unqualify_columns
pub fn unqualify_columns(ast: &mut Ast, expression: NodeId) -> Res {
    let columns: Vec<_> = ast.find_all(expression, &[Kind::Column], true).collect();
    for column in columns {
        let parts = ast.parts(column)?;
        for &part in &parts[..parts.len().saturating_sub(1)] {
            ast.pop(part);
        }
    }
    Ok(expression)
}

/// Unqualifies the columns of a (UN)PIVOT's FOR clause and IN list.
// py: transforms.py::unqualify_pivot_fields
pub fn unqualify_pivot_fields(ast: &mut Ast, expression: NodeId) -> Res {
    if ast.is(expression, Kind::Pivot) {
        let mut fields = nodes(ast, expression, "fields");
        for field in &mut fields {
            *field = unqualify_columns(ast, *field)?;
        }
        ast.set(expression, "fields", fields);
    }
    Ok(expression)
}

/// The node must be a CREATE.
fn assert_create(ast: &Ast, expression: NodeId) -> Res<()> {
    match ast.is(expression, Kind::Create) {
        true => Ok(()),
        false => Err(SqlglotError::Value("Expected a Create".to_owned())),
    }
}

// py: transforms.py::remove_unique_constraints
pub fn remove_unique_constraints(ast: &mut Ast, expression: NodeId) -> Res {
    assert_create(ast, expression)?;
    let constraints: Vec<_> = ast
        .find_all(expression, &[Kind::UniqueColumnConstraint], true)
        .collect();
    for constraint in constraints {
        let parent = ast[constraint]
            .parent
            .filter(|parent| ast.is_any(*parent, &[Kind::ColumnConstraint, Kind::Constraint]));
        ast.pop(parent.unwrap_or(constraint));
    }
    Ok(expression)
}

/// CTAS with temp tables map to CREATE TEMPORARY VIEW.
// py: transforms.py::ctas_with_tmp_tables_to_create_tmp_view
pub fn ctas_with_tmp_tables_to_create_tmp_view(
    ast: &mut Ast,
    expression: NodeId,
    tmp_storage_provider: Transform,
) -> Res {
    assert_create(ast, expression)?;
    let temporary = ast
        .child(expression, "properties")
        .is_some_and(|properties| {
            let list = nodes(ast, properties, "expressions");
            list.iter().any(|p| ast.is(*p, Kind::TemporaryProperty))
        });
    if ast.kind_name(expression).as_deref() != Some("TABLE") || !temporary {
        return Ok(expression);
    }
    if !ast.expression(expression).truthy() {
        return tmp_storage_provider(ast, expression);
    }
    // not `exists`: Spark rejects IF NOT EXISTS on a temporary view
    let [this, query, replace] =
        ["this", "expression", "replace"].map(|key| ast.get(expression, key).clone());
    Ok(make!(
        ast,
        Kind::Create,
        kind = "TEMPORARY VIEW",
        this,
        replace,
        expression = query
    ))
}

/// Turns the column names of PARTITIONED BY into a schema and takes them out of the table's.
// py: transforms.py::move_schema_columns_to_partitioned_by
pub fn move_schema_columns_to_partitioned_by(ast: &mut Ast, expression: NodeId) -> Res {
    assert_create(ast, expression)?;
    let kind = ast.kind_name(expression);
    let Some(schema) = ast.child(expression, "this") else {
        return Ok(expression);
    };
    if !ast.is(schema, Kind::Schema) || !matches!(kind.as_deref(), Some("TABLE" | "VIEW")) {
        return Ok(expression);
    }
    let Some(property) = ast.find(expression, &[Kind::PartitionedByProperty], true) else {
        return Ok(expression);
    };
    let Some(this) = ast.child(property, "this") else {
        return Ok(expression);
    };
    if ast.is(this, Kind::Schema) {
        return Ok(expression);
    }
    let upper = |ast: &Ast, id| ast.name(id).to_uppercase();
    let names: Vec<_> = nodes(ast, this, "expressions")
        .into_iter()
        .map(|v| upper(ast, v))
        .collect();
    let (partitions, others): (Vec<_>, Vec<_>) = nodes(ast, schema, "expressions")
        .into_iter()
        .partition(|column| names.contains(&upper(ast, *column)));
    ast.set(schema, "expressions", others);
    let partitions = make!(ast, Kind::Schema, expressions = partitions);
    let replacement = make!(ast, Kind::PartitionedByProperty, this = partitions);
    ast.replace(property, replacement);
    ast.set(expression, "this", schema);
    Ok(expression)
}

/// The reverse: the columns of the PARTITIONED BY schema move into the table's schema.
// py: transforms.py::move_partitioned_by_to_schema_columns
pub fn move_partitioned_by_to_schema_columns(ast: &mut Ast, expression: NodeId) -> Res {
    assert_create(ast, expression)?;
    let Some(property) = ast.find(expression, &[Kind::PartitionedByProperty], true) else {
        return Ok(expression);
    };
    let Some(this) = ast.child(property, "this") else {
        return Ok(expression);
    };
    let columns = nodes(ast, this, "expressions");
    let all_typed = columns
        .iter()
        .all(|e| ast.is(*e, Kind::ColumnDef) && ast.get(*e, "kind").truthy());
    if !ast.is(this, Kind::Schema) || !all_typed {
        return Ok(expression);
    }
    let mut names = Vec::new();
    for &e in &columns {
        let name = match ast.child(e, "this") {
            Some(name) if ast.is(name, Kind::Identifier) => ast.copy(name),
            // `to_identifier` takes no other node
            Some(name) => {
                return Err(SqlglotError::Value(format!(
                    "Name needs to be a string or an Identifier, got: {}",
                    ast[name].kind.info().name
                )));
            }
            None => {
                let name = ast.name(e).to_owned();
                ast.identifier(&name, None)
            }
        };
        names.push(name);
    }
    let tuple = make!(ast, Kind::Tuple, expressions = names);
    if let Some(schema) = ast.child(expression, "this") {
        for e in columns {
            ast.append(schema, "expressions", e);
        }
    }
    ast.set(property, "this", tuple);
    Ok(expression)
}

/// Converts struct arguments to aliases, e.g. STRUCT(1 AS y).
// py: transforms.py::struct_kv_to_alias
pub fn struct_kv_to_alias(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Struct) {
        return Ok(expression);
    }
    let mut items = nodes(ast, expression, "expressions");
    for item in &mut items {
        if ast.is(*item, Kind::PropertyEQ)
            && let (Some(this), Some(value)) =
                (ast.child(*item, "this"), ast.child(*item, "expression"))
        {
            let name = match ast.is(this, Kind::Identifier) {
                true => Name::Node(this),
                false => {
                    let message = "Name needs to be a string or an Identifier";
                    return Err(SqlglotError::Value(message.to_owned()));
                }
            };
            *item = ast.alias_(value, Some(name), None, None, true)?;
        }
    }
    ast.set(expression, "expressions", items);
    Ok(expression)
}

/// Turns Oracle's `(+)` predicates in `WHERE` into `LEFT JOIN`s.
// py: transforms.py::eliminate_join_marks
pub fn eliminate_join_marks(ast: &mut Ast, expression: NodeId) -> Res {
    // Without a mark no scope changes, and building scopes is not free
    if !has_join_mark(ast, expression) {
        return Ok(expression);
    }
    // Reversed, so that the main query is checked for left correlation
    let (mut scopes, order) = traverse_scope(ast, expression)?;
    for &scope in order.iter().rev() {
        let query = scopes[scope].expression;
        let Some(clause) = ast.child(query, "where") else {
            continue;
        };
        if !has_join_mark(ast, clause) {
            continue;
        }
        let assert = |holds: bool, message: &str| match holds {
            true => Ok(()),
            false => Err(SqlglotError::Value(message.to_owned())),
        };
        assert(
            !scopes.is_correlated_subquery(ast, scope)?,
            "Correlated queries are not supported",
        )?;
        eliminate_in_query(ast, query, clause)?;
    }
    Ok(expression)
}

fn has_join_mark(ast: &Ast, expression: NodeId) -> bool {
    ast.find_all(expression, &[Kind::Column], true)
        .any(|column| ast.get(column, "join_mark").truthy())
}

/// The body of `eliminate_join_marks` for one query whose `WHERE` has a `(+)`.
// py: transforms.py::eliminate_join_marks
fn eliminate_in_query(ast: &mut Ast, query: NodeId, clause: NodeId) -> Result<(), SqlglotError> {
    let fail = |message: &str| SqlglotError::Value(message.to_owned());
    let joins: Vec<NodeId> = ast
        .get(query, "joins")
        .items()
        .iter()
        .filter_map(Value::as_node)
        .collect();

    // Conjunctive normal form gives clear join terms
    let predicate = ast
        .child(clause, "this")
        .ok_or_else(|| fail("Cannot normalize JOIN predicates"))?;
    let predicate = normalize(ast, predicate, false, MAX_DISTANCE)?;
    if !normalized(ast, predicate, false) {
        return Err(fail("Cannot normalize JOIN predicates"));
    }

    let conditions: Vec<NodeId> = match ast.is(predicate, Kind::And) {
        true => ast.flatten(predicate, true).collect(),
        false => vec![predicate],
    };
    let mut join_ons: Vec<(String, Vec<NodeId>)> = Vec::new();
    for condition in conditions {
        let columns: Vec<NodeId> = ast
            .find_all(condition, &[Kind::Column], true)
            .filter(|&column| ast.get(column, "join_mark").truthy())
            .collect();
        let Some(&first) = columns.first() else {
            continue;
        };
        let table = ast.text(first, "table").to_owned();
        if columns
            .iter()
            .any(|&column| ast.text(column, "table") != table)
        {
            return Err(fail("Cannot combine JOIN predicates from different tables"));
        }
        for column in columns {
            ast.set(column, "join_mark", false);
        }
        match join_ons.iter_mut().find(|(name, _)| *name == table) {
            Some((_, predicates)) => predicates.push(condition),
            None => join_ons.push((table, vec![condition])),
        }
    }

    let mut old_joins: Vec<(String, NodeId)> = Vec::new();
    for join in joins {
        set_named(&mut old_joins, ast.alias_or_name(join).to_owned(), join);
    }
    let source = ast
        .child(query, "from_")
        .ok_or_else(|| fail("Cannot determine which table to use in the new FROM clause"))?;
    let mut new_joins: Vec<(String, NodeId)> = Vec::new();

    for (table, predicates) in join_ons {
        let found = old_joins.iter().find(|(name, _)| *name == table);
        let what = ast
            .child(found.map_or(source, |&(_, join)| join), "this")
            .ok_or_else(|| fail("A join without a table"))?;
        let what = ast.copy(what);
        let name = ast.alias_or_name(what).to_owned();
        let on = ast.and_(&predicates, true, true)?;
        let join = make!(ast, Kind::Join, this = what, on, kind = "LEFT");
        set_named(&mut new_joins, name, join);

        for predicate in predicates {
            while let Some(parent) = ast[predicate].parent
                && ast.is(parent, Kind::Paren)
            {
                ast.replace(parent, predicate);
            }
            let parent = ast[predicate].parent;
            ast.pop(predicate);
            let Some(parent) = parent else {
                continue;
            };
            if ast.is(parent, Kind::Binary) {
                let kept = ast
                    .child(parent, "this")
                    .or_else(|| ast.child(parent, "expression"));
                if let Some(kept) = kept {
                    ast.replace(parent, kept);
                }
            } else if ast.is(parent, Kind::Where) {
                ast.pop(parent);
            }
        }
    }

    let from_name = ast.alias_or_name(source).to_owned();
    if new_joins.iter().any(|(name, _)| *name == from_name) {
        // The first of a set difference, in join order
        let kept = old_joins
            .iter()
            .find(|(name, _)| !new_joins.iter().any(|(new, _)| new == name))
            .and_then(|&(_, join)| ast.child(join, "this"))
            .ok_or_else(|| fail("Cannot determine which table to use in the new FROM clause"))?;
        let from = make!(ast, Kind::From, this = kept);
        ast.set(query, "from_", from);
    }

    if !new_joins.is_empty() {
        for (name, join) in old_joins {
            let from_name = ast.child(query, "from_").map_or("", |from| ast.name(from));
            if new_joins.iter().any(|(new, _)| *new == name) || name == from_name {
                continue;
            }
            if ast.text(join, "kind").is_empty() {
                ast.set(join, "kind", "CROSS");
            }
            new_joins.push((name, join));
        }
        let joins: Vec<NodeId> = new_joins.into_iter().map(|(_, join)| join).collect();
        ast.set(query, "joins", joins);
    }
    Ok(())
}

/// `dict[name] = node`, keeping the first insertion's place.
fn set_named(dict: &mut Vec<(String, NodeId)>, name: String, node: NodeId) {
    match dict.iter_mut().find(|(key, _)| *key == name) {
        Some((_, value)) => *value = node,
        None => dict.push((name, node)),
    }
}

/// Transforms `x > ANY(array)` into Spark's `EXISTS(array, x -> ...)`.
// py: transforms.py::any_to_exists
pub fn any_to_exists(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.may_hold(Kind::Any) || !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let found: Vec<_> = ast.find_all(expression, &[Kind::Any], true).collect();
    for any in found {
        let Some(this) = ast.child(any, "this") else {
            continue;
        };
        let parent = ast[any].parent;
        if ast.is(this, Kind::Query)
            || parent.is_some_and(|p| ast.is_any(p, &[Kind::Like, Kind::ILike]))
        {
            continue;
        }
        let Some(binary) = parent.filter(|p| ast.is(*p, Kind::Binary)) else {
            continue;
        };
        let argument = ast.identifier("x", None);
        ast.replace(any, argument);
        let body = ast.copy(binary);
        let lambda = make!(ast, Kind::Lambda, this = body, expressions = vec![argument]);
        let exists = make!(
            ast,
            Kind::Exists,
            this = ast.unnest(this),
            expression = lambda
        );
        ast.replace(binary, exists);
    }
    Ok(expression)
}

/// Inlines named windows. `should_inline` takes a use and its resolved definition.
// py: transforms.py::eliminate_window_clause
pub fn eliminate_window_clause(
    ast: &mut Ast,
    expression: NodeId,
    should_inline: Option<fn(&Ast, NodeId, NodeId) -> bool>,
) -> Res {
    if !ast.is(expression, Kind::Select) || ast.get(expression, "windows").is_none() {
        return Ok(expression);
    }
    let windows = nodes(ast, expression, "windows");
    ast.set(expression, "windows", Value::None);
    let mut definitions: Vec<(String, NodeId)> = Vec::new();
    let find = |definitions: &[(String, NodeId)], name: &str| {
        let found = definitions.iter().rev().find(|(n, _)| n == name);
        found.map(|(_, window)| *window)
    };

    // py: transforms.py::eliminate_window_clause._inline
    fn inline(ast: &mut Ast, window: NodeId, inherited: NodeId) {
        ast.set(window, "alias", Value::None);
        for key in ["partition_by", "order", "spec"] {
            match ast.get(inherited, key).clone() {
                Value::Node(node) => {
                    let copy = ast.copy(node);
                    ast.set(window, key, copy);
                }
                Value::List(items) => {
                    let copies: Vec<_> = items
                        .iter()
                        .filter_map(Value::as_node)
                        .map(|node| ast.copy(node))
                        .collect();
                    ast.set(window, key, copies);
                }
                Value::None => {}
                value => ast.set(window, key, value),
            }
        }
    }

    for &window in &windows {
        let mut window = window;
        if let Some(inherited) = find(&definitions, &ast.alias(window).to_lowercase()) {
            if should_inline.is_some() {
                window = ast.copy(window);
            }
            inline(ast, window, inherited);
        }
        definitions.push((ast.name(window).to_lowercase(), window));
    }

    let mut keep = Vec::new();
    let mut inlined = Vec::new();
    for window in find_all_in_scope(ast, expression, Kind::Window) {
        let name = ast.alias(window).to_lowercase();
        if let Some(inherited) = find(&definitions, &name) {
            if should_inline.is_none_or(|should| should(ast, window, inherited)) {
                inlined.push(name);
                inline(ast, window, inherited);
            } else {
                keep.push(name);
            }
        }
    }

    if should_inline.is_some() {
        let mut retained = Vec::new();
        for &window in windows.iter().rev() {
            let name = ast.name(window).to_lowercase();
            let alias = ast.alias(window).to_lowercase();
            if inlined.contains(&name) && !keep.contains(&name) {
                inlined.push(alias);
            } else {
                retained.push(window);
                keep.push(alias);
            }
        }
        retained.reverse();
        if !retained.is_empty() {
            ast.set(expression, "windows", retained);
        }
    }
    Ok(expression)
}

/// Names the fields of the structs in an array after those of the first one.
// py: transforms.py::inherit_struct_field_names
pub fn inherit_struct_field_names(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Array) || !ast.get(expression, "struct_name_inheritance").truthy()
    {
        return Ok(expression);
    }
    let items = nodes(ast, expression, "expressions");
    let Some((&first, rest)) = items.split_first() else {
        return Ok(expression);
    };
    let fields = nodes(ast, first, "expressions");
    if !ast.is(first, Kind::Struct) || !fields.iter().all(|f| ast.is(*f, Kind::PropertyEQ)) {
        return Ok(expression);
    }
    let names: Vec<_> = fields
        .iter()
        .filter_map(|f| ast.child(*f, "this"))
        .collect();

    for &item in rest {
        let values = nodes(ast, item, "expressions");
        if values.len() != names.len() {
            continue;
        }
        if ast.is(item, Kind::Tuple) {
            let mut named = Vec::new();
            for (&value, &name) in values.iter().zip(&names) {
                named.push(property_eq(ast, name, value));
            }
            let new_struct = make!(ast, Kind::Struct, expressions = named);
            ast[new_struct].dtype = ast.type_of(item);
            ast.replace(item, new_struct);
        } else if ast.is(item, Kind::Struct) {
            let mut named = Vec::new();
            for (&value, &name) in values.iter().zip(&names) {
                named.push(match ast.is(value, Kind::PropertyEQ) {
                    true => value,
                    false => property_eq(ast, name, value),
                });
            }
            ast.set(item, "expressions", named);
        }
    }
    Ok(expression)
}

fn property_eq(ast: &mut Ast, name: NodeId, value: NodeId) -> NodeId {
    let dtype = ast.type_of(value);
    let name = ast.copy(name);
    let property = make!(ast, Kind::PropertyEQ, this = name, expression = value);
    ast[property].dtype = dtype;
    property
}
