//! Runs a query plan by compiling each expression to a [`Code`] tree and evaluating it.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{Ast, DType, Kind, NodeId, Value as Arg};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::{Generator, GeneratorOptions};
use crate::optimizer::scope::build_scope;
use crate::planner::{JoinStep, Plan, StepId, StepKind};

use super::context::{Context, Scope};
use super::env::{self, PyError, PyErrorKind, Value, error};
use super::not_in_tables;
use super::table::{Row, Table, Tables};

/// A function added to, or replacing one of, those a query can call.
pub type Function = Rc<dyn Fn(&[Value]) -> Result<Value, PyError>>;

/// A compiled expression.
#[derive(Debug)]
pub(crate) enum Code {
    Const(Value),
    /// A column read, qualified by an optional table name.
    Column(Option<String>, Box<Code>),
    /// A name read from the scope: a lambda parameter, or else a name error.
    Name(String),
    Raise(PyError),
    Call(String, Vec<Code>),
    Logic {
        or: bool,
        left: Box<Code>,
        right: Box<Code>,
    },
    Is {
        this: Box<Code>,
        other: Box<Code>,
        negate: bool,
        identity: bool,
    },
    Case(Vec<(Code, Code)>, Box<Code>),
    Or(Box<Code>, Box<Code>),
    Neg(Box<Code>),
    Invert(Box<Code>),
    Tuple(Vec<Code>),
    List(Vec<Code>),
    SetOf(Box<Code>),
    Index(Box<Code>, Box<Code>),
    Slice(Box<Code>, Box<[Code; 3]>),
    ArrayAny(Box<Code>, Vec<String>, Box<Code>),
    Subquery(Box<Subquery>),
}

#[derive(Debug)]
pub(crate) struct Subquery {
    plan: usize,
    kind: SubqueryKind,
    /// The compared value of `ANY` and `ALL`.
    pub(crate) value: Option<Code>,
    /// The columns of the enclosing query which the subquery reads.
    pub(crate) outer: Vec<Code>,
}

#[derive(Debug)]
enum SubqueryKind {
    Exists,
    Scalar,
    Any(String),
    All(String),
}

struct SubqueryPlan {
    plan: Rc<Plan>,
    /// One result per distinct values of the outer columns.
    cache: HashMap<u64, Vec<(Vec<Value>, Table)>>,
}

/// A query failure, carrying the error that caused it.
#[derive(Debug)]
pub struct StepError {
    /// `Step '{id}' failed: {cause}`.
    pub message: String,
    pub cause: PyError,
}

/// Runs a [`Plan`] against tables.
// py: executor/python.py::PythonExecutor
pub struct PythonExecutor<'a> {
    pub(crate) ast: &'a mut Ast,
    pub(crate) functions: HashMap<String, Function>,
    tables: Tables,
    subquery_plans: Vec<SubqueryPlan>,
    plan_names_by_sql: HashMap<String, usize>,
    ctes: Option<NodeId>,
    outer_scope: Option<Scope>,
}

/// An error of a step, or of the code in it.
pub(crate) type Res<T = Value> = Result<T, PyError>;

pub(crate) fn from_sqlglot(e: SqlglotError) -> PyError {
    error(PyErrorKind::Execute, e.to_string())
}

fn nodes(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    ast.get(id, key)
        .items()
        .iter()
        .filter_map(Arg::as_node)
        .collect()
}

fn syntax_error(what: &str) -> Code {
    Code::Raise(error(
        PyErrorKind::Syntax,
        format!("invalid syntax: {what}"),
    ))
}

const SUBQUERY_NODES: [Kind; 4] = [Kind::Subquery, Kind::Exists, Kind::All, Kind::Any];

impl<'a> PythonExecutor<'a> {
    // py: executor/python.py::PythonExecutor.__init__
    pub fn new(ast: &'a mut Ast, tables: Tables) -> Self {
        Self {
            ast,
            functions: HashMap::new(),
            tables,
            subquery_plans: Vec::new(),
            plan_names_by_sql: HashMap::new(),
            ctes: None,
            outer_scope: None,
        }
    }

    /// Adds a function, or replaces a built-in, under its upper case name.
    pub fn set_function(&mut self, name: impl Into<String>, function: Function) {
        self.functions.insert(name.into(), function);
    }

    /// The number of distinct correlated values each subquery ran for, in plan order.
    pub fn subquery_runs(&self) -> Vec<usize> {
        let runs = |plan: &SubqueryPlan| plan.cache.values().map(Vec::len).sum();
        self.subquery_plans.iter().map(runs).collect()
    }

