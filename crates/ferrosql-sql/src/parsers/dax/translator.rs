//! Port of the `_Table` and `_Translator` classes of `sqlglot/parsers/dax.py`, which translate an
//! `EVALUATE`'s table expression into a `SELECT`.

use std::cell::RefCell;
use std::rc::Rc;

use super::is_null_node;
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::expressions::{JoinOptions, Name};
use crate::optimizer::schema::MappingSchema;

type Res<T = NodeId> = Result<T, SqlglotError>;

/// The parser's `schema`.
type Schema = Option<Rc<RefCell<MappingSchema>>>;

/// A `DEFINE VAR`.
pub(super) struct Variable {
    /// The upper-cased name.
    pub key: String,
    pub name: NodeId,
    pub value: NodeId,
}

/// Python's dict of a table's output names and their DAX columns.
type Columns = Vec<(String, NodeId)>;

/// `dict[key] = value`, which keeps the position of a key that is already there.
fn put<K: PartialEq, V>(entries: &mut Vec<(K, V)>, key: K, value: V) {
    match entries.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = value,
        None => entries.push((key, value)),
    }
}

fn get<'a, K: PartialEq, V>(entries: &'a [(K, V)], key: &K) -> Option<&'a V> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn require(value: Option<NodeId>, name: &str) -> Res {
    value.ok_or_else(|| SqlglotError::Value(format!("'{name}'")))
}

fn expressions_of(ast: &Ast, id: NodeId) -> Vec<NodeId> {
    ast.expressions(id)
        .iter()
        .filter_map(Value::as_node)
        .collect()
}

/// `node.transform(fun, copy=False)` with a `fun` that can raise.
#[recursive::recursive]
fn transform(
    ast: &mut Ast,
    id: NodeId,
    mut fun: impl FnMut(&mut Ast, NodeId) -> Res,
) -> Res {
    let mut failure = None;
    let root = ast.transform(id, |ast, node| {
        if failure.is_some() {
            return node.into();
        }
        match fun(ast, node) {
            Ok(new) => new.into(),
            Err(error) => {
                failure = Some(error);
                node.into()
            }
        }
    });
    match failure {
        Some(error) => Err(error),
        None => require(root.as_node(), "expression"),
    }
}

// py: parsers/dax.py::_reference
fn reference(ast: &Ast, column: NodeId) -> Option<String> {
    // A bare, unquoted name, e.g. __DS0Core, can name a variable: this is its upper-cased name.
    let quoted = ast
        .child(column, "this")
        .is_some_and(|this| ast.get(this, "quoted").truthy());
    if !ast.text(column, "table").is_empty() || quoted {
        return None;
    }
    Some(ast.name(column).to_uppercase())
}

// py: parsers/dax.py::_key
fn key(ast: &Ast, column: NodeId) -> (String, String) {
    (
        ast.text(column, "table").to_lowercase(),
        ast.name(column).to_lowercase(),
    )
}

// py: parsers/dax.py::_shared
fn shared(ast: &Ast, a: &str, a_column: NodeId, b: &str, b_column: NodeId) -> bool {
    // Columns are shared if they hold the same model column, or are the same computed column under
    // the same name.
    if !ast.text(a_column, "table").is_empty() {
        return key(ast, a_column) == key(ast, b_column);
    }
    a_column == b_column && a.to_lowercase() == b.to_lowercase()
}

// py: parsers/dax.py::_is_measure
fn is_measure(ast: &mut Ast, schema: &mut MappingSchema, column: NodeId) -> Res<bool> {
    // A table's reference to none of its columns is to a measure, if the schema has the table.
    let name = require(ast.child(column, "table"), "table")?;
    let table = table_node(ast, name);
    if schema.column_names(ast, table, false)?.is_empty() {
        return Ok(false);
    }
    let this = require(ast.child(column, "this"), "this")?;
    Ok(!schema.has_column(ast, table, this)?)
}

// py: parsers/dax.py::_is_call
fn is_call(ast: &Ast, node: NodeId, name: &str) -> bool {
    ast.is(node, Kind::Anonymous) && ast.name(node).to_uppercase() == name
}

// py: parsers/dax.py::_outer
fn outer(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    ast.walk_pruned(expression, true, |node| ast.is(node, Kind::Subquery))
        .collect()
}

// py: parsers/dax.py::_is_calculate
fn is_calculate(ast: &Ast, node: NodeId) -> bool {
    // CALCULATE without filters computes its expression in the context it's in.
    is_call(ast, node, "CALCULATE") && ast.expressions(node).len() == 1
}

/// `node.expressions[0].pop()`.
fn pop_first(ast: &mut Ast, node: NodeId) -> Res {
    let first = require(expressions_of(ast, node).first().copied(), "expressions")?;
    ast.pop(first);
    Ok(first)
}

// py: parsers/dax.py::_enclosed
fn enclosed(ast: &Ast, node: NodeId) -> bool {
    ast.find_ancestor(node, &[Kind::Subquery, Kind::AggFunc])
        .is_some()
}

// py: parsers/dax.py::_aggregations
fn aggregations(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    let prune = |n| ast.is(n, Kind::Subquery) || ast.is(n, Kind::AggFunc);
    ast.walk_pruned(expression, true, prune)
        .filter(|&n| ast.is(n, Kind::AggFunc))
        .collect()
}

// py: parsers/dax.py::_aggregation_key
fn aggregation_key(ast: &mut Ast, node: NodeId) -> Res<(String, String)> {
    if ast.is(node, Kind::Agg) {
        let this = require(ast.child(node, "this"), "this")?;
        return Ok(key(ast, this));
    }
    let copy = ast.copy(node);
    let sql = Dialect::get_or_raise("")?.generate(ast, copy, Default::default())?;
    Ok((String::new(), sql))
}

/// A table expression's SELECT, with its output names' DAX columns (None if unknown) and, if it
/// doesn't read the model directly, the model table its rows were read from (its context).
// py: parsers/dax.py::_Table
#[derive(Clone)]
struct Table {
    query: NodeId,
    columns: Option<Columns>,
    model: bool,
    /// Set for a model table read from the schema.
    schema: Schema,
    context: Option<Rc<Table>>,
    qualifier: Option<NodeId>,
}

impl Table {
    fn new(query: NodeId, columns: Option<Columns>, model: bool) -> Self {
        Self {
            query,
            columns,
            model,
            schema: None,
            context: None,
            qualifier: None,
        }
    }

    fn entries(&self) -> &[(String, NodeId)] {
        self.columns.as_deref().unwrap_or_default()
    }

    // py: parsers/dax.py::_plain
    fn plain(&self, ast: &mut Ast) -> Res<bool> {
        // Reads its source's rows as they are, or joined with their measures, so its WHERE and
        // projection can still change.
        let query = self.query;
        Ok(ast
            .selects(query)?
            .into_iter()
            .all(|s| ast.is(s, Kind::Column) || ast.is(s, Kind::Star))
            && !["group", "having", "limit", "order"]
                .iter()
                .any(|arg| ast.get(query, arg).truthy())
            && (self.qualifier.is_some() || !ast.get(query, "joins").truthy()))
    }

    // py: parsers/dax.py::_grouped
    fn grouped(&self, ast: &Ast) -> bool {
        // Its rows are the model's groups, e.g. SUMMARIZECOLUMNS', which HAVING filters.
        let has = |arg| ast.get(self.query, arg).truthy();
        self.model && (has("group") || has("having")) && !has("limit")
    }

    // py: parsers/dax.py::_Table.is_filter
    fn is_filter(&self, ast: &mut Ast) -> Res<bool> {
        // A filter table, e.g. TREATAS's, is the SELECT of the model's rows it keeps: its WHERE.
        Ok(self.model && ast.get(self.query, "from_").truthy() && self.plain(ast)?)
    }