    /// Compiles and evaluates an expression which reads no table.
    ///
    /// ```
    /// use ferrosql_core::dialects::Dialect;
    /// use ferrosql_core::executor::{PythonExecutor, Tables, Value};
    /// use ferrosql_core::parser::ParserOptions;
    ///
    /// let dialect = Dialect::get_or_raise("")?;
    /// let (mut ast, root) = dialect.parse_one("1 + 2", ParserOptions::default())?;
    /// let value = PythonExecutor::new(&mut ast, Tables::default()).evaluate(root)?;
    /// assert_eq!(value, Value::Int(3));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn evaluate(&mut self, expression: NodeId) -> Result<Value, PyError> {
        let code = self.generate(expression)?;
        self.context(Vec::new()).eval(self, &code)
    }

    // py: executor/python.py::PythonExecutor.execute
    pub fn execute(&mut self, plan: &Plan) -> Result<Table, StepError> {
        self.run(plan, None)
    }

    fn run(&mut self, plan: &Plan, outer_scope: Option<Scope>) -> Result<Table, StepError> {
        let ctes = std::mem::replace(&mut self.ctes, plan.ctes);
        let scope = std::mem::replace(&mut self.outer_scope, outer_scope);
        let result = self.run_steps(plan);
        self.ctes = ctes;
        self.outer_scope = scope;
        result
    }

    // py: executor/python.py::PythonExecutor._execute
    fn run_steps(&mut self, plan: &Plan) -> Result<Table, StepError> {
        let mut finished = vec![false; plan.steps.len()];
        let mut queue: Vec<StepId> = plan.leaves().collect();
        queue.reverse();
        let mut contexts: Vec<Option<Context>> = plan.steps.iter().map(|_| None).collect();

        let mut result = Table::new(Vec::<String>::new());
        while let Some(id) = queue.pop() {
            let node = &plan.steps[id];
            let context = self
                .run_step(plan, id, &contexts)
                .and_then(|context| {
                    if id == plan.root {
                        result = context.table(node.name.as_deref())?;
                    }
                    Ok(context)
                })
                .map_err(|cause| StepError {
                    message: format!("Step '{}' failed: {cause}", node.id(id)),
                    cause,
                })?;
            contexts[id] = Some(context);
            finished[id] = true;

            for &dep in &node.dependents {
                let ready = &plan.steps[dep].dependencies;
                if ready.iter().all(|&d| contexts[d].is_some()) && !queue.contains(&dep) {
                    queue.push(dep);
                }
            }
            for &dep in &node.dependencies {
                if plan.steps[dep].dependents.iter().all(|&d| finished[d]) {
                    contexts[dep] = None;
                }
            }
        }

        Ok(result)
    }

    fn run_step(&mut self, plan: &Plan, id: StepId, contexts: &[Option<Context>]) -> Res<Context> {
        let node = &plan.steps[id];
        let mut tables: Vec<(Option<String>, Table)> = Vec::new();
        for &dep in &node.dependencies {
            for (name, table) in contexts[dep].iter().flat_map(|c| &c.tables) {
                insert(&mut tables, name.clone(), table.clone());
            }
        }
        let context = self.context(tables);
        let result = match &node.kind {
            StepKind::Scan { source } => self.scan(plan, id, context, *source)?,
            StepKind::Aggregate {
                aggregations,
                operands,
                group,
                ..
            } => self.aggregate(plan, id, context, aggregations, operands, group)?,
            StepKind::Join { source_name, joins } => {
                self.join(plan, id, context, source_name.clone(), joins)?
            }
            StepKind::Sort { key } => self.sort(plan, id, context, key)?,
            StepKind::SetOperation {
                op,
                left,
                right,
                distinct,
                by_name,
            } => {
                // By dependency: both sides may have the same name, as in `.. t UNION .. t`
                let side = |i: usize, name: &str| {
                    let found = node
                        .dependencies
                        .get(i)
                        .and_then(|&dep| contexts[dep].as_ref());
                    found.unwrap_or(&context).table(Some(name))
                };
                let sides = (side(0, left)?, side(1, right)?);
                let (left, right) = match by_name {
                    Some(mode) => align(&sides.0, &sides.1, mode),
                    None => sides,
                };
                self.set_operation(plan, id, (left, right), (*op, *distinct))?
            }
        };
        if node.offset != 0 {
            let table = result.table(node.name.as_deref())?;
            let mut rows = table.rows.borrow_mut();
            let skipped = env::slice_items(&rows, Some(node.offset.into()), None, None)?;
            *rows = skipped;
        }
        Ok(result)
    }

    // py: executor/python.py::PythonExecutor.context
    fn context(&self, tables: Vec<(Option<String>, Table)>) -> Context {
        Context::new(tables, self.outer_scope.clone())
    }

    // py: executor/python.py::PythonExecutor.table
    fn table(&self, expressions: &[NodeId]) -> Table {
        Table::new(
            expressions
                .iter()
                .map(|&e| self.ast.alias_or_name(e).to_owned()),
        )
    }

    // py: executor/python.py::PythonExecutor.scan
    fn scan(
        &mut self,
        plan: &Plan,
        id: StepId,
        context: Context,
        source: Option<NodeId>,
    ) -> Res<Context> {
        let step = &plan.steps[id];
        let name = source.map(|source| match self.ast.name(source) {
            "" => self.ast.alias(source).to_owned(),
            name => name.to_owned(),
        });
        let (mut context, rows) = match (name, source) {
            (Some(name), _) if context.contains(&name) => {
                if step.projections.is_empty() && step.condition.is_none() {
                    let table = context.table(Some(&name))?;
                    return Ok(self.context(vec![(step.name.clone(), table)]));
                }
                let index = context
                    .tables
                    .iter()
                    .position(|(n, _)| n.as_deref() == Some(&name))
                    .unwrap_or(0);
                (context, Iterate::Table(index))
            }
            (_, Some(source)) => (self.scan_table(source)?, Iterate::Table(0)),
            _ => (self.context(Vec::new()), Iterate::Static),
        };
        let sink = self.project_and_filter(&mut context, plan, id, rows)?;
        Ok(self.context(vec![(step.name.clone(), sink)]))
    }

    // py: executor/python.py::PythonExecutor._project_and_filter
    fn project_and_filter(
        &mut self,
        context: &mut Context,
        plan: &Plan,
        id: StepId,
        iterate: Iterate,
    ) -> Res<Table> {
        let step = &plan.steps[id];
        let mut sink = match step.projections.is_empty() {
            true => Table::new(context.columns()?),
            false => self.table(&step.projections),
        };
        let condition = step.condition.map(|c| self.generate(c)).transpose()?;
        let projections = self.generate_tuple(&step.projections)?;
        let count = match iterate {
            Iterate::Static => 1,
            Iterate::Table(i) => context.tables.get(i).map_or(0, |(_, t)| t.len()),
            Iterate::All => context.first()?.len(),
        };
        let wanted = step.limit.map(|limit| limit.saturating_add(step.offset));

        for i in 0..count {
            let reader = match iterate {
                Iterate::Static => 0,
                Iterate::Table(table) => {
                    context.set_table_index(table, i)?;
                    table
                }
                Iterate::All => {
                    context.set_index(i)?;
                    context.tables.len() - 1
                }
            };
            if wanted.is_some_and(|wanted| sink.len() as i64 >= wanted) {
                break;
            }
            if let Some(condition) = &condition
                && !context.eval(self, condition)?.truthy()
            {
                continue;
            }
            let row = match projections.is_empty() {
                true => context.current(reader).to_vec(),
                false => context.eval_tuple(self, &projections)?,
            };
            sink.append(row).map_err(from_sqlglot)?;
        }
        Ok(sink)
    }

    // py: executor/python.py::PythonExecutor.scan_table
    fn scan_table(&mut self, source: NodeId) -> Res<Context> {
        let parts = table_parts(self.ast, source);
        let table = self
            .tables
            .find(&parts)
            .map_err(from_sqlglot)?
            .ok_or_else(|| {
                let name: Vec<&str> = parts.iter().rev().copied().collect();
                error(PyErrorKind::Attribute, not_in_tables(&name.join(".")))
            })?;
        let name = self.ast.alias_or_name(source).to_owned();
        Ok(self.context(vec![(Some(name), table)]))
    }

    // py: executor/python.py::PythonExecutor.join
    fn join(
        &mut self,
        plan: &Plan,
        id: StepId,
        context: Context,
        source: Option<String>,
        joins: &[(String, JoinStep)],
    ) -> Res<Context> {
        let step = &plan.steps[id];
        let source_table = context.table(source.as_deref())?;
        let width = source_table.width();
        let mut source_context = self.context(vec![(source.clone(), source_table)]);
        let mut column_ranges = vec![(source, (0, width))];

        for (name, join) in joins {
            let name = Some(name.clone());
            let table = context.table(name.as_deref())?;
            let start = column_ranges.iter().map(|r| r.1.1).max().unwrap_or(0);
            let range = (start, table.width() + start);
            match column_ranges.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 = range,
                None => column_ranges.push((name.clone(), range)),
            }
            let mut join_context = self.context(vec![(name, table)]);
            let condition = self.generate(join.condition)?;
            let mut columns = source_context.columns()?;
            columns.extend(join_context.columns()?);
            let mut condition_context = self.context(
                column_ranges
                    .iter()
                    .map(|(name, range)| {
                        let mut table = Table::new(columns.clone());
                        table.column_range = Some(*range);
                        (name.clone(), table)
                    })
                    .collect(),
            );
            let mut matching = Matching {
                join,
                condition,
                context: &mut condition_context,
                table: Table::new(columns),
            };
            let table = if join.source_key.is_empty() {
                self.nested_loop_join(&mut matching, &source_context, &join_context)?
            } else {
                self.hash_join(&mut matching, &mut source_context, &mut join_context)?
            };

            source_context = self.context(
                column_ranges
                    .iter()
                    .map(|(name, range)| {
                        let mut view = table.clone();
                        view.column_range = Some(*range);
                        (name.clone(), view)
                    })
                    .collect(),
            );
        }

        if step.condition.is_none() && step.projections.is_empty() {
            return Ok(source_context);
        }

        let sink = self.project_and_filter(&mut source_context, plan, id, Iterate::All)?;

        Ok(if step.projections.is_empty() {
            let tables = source_context
                .tables
                .iter()
                .map(|(name, table)| {
                    let mut view = table.clone();
                    view.rows = sink.rows.clone();
                    (name.clone(), view)
                })
                .collect();
            self.context(tables)
        } else {
            self.context(vec![(step.name.clone(), sink)])
        })
    }

    // py: executor/python.py::PythonExecutor.nested_loop_join
    fn nested_loop_join(
        &mut self,
        matching: &mut Matching<'_>,
        source: &Context,
        joined: &Context,
    ) -> Res<Table> {
        let source_rows = source.first()?.rows();
        let join_rows = joined.first()?.rows();
        let mut matched_source = vec![false; source_rows.len()];
        let mut matched_join = vec![false; join_rows.len()];

        for (i, source_row) in source_rows.iter().enumerate() {
            for (j, join_row) in join_rows.iter().enumerate() {
                if self.join_matches(matching, source_row, join_row)? {
                    matched_source[i] = true;
                    matched_join[j] = true;
                }
            }
        }

        append_unmatched_join_rows(
            matching,
            &source_rows,
            &join_rows,
            &matched_source,
            &matched_join,
        )
    }

    /// Appends the combined row when it matches.
    // py: executor/python.py::PythonExecutor._join_matches
    fn join_matches(
        &mut self,
        matching: &mut Matching<'_>,
        source: &Row,
        joined: &Row,
    ) -> Res<bool> {
        let row: Row = source.iter().chain(joined.iter()).cloned().collect();
        matching.context.set_row(&row);
        let matches = matches!(
            matching.context.eval(self, &matching.condition)?,
            Value::Bool(true)
        );
        if matches && !matching.filters() {
            matching.table.rows.borrow_mut().push(row);
        }
        Ok(matches)
    }

    // py: executor/python.py::PythonExecutor.hash_join
    fn hash_join(
        &mut self,
        matching: &mut Matching<'_>,
        source: &mut Context,
        joined: &mut Context,
    ) -> Res<Table> {
        type Group = (Vec<Value>, Vec<(usize, Row)>, Vec<(usize, Row)>);
        let keys = [
            self.generate_tuple(&matching.join.source_key)?,
            self.generate_tuple(&matching.join.join_key)?,
        ];
        let mut results: Vec<Group> = Vec::new();
        let mut groups: HashMap<String, usize> = HashMap::new();

        for (side, context) in [&mut *source, &mut *joined].into_iter().enumerate() {
            for index in 0..context.first()?.len() {
                context.set_index(index)?;
                let key = context.eval_tuple(self, &keys[side])?;
                if key.iter().any(Value::is_none) {
                    continue;
                }
                let next = results.len();
                let group = *groups.entry(hash_key(&key)?).or_insert(next);
                if group == next {
                    results.push((key, Vec::new(), Vec::new()));
                }
                let row = context.current(context.tables.len() - 1);
                match side {
                    0 => results[group].1.push((index, row)),
                    _ => results[group].2.push((index, row)),
                }
            }
        }

        let source_rows = source.first()?.rows();
        let join_rows = joined.first()?.rows();
        let mut matched_source = vec![false; source_rows.len()];
        let mut matched_join = vec![false; join_rows.len()];

        for (_, source_group, join_group) in &results {
            for (i, source_row) in source_group {
                for (j, join_row) in join_group {
                    if self.join_matches(matching, source_row, join_row)? {
                        matched_source[*i] = true;
                        matched_join[*j] = true;
                    }
                }
            }
        }

        append_unmatched_join_rows(
            matching,
            &source_rows,
            &join_rows,
            &matched_source,
            &matched_join,
        )
    }

    // py: executor/python.py::PythonExecutor.aggregate
    fn aggregate(
        &mut self,
        plan: &Plan,
        id: StepId,
        mut context: Context,
        aggregations: &[NodeId],
        operands: &[NodeId],
        group: &[(String, NodeId)],
    ) -> Res<Context> {
        let step = &plan.steps[id];
        let group_nodes: Vec<NodeId> = group.iter().map(|g| g.1).collect();
        let group_by = self.generate_tuple(&group_nodes)?;
        let aggregate_codes = self.generate_tuple(aggregations)?;
        let operand_codes = self.generate_tuple(operands)?;

        if !operand_codes.is_empty() {
            let operand_columns = self.table(operands).columns().to_vec();
            let source = context.first()?;
            let mut computed = Vec::new();
            for i in 0..source.len() {
                context.set_index(i)?;
                computed.push(context.eval_tuple(self, &operand_codes)?);
            }
            for (row, values) in source.rows.borrow_mut().iter_mut().zip(computed) {
                *row = row.iter().cloned().chain(values).collect();
            }

            let width = context.columns()?.len();
            context.add_columns(&operand_columns);

            let mut operand_table = Table::new(context.columns()?);
            operand_table.rows = context.first()?.rows;
            operand_table.column_range = Some((width, width + operand_columns.len()));
            let mut tables = vec![(None, operand_table)];
            for (name, table) in context.tables {
                insert(&mut tables, name, table);
            }
            context = self.context(tables);
        }

        sort_table(self, &mut context, &group_by)?;

        let mut key_of_group: Option<Vec<Value>> = None;
        let mut start = 0;
        let mut end = 1;
        let length = context.first()?.len();
        let mut columns: Vec<String> = group.iter().map(|g| g.0.clone()).collect();
        columns.extend(self.table(aggregations).columns().iter().cloned());
        let mut table = Table::new(columns);
        let wanted = step.limit.map(|limit| limit.saturating_add(step.offset));

        macro_rules! add_row {
            ($group:expr) => {
                let mut row = $group.clone();
                row.extend(context.eval_tuple(self, &aggregate_codes)?);
                table.append(row).map_err(from_sqlglot)?;
            };
        }

        if length > 0 {
            for i in 0..length {
                context.set_index(i)?;
                let key = context.eval_tuple(self, &group_by)?;
                let current = key_of_group.get_or_insert_with(|| key.clone());
                end += 1;
                if key != *current {
                    context.set_range(start, end - 2);
                    add_row!(current);
                    *current = key;
                    start = end - 2;
                }
                if step.condition.is_none()
                    && wanted.is_some_and(|wanted| table.len() as i64 >= wanted)
                {
                    break;
                }
                if i == length - 1 {
                    context.set_range(start, end - 1);
                    add_row!(current);
                }
            }
        } else if step.limit.is_none_or(|limit| limit > 0) && group_by.is_empty() {
            context.set_range(0, 0);
            let row = context.eval_tuple(self, &aggregate_codes)?;
            table.append(row).map_err(from_sqlglot)?;
        }

        let mut tables = vec![(step.name.clone(), table.clone())];
        for (name, _) in &context.tables {
            insert(&mut tables, name.clone(), table.clone());
        }
        let mut context = self.context(tables);

        if !step.projections.is_empty() || step.condition.is_some() {
            let sink = self.project_and_filter(&mut context, plan, id, Iterate::Table(0))?;
            return Ok(self.context(vec![(step.name.clone(), sink)]));
        }
        Ok(context)
    }

    // py: executor/python.py::PythonExecutor.sort
    fn sort(
        &mut self,
        plan: &Plan,
        id: StepId,
        mut context: Context,
        key: &[NodeId],
    ) -> Res<Context> {
        let step = &plan.steps[id];
        let projections = self.generate_tuple(&step.projections)?;
        let projection_columns = self.table(&step.projections).columns().to_vec();
        let width = context.columns()?.len();
        let mut all_columns = context.columns()?;
        all_columns.extend(projection_columns.iter().cloned());
        let mut sink = Table::new(all_columns);
        for i in 0..context.first()?.len() {
            context.set_index(i)?;
            let mut row = context.current(context.tables.len() - 1).to_vec();
            row.extend(context.eval_tuple(self, &projections)?);
            sink.append(row).map_err(from_sqlglot)?;
        }

        let mut tables = vec![(None, sink.clone())];
        for (name, _) in &context.tables {
            insert(&mut tables, name.clone(), sink.clone());
        }
        let mut sort_context = self.context(tables);
        let key = self.generate_tuple(key)?;
        sort_table(self, &mut sort_context, &key)?;

        let mut rows = sink.rows();
        if let Some(limit) = step.limit {
            let end = limit.saturating_add(step.offset);
            rows = env::slice_items(&rows, None, Some(end.into()), None)?;
        }

        let columns = if projection_columns.is_empty() {
            context.columns()?
        } else {
            for row in &mut rows {
                *row = row.get(width..).unwrap_or_default().into();
            }
            projection_columns
        };
        let mut output = Table::new(columns);
        output.rows = Rc::new(rows.into());
        Ok(self.context(vec![(step.name.clone(), output)]))
    }

    // py: executor/python.py::PythonExecutor.set_operation
    fn set_operation(
        &mut self,
        plan: &Plan,
        id: StepId,
        (left, right): (Table, Table),
        (op, distinct): (Kind, bool),
    ) -> Res<Context> {
        let step = &plan.steps[id];
        let (left_rows, right_rows) = (left.rows(), right.rows());
        let intersect = op.is_subclass(Kind::Intersect) || op == Kind::Intersect;
        let except = op.is_subclass(Kind::Except) || op == Kind::Except;

        let rows: Vec<Row> = if intersect || except {
            let mut right_counts: HashMap<String, usize> = HashMap::new();
            for row in &right_rows {
                *right_counts.entry(hash_key(row)?).or_default() += 1;
            }
            let mut seen = std::collections::HashSet::new();
            let mut rows = Vec::new();
            for row in &left_rows {
                let key = hash_key(row)?;
                let count = right_counts.entry(key.clone()).or_default();
                let keep = if intersect {
                    let keep = *count > 0 && (!distinct || !seen.contains(&key));
                    if keep && !distinct {
                        *count -= 1;
                    }
                    keep
                } else if *count > 0 && !distinct {
                    *count -= 1;
                    false
                } else {
                    *count == 0 && (!distinct || !seen.contains(&key))
                };
                if keep {
                    seen.insert(key);
                    rows.push(row.clone());
                }
            }
            rows
        } else if distinct && (op.is_subclass(Kind::Union) || op == Kind::Union) {
            let tuples = |rows: Vec<Row>| rows.into_iter().map(Value::Tuple).collect();
            env::py_union(tuples(left_rows), tuples(right_rows))?
                .into_iter()
                .flat_map(|row| row.items())
                .map(Row::from)
                .collect()
        } else {
            left_rows.into_iter().chain(right_rows).collect()
        };

        let rows = match step.limit {
            Some(limit) => {
                let end = limit.saturating_add(step.offset);
                env::slice_items(&rows, None, Some(end.into()), None)?
            }
            None => rows,
        };
        let mut sink = Table::new(left.columns().to_vec());
        sink.rows = Rc::new(rows.into());
        Ok(self.context(vec![(step.name.clone(), sink)]))
    }

    // py: executor/python.py::PythonExecutor._compile_subquery
    // py: executor/python.py::PythonExecutor._compile_quantified
    fn compile_subquery(
        &mut self,
        subquery: NodeId,
        comparison: Option<NodeId>,
        in_query: bool,
    ) -> Res<Code> {
        let Some(this) = self.ast.child(subquery, "this") else {
            return Ok(syntax_error("subquery"));
        };
        let query = self.ast.unnest(this);
        let outer = match build_scope(self.ast, query).map_err(from_sqlglot)? {
            Some((mut scopes, root)) => scopes
                .external_columns(self.ast, root)
                .map_err(from_sqlglot)?,
            None => Vec::new(),
        };
        let plan = self.register_subquery(query)?;
        let quantifier = if self.ast.is(subquery, Kind::All) {
            Some("ALL")
        } else if self.ast.is(subquery, Kind::Any) || in_query {
            Some("ANY")
        } else {
            None
        };

        let exists = self.ast.is(subquery, Kind::Exists);
        if !exists {
            let columns = self.ast.get(query, "expressions").items().len();
            let columns = match self.ast.is(query, Kind::SetOperation) {
                true => set_operation_width(self.ast, query),
                false => columns,
            };
            if columns != 1 {
                return Err(error(
                    PyErrorKind::Execute,
                    format!("Subquery used as an expression returned {columns} columns"),
                ));
            }
        }

        let (kind, value) = match quantifier {
            _ if exists => (SubqueryKind::Exists, None),
            None => (SubqueryKind::Scalar, None),
            Some(quantifier) => {
                let Some(comparison) = comparison else {
                    return Err(error(
                        PyErrorKind::Execute,
                        format!("Unsupported {quantifier} subquery: expected a comparison"),
                    ));
                };
                let op = match in_query {
                    true => "EQ".to_owned(),
                    false => self.ast[comparison].kind.info().key.to_uppercase(),
                };
                let this = self.ast.child(comparison, "this");
                let value = this.map(|this| self.compile(this)).transpose()?;
                let kind = match quantifier {
                    "ALL" => SubqueryKind::All(op),
                    _ => SubqueryKind::Any(op),
                };
                (kind, value)
            }
        };
        let outer = self.compile_all(&outer)?;
        Ok(Code::Subquery(Box::new(Subquery {
            plan,
            kind,
            value,
            outer,
        })))
    }

    // py: executor/python.py::PythonExecutor._register_subquery
    fn register_subquery(&mut self, query: NodeId) -> Res<usize> {
        let query = self.ast.copy(query);
        if let Some(ctes) = self.ctes
            && self.ast.child(query, "with_").is_none()
        {
            let ctes = self.ast.copy(ctes);
            self.ast.set(query, "with_", ctes);
        }
        let base = Dialect::get_or_raise("").map_err(from_sqlglot)?;
        let sql = base
            .generate(self.ast, query, GeneratorOptions::default())
            .map_err(from_sqlglot)?;
        if let Some(&plan) = self.plan_names_by_sql.get(&sql) {
            return Ok(plan);
        }
        let plan = Plan::new(self.ast, query).map_err(from_sqlglot)?;
        let name = self.subquery_plans.len();
        self.plan_names_by_sql.insert(sql, name);
        self.subquery_plans.push(SubqueryPlan {
            plan: Rc::new(plan),
            cache: HashMap::new(),
        });
        Ok(name)
    }

    // py: executor/python.py::PythonExecutor._subquery_table
    // py: executor/python.py::PythonExecutor._subquery_exists
    // py: executor/python.py::PythonExecutor._subquery_scalar
    // py: executor/python.py::PythonExecutor._subquery_comparison
    /// Runs a subquery of the given kind: exists, scalar, or an any/all comparison.
    pub(crate) fn subquery(
        &mut self,
        subquery: &Subquery,
        value: Value,
        scope: Scope,
        args: Vec<Value>,
    ) -> Res {
        // an unhashable correlated value can't be memoized
        let memoize = args.iter().all(|arg| env::hashable(arg).is_ok());
        let key = env::eq_hash(&args);
        let cached = memoize
            .then(|| {
                let cache = self.subquery_plans[subquery.plan].cache.get(&key)?;
                cache.iter().find(|(seen, _)| *seen == args)
            })
            .flatten()
            .map(|(_, table)| table.clone());
        let table = match cached {
            Some(table) => table,
            None => {
                let plan = self.subquery_plans[subquery.plan].plan.clone();
                let table = self
                    .run(&plan, Some(scope))
                    .map_err(|e| error(PyErrorKind::Execute, e.message))?;
                if memoize {
                    self.subquery_plans[subquery.plan]
                        .cache
                        .entry(key)
                        .or_default()
                        .push((args, table.clone()));
                }
                table
            }
        };

        let rows = table.rows.borrow();
        // the number of columns was checked when the subquery was compiled
        let no_column = || error(PyErrorKind::Index, "tuple index out of range");
        let first = |row: &Row| row.first().cloned().ok_or_else(no_column);
        let (op, is_any) = match &subquery.kind {
            SubqueryKind::Exists => return Ok(Value::Bool(!rows.is_empty())),
            SubqueryKind::Scalar if rows.len() > 1 => {
                return Err(error(
                    PyErrorKind::Execute,
                    "More than one row returned by a subquery used as an expression",
                ));
            }
            SubqueryKind::Scalar => {
                return rows.first().map_or(Ok(Value::None), first);
            }
            SubqueryKind::Any(op) => (op, true),
            SubqueryKind::All(op) => (op, false),
        };
        let mut saw_null = false;
        for row in rows.iter() {
            let args = [value.clone(), first(row)?];
            let result = match self.functions.get(op.as_str()) {
                Some(function) => function(&args)?,
                None => env::call(op, &args)?,
            };
            if result.is_none() {
                saw_null = true;
            } else if result.truthy() == is_any {
                return Ok(Value::Bool(is_any));
            }
        }
        Ok(match saw_null {
            true => Value::None,
            false => Value::Bool(!is_any),
        })
    }

    // py: executor/python.py::PythonExecutor.generate_tuple
    fn generate_tuple(&mut self, expressions: &[NodeId]) -> Res<Vec<Code>> {
        expressions.iter().map(|&e| self.generate(e)).collect()
    }

    // py: executor/python.py::PythonExecutor.generate
    // py: executor/python.py::PythonExecutor._replace_subqueries
    pub(crate) fn generate(&mut self, expression: NodeId) -> Res<Code> {
        self.compile(expression)
    }

    fn compile_key(&mut self, id: NodeId, key: &str) -> Res<Code> {
        match self.ast.get(id, key).clone() {
            Arg::Node(node) => self.compile(node),
            Arg::Str(name) => Ok(Code::Name(name.into())),
            _ => Ok(syntax_error(key)),
        }
    }

    fn compile_all(&mut self, ids: &[NodeId]) -> Res<Vec<Code>> {
        ids.iter().map(|&id| self.compile(id)).collect()
    }

    fn call(&mut self, name: &str, ids: &[NodeId]) -> Res<Code> {
        Ok(Code::Call(name.to_owned(), self.compile_all(ids)?))
    }

    /// A call on the node's keys, skipping unset and boolean ones.
    fn call_keys(&mut self, name: &str, id: NodeId, keys: &[&str]) -> Res<Code> {
        let mut args = Vec::new();
        for key in keys {
            match self.ast.get(id, key) {
                Arg::None | Arg::Bool(_) => {}
                _ => args.push(self.compile_key(id, key)?),
            }
        }
        Ok(Code::Call(name.to_owned(), args))
    }

    /// Every argument of a function or operator, in the order they were set.
    // py: generators/python.py::_rename
    fn rename(&mut self, id: NodeId) -> Res<Code> {
        let name = self.ast[id].kind.info().key.to_uppercase();
        let values: Vec<Arg> = self.ast[id].args.iter().map(|(_, v)| v.clone()).collect();
        // A list is spread when it is the only argument or the function takes any number
        let spread = values.len() == 1 || self.ast[id].kind.info().is_var_len_args;
        let mut args = Vec::new();
        for value in values {
            let items = match value {
                Arg::List(items) if spread => items,
                Arg::List(items) if items.is_empty() => continue,
                value => vec![value],
            };
            for item in items {
                args.push(match item {
                    Arg::None | Arg::Bool(_) => continue,
                    Arg::Node(node) => self.compile(node)?,
                    Arg::Str(name) => Code::Name(name.into()),
                    Arg::DType(dtype) => Code::Name(dtype.name().to_owned()),
                    _ => syntax_error(&name),
                });
            }
        }
        Ok(Code::Call(name, args))
    }

    // py: generators/python.py::PythonGenerator
    fn compile(&mut self, id: NodeId) -> Res<Code> {
        ferrosql_sql::helper::maybe_grow(|| {
            let kind = self.ast[id].kind;
            if SUBQUERY_NODES.contains(&kind) {
                return self.compile_subquery(id, None, false);
            }
            // `x = ANY (...)` and `x IN (SELECT ...)` replace the whole comparison
            if self.ast.is(id, Kind::Binary) || kind == Kind::In {
                if kind == Kind::In
                    && let Some(query) = self.ast.child(id, "query")
                    && self.ast.is(query, Kind::Subquery)
                {
                    return self.compile_subquery(query, Some(id), true);
                }
                for key in ["expression", "this"] {
                    if let Some(child) = self.ast.child(id, key)
                        && (self.ast.is(child, Kind::All) || self.ast.is(child, Kind::Any))
                    {
                        return self.compile_subquery(child, Some(id), false);
                    }
                }
            }

            Ok(match kind {
                Kind::Case => self.case(id)?,
                Kind::Alias => self.compile_key(id, "this")?,
                Kind::Paren => self.compile_key(id, "this")?,
                Kind::Array => Code::List(self.compile_all(&nodes(self.ast, id, "expressions"))?),
                Kind::Tuple => {
                    let items = nodes(self.ast, id, "expressions");
                    match items[..] {
                        [only] => self.compile(only)?,
                        _ => Code::Tuple(self.compile_all(&items)?),
                    }
                }
                Kind::And | Kind::Or => Code::Logic {
                    or: kind == Kind::Or,
                    left: Box::new(self.compile_key(id, "this")?),
                    right: Box::new(self.compile_key(id, "expression")?),
                },
                Kind::Boolean => Code::Const(Value::Bool(self.ast.get(id, "this").truthy())),
                Kind::Null => Code::Const(Value::None),
                Kind::Star => Code::Const(Value::Int(1)),
                Kind::Literal => self.literal(id),
                Kind::Identifier => Code::Const(Value::from(self.ast.name(id))),
                Kind::Var => Code::Name(self.ast.name(id).to_owned()),
                Kind::Neg => Code::Neg(Box::new(self.compile_key(id, "this")?)),
                Kind::BitwiseNot => Code::Invert(Box::new(self.compile_key(id, "this")?)),
                Kind::Column => {
                    let table = self.ast.text(id, "table");
                    let table = (!table.is_empty()).then(|| table.to_owned());
                    Code::Column(table, Box::new(self.compile_key(id, "this")?))
                }
                Kind::Cast => self.cast(id)?,
                Kind::Concat => {
                    let name = match self.ast.get(id, "safe").truthy() {
                        true => "SAFECONCAT",
                        false => "CONCAT",
                    };
                    let mut args = self.compile_all(&nodes(self.ast, id, "expressions"))?;
                    if self.ast.get(id, "coalesce").truthy() {
                        let empty = || Code::Const(Value::from(""));
                        args = args
                            .into_iter()
                            .map(|arg| Code::Call("COALESCE".to_owned(), vec![arg, empty()]))
                            .collect();
                    }
                    Code::Call(name.to_owned(), args)
                }
                // py: generators/python.py::_distinct_sql
                Kind::Distinct => {
                    let items = nodes(self.ast, id, "expressions");
                    let items_code = match items[..] {
                        [only] => self.compile(only)?,
                        _ => self.call("ZIPNOTNULL", &items)?,
                    };
                    Code::SetOf(Box::new(items_code))
                }
                Kind::Div => self.div(id)?,
                // py: generators/python.py::_dpipe_sql
                Kind::DPipe => {
                    let is_array = |key| {
                        self.ast
                            .child(id, key)
                            .is_some_and(|child| self.ast.is_type(child, &[DType::ARRAY]))
                    };
                    let name = if is_array("this") || is_array("expression") {
                        "ARRAYCONCAT"
                    } else if self.ast.get(id, "safe").truthy() {
                        "SAFECONCAT"
                    } else {
                        "CONCAT"
                    };
                    self.call_keys(name, id, &["this", "expression"])?
                }
                Kind::Extract => {
                    let part = self
                        .ast
                        .child(id, "this")
                        .map_or("", |this| self.ast.name(this))
                        .to_lowercase();
                    Code::Call(
                        "EXTRACT".to_owned(),
                        vec![
                            Code::Const(Value::from(part)),
                            self.compile_key(id, "expression")?,
                        ],
                    )
                }
                // py: generators/python.py::_like_sql
                Kind::Like | Kind::ILike => {
                    let name = if kind == Kind::Like { "LIKE" } else { "ILIKE" };
                    let call = self.call_keys(name, id, &["this", "expression"])?;
                    match self.ast.get(id, "negate").truthy() {
                        true => Code::Call("NOT".to_owned(), vec![call]),
                        false => call,
                    }
                }
                Kind::In => {
                    let mut items = Vec::new();
                    items.extend(self.ast.child(id, "this"));
                    items.extend(nodes(self.ast, id, "expressions"));
                    self.call("IN", &items)?
                }
                Kind::Interval => {
                    let unit = match self.ast.child(id, "unit") {
                        Some(unit) => self.ast.name(unit).to_uppercase(),
                        None => String::new(),
                    };
                    let this = self.compile_key(id, "this")?;
                    Code::Call(
                        "INTERVAL".to_owned(),
                        vec![this, Code::Const(Value::from(unit))],
                    )
                }
                Kind::Is => {
                    let literal = self
                        .ast
                        .child(id, "this")
                        .is_some_and(|this| self.ast.is(this, Kind::Literal));
                    Code::Is {
                        this: Box::new(self.compile_key(id, "this")?),
                        other: Box::new(self.compile_key(id, "expression")?),
                        negate: self.ast.get(id, "negate").truthy(),
                        identity: !literal,
                    }
                }
                Kind::JSONExtract => {
                    let mut items = Vec::new();
                    items.extend(self.ast.child(id, "this"));
                    items.extend(self.ast.child(id, "expression"));
                    items.extend(nodes(self.ast, id, "expressions"));
                    self.call("JSONEXTRACT", &items)?
                }
                Kind::JSONPath => {
                    let parts = nodes(self.ast, id, "expressions");
                    let mut keys = Vec::new();
                    for &part in parts.iter().skip(1) {
                        let held = self.ast.get(part, "this").clone();
                        keys.push(match (self.ast[part].kind, held) {
                            (Kind::JSONPathKey, Arg::Str(key)) => {
                                Code::Const(Value::from(key.as_str()))
                            }
                            (Kind::JSONPathSubscript, Arg::Int(key)) => {
                                Code::Const(Value::from(key.to_string()))
                            }
                            // A wildcard or slice key, written as the base dialect writes it.
                            (Kind::JSONPathSubscript, Arg::Node(node)) => {
                                let base = Dialect::get_or_raise("").map_err(from_sqlglot)?;
                                let text = base
                                    .generate(self.ast, node, GeneratorOptions::default())
                                    .map_err(from_sqlglot)?;
                                Code::Const(Value::from(text))
                            }
                            (kind, _) => Code::Raise(error(
                                PyErrorKind::Value,
                                format!("Unsupported expression type {}", kind.info().name),
                            )),
                        });
                    }
                    Code::List(keys)
                }
                Kind::Lambda => syntax_error("lambda"),
                Kind::Not => {
                    let this = self.compile_key(id, "this")?;
                    Code::Call("NOT".to_owned(), vec![this])
                }
                Kind::Ordered => {
                    let flag = |key| Code::Const(Value::Bool(self.ast.get(id, key).truthy()));
                    let (desc, nulls_first) = (flag("desc"), flag("nulls_first"));
                    Code::Call(
                        "ORDERED".to_owned(),
                        vec![self.compile_key(id, "this")?, desc, nulls_first],
                    )
                }
                Kind::Bracket => self.bracket(id)?,
                // A predicate, neither `Binary` nor `Func`
                Kind::Between => self.rename(id)?,
                Kind::Anonymous => self.anonymous(id)?,
                _ if self.ast.is(id, Kind::Func) => match self.lambda_call(id)? {
                    Some(code) => code,
                    None => self.rename(id)?,
                },
                _ if self.ast.is(id, Kind::Binary) => self.rename(id)?,
                _ => syntax_error(kind.info().name),
            })
        })
    }

    // py: generator.py::Generator.anonymous_sql
    /// Compiles a function call that has no dedicated handler.
    fn anonymous(&mut self, id: NodeId) -> Res<Code> {
        let name = self.ast.name(id).to_owned();
        // A qualified name `a.b.f()` keeps its case
        let qualified = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is(parent, Kind::Dot) && self.ast.child(parent, "expression") == Some(id)
        });
        let name = if qualified { name } else { name.to_uppercase() };
        self.call(&name, &nodes(self.ast, id, "expressions"))
    }

    // py: generators/python.py::_lambda_sql
    fn lambda_call(&mut self, id: NodeId) -> Res<Option<Code>> {
        if self.ast[id].kind != Kind::ArrayAny {
            return Ok(None);
        }
        let lambda = self.ast.child(id, "expression");
        let Some(lambda) = lambda.filter(|&child| self.ast.is(child, Kind::Lambda)) else {
            return Ok(None);
        };
        let params: Vec<String> = nodes(self.ast, lambda, "expressions")
            .iter()
            .map(|&p| self.ast.name(p).to_lowercase())
            .collect();
        let lambda = self.ast.copy(lambda);
        let identifiers: Vec<NodeId> = self
            .ast
            .walk(lambda, true)
            .filter(|&n| {
                self.ast.is(n, Kind::Identifier)
                    && params.contains(&self.ast.name(n).to_lowercase())
            })
            .collect();
        for identifier in identifiers {
            let name = self.ast.name(identifier).to_owned();
            let var = self.ast.push(Kind::Var);
            self.ast.set(var, "this", name.as_str());
            self.ast.replace(identifier, var);
        }
        let params = nodes(self.ast, lambda, "expressions")
            .iter()
            .map(|&p| self.ast.name(p).to_owned())
            .collect();
        let body = self.compile_key(lambda, "this")?;
        let array = self.compile_key(id, "this")?;
        Ok(Some(Code::ArrayAny(
            Box::new(array),
            params,
            Box::new(body),
        )))
    }

    fn literal(&mut self, id: NodeId) -> Code {
        let text = self.ast.name(id);
        if self.ast.is_string(id) {
            return Code::Const(Value::from(text));
        }
        let digits = text.replace('_', "");
        let leading_zero = digits.len() > 1
            && digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit())
            && digits.bytes().any(|b| b != b'0');
        let value = match digits.parse::<i128>() {
            Ok(value) => Some(Value::Int(value)),
            Err(_) => digits.parse::<f64>().ok().map(Value::Float),
        };
        match value {
            Some(value) if !leading_zero => Code::Const(value),
            _ => syntax_error(text),
        }
    }

    // py: generators/python.py::_case_sql
    fn case(&mut self, id: NodeId) -> Res<Code> {
        // A CASE with an operand is unsupported; only the searched form compiles.
        if self.ast.get(id, "this").truthy() {
            return Ok(syntax_error("CASE with an operand"));
        }
        let default = match self.ast.child(id, "default") {
            Some(default) => self.compile(default)?,
            None => Code::Const(Value::None),
        };
        let mut ifs = Vec::new();
        for branch in nodes(self.ast, id, "ifs") {
            ifs.push((
                self.compile_key(branch, "this")?,
                self.compile_key(branch, "true")?,
            ));
        }
        Ok(Code::Case(ifs, Box::new(default)))
    }

    fn cast(&mut self, id: NodeId) -> Res<Code> {
        let this = self.compile_key(id, "this")?;
        let Some(to) = self.ast.child(id, "to") else {
            return Ok(syntax_error("CAST"));
        };
        let base = Dialect::get_or_raise("").map_err(from_sqlglot)?;
        let to = self.ast.copy(to);
        let to = base
            .generate(self.ast, to, GeneratorOptions::default())
            .map_err(from_sqlglot)?;
        // A parametrized type such as `VARCHAR(3)` is a call, not a member.
        let parametrized = to
            .split_once('(')
            .and_then(|(name, _)| DType::from_name(name));
        let dtype = match DType::from_name(&to) {
            Some(dtype) => Code::Const(Value::DType(dtype)),
            None if parametrized.is_some() => {
                Code::Raise(error(PyErrorKind::Type, "'DType' object is not callable"))
            }
            // Types with spaces or angle brackets are not valid member names.
            None if to.contains([' ', '<']) => syntax_error("CAST"),
            None => Code::Raise(error(
                PyErrorKind::Attribute,
                format!("type object 'DType' has no attribute '{to}'"),
            )),
        };
        Ok(Code::Call("CAST".to_owned(), vec![this, dtype]))
    }

    // py: generators/python.py::_div_sql
    fn div(&mut self, id: NodeId) -> Res<Code> {
        let this = self.compile_key(id, "this")?;
        let mut denominator = self.compile_key(id, "expression")?;
        if self.ast.get(id, "safe").truthy() {
            denominator = Code::Or(Box::new(denominator), Box::new(Code::Const(Value::None)));
        }
        let call = Code::Call("DIV".to_owned(), vec![this, denominator]);
        const REAL: [DType; 13] = [
            DType::DOUBLE,
            DType::FLOAT,
            DType::BIGDECIMAL,
            DType::DECIMAL,
            DType::DECIMAL32,
            DType::DECIMAL64,
            DType::DECIMAL128,
            DType::DECIMAL256,
            DType::DECFLOAT,
            DType::MONEY,
            DType::SMALLMONEY,
            DType::UDECIMAL,
            DType::UDOUBLE,
        ];
        let real = |key| {
            self.ast
                .child(id, key)
                .is_some_and(|child| self.ast.is_type(child, &REAL))
        };
        Ok(
            match self.ast.get(id, "typed").truthy() && !(real("this") || real("expression")) {
                true => Code::Call("INT".to_owned(), vec![call]),
                false => call,
            },
        )
    }

    // py: generator.py::Generator.bracket_sql
    // py: generators/python.py::PythonGenerator.slice_sql
    fn bracket(&mut self, id: NodeId) -> Res<Code> {
        let this = self.compile_key(id, "this")?;
        // Keys are 0-based, as the base dialect generates them.
        let base = Dialect::get_or_raise("").map_err(from_sqlglot)?;
        let ast = std::mem::take(self.ast);
        let mut generator =
            Generator::new(base, GeneratorOptions::default(), ast).map_err(from_sqlglot)?;
        let keys = generator.bracket_offset_expressions(id, None);
        *self.ast = generator.ast;
        let keys = keys.map_err(from_sqlglot)?;
        if let [key] = keys[..]
            && self.ast.is(key, Kind::Slice)
        {
            let mut bounds = [(); 3].map(|()| Code::Const(Value::None));
            for (bound, part) in bounds.iter_mut().zip(["this", "expression", "step"]) {
                if let Some(child) = self.ast.child(key, part) {
                    *bound = self.compile(child)?;
                }
            }
            return Ok(Code::Slice(Box::new(this), Box::new(bounds)));
        }
        let mut codes = self.compile_all(&keys)?;
        let index = match codes.len() {
            1 => codes.remove(0),
            _ => Code::Tuple(codes),
        };
        Ok(Code::Index(Box::new(this), Box::new(index)))
    }
}

/// Which readers move while filtering.
#[derive(Clone, Copy)]
enum Iterate {
    /// The single empty row of a query without a source.
    Static,
    /// Iterates the rows of one table, by index.
    Table(usize),
    /// Iterates every table in the context.
    All,
}

struct Matching<'a> {
    join: &'a JoinStep,
    condition: Code,
    context: &'a mut Context,
    table: Table,
}

impl Matching<'_> {
    /// Whether the join keeps or drops left rows instead of combining them.
    fn filters(&self) -> bool {
        matches!(self.join.kind.as_str(), "SEMI" | "ANTI")
    }
}

/// The two sides of a set operation `BY NAME`, on the same columns.
fn align(left: &Table, right: &Table, mode: &str) -> (Table, Table) {
    let mut columns = left.columns().to_vec();
    match mode {
        "LEFT" => {}
        "INNER" => columns.retain(|c| right.columns().contains(c)),
        _ => columns.extend(
            right
                .columns()
                .iter()
                .filter(|c| !left.columns().contains(c))
                .cloned(),
        ),
    }
    let project = |table: &Table| {
        let positions: Vec<_> = columns
            .iter()
            .map(|c| table.columns().iter().position(|other| other == c))
            .collect();
        let rows: Vec<Row> = table
            .rows()
            .iter()
            .map(|row| {
                positions
                    .iter()
                    .map(|p| p.and_then(|p| row.get(p).cloned()).unwrap_or_default())
                    .collect()
            })
            .collect();
        let mut projected = Table::new(columns.clone());
        projected.rows = Rc::new(rows.into());
        projected
    };
    (project(left), project(right))
}