    // py: parsers/dax.py::_Table.source
    fn source(&self) -> Option<Rc<Table>> {
        match self.model {
            true => Some(Rc::new(self.clone())),
            false => self.context.clone(),
        }
    }

    // py: parsers/dax.py::_Table.subquery
    fn subquery(&self, ast: &mut Ast) -> Res<Table> {
        let subquery = ast.subquery(self.query, Some(Name::Str("_q_0")), false)?;
        let query = select_all(ast, subquery)?;
        Ok(Table {
            context: self.source(),
            ..Table::new(query, self.columns.clone(), false)
        })
    }

    /// The projected table, and whether it is `self`.
    // py: parsers/dax.py::_Table.projectable
    fn projectable(&self, ast: &mut Ast) -> Res<(Table, bool)> {
        Ok(
            match self.plain(ast)? && !ast.get(self.query, "distinct").truthy() {
                true => (self.clone(), true),
                false => (self.subquery(ast)?, false),
            },
        )
    }

    // py: parsers/dax.py::_Table.select
    fn select(&self, ast: &mut Ast, columns: &[(NodeId, NodeId)]) -> Res<Table> {
        let (selects, names) = named_columns(ast, columns)?;
        let query = ast.query_select(self.query, &selects, false, false)?;
        Ok(Table {
            context: self.context.clone(),
            ..Table::new(query, Some(names), self.model)
        })
    }

    // py: parsers/dax.py::_Table._resolve
    fn resolve_name(ast: &Ast, columns: &[(String, NodeId)], column: NodeId) -> Option<String> {
        let wanted = key(ast, column);
        let by_name = match ast.text(column, "table").is_empty() {
            true => columns.iter().find(|(n, _)| n.to_lowercase() == wanted.1),
            false => None,
        };
        by_name
            .filter(|(n, _)| !n.is_empty())
            .or_else(|| columns.iter().find(|(_, c)| key(ast, *c) == wanted))
            .map(|(n, _)| n.clone())
    }

    // py: parsers/dax.py::_Table.lineage
    fn lineage(&self, ast: &Ast, column: NodeId) -> Option<NodeId> {
        let Some(columns) = &self.columns else {
            return (self.model && !ast.text(column, "table").is_empty()).then_some(column);
        };
        let name = Self::resolve_name(ast, columns, column)?;
        get(columns, &name).copied()
    }

    /// Resolves column references against the table's columns. Where measures can be computed, a
    /// reference to none of them is a measure, e.g. [Revenue], and an aggregation that CALCULATE
    /// doesn't compute in a row's context is the total.
    // py: parsers/dax.py::_Table.scope
    #[recursive::recursive]
    fn scope(&self, ast: &mut Ast, expression: NodeId, measures: bool, copy: bool) -> Res {
        let expression = match copy {
            true => ast.copy(expression),
            false => expression,
        };
        transform(ast, expression, |ast, node| self.resolve(ast, node, measures))
    }

    /// A row's model columns filter it; without them, it's the total.
    fn computed(&self, ast: &mut Ast, value: NodeId) -> Res {
        let filtered = self
            .entries()
            .iter()
            .any(|(_, c)| !ast.text(*c, "table").is_empty());
        match filtered {
            true => Ok(value),
            false => total(ast, value, self.source().as_deref()),
        }
    }

    fn resolve(&self, ast: &mut Ast, node: NodeId, measures: bool) -> Res {
        if !(ast.is(node, Kind::Column) || ast.is(node, Kind::Func)) || enclosed(ast, node) {
            return Ok(node);
        }
        if is_calculate(ast, node) {
            let first = pop_first(ast, node)?;
            if !measures {
                return self.scope(ast, first, measures, false);
            }
            let value = aggregated(ast, first)?;
            return match aggregations(ast, value).is_empty() {
                true => Ok(value),
                false => self.computed(ast, value),
            };
        }
        if ast.is(node, Kind::AggFunc) {
            return match measures {
                true => total(ast, node, self.source().as_deref()),
                false => Ok(node),
            };
        }
        if !ast.is(node, Kind::Column) {
            return Ok(node);
        }
        let Some(columns) = &self.columns else {
            if self.model {
                return Ok(node);
            }
            let this = ast.get(node, "this").clone();
            return Ok(ast.create(Kind::Column, [("this", this)]));
        };
        if let Some(name) = Self::resolve_name(ast, columns, node) {
            let column = require(get(columns, &name).copied(), &name)?;
            if self.model && !ast.text(column, "table").is_empty() {
                return Ok(ast.copy(column));
            }
            return Ok(qualified(ast, &name, self.qualifier));
        }
        // A reference to none of them is a measure, unless the schema says it's another table's
        // column, or it's an argument of a call this doesn't translate.
        if !measures || ast.find_ancestor(node, &[Kind::Anonymous]).is_some() {
            return Ok(node);
        }
        if let Some(schema) = &self.schema
            && !ast.text(node, "table").is_empty()
            && !is_measure(ast, &mut schema.borrow_mut(), node)?
        {
            return Ok(node);
        }
        let agg = ast.create(Kind::Agg, [("this", node.into())]);
        self.computed(ast, agg)
    }

    /// Resolves expressions computed for each row, with the table to add them to. A measure is
    /// computed with the row's model columns, alone, filtering it.
    // py: parsers/dax.py::_Table.row_context
    fn row_context(
        &self,
        ast: &mut Ast,
        expressions: &[NodeId],
        projection: bool,
    ) -> Res<(Table, Vec<NodeId>)> {
        let scoped = self.scope_all(ast, expressions)?;
        let measures: Vec<NodeId> = scoped.iter().flat_map(|&e| aggregations(ast, e)).collect();
        if measures.is_empty() {
            let (table, same) = match projection {
                true => self.projectable(ast)?,
                false => (self.clone(), true),
            };
            let scoped = match same {
                true => scoped,
                false => table.scope_all(ast, expressions)?,
            };
            return Ok((table, scoped));
        }

        let query = self.query;
        let mut model = Vec::new();
        for &(_, column) in self.entries() {
            if !ast.text(column, "table").is_empty() {
                put(&mut model, key(ast, column), column);
            }
        }
        // Rows unique on their model columns are grouped by them, unless other columns filter them,
        // which their measures mustn't see; others are joined with their measures.
        let unfiltered = match ast.child(query, "where") {
            Some(clause) => ast
                .find_all(clause, &[Kind::Column], true)
                .all(|c| get(&model, &key(ast, c)).is_some()),
            None => true,
        };
        if unfiltered {
            if self.model && self.plain(ast)? && ast.get(query, "distinct").truthy() {
                let star = ast.create(Kind::Star, []);
                let selects = ast.selects(query)?;
                if matches!(selects[..], [only] if ast.eq(only, star))
                    && !self.entries().is_empty()
                {
                    let columns: Vec<NodeId> =
                        self.entries().iter().map(|&(_, c)| ast.copy(c)).collect();
                    ast.query_select(query, &columns, false, false)?;
                }
                ast.set(query, "distinct", Value::None);
                let groups: Vec<NodeId> = ast
                    .selects(query)?
                    .into_iter()
                    .map(|s| ast.copy(s))
                    .collect();
                ast.group_by(query, Kind::Group, &groups, true, false)?;
                return Ok((self.clone(), scoped));
            }
            // A summary's projection can't be replaced: its columns are computed with its groups.
            if !projection && self.grouped(ast) {
                let groups = ast
                    .child(query, "group")
                    .map(|group| expressions_of(ast, group))
                    .unwrap_or_default();
                let keys: Vec<_> = groups
                    .iter()
                    .map(|&g| ast.is(g, Kind::Column).then(|| key(ast, g)))
                    .collect();
                let same = keys
                    .iter()
                    .all(|k| k.as_ref().is_some_and(|k| get(&model, k).is_some()))
                    && model.iter().all(|(k, _)| keys.iter().any(|g| g.as_ref() == Some(k)));
                if same {
                    return Ok((self.clone(), scoped));
                }
            }
        }
        let model: Vec<NodeId> = model.into_iter().map(|(_, column)| column).collect();
        self.join_measures(ast, expressions, &measures, &model)
    }