/// Inserts a table, replacing one of the same name in place.
fn insert(tables: &mut Vec<(Option<String>, Table)>, name: Option<String>, table: Table) {
    match tables.iter_mut().find(|(other, _)| *other == name) {
        Some(entry) => entry.1 = table,
        None => tables.push((name, table)),
    }
}

// py: executor/python.py::PythonExecutor._append_unmatched_join_rows
fn append_unmatched_join_rows(
    matching: &mut Matching<'_>,
    source_rows: &[Row],
    join_rows: &[Row],
    matched_source: &[bool],
    matched_join: &[bool],
) -> Res<Table> {
    let table = matching.table.clone();
    let side = matching.join.side.as_str();
    let mut rows = table.rows.borrow_mut();
    if matching.filters() {
        // The joined columns stay in the layout, as NULLs no valid query reads.
        let wanted = matching.join.kind == "SEMI";
        let right = side == "RIGHT";
        let (kept, matched) = match right {
            true => (join_rows, matched_join),
            false => (source_rows, matched_source),
        };
        for (row, &matched) in kept.iter().zip(matched) {
            if matched == wanted {
                let nulls = vec![Value::None; table.width().saturating_sub(row.len())];
                let row = match right {
                    true => nulls.iter().chain(row.iter()).cloned().collect(),
                    false => row.iter().chain(&nulls).cloned().collect(),
                };
                rows.push(row);
            }
        }
        drop(rows);
        return Ok(table);
    }
    let nulls = |matched: &[Row]| {
        let width = matched
            .first()
            .map_or(0, |row| table.width().saturating_sub(row.len()));
        vec![Value::None; width]
    };
    if side == "LEFT" || side == "FULL" {
        let join_nulls = nulls(source_rows);
        for (row, _) in source_rows.iter().zip(matched_source).filter(|r| !r.1) {
            rows.push(row.iter().chain(&join_nulls).cloned().collect());
        }
    }
    if side == "RIGHT" || side == "FULL" {
        let source_nulls = match join_rows.first() {
            Some(_) => nulls(join_rows),
            None => vec![Value::None; table.width()],
        };
        for (row, _) in join_rows.iter().zip(matched_join).filter(|r| !r.1) {
            rows.push(source_nulls.iter().chain(row.iter()).cloned().collect());
        }
    }
    drop(rows);
    Ok(table)
}

/// A string that is equal for values which compare equal as dict keys.
fn hash_key(values: &[Value]) -> Res<String> {
    fn write(value: &Value, out: &mut String) -> Res<()> {
        ferrosql_sql::helper::maybe_grow(|| {
            env::hashable(value)?;
            match value {
                Value::Bool(_) | Value::Int(_) => {
                    out.push_str(&value.int().unwrap_or(0).to_string())
                }
                Value::Float(f) if f.fract() == 0.0 && f.abs() < 1e30 => {
                    out.push_str(&(*f as i128).to_string())
                }
                Value::Str(s) => out.push_str(&format!("s{s:?}")),
                Value::Temporal(t) => {
                    out.push_str(&format!("t{}{}{}", t.is_datetime(), t.is_aware(), t))
                }
                Value::Tuple(items) => {
                    out.push('(');
                    for item in items.iter() {
                        write(item, out)?;
                    }
                    out.push(')');
                }
                other => out.push_str(&format!("{}{other}", other.type_name())),
            }
            out.push(';');
            Ok(())
        })
    }
    let mut out = String::new();
    for value in values {
        write(value, &mut out)?;
    }
    Ok(out)
}

// py: executor/context.py::Context.sort
fn sort_table(executor: &mut PythonExecutor<'_>, context: &mut Context, key: &[Code]) -> Res<()> {
    let table = context.first()?;
    let mut keyed = Vec::new();
    for row in table.rows() {
        context.set_row(&row);
        let values = context.eval_tuple(executor, key)?;
        let values = values
            .into_iter()
            .map(|v| Value::Tuple([Value::Bool(v.is_none()), v].into()))
            .collect();
        keyed.push((Value::Tuple(values), row));
    }
    let sorted = merge_sort(keyed)?;
    *table.rows.borrow_mut() = sorted.into_iter().map(|(_, row)| row).collect();
    Ok(())
}