    /// `[self.scope(e, measures=True) for e in expressions]`.
    fn scope_all(&self, ast: &mut Ast, expressions: &[NodeId]) -> Res<Vec<NodeId>> {
        expressions
            .iter()
            .map(|&e| self.scope(ast, e, true, true))
            .collect()
    }

    // py: parsers/dax.py::_Table._join_measures
    fn join_measures(
        &self,
        ast: &mut Ast,
        expressions: &[NodeId],
        aggregations: &[NodeId],
        model: &[NodeId],
    ) -> Res<(Table, Vec<NodeId>)> {
        let mut measures = Vec::new();
        for &aggregation in aggregations {
            let key = aggregation_key(ast, aggregation)?;
            put(&mut measures, key, aggregation);
        }
        let values: Vec<NodeId> = measures.iter().map(|(_, m)| *m).collect();
        let query = measures_query(ast, &values, model)?;
        let groups: Vec<NodeId> = model.iter().map(|&c| ast.copy(c)).collect();
        ast.group_by(query, Kind::Group, &groups, true, false)?;

        let mut columns: Vec<(NodeId, NodeId)> =
            model.iter().map(|&c| (c, ast.copy(c))).collect();
        for (i, &m) in values.iter().enumerate() {
            columns.push(match ast.is(m, Kind::Agg) {
                true => {
                    let this = require(ast.child(m, "this"), "this")?;
                    let name = ast.name(this).to_owned();
                    (this, alias(ast, m, &name))
                }
                false => {
                    let name = format!("_m{i}");
                    (qualified(ast, &name, None), alias(ast, m, &name))
                }
            });
        }
        let grouped = Table::new(query, None, true).select(ast, &columns)?;

        let joined = joined(ast, self, &grouped, Some("LEFT"))?;
        let names: Vec<String> = self.entries().iter().map(|(n, _)| n.clone()).collect();
        let selects: Vec<NodeId> = names
            .iter()
            .map(|name| qualified(ast, name, joined.left))
            .collect();
        ast.query_select(joined.query, &selects, true, false)?;
        let table = Table {
            schema: self.schema.clone(),
            context: self.source(),
            qualifier: joined.left,
            ..Table::new(joined.query, self.columns.clone(), false)
        };
        let refs: Vec<_> = measures
            .into_iter()
            .zip(grouped.entries().iter().skip(model.len()))
            .map(|((key, _), (name, _))| (key, qualified(ast, name, joined.right)))
            .collect();

        let mut scoped = Vec::with_capacity(expressions.len());
        for &e in expressions {
            let e = table.scope(ast, e, true, true)?;
            scoped.push(transform(ast, e, |ast, node| {
                if ast.is(node, Kind::AggFunc) && !enclosed(ast, node) {
                    let key = aggregation_key(ast, node)?;
                    let column = require(get(&refs, &key).copied(), &key.1)?;
                    return Ok(ast.copy(column));
                }
                Ok(node)
            })?);
        }
        Ok((table, scoped))
    }
}

/// `exp.select("*").from_(expression, copy=False)`.
fn select_all(ast: &mut Ast, expression: NodeId) -> Res {
    let star = ast.create(Kind::Star, []);
    let select = ast.select(&[star], false)?;
    Ok(ast.from_(select, expression, false))
}

/// `exp.Table(this=name.copy())`.
fn table_node(ast: &mut Ast, name: NodeId) -> NodeId {
    let this = ast.copy(name);
    ast.create(Kind::Table, [("this", this.into())])
}

// py: parsers/dax.py::_named_columns
fn named_columns(ast: &mut Ast, columns: &[(NodeId, NodeId)]) -> Res<(Vec<NodeId>, Columns)> {
    // Model columns whose names clash are named like Power BI names them, e.g. "Customer[Name]".
    let counts: Vec<String> = columns
        .iter()
        .map(|&(_, s)| ast.alias_or_name(s).to_lowercase())
        .collect();
    let mut selects = Vec::with_capacity(columns.len());
    let mut names = Vec::with_capacity(columns.len());
    for &(column, mut select) in columns {
        let name = ast.alias_or_name(select).to_lowercase();
        let table = ast.text(column, "table").to_owned();
        if counts.iter().filter(|n| **n == name).count() > 1 && !table.is_empty() {
            let name = format!("{table}[{}]", ast.name(column));
            let this = ast.unalias(select);
            select = alias(ast, this, &name);
        }
        selects.push(select);
        put(&mut names, ast.alias_or_name(select).to_owned(), column);
    }
    Ok((selects, names))
}

/// `exp.to_identifier(name, quoted=True)`.
fn quoted(ast: &mut Ast, name: &str) -> NodeId {
    ast.create(
        Kind::Identifier,
        [("this", name.into()), ("quoted", true.into())],
    )
}

// py: parsers/dax.py::_alias
fn alias(ast: &mut Ast, expression: NodeId, name: &str) -> NodeId {
    let name = quoted(ast, name);
    let pairs = [("this", expression.into()), ("alias", name.into())];
    ast.create(Kind::Alias, pairs)
}

// py: parsers/dax.py::_qualified
fn qualified(ast: &mut Ast, name: &str, table: Option<NodeId>) -> NodeId {
    let this = quoted(ast, name);
    let table = table.map(|table| ast.copy(table));
    let pairs = [("this", this.into()), ("table", table.into())];
    ast.create(Kind::Column, pairs)
}

// py: parsers/dax.py::_ordered
fn ordered(ast: &mut Ast, this: NodeId, desc: bool) -> NodeId {
    // BLANK sorts first ascending, last descending.
    let pairs = [
        ("this", this.into()),
        ("desc", desc.then_some(true).into()),
        ("nulls_first", (!desc).into()),
    ];
    ast.create(Kind::Ordered, pairs)
}

// py: parsers/dax.py::_order_direction
fn order_direction(ast: &Ast, arg: NodeId) -> Option<bool> {
    if ast.is(arg, Kind::Column)
        && let Some(name @ ("ASC" | "DESC")) = reference(ast, arg).as_deref()
    {
        return Some(name == "DESC");
    }
    if ast.is(arg, Kind::Boolean) {
        return Some(!ast.get(arg, "this").truthy());
    }
    if !ast.is_number(arg) {
        return None;
    }
    let literal = match ast.is(arg, Kind::Neg) {
        true => ast.child(arg, "this")?,
        false => arg,
    };
    let value: f64 = ast.text(literal, "this").parse().ok()?;
    match value {
        0.0 => Some(true),
        1.0 if literal == arg => Some(false),
        _ => None,
    }
}

// py: parsers/dax.py::_sorted
fn sorted(ast: &mut Ast, mut table: Table, order: &[NodeId], count: Option<NodeId>) -> Res<Table> {
    if ast.get(table.query, "limit").truthy() {
        let current = ast.child(table.query, "order");
        let scoped = table.scope_all(ast, order)?;
        if count.is_none()
            && let Some(current) = current
        {
            let current = expressions_of(ast, current);
            let same = current.len() == scoped.len()
                && current.iter().zip(&scoped).all(|(&a, &b)| {
                    ast.get(a, "desc").truthy() == ast.get(b, "desc").truthy()
                        && match (ast.child(a, "this"), ast.child(b, "this")) {
                            (Some(a), Some(b)) => ast.eq(a, b),
                            _ => false,
                        }
                });
            if same {
                return Ok(table);
            }
        }
        table = table.subquery(ast)?;
    }

    let (table, scoped) = table.row_context(ast, order, false)?;
    let query = table.query;
    if !scoped.is_empty() {
        ast.order_by(query, &scoped, true, false)?;
    }
    if let Some(count) = count {
        let pairs = [
            ("rows", true.into()),
            ("with_ties", (!order.is_empty()).into()),
        ];
        let options = ast.create(Kind::LimitOptions, pairs);
        let pairs = [
            ("direction", "FIRST".into()),
            ("count", count.into()),
            ("limit_options", options.into()),
        ];
        let fetch = ast.create(Kind::Fetch, pairs);
        ast.set(query, "limit", fetch);
    }
    Ok(table)
}

// py: parsers/dax.py::_aggregated
fn aggregated(ast: &mut Ast, measure: NodeId) -> Res {
    // A measure expression's bare references are to measures, except in calls this doesn't
    // translate.
    transform(ast, measure, |ast, node| {
        if !(ast.is(node, Kind::Column) || ast.is(node, Kind::Anonymous)) || enclosed(ast, node) {
            return Ok(node);
        }
        if is_calculate(ast, node) {
            let first = pop_first(ast, node)?;
            return aggregated(ast, first);
        }
        if ast.is(node, Kind::Column) && ast.find_ancestor(node, &[Kind::Anonymous]).is_none() {
            return Ok(ast.create(Kind::Agg, [("this", node.into())]));
        }
        Ok(node)
    })
}

/// `exp.select()`, which stores an empty list of projections.
fn empty_select(ast: &mut Ast) -> NodeId {
    ast.create(Kind::Select, [("expressions", Value::List(Vec::new()))])
}

// py: parsers/dax.py::_measures_query
fn measures_query(ast: &mut Ast, measures: &[NodeId], columns: &[NodeId]) -> Res {
    // The query reads the measures' table, through which other tables' columns are reached: that of
    // the first column they aggregate, else of their first column, else of the first of the columns.
    let has_table = |ast: &Ast, c: NodeId| !ast.text(c, "table").is_empty();
    let mut sources: Vec<NodeId> = measures
        .iter()
        .flat_map(|&m| outer(ast, m))
        .filter(|&c| ast.is(c, Kind::Column) && has_table(ast, c))
        .collect();
    sources.sort_by_key(|&c| !ast[c].parent.is_some_and(|p| ast.is(p, Kind::Agg)));
    sources.extend(columns.iter().copied().filter(|&c| has_table(ast, c)));
    let query = empty_select(ast);
    if let Some(&source) = sources.first() {
        let name = require(ast.child(source, "table"), "table")?;
        let table = table_node(ast, name);
        ast.from_(query, table, false);
    }
    Ok(query)
}

// py: parsers/dax.py::_total
fn total(ast: &mut Ast, measure: NodeId, source: Option<&Table>) -> Res {
    // Read from the rows' model table if it doesn't name its own, so it isn't computed per group.
    let query = measures_query(ast, &[measure], &[])?;
    ast.query_select(query, &[measure], true, false)?;
    if let Some(from) = source.and_then(|s| ast.child(s.query, "from_"))
        && !ast.get(query, "from_").truthy()
    {
        let this = require(ast.child(from, "this"), "this")?;
        let this = ast.copy(this);
        ast.from_(query, this, false);
    }
    Ok(ast.subquery(query, None, false)?)
}

// py: parsers/dax.py::_expand_aliases
fn expand_aliases(ast: &mut Ast, query: NodeId, expression: NodeId) -> Res {
    let mut aliases = Vec::new();
    for s in ast.selects(query)? {
        if ast.is(s, Kind::Alias)
            && let Some(this) = ast.child(s, "this")
        {
            put(&mut aliases, ast.alias(s).to_lowercase(), this);
        }
    }
    transform(ast, expression, |ast, node| {
        if !ast.is(node, Kind::Column)
            || !ast.text(node, "table").is_empty()
            || ast.find_ancestor(node, &[Kind::Subquery]).is_some()
        {
            return Ok(node);
        }
        let Some(&this) = get(&aliases, &ast.name(node).to_lowercase()) else {
            return Ok(node);
        };
        let wrap = [Kind::Binary, Kind::Predicate, Kind::Unary]
            .iter()
            .any(|kind| ast.is(this, *kind));
        let copy = ast.copy(this);
        Ok(match wrap {
            true => ast.create(Kind::Paren, [("this", copy.into())]),
            false => copy,
        })
    })
}

// py: parsers/dax.py::_target
fn target(ast: &mut Ast, columns: Vec<NodeId>) -> NodeId {
    match columns[..] {
        [column] => column,
        _ => ast.create(Kind::Tuple, [("expressions", columns.into())]),
    }
}

// py: parsers/dax.py::_arguments
fn arguments(args: &[NodeId], count: usize) -> Res<&[NodeId]> {
    args.get(..count)
        .ok_or_else(|| SqlglotError::parse(format!("Expecting {count} arguments")))
}

fn two(args: &[NodeId]) -> Res<(NodeId, NodeId)> {
    let found = arguments(args, 2)?;
    Ok((found[0], found[1]))
}

// py: parsers/dax.py::_pairs
fn pairs(ast: &Ast, args: &[NodeId], names_first: bool) -> Vec<(String, NodeId)> {
    // "name", expression, ... or, if names aren't first, expression, "name", ...
    args.as_chunks::<2>()
        .0
        .iter()
        .map(|&[first, second]| {
            let (name, value) = match names_first {
                true => (first, second),
                false => (second, first),
            };
            (ast.name(name).to_owned(), value)
        })
        .collect()
}

// py: parsers/dax.py::_summarized
fn summarized(ast: &mut Ast, table: Table, columns: &[NodeId]) -> Res<Table> {
    let (table, _) = table.projectable(ast)?;
    let mut selects = Vec::new();
    for &c in columns {
        if ast.is(c, Kind::Column) {
            let lineage = table.lineage(ast, c).unwrap_or(c);
            selects.push((lineage, table.scope(ast, c, false, true)?));
        }
    }
    let table = table.select(ast, &selects)?;
    ast.distinct(table.query, &[], true, false);
    Ok(table)
}

// py: parsers/dax.py::_column_name
fn column_name(name: &str) -> String {
    // Power BI names a column's copy after it, e.g. "'Customer'[Plan]", which names it "Plan".
    match (name.rfind('['), name.strip_suffix(']')) {
        (Some(start), Some(inner)) => inner[start + 1..].replace("]]", "]"),
        _ => name.to_owned(),
    }
}

// py: parsers/dax.py::_source
fn source(ast: &mut Ast, table: &Table, name: &str, taken: &str) -> Res {
    // A table read whole, e.g. a CTE, is joined directly, under the alias if its name is taken; a
    // subquery read whole, under the alias.
    let query = table.query;
    let from = require(ast.child(query, "from_"), "from_")?;
    let source = require(ast.child(from, "this"), "this")?;
    let star = ast.create(Kind::Star, []);
    let whole = table.plain(ast)?
        && matches!(ast.selects(query)?[..], [only] if ast.eq(only, star))
        && !ast.get(query, "where").truthy()
        && !ast.get(query, "distinct").truthy();
    if !whole {
        return Ok(ast.subquery(query, Some(Name::Str(name)), false)?);
    }
    if ast.is(source, Kind::Subquery) || ast.name(source).to_lowercase() == taken {
        return Ok(ast.alias_(source, Some(Name::Str(name)), Some(&[]), None, false)?);
    }
    Ok(source)
}