/// A stable merge sort that only uses `<` and propagates its errors.
fn merge_sort(mut items: Vec<(Value, Row)>) -> Res<Vec<(Value, Row)>> {
    ferrosql_sql::helper::maybe_grow(|| {
        if items.len() < 2 {
            return Ok(items);
        }
        let right = merge_sort(items.split_off(items.len() / 2))?;
        let mut left = merge_sort(items)?.into_iter().peekable();
        let mut right = right.into_iter().peekable();
        let mut out = Vec::new();
        while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
            let next = match b.0.lt(&a.0)? {
                true => right.next(),
                false => left.next(),
            };
            out.extend(next);
        }
        out.extend(left);
        out.extend(right);
        Ok(out)
    })
}

/// The number of columns of the leftmost select.
fn set_operation_width(ast: &Ast, mut query: NodeId) -> usize {
    let left = |query| {
        ast.child(query, "this")
            .filter(|_| ast.is(query, Kind::SetOperation))
    };
    while let Some(left) = left(query) {
        query = ast.unnest(left);
    }
    ast.get(query, "expressions").items().len()
}

/// The name of a table node, the table name first.
pub(super) fn table_parts(ast: &Ast, table: NodeId) -> Vec<&str> {
    ["this", "db", "catalog"]
        .iter()
        .map(|key| ast.text(table, key))
        .filter(|part| !part.is_empty())
        .collect()
}