// py: parsers/dax.py::_matching
fn matching(ast: &mut Ast, columns: &[NodeId], table: &Table, names: &[String]) -> Res {
    // Whether the columns' values, BLANK included, are in a row of the table's columns of the names
    let source = ast.subquery(table.query, Some(Name::Str("_q_0")), false)?;
    let table_alias = require(ast.child(source, "alias"), "alias")?;
    let name = require(ast.child(table_alias, "this"), "this")?;
    let mut on = Vec::new();
    for (&c, n) in columns.iter().zip(names) {
        let this = ast.copy(c);
        let other = qualified(ast, n, Some(name));
        let pairs = [("this", this.into()), ("expression", other.into())];
        on.push(ast.create(Kind::NullSafeEQ, pairs));
    }
    let one = ast.number("1");
    let query = ast.select(&[one], false)?;
    let query = ast.from_(query, source, false);
    let condition = ast.and_(&on, false, true)?;
    let query = ast.where_(query, &[condition], true, false)?;
    Ok(ast.create(Kind::Exists, [("this", query.into())]))
}

/// What `_joined` returns.
struct Joined {
    query: NodeId,
    on: Vec<(String, String)>,
    /// The sources' identifiers; `None` for a source read as an unknown function.
    left: Option<NodeId>,
    right: Option<NodeId>,
}

// py: parsers/dax.py::_joined
fn joined(ast: &mut Ast, left: &Table, right: &Table, join_type: Option<&str>) -> Res<Joined> {
    // Rows match on the columns the tables share, or, if they're unknown, those of the same names.
    let natural = left.columns.is_none() || right.columns.is_none();
    let mut on = Vec::new();
    for (a, a_column) in left.entries() {
        for (b, b_column) in right.entries() {
            if shared(ast, a, *a_column, b, *b_column) {
                on.push((a.clone(), b.clone()));
            }
        }
    }
    let left_source = source(ast, left, "_q_0", "")?;
    let taken = ast.alias_or_name(left_source).to_lowercase();
    let name = if taken == "_q_1" { "_q_2" } else { "_q_1" };
    let right_source = source(ast, right, name, &taken)?;
    // Columns are qualified by the sources' identifiers, which keep their quotes.
    let identifier = |ast: &Ast, source: NodeId| {
        let holder = ast.child(source, "alias").unwrap_or(source);
        ast.child(holder, "this")
    };
    let left_alias = identifier(ast, left_source);
    let right_alias = identifier(ast, right_source);
    // Total rows have blank keys, which match.
    let mut conditions = Vec::new();
    for (a, b) in &on {
        let this = qualified(ast, a, left_alias);
        let other = qualified(ast, b, right_alias);
        let pairs = [("this", this.into()), ("expression", other.into())];
        conditions.push(ast.create(Kind::NullSafeEQ, pairs));
    }
    let mut condition = match conditions.is_empty() {
        true => None,
        false => Some(ast.and_(&conditions, false, true)?),
    };
    if !natural && condition.is_none() {
        condition = Some(ast.create(Kind::Boolean, [("this", true.into())]));
    }
    let parsed = (natural || join_type.is_some()).then(|| {
        let mut pairs = Vec::new();
        if natural {
            pairs.push(("method", Value::from("NATURAL")));
        }
        if let Some(side) = join_type {
            pairs.push(("side", Value::from(side)));
        }
        ast.create(Kind::Join, pairs)
    });
    let query = empty_select(ast);
    let query = ast.from_(query, left_source, false);
    let options = JoinOptions {
        on: condition.as_slice(),
        using: &[],
        join_type: parsed,
        join_alias: None,
    };
    let query = ast.join(query, right_source, options, true, false)?;
    Ok(Joined {
        query,
        on,
        left: left_alias,
        right: right_alias,
    })
}

/// SUMX and co. over a model table aggregate their row expression.
// py: parsers/dax.py::_ITERATIONS
fn iteration(name: &str) -> Option<Kind> {
    Some(match name {
        "AVERAGEX" => Kind::Avg,
        "COUNTX" => Kind::Count,
        "MAXX" => Kind::Max,
        "MINX" => Kind::Min,
        "SUMX" => Kind::Sum,
        _ => return None,
    })
}

/// Translates an EVALUATE's table expression into a SELECT. A table variable used more than once
/// is a CTE, unless it's a filter table, which is copied.
// py: parsers/dax.py::_Translator
pub(super) struct Translator<'a> {
    ast: &'a mut Ast,
    state: State<'a>,
}

impl<'a> Translator<'a> {
    pub(super) fn new(
        ast: &'a mut Ast,
        variables: &'a [Variable],
        schema: Option<MappingSchema>,
    ) -> Self {
        let state = State {
            variables,
            schema: schema.map(|schema| Rc::new(RefCell::new(schema))),
            names: Vec::new(),
            uses: Vec::new(),
            active: Vec::new(),
            tables: Vec::new(),
        };
        Self { ast, state }
    }

    pub(super) fn evaluate(mut self, query: NodeId, order: &[NodeId]) -> Res {
        self.state.evaluate(self.ast, query, order)
    }
}

struct State<'a> {
    variables: &'a [Variable],
    uses: Vec<(String, usize)>,
    /// The variables being translated, whose names, in their own expressions, name tables.
    active: Vec<String>,
    tables: Vec<(String, Table)>,
    schema: Schema,
    /// The names of the model's columns, as the query writes them, by their lower-cased keys.
    names: Vec<((String, String), NodeId)>,
}

impl State<'_> {
    fn definition(&self, name: &str) -> Res<(NodeId, NodeId)> {
        let found = self.variables.iter().find(|v| v.key == name);
        let variable = found.ok_or_else(|| SqlglotError::Value(format!("'{name}'")))?;
        Ok((variable.name, variable.value))
    }

    fn uses(&self, name: &String) -> usize {
        get(&self.uses, name).copied().unwrap_or_default()
    }

    // py: parsers/dax.py::_Translator._count_uses
    #[recursive::recursive]
    fn count_uses(&mut self, ast: &mut Ast, expression: NodeId) -> Res<()> {
        // A variable's expression is translated once, inline or as a CTE, so its uses count once.
        let columns: Vec<NodeId> = ast.find_all(expression, &[Kind::Column], true).collect();
        for column in columns {
            if let Some(name) = self.variable(ast, column) {
                let count = self.uses(&name) + 1;
                put(&mut self.uses, name.clone(), count);
                if count == 1 {
                    self.translate(ast, &name, Self::count_uses)?;
                }
            }
        }
        Ok(())
    }

    // py: parsers/dax.py::_Translator._variable
    fn variable(&self, ast: &Ast, node: NodeId) -> Option<String> {
        if !ast.is(node, Kind::Column) {
            return None;
        }
        reference(ast, node).filter(|name| {
            self.variables.iter().any(|v| v.key == *name) && !self.active.contains(name)
        })
    }

    // py: parsers/dax.py::_Translator._translate
    fn translate<T>(
        &mut self,
        ast: &mut Ast,
        name: &str,
        translate: impl FnOnce(&mut Self, &mut Ast, NodeId) -> Res<T>,
    ) -> Res<T> {
        let (_, value) = self.definition(name)?;
        self.active.push(name.to_owned());
        let result = translate(self, ast, value);
        self.active.retain(|active| active != name);
        result
    }

    // py: parsers/dax.py::_Translator.evaluate
    fn evaluate(&mut self, ast: &mut Ast, query: NodeId, order: &[NodeId]) -> Res {
        if self.schema.is_some() {
            let mut expressions = vec![query];
            expressions.extend_from_slice(order);
            expressions.extend(self.variables.iter().map(|v| v.value));
            for expression in expressions {
                for column in ast.find_all(expression, &[Kind::Column], true) {
                    if !ast.text(column, "table").is_empty()
                        && let Some(this) = ast.child(column, "this")
                    {
                        let key = key(ast, column);
                        if get(&self.names, &key).is_none() {
                            self.names.push((key, this));
                        }
                    }
                }
            }
        }

        self.count_uses(ast, query)?;
        let mut table = self.table(ast, query)?;
        if !order.is_empty() {
            let mut scalars = Vec::with_capacity(order.len());
            for &o in order {
                scalars.push(self.scalar(ast, o, false)?);
            }
            table = sorted(ast, table, &scalars, None)?;
        }

        for (name, cte) in &self.tables {
            if !cte.is_filter(ast)? {
                let (variable, _) = self.definition(name)?;
                let this = ast.copy(variable);
                let table_alias = ast.create(Kind::TableAlias, [("this", this.into())]);
                ast.with_(table.query, table_alias, cte.query, [None; 3], true, false)?;
            }
        }

        // A measure's name is unique in its model, so its table, optional in DAX, is dropped once
        // it has chosen the query's FROM.
        let aggs: Vec<NodeId> = ast.find_all(table.query, &[Kind::Agg], true).collect();
        for agg in aggs {
            let this = require(ast.child(agg, "this"), "this")?;
            ast.set(this, "table", Value::None);
        }
        Ok(table.query)
    }

    // py: parsers/dax.py::_Translator._model_table
    fn model_table(&self, ast: &mut Ast, name: NodeId) -> Res<Table> {
        // A model table read whole: its columns are the schema's, named as the query writes them.
        let table = table_node(ast, name);
        let found = match &self.schema {
            Some(schema) => schema.borrow_mut().column_names(ast, table, false)?,
            None => Vec::new(),
        };
        let query = select_all(ast, table)?;
        if found.is_empty() {
            return Ok(Table::new(query, None, true));
        }
        let mut columns = Columns::new();
        for column_name in found {
            let key = (ast.name(name).to_lowercase(), column_name.to_lowercase());
            let this = match get(&self.names, &key) {
                Some(&this) => ast.copy(this),
                None => quoted(ast, &column_name),
            };
            let table = ast.copy(name);
            let column = ast.create(Kind::Column, [("this", this.into()), ("table", table.into())]);
            put(&mut columns, ast.name(column).to_owned(), column);
        }
        Ok(Table {
            schema: self.schema.clone(),
            ..Table::new(query, Some(columns), true)
        })
    }

    // py: parsers/dax.py::_Translator.table
    #[recursive::recursive]
    fn table(&mut self, ast: &mut Ast, node: NodeId) -> Res<Table> {
        if let Some(name) = self.variable(ast, node) {
            return self.table_variable(ast, &name);
        }
        if ast.is(node, Kind::Column) && ast.text(node, "table").is_empty() {
            let name = require(ast.child(node, "this"), "this")?;
            return self.model_table(ast, name);
        }
        let mut table = None;
        if ast.is(node, Kind::Anonymous) {
            let name = ast.name(node).to_uppercase();
            let args = expressions_of(ast, node);
            table = self.table_function(ast, &name, &args)?;
        }
        match table {
            Some(table) => Ok(table),
            // Anything else, e.g. a function this doesn't translate, is read as a table.
            None => {
                let copy = ast.copy(node);
                Ok(Table::new(select_all(ast, copy)?, None, false))
            }
        }
    }

    // py: parsers/dax.py::_Translator.TABLE_FUNCTIONS
    fn table_function(
        &mut self,
        ast: &mut Ast,
        name: &str,
        args: &[NodeId],
    ) -> Res<Option<Table>> {
        let table = match name {
            "ADDCOLUMNS" | "SELECTCOLUMNS" => {
                let table = self.table(ast, arguments(args, 1)?[0])?;
                self.select_columns(ast, table, &args[1..], name == "ADDCOLUMNS")?
            }
            "DISTINCT" => self.values(ast, args, true)?,
            "FILTER" => self.filter(ast, args)?,
            "KEEPFILTERS" => self.table(ast, arguments(args, 1)?[0])?,
            "NATURALLEFTOUTERJOIN" => {
                let (left, right) = two(args)?;
                let left = self.table(ast, left)?;
                let right = self.table(ast, right)?;
                self.join(ast, &left, &right, Some("LEFT"), None)?
            }
            "ROW" => self.summarize_columns(ast, args, true)?,
            // Power BI only thins out series longer than its first argument, so the table stands
            // for it.
            "SAMPLEAXISWITHLOCALMINMAX" => self.table(ast, two(args)?.1)?,
            "SUBSTITUTEWITHINDEX" => self.substitute_with_index(ast, args)?,
            "SUMMARIZE" => self.summarize(ast, args)?,
            "SUMMARIZECOLUMNS" => self.summarize_columns(ast, args, false)?,
            "TOPN" => self.topn(ast, args)?,
            "TREATAS" => return self.treatas(ast, args),
            "VALUES" => self.values(ast, args, false)?,
            _ => return Ok(None),
        };
        Ok(Some(table))
    }

    // py: parsers/dax.py::_Translator._table_variable
    fn table_variable(&mut self, ast: &mut Ast, name: &String) -> Res<Table> {
        if self.uses(name) < 2 {
            return self.translate(ast, name, Self::table);
        }
        if get(&self.tables, name).is_none() {
            let table = self.translate(ast, name, Self::table)?;
            put(&mut self.tables, name.clone(), table);
        }
        let table = get(&self.tables, name)
            .cloned()
            .ok_or_else(|| SqlglotError::Value(format!("'{name}'")))?;
        if table.is_filter(ast)? {
            return Ok(Table::new(ast.copy(table.query), table.columns, true));
        }
        let (variable, _) = self.definition(name)?;
        let cte = table_node(ast, variable);
        Ok(Table {
            context: table.source(),
            ..Table::new(select_all(ast, cte)?, table.columns, false)
        })
    }

    /// Only an expression computed in the query's context, e.g. a variable's, can count a table's
    /// rows.
    // py: parsers/dax.py::_Translator.scalar
    #[recursive::recursive]
    fn scalar(&mut self, ast: &mut Ast, node: NodeId, query_level: bool) -> Res {
        let copy = ast.copy(node);
        transform(ast, copy, |ast, node| {
            self.resolve_scalar(ast, node, query_level)
        })
    }

    fn resolve_scalar(&mut self, ast: &mut Ast, node: NodeId, query_level: bool) -> Res {
        if let Some(name) = self.variable(ast, node) {
            let value = self.translate(ast, &name, |state, ast, v| state.scalar(ast, v, true))?;
            let value = aggregated(ast, value)?;
            if !outer(ast, value)
                .into_iter()
                .any(|n| ast.is(n, Kind::Column))
            {
                return Ok(value);
            }
            // A variable's measure is computed in the query's context: it's the query's total.
            return total(ast, value, None);
        }
        let iterated = match ast.is(node, Kind::Anonymous) {
            true => iteration(&ast.name(node).to_uppercase()),
            false => None,
        };
        if let Some(aggregation) = iterated {
            let (table, value) = two(&expressions_of(ast, node))?;
            if ast.is(table, Kind::Column)
                && ast.text(table, "table").is_empty()
                && self.variable(ast, table).is_none()
            {
                let value = self.scalar(ast, value, query_level)?;
                return Ok(ast.create(aggregation, [("this", value.into())]));
            }
        }
        if !(query_level && is_call(ast, node, "COUNTROWS")) {
            return Ok(node);
        }
        let arg = arguments(&expressions_of(ast, node), 1)?[0];
        // COUNTROWS is blank for an empty table.
        let star = ast.create(Kind::Star, []);
        let count = ast.create(Kind::Count, [("this", star.into())]);
        let zero = ast.number("0");
        let pairs = [("this", count.into()), ("expression", zero.into())];
        let count = ast.create(Kind::Nullif, pairs);
        let query = self.table(ast, arg)?.projectable(ast)?.0.query;
        let query = ast.query_select(query, &[count], false, false)?;
        Ok(ast.subquery(query, None, false)?)
    }

    // py: parsers/dax.py::_Translator._order
    fn order(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Vec<NodeId>> {
        // expression[, order], ...: sorts are descending unless told otherwise.
        let mut order = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let desc = args.get(i + 1).and_then(|&next| order_direction(ast, next));
            let value = self.scalar(ast, args[i], false)?;
            order.push(ordered(ast, value, desc != Some(false)));
            i += if desc.is_none() { 1 } else { 2 };
        }
        Ok(order)
    }

    // py: parsers/dax.py::_Translator._filter
    fn filter(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Table> {
        let (table_arg, condition) = two(args)?;
        let table = self.table(ast, table_arg)?;
        let condition = self.scalar(ast, condition, false)?;
        let (mut table, scoped) = table.row_context(ast, &[condition], false)?;
        let query = table.query;
        if table.plain(ast)? {
            ast.where_(query, &scoped, true, false)?;
        } else if table.grouped(ast) {
            let having = require(scoped.first().copied(), "expressions")?;
            let having = expand_aliases(ast, query, having)?;
            ast.having(query, &[having], true, false)?;
        } else {
            table = table.subquery(ast)?;
            let condition = table.scope(ast, condition, true, true)?;
            ast.where_(table.query, &[condition], true, false)?;
        }
        Ok(table)
    }

    // py: parsers/dax.py::_Translator._values
    fn values(&mut self, ast: &mut Ast, args: &[NodeId], distinct: bool) -> Res<Table> {
        // A column's values are distinct; a table's rows are, if they're DISTINCT's.
        let arg = arguments(args, 1)?[0];
        if ast.is(arg, Kind::Column) && !ast.text(arg, "table").is_empty() {
            let name = require(ast.child(arg, "table"), "table")?;
            let table = self.model_table(ast, name)?;
            return summarized(ast, table, &[arg]);
        }
        let table = self.table(ast, arg)?;
        if !distinct {
            return Ok(table);
        }
        let (table, _) = table.projectable(ast)?;
        ast.distinct(table.query, &[], true, false);
        Ok(table)
    }

    // py: parsers/dax.py::_Translator._select_columns
    fn select_columns(
        &mut self,
        ast: &mut Ast,
        table: Table,
        args: &[NodeId],
        add: bool,
    ) -> Res<Table> {
        // "name", expression, ... pairs; ADDCOLUMNS keeps the table's columns before those it adds.
        let mut named: Vec<(String, NodeId)> = pairs(ast, args, true)
            .into_iter()
            .map(|(name, value)| (column_name(&name), value))
            .collect();
        let star = add && table.columns.is_none();
        if add {
            let kept: Vec<_> = table
                .entries()
                .iter()
                .map(|(n, _)| (n.clone(), qualified(ast, n, None)))
                .collect();
            named.splice(0..0, kept);
        }
        let mut values = Vec::with_capacity(named.len());
        for &(_, value) in &named {
            values.push(self.scalar(ast, value, false)?);
        }
        let (table, scoped) = table.row_context(ast, &values, true)?;
        let mut columns = Vec::with_capacity(named.len());
        for (((name, _), value), mut select) in named.iter().zip(values).zip(scoped) {
            // A copied column holds what its value holds.
            let lineage = match ast.is(value, Kind::Column) {
                true => table.lineage(ast, value),
                false => None,
            };
            if !ast.is(select, Kind::Column)
                || ast.name(select).to_lowercase() != name.to_lowercase()
            {
                select = alias(ast, select, name);
            }
            let column = match lineage {
                Some(column) => column,
                None => qualified(ast, name, None),
            };
            columns.push((column, select));
        }
        if star {
            let mut selects = vec![ast.create(Kind::Star, [])];
            selects.extend(columns.iter().map(|&(_, s)| s));
            let query = ast.query_select(table.query, &selects, false, false)?;
            return Ok(Table {
                context: table.context,
                ..Table::new(query, None, table.model)
            });
        }
        table.select(ast, &columns)
    }

    // py: parsers/dax.py::_Translator._summarize
    fn summarize(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Table> {
        let i = args
            .iter()
            .position(|&arg| ast.is_string(arg))
            .unwrap_or(args.len());
        let table = self.table(ast, arguments(args, 1)?[0])?;
        let table = summarized(ast, table, args.get(1..i).unwrap_or_default())?;
        match i < args.len() {
            true => self.select_columns(ast, table, &args[i..], true),
            false => Ok(table),
        }
    }

    // py: parsers/dax.py::_Translator._substitute_with_index
    fn substitute_with_index(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Table> {
        let found = arguments(args, 3)?;
        let (table_arg, name_arg, index_arg) = (found[0], found[1], found[2]);
        let name = ast.name(name_arg).to_owned();
        let (index_table, _) = self.table(ast, index_arg)?.projectable(ast)?;
        // Each row's index is the 0-based position of its matching row in the index table.
        let mut order = Vec::new();
        for o in self.order(ast, &args[3..])? {
            order.push(index_table.scope(ast, o, false, false)?);
        }
        let order = ast.create(Kind::Order, [("expressions", order.into())]);
        let row_number = ast.create(Kind::RowNumber, []);
        let pairs = [("this", row_number.into()), ("order", order.into())];
        let window = ast.create(Kind::Window, pairs);
        let one = ast.number("1");
        let pairs = [("this", window.into()), ("expression", one.into())];
        let difference = ast.create(Kind::Sub, pairs);
        let index = alias(ast, difference, &name);
        let mut columns = index_table.columns.clone();
        if let Some(columns) = &mut columns {
            let column = qualified(ast, &name, None);
            put(columns, name.clone(), column);
        }
        let query = ast.query_select(index_table.query, &[index], true, false)?;
        let index_table = Table::new(query, columns, index_table.model);
        let table = self.table(ast, table_arg)?;
        self.join(ast, &table, &index_table, None, Some(&name))
    }

    /// The shared columns are kept once, or, if there's an index, replaced by it.
    // py: parsers/dax.py::_Translator._join
    fn join(
        &mut self,
        ast: &mut Ast,
        left: &Table,
        right: &Table,
        join_type: Option<&str>,
        index: Option<&str>,
    ) -> Res<Table> {
        let joined = joined(ast, left, right, join_type)?;
        if left.columns.is_none() || right.columns.is_none() {
            let star = ast.create(Kind::Star, []);
            let query = ast.query_select(joined.query, &[star], true, false)?;
            return Ok(Table {
                context: left.source(),
                ..Table::new(query, None, false)
            });
        }
        let index = index.filter(|index| !index.is_empty());
        let mut columns = Vec::new();
        for (n, column) in left.entries() {
            if index.is_none() || !joined.on.iter().any(|(a, _)| a == n) {
                columns.push((*column, qualified(ast, n, joined.left)));
            }
        }
        let right_names: Vec<&str> = match index {
            Some(index) => vec![index],
            None => right
                .entries()
                .iter()
                .map(|(n, _)| n.as_str())
                .filter(|n| !joined.on.iter().any(|(_, b)| b == n))
                .collect(),
        };
        for n in right_names {
            let found = right.entries().iter().find(|(name, _)| name == n);
            let column = require(found.map(|(_, c)| *c), n)?;
            columns.push((column, qualified(ast, n, joined.right)));
        }
        // A left join's rows are its left table's.
        let table = Table {
            context: left.source(),
            ..Table::new(joined.query, None, false)
        };
        table.select(ast, &columns)
    }

    // py: parsers/dax.py::_Translator._treatas
    fn treatas(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Option<Table>> {
        // The rows of a table constructor, or of a table of known columns, filter the columns.
        let source = arguments(args, 2)?[0];
        let columns = &args[1..];
        let condition = if ast.is(source, Kind::Struct) {
            let constructor = self.scalar(ast, source, false)?;
            let rows = expressions_of(ast, constructor);
            let has_null = |ast: &Ast, row| ast.find(row, &[Kind::Null], true).is_some();

            // BLANK is NULL, which IN doesn't match.
            let mut conditions = Vec::new();
            for &row in &rows {
                if !has_null(ast, row) {
                    continue;
                }
                let values = match ast.is(row, Kind::Tuple) {
                    true => expressions_of(ast, row),
                    false => vec![row],
                };
                let mut matches = Vec::new();
                for (&c, v) in columns.iter().zip(values) {
                    let column = ast.copy(c);
                    matches.push(match ast.is(v, Kind::Null) {
                        true => is_null_node(ast, Some(column)),
                        false => {
                            let pairs = [("this", column.into()), ("expression", v.into())];
                            ast.create(Kind::EQ, pairs)
                        }
                    });
                }
                conditions.push(ast.and_(&matches, false, true)?);
            }
            let values: Vec<NodeId> = rows
                .into_iter()
                .filter(|&row| !has_null(ast, row))
                .collect();
            if !values.is_empty() {
                let copies = columns.iter().map(|&c| ast.copy(c)).collect();
                let this = target(ast, copies);
                let pairs = [("this", this.into()), ("expressions", values.into())];
                conditions.push(ast.create(Kind::In, pairs));
            }
            ast.or_(&conditions, false, true)?
        } else {
            let table = self.table(ast, source)?;
            if table.columns.is_none() {
                return Ok(None);
            }
            let names: Vec<String> = table.entries().iter().map(|(n, _)| n.clone()).collect();
            matching(ast, columns, &table, &names)?
        };
        let selects: Vec<NodeId> = columns.iter().map(|&c| ast.copy(c)).collect();
        let query = ast.select(&selects, false)?;
        let name = require(ast.child(columns[0], "table"), "table")?;
        let table = table_node(ast, name);
        let query = ast.from_(query, table, false);
        let query = ast.where_(query, &[condition], true, false)?;
        let query = ast.distinct(query, &[], true, false);
        let mut names = Vec::new();
        for &c in columns {
            put(&mut names, ast.name(c).to_owned(), c);
        }
        Ok(Some(Table::new(query, Some(names), true)))
    }

    /// Group-by columns and filter tables, then the "name", measure pairs. ROW is the measures
    /// alone, computed in the query's context and kept even when they're blank.
    // py: parsers/dax.py::_Translator._summarize_columns
    fn summarize_columns(&mut self, ast: &mut Ast, args: &[NodeId], row: bool) -> Res<Table> {
        let i = match row {
            true => 0,
            false => args
                .iter()
                .position(|&arg| ast.is_string(arg))
                .unwrap_or(args.len()),
        };
        let mut columns: Vec<(NodeId, NodeId)> = Vec::new();
        let mut groups = Vec::new();
        let mut conditions = Vec::new();

        for &arg in &args[..i] {
            if is_call(ast, arg, "ROLLUPADDISSUBTOTAL") {
                // A level's total rows are those that roll it up; ROLLUPGROUP's columns roll up
                // together.
                let mut rollup = Vec::new();
                for (name, level) in pairs(ast, &expressions_of(ast, arg), false) {
                    let level_columns = match is_call(ast, level, "ROLLUPGROUP") {
                        true => expressions_of(ast, level),
                        false => vec![level],
                    };
                    let first = require(level_columns.first().copied(), "expressions")?;
                    let first = ast.copy(first);
                    let pairs = [("expressions", vec![first].into())];
                    let grouping = ast.create(Kind::Grouping, pairs);
                    let one = ast.number("1");
                    let pairs = [("this", grouping.into()), ("expression", one.into())];
                    let total = ast.create(Kind::EQ, pairs);
                    for &c in &level_columns {
                        columns.push((c, ast.copy(c)));
                    }
                    let flag = qualified(ast, &name, None);
                    columns.push((flag, alias(ast, total, &name)));
                    let copies = level_columns.iter().map(|&c| ast.copy(c)).collect();
                    rollup.push(target(ast, copies));
                }
                groups.push(ast.create(Kind::Rollup, [("expressions", rollup.into())]));
            } else if self.variable(ast, arg).is_some() || ast.is(arg, Kind::Anonymous) {
                let table = self.table(ast, arg)?;
                conditions.extend(Self::conditions(ast, &table)?);
            } else {
                columns.push((arg, ast.copy(arg)));
                groups.push(ast.copy(arg));
            }
        }

        let mut measures = Vec::new();
        let mut nonblank = Vec::new();
        for (name, value) in pairs(ast, &args[i..], true) {
            let ignored = is_call(ast, value, "IGNORE");
            let value = match ignored {
                true => arguments(&expressions_of(ast, value), 1)?[0],
                false => value,
            };
            let value = self.scalar(ast, value, row)?;
            let measure = aggregated(ast, value)?;
            // SUMMARIZECOLUMNS leaves out rows whose measures, except IGNORE's, are all blank.
            if !(ignored || row) {
                let copy = ast.copy(measure);
                let is = is_null_node(ast, Some(copy));
                nonblank.push(ast.create(Kind::Not, [("this", is.into())]));
            }
            measures.push(measure);
            let column = qualified(ast, &name, None);
            columns.push((column, alias(ast, measure, &name)));
        }

        let named: Vec<NodeId> = columns.iter().map(|&(c, _)| c).collect();
        let query = measures_query(ast, &measures, &named)?;
        if !conditions.is_empty() {
            ast.where_(query, &conditions, true, false)?;
        }
        if !groups.is_empty() {
            ast.group_by(query, Kind::Group, &groups, true, false)?;
        }
        if !nonblank.is_empty() {
            let condition = ast.or_(&nonblank, false, true)?;
            ast.having(query, &[condition], true, false)?;
        }
        Table::new(query, None, true).select(ast, &columns)
    }

    // py: parsers/dax.py::_Translator._conditions
    fn conditions(ast: &mut Ast, table: &Table) -> Res<Vec<NodeId>> {
        // A filter table's condition is its WHERE; another table filters by its model columns.
        let query = table.query;
        if table.is_filter(ast)? {
            let Some(clause) = ast.child(query, "where") else {
                return Ok(Vec::new());
            };
            let this = require(ast.child(clause, "this"), "this")?;
            return Ok(match ast.is(this, Kind::And) {
                true => ast.flatten(this, true).collect(),
                false => vec![this],
            });
        }

        let (names, columns): (Vec<String>, Vec<NodeId>) = table
            .entries()
            .iter()
            .filter(|(_, c)| !ast.text(*c, "table").is_empty())
            .cloned()
            .unzip();
        match names.is_empty() {
            true => Ok(Vec::new()),
            false => Ok(vec![matching(ast, &columns, table, &names)?]),
        }
    }

    // py: parsers/dax.py::_Translator._topn
    fn topn(&mut self, ast: &mut Ast, args: &[NodeId]) -> Res<Table> {
        let (count, table) = two(args)?;
        let table = self.table(ast, table)?;
        let order = self.order(ast, &args[2..])?;
        let count = self.scalar(ast, count, false)?;
        sorted(ast, table, &order, Some(count))
    }
}
