//! Splits a query into a DAG of steps that the executor runs in dependency order.

use ferrosql_sql::ast::nodes;
use std::fmt::Write as _;

use crate::ast::{Ast, KIND_INFO, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::optimizer::eliminate_joins::join_condition;
use crate::optimizer::scope::{find_all_in_scope, find_in_scope};

/// Index of a [`Step`] in [`Plan::steps`].
pub type StepId = usize;

/// The plan of one query. Its expressions live in the `Ast` it was built from.
#[derive(Debug, Clone)]
pub struct Plan {
    /// A copy of the planned expression, which the planner rewrites.
    pub expression: NodeId,
    pub ctes: Option<NodeId>,
    pub root: StepId,
    pub steps: Vec<Step>,
}

/// One join of a [`StepKind::Join`].
#[derive(Debug, Clone)]
pub struct JoinStep {
    pub side: String,
    /// `SEMI` and `ANTI` joins only filter the left rows.
    pub kind: String,
    pub source_key: Vec<NodeId>,
    pub join_key: Vec<NodeId>,
    pub condition: NodeId,
}

#[derive(Debug, Clone)]
pub enum StepKind {
    Scan {
        source: Option<NodeId>,
    },
    Join {
        source_name: Option<String>,
        /// By the name of the joined table, in join order.
        joins: Vec<(String, JoinStep)>,
    },
    Aggregate {
        aggregations: Vec<NodeId>,
        operands: Vec<NodeId>,
        group: Vec<(String, NodeId)>,
        source: Option<String>,
    },
    Sort {
        key: Vec<NodeId>,
    },
    SetOperation {
        op: Kind,
        left: String,
        right: String,
        distinct: bool,
        /// Set for `BY NAME`: `LEFT` or `INNER` narrow the columns, empty keeps all.
        by_name: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct Step {
    pub name: Option<String>,
    /// In the order they were added.
    pub dependencies: Vec<StepId>,
    pub dependents: Vec<StepId>,
    pub projections: Vec<NodeId>,
    /// `None` means no limit.
    pub limit: Option<i64>,
    pub offset: i64,
    pub condition: Option<NodeId>,
    pub kind: StepKind,
}

impl Step {
    fn new(kind: StepKind) -> Self {
        Self {
            name: None,
            dependencies: Vec::new(),
            dependents: Vec::new(),
            projections: Vec::new(),
            limit: None,
            offset: 0,
            condition: None,
            kind,
        }
    }

    // py: planner.py::Step.type_name
    pub fn type_name(&self) -> &'static str {
        match &self.kind {
            StepKind::Scan { .. } => "Scan",
            StepKind::Join { .. } => "Join",
            StepKind::Aggregate { .. } => "Aggregate",
            StepKind::Sort { .. } => "Sort",
            StepKind::SetOperation { op, .. } => op.info().name,
        }
    }

    // py: planner.py::Step.id
    /// `Type:name (id)`, where the id is the step's index.
    pub fn id(&self, index: StepId) -> String {
        let name = match &self.name {
            Some(name) if !name.is_empty() => format!(" {name}"),
            _ => String::new(),
        };
        format!("{}:{name} ({index})", self.type_name())
    }
}

type Ctes = Vec<(String, StepId)>;

struct Planner<'a> {
    ast: &'a mut Ast,
    steps: Vec<Step>,
}

impl Plan {
    /// Plans a copy of `expression`, whose tables and subqueries must be aliased.
    // py: planner.py::Plan.__init__
    pub fn new(ast: &mut Ast, expression: NodeId) -> Result<Self, SqlglotError> {
        let expression = ast.copy(expression);
        let ctes = ast.child(expression, "with_").map(|with| ast.copy(with));
        let mut planner = Planner {
            ast,
            steps: Vec::new(),
        };
        let root = planner.step(expression, &Vec::new())?;
        Ok(Self {
            expression,
            ctes,
            root,
            steps: planner.steps,
        })
    }

    /// Every step reachable from the root.
    // py: planner.py::Plan.dag
    pub fn dag(&self) -> Vec<StepId> {
        let mut seen = vec![self.root];
        let mut next = 0;
        while next < seen.len() {
            for &dep in &self.steps[seen[next]].dependencies {
                if !seen.contains(&dep) {
                    seen.push(dep);
                }
            }
            next += 1;
        }
        seen
    }

    // py: planner.py::Plan.leaves
    pub fn leaves(&self) -> impl Iterator<Item = StepId> + '_ {
        self.dag()
            .into_iter()
            .filter(|&step| self.steps[step].dependencies.is_empty())
    }

    // py: planner.py::Plan.__repr__
    pub fn to_s(&self, ast: &mut Ast) -> Result<String, SqlglotError> {
        Ok(format!(
            "Plan\n----\n{}",
            self.step_to_s(ast, self.root, 0)?
        ))
    }

    // py: planner.py::Step.to_s
    // py: planner.py::Scan._to_s
    // py: planner.py::Join._to_s
    // py: planner.py::Aggregate._to_s
    // py: planner.py::Sort._to_s
    // py: planner.py::SetOperation._to_s
    fn step_to_s(&self, ast: &mut Ast, id: StepId, level: usize) -> Result<String, SqlglotError> {
        ferrosql_sql::helper::maybe_grow(|| {
            let step = &self.steps[id];
            let indent = "  ".repeat(level);
            let nested = format!("{indent}    ");
            let inner = format!("{nested}  ");
            let base = crate::dialects::Dialect::get_or_raise("")?;
            let mut sql = |node: NodeId| base.generate(ast, node, Default::default());
            let mut context = Vec::new();
            match &step.kind {
                StepKind::Scan { source } => {
                    let source = match source {
                        Some(source) => sql(*source)?,
                        None => "-static-".to_owned(),
                    };
                    context.push(format!("{inner}Source: {source}"));
                }
                StepKind::Join { source_name, joins } => {
                    let name = source_name.as_ref().or(step.name.as_ref());
                    context.push(format!(
                        "{inner}Source: {}",
                        name.map_or("None", String::as_str)
                    ));
                    for (name, join) in joins {
                        let side = match join.side.as_str() {
                            "" => "INNER",
                            side => side,
                        };
                        context.push(format!("{inner}{name}: {side}"));
                        let keys: Result<Vec<_>, _> =
                            join.join_key.iter().map(|&k| sql(k)).collect();
                        let keys = keys?.join(", ");
                        if !keys.is_empty() {
                            context.push(format!("{inner}Key: {keys}"));
                        }
                        context.push(format!("{inner}On: {}", sql(join.condition)?));
                    }
                }
                StepKind::Aggregate {
                    aggregations,
                    operands,
                    group,
                    ..
                } => {
                    context.push(format!("{inner}Aggregations:"));
                    for &node in aggregations {
                        context.push(format!("{inner}  - {}", sql(node)?));
                    }
                    if !group.is_empty() {
                        context.push(format!("{inner}Group:"));
                        for &(_, node) in group {
                            context.push(format!("{inner}  - {}", sql(node)?));
                        }
                    }
                    if let Some(condition) = step.condition {
                        context.push(format!("{inner}Having:"));
                        context.push(format!("{inner}  - {}", sql(condition)?));
                    }
                    if !operands.is_empty() {
                        context.push(format!("{inner}Operands:"));
                        for &node in operands {
                            context.push(format!("{inner}  - {}", sql(node)?));
                        }
                    }
                }
                StepKind::Sort { key } => {
                    context.push(format!("{inner}Key:"));
                    for &node in key {
                        context.push(format!("{inner}  - {}", sql(node)?));
                    }
                }
                StepKind::SetOperation { distinct, .. } => {
                    if *distinct {
                        context.push(format!("{inner}Distinct: True"));
                    }
                }
            }
            let mut lines = vec![format!("{indent}- {}", step.id(id))];
            if !context.is_empty() {
                lines.push(format!("{nested}Context:"));
                lines.append(&mut context);
            }
            lines.push(format!("{nested}Projections:"));
            for &node in &step.projections {
                lines.push(format!("{nested}  - {}", sql(node)?));
            }
            if let Some(condition) = step.condition {
                lines.push(format!("{nested}Condition: {}", sql(condition)?));
            }
            let mut tail = String::new();
            if let Some(limit) = step.limit {
                let _ = write!(tail, "\n{nested}Limit: {limit}");
            }
            if step.offset != 0 {
                let _ = write!(tail, "\n{nested}Offset: {}", step.offset);
            }
            if !step.dependencies.is_empty() {
                let _ = write!(tail, "\n{nested}Dependencies:");
                for &dependency in &step.dependencies {
                    let _ = write!(tail, "\n  {}", self.step_to_s(ast, dependency, level + 1)?);
                }
            }
            Ok(lines.join("\n") + &tail)
        })
    }
}

impl Planner<'_> {
    fn push(&mut self, step: Step) -> StepId {
        self.steps.push(step);
        self.steps.len() - 1
    }

    // py: planner.py::Step.add_dependency
    fn add_dependency(&mut self, step: StepId, dependency: StepId) {
        // a step is made for one dependent at a time, so no pair is added twice
        self.steps[step].dependencies.push(dependency);
        self.steps[dependency].dependents.push(step);
    }

    /// A column of `name`; a `None` or empty table is left out.
    fn column(&mut self, name: &str, table: Option<&str>, quoted: Option<bool>) -> Res {
        let table = table.filter(|table| !table.is_empty()).map(Name::Str);
        self.ast
            .column(Name::Str(name), [table, None, None], &[], quoted, false)
            .map_err(SqlglotError::from)
    }

    /// Aliases `expression`, copying it.
    fn alias(&mut self, expression: NodeId, alias: &str, quoted: Option<bool>) -> Res {
        self.ast
            .alias_(expression, Some(Name::Str(alias)), None, quoted, true)
            .map_err(SqlglotError::from)
    }

    // py: planner.py::Step.from_expression
    fn step(&mut self, expression: NodeId, ctes: &Ctes) -> Result<StepId, SqlglotError> {
        ferrosql_sql::helper::maybe_grow(|| {
            let mut ctes = ctes.clone();
            let expression = self.ast.unnest(expression);

            // CTEs are not scoped: each one is registered for all later steps.
            if let Some(with) = self.ast.child(expression, "with_") {
                for cte in nodes(self.ast, with, "expressions") {
                    let Some(query) = self.ast.child(cte, "this") else {
                        continue;
                    };
                    let step = self.step(query, &ctes)?;
                    let name = self.ast.alias(cte).to_owned();
                    self.steps[step].name = Some(name.clone());
                    ctes.retain(|(other, _)| *other != name);
                    ctes.push((name, step));
                }
            }

            // Ignoring a clause returns other rows; sqlglot ignores these
            let ignored = [Kind::Qualify, Kind::TableSample];
            if let Some(clause) = ignored
                .iter()
                .find_map(|&kind| find_in_scope(self.ast, expression, kind))
            {
                return Err(SqlglotError::Execute(format!(
                    "The executor cannot run {}",
                    KIND_INFO[self.ast[clause].kind as usize].name
                )));
            }

            if self.ast.child(expression, "group").is_none()
                && let Some(having) = self.ast.child(expression, "having")
            {
                let mut read = nodes(self.ast, expression, "expressions");
                read.push(having);
                for column in read
                    .into_iter()
                    .flat_map(|e| find_all_in_scope(self.ast, e, Kind::Column))
                {
                    if self.ast.find_ancestor(column, &[Kind::AggFunc]).is_none() {
                        return Err(SqlglotError::Execute(format!(
                            "Column {} must be aggregated: the query has HAVING and no GROUP BY",
                            self.ast.name(column)
                        )));
                    }
                }
            }

            let from = self.ast.child(expression, "from_");
            let is_select = self.ast.is(expression, Kind::Select);
            let mut step = match from.and_then(|from| self.ast.child(from, "this")) {
                Some(table) if is_select => self.scan(table, &ctes)?,
                _ if self.ast.is(expression, Kind::SetOperation) => {
                    self.set_operation(expression, &ctes)?
                }
                _ => self.push(Step::new(StepKind::Scan { source: None })),
            };

            if !matches!(self.ast.get(expression, "joins"), Value::None) {
                let name = self.steps[step].name.clone();
                let join = self.join_step(expression, &ctes, name)?;
                self.add_dependency(join, step);
                step = join;
            }

            let mut projections = Vec::new();
            let mut aggs = Aggs::default();

            for e in nodes(self.ast, expression, "expressions") {
                if find_in_scope(self.ast, e, Kind::AggFunc).is_some() {
                    let name = self.ast.alias_or_name(e).to_owned();
                    let step_name = self.steps[step].name.clone();
                    projections.push(self.column(&name, step_name.as_deref(), Some(true))?);
                    self.extract_agg_operands(&mut aggs, e)?;
                } else {
                    projections.push(e);
                }
            }

            if let Some(filter) = self.ast.child(expression, "where") {
                self.steps[step].condition = self.ast.child(filter, "this");
            }

            // ORDER BY keys, paired with their position.
            let order = self.ast.child(expression, "order");
            let ordered = order.map(|order| nodes(self.ast, order, "expressions"));
            let order_keys: Vec<(usize, NodeId)> = ordered
                .iter()
                .flatten()
                .enumerate()
                .filter_map(|(i, &item)| Some((i, self.ast.child(item, "this")?)))
                .collect();

            let group = self.ast.child(expression, "group");
            let mut aggregated = false;
            let having = self.ast.child(expression, "having");
            if group.is_some() || having.is_some() || !aggs.aggregations.is_empty() {
                let name = self.steps[step].name.clone();
                let mut condition = None;
                if let Some(having) = having
                    && let Some(this) = self.ast.child(having, "this")
                {
                    let aliased = self.alias(this, "_h", Some(true))?;
                    condition = Some(if self.extract_agg_operands(&mut aggs, aliased)? {
                        self.column("_h", name.as_deref(), Some(true))?
                    } else {
                        this
                    });
                }

                // Name the group keys `_g{i}` and point projections at them.
                let keys = group.map_or_else(Vec::new, |g| nodes(self.ast, g, "expressions"));
                let grouped: Vec<_> = keys
                    .iter()
                    .enumerate()
                    .map(|(i, &e)| (format!("_g{i}"), e))
                    .collect();

                // By node and by name, later entries winning
                let mut by_node: Vec<(NodeId, String)> = Vec::new();
                let mut by_name: Vec<(String, String)> = Vec::new();
                for (key, value) in &grouped {
                    by_node.push((*value, key.clone()));
                    if self.ast.is(*value, Kind::Column) {
                        by_name.push((self.ast.name(*value).to_owned(), key.clone()));
                    }
                }

                for &projection in &projections {
                    self.rename(projection, name.as_deref(), &by_node, &[])?;
                }
                if let Some(condition) = condition {
                    self.rename(condition, name.as_deref(), &by_node, &by_name)?;
                }

                for &(i, this) in &order_keys {
                    let alias = format!("_o_{i}");
                    let aliased = self.alias(this, &alias, Some(true))?;
                    if self.extract_agg_operands(&mut aggs, aliased)? {
                        let column = self.column(&alias, name.as_deref(), Some(true))?;
                        self.ast.replace(this, column);
                    }
                }

                let (operands, aggregations) = self.set_ops_and_aggs(&aggs)?;
                let mut aggregate_step = Step::new(StepKind::Aggregate {
                    aggregations,
                    operands,
                    group: grouped,
                    source: name.clone(),
                });
                aggregate_step.name = name;
                aggregate_step.condition = condition;
                let id = self.push(aggregate_step);
                self.add_dependency(id, step);
                step = id;
                aggregated = true;
            }

            // Keys that hold an aggregate were already replaced above.
            let order_keys: Vec<(usize, NodeId)> = match aggregated {
                true => ordered
                    .iter()
                    .flatten()
                    .enumerate()
                    .filter_map(|(i, &item)| Some((i, self.ast.child(item, "this")?)))
                    .collect(),
                false => order_keys,
            };

            // Plan DISTINCT before ORDER BY, since Aggregate sorts by its own group key
            if is_select && self.ast.get(expression, "distinct").truthy() {
                let name = self.steps[step].name.clone();
                let mut grouped: Vec<(String, NodeId)> = Vec::new();
                let mut outputs = Vec::new();
                for (i, &e) in projections.iter().enumerate() {
                    let output = self.ast.alias_or_name(e).to_owned();
                    let value = self.ast.unalias(e);
                    // The same column twice stays one, as in sqlglot
                    let mut known = grouped.iter().zip(&outputs);
                    if known.any(|((_, other), name)| *name == output && self.ast.eq(*other, value))
                    {
                        continue;
                    }
                    let mut key = output.clone();
                    // Unlike sqlglot, different columns of the same name stay apart
                    while grouped.iter().any(|(other, _)| *other == key) {
                        key = format!("{key}_{i}");
                    }
                    grouped.push((key, value));
                    outputs.push(output);
                }
                projections = Vec::new();
                for ((key, _), output) in grouped.iter().zip(&outputs) {
                    let mut column = self.column(key, name.as_deref(), Some(true))?;
                    if key != output {
                        column = self.alias(column, output, Some(true))?;
                    }
                    projections.push(column);
                }
                let (operands, aggregations) =
                    self.order_distinct(&grouped, name.as_deref(), &order_keys)?;
                let mut distinct_step = Step::new(StepKind::Aggregate {
                    aggregations,
                    operands,
                    group: grouped,
                    source: name.clone(),
                });
                distinct_step.name = name;
                let id = self.push(distinct_step);
                self.add_dependency(id, step);
                step = id;
            }

            if let Some(key) = ordered {
                let name = self.steps[step].name.clone();
                let mut sort = Step::new(StepKind::Sort { key });
                sort.name = name;
                let id = self.push(sort);
                self.add_dependency(id, step);
                step = id;
            }

            self.steps[step].projections = projections;

            if let Some(limit) = self.ast.child(expression, "limit") {
                let all = self.ast.child(limit, "expression").is_some_and(|e| {
                    self.ast.is(e, Kind::Var) && self.ast.name(e).eq_ignore_ascii_case("ALL")
                });
                if !all {
                    self.steps[step].limit = Some(self.int_arg(limit)?);
                }
            }

            if let Some(offset) = self.ast.child(expression, "offset") {
                self.steps[step].offset = self.int_arg(offset)?;
            }

            Ok(step)
        })
    }

    fn int_arg(&mut self, node: NodeId) -> Result<i64, SqlglotError> {
        let text = self.ast.text(node, "expression");
        if let Ok(count) = text.trim().replace('_', "").parse() {
            return Ok(count);
        }
        // `-1` is no literal, so has no text: show the SQL
        let value = self.ast.child(node, "expression").unwrap_or(node);
        let dialect = crate::dialects::Dialect::get_or_raise("")?;
        let got = dialect.generate(self.ast, value, Default::default())?;
        Err(SqlglotError::Execute(format!(
            "LIMIT and OFFSET must be a non-negative integer literal, got {got}"
        )))
    }

    /// Plans the `ORDER BY` keys after a `DISTINCT`.
    /// Returns the operands and aggregations the keys add to the `DISTINCT` step.
    fn order_distinct(
        &mut self,
        group: &[(String, NodeId)],
        name: Option<&str>,
        keys: &[(usize, NodeId)],
    ) -> Result<(Vec<NodeId>, Vec<NodeId>), SqlglotError> {
        let (mut operands, mut aggregations) = (Vec::new(), Vec::new());
        for &(i, key) in keys {
            let found = group.iter().find(|(_, e)| self.ast.eq(*e, key));
            if let Some((group_name, _)) = found.filter(|(name, _)| !name.is_empty()) {
                let column = self.column(group_name, name, Some(true))?;
                self.ast.replace(key, column);
                continue;
            }

            // a bare column is a reference to an output name
            let output = |ast: &Ast, node: NodeId| {
                if !ast.is(node, Kind::Column) || !ast.text(node, "table").is_empty() {
                    return None;
                }
                let column = ast.name(node);
                group.iter().find(|(name, _)| name == column).map(|g| g.1)
            };
            if output(self.ast, key).is_some() {
                continue;
            }

            let mut key_copy = self.ast.copy(key);
            let replaced: Vec<_> = self
                .ast
                .walk(key_copy, true)
                .filter_map(|node| Some((node, output(self.ast, node)?)))
                .collect();
            for (node, value) in replaced {
                let value = self.ast.copy(value);
                self.ast.replace(node, value);
            }

            // the key has no single value once DISTINCT collapses rows; follow
            // duckdb/sqlite and take an arbitrary one
            if !self.ast.is(key_copy, Kind::Column) {
                let alias = format!("_a_{i}");
                operands.push(self.alias(key_copy, &alias, None)?);
                key_copy = self.column(&alias, None, Some(true))?;
            }

            let first = self.ast.push(Kind::First);
            self.ast.set(first, "this", key_copy);
            let alias = format!("_o_{i}");
            aggregations.push(self.alias(first, &alias, Some(true))?);
            let column = self.column(&alias, name, Some(true))?;
            self.ast.replace(key, column);
        }
        Ok((operands, aggregations))
    }

    // py: planner.py::Step.from_expression (extract_agg_operands)
    fn extract_agg_operands(
        &mut self,
        aggs: &mut Aggs,
        expression: NodeId,
    ) -> Result<bool, SqlglotError> {
        let funcs = find_all_in_scope(self.ast, expression, Kind::AggFunc);
        if funcs.is_empty() {
            return Ok(false);
        }
        if !aggs
            .aggregations
            .iter()
            .any(|&a| self.ast.eq(a, expression))
        {
            aggs.aggregations.push(expression);
        }
        for agg in funcs {
            for operand in self.ast.unnest_operands(agg) {
                let targets = match self.ast.is(operand, Kind::Distinct) {
                    true => nodes(self.ast, operand, "expressions"),
                    false => vec![operand],
                };
                for target in targets {
                    if self.ast.is(target, Kind::Column) {
                        continue;
                    }
                    let known = aggs.operands.iter().find(|(o, _)| self.ast.eq(*o, target));
                    let name = match known {
                        Some((_, name)) => name.clone(),
                        None => {
                            let name = format!("_a_{}", aggs.operands.len());
                            aggs.operands.push((target, name.clone()));
                            name
                        }
                    };
                    let column = self.column(&name, None, Some(true))?;
                    self.ast.replace(target, column);
                }
            }
        }
        Ok(true)
    }

    // py: planner.py::Step.from_expression (set_ops_and_aggs)
    fn set_ops_and_aggs(
        &mut self,
        aggs: &Aggs,
    ) -> Result<(Vec<NodeId>, Vec<NodeId>), SqlglotError> {
        let mut operands = Vec::new();
        for (operand, name) in &aggs.operands {
            operands.push(self.alias(*operand, name, None)?);
        }
        Ok((operands, aggs.aggregations.clone()))
    }

    /// Replaces each node under `root` that is a group key by a reference to it, walking
    /// breadth first through the nodes as they were.
    fn rename(
        &mut self,
        root: NodeId,
        table: Option<&str>,
        by_node: &[(NodeId, String)],
        by_name: &[(String, String)],
    ) -> Result<(), SqlglotError> {
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(node) = queue.pop_front() {
            let mut name = by_node
                .iter()
                .rev()
                .find(|(key, _)| self.ast.eq(*key, node))
                .map(|(_, name)| name.clone());
            if name.is_none() && !by_name.is_empty() {
                let wanted = self.ast.name(node);
                name = by_name
                    .iter()
                    .rev()
                    .find(|(key, _)| key == wanted)
                    .map(|(_, name)| name.clone());
            }
            if let Some(name) = name {
                let column = self.column(&name, table, None)?;
                self.ast.replace(node, column);
            }
            queue.extend(self.ast.iter_expressions(node));
        }
        Ok(())
    }

    // py: planner.py::Scan.from_expression
    fn scan(&mut self, expression: NodeId, ctes: &Ctes) -> Result<StepId, SqlglotError> {
        let alias = self.ast.alias_or_name(expression).to_owned();

        if self.ast.is(expression, Kind::Subquery)
            && let Some(query) = self.ast.child(expression, "this")
        {
            let step = self.step(query, ctes)?;
            self.steps[step].name = Some(alias);
            return Ok(step);
        }

        let mut step = Step::new(StepKind::Scan {
            source: Some(expression),
        });
        step.name = Some(alias);
        let step = self.push(step);
        let table = self.ast.name(expression);
        if let Some(&(_, cte)) = ctes.iter().find(|(name, _)| name == table) {
            self.add_dependency(step, cte);
        }
        Ok(step)
    }

    // py: planner.py::Join.from_joins
    fn join_step(
        &mut self,
        expression: NodeId,
        ctes: &Ctes,
        source_name: Option<String>,
    ) -> Result<StepId, SqlglotError> {
        let mut joined: Vec<(String, JoinStep)> = Vec::new();
        let mut dependencies = Vec::new();
        for join in nodes(self.ast, expression, "joins") {
            let (source_key, join_key, condition) = join_condition(self.ast, join)?;
            let name = self.ast.alias_or_name(join).to_owned();
            let info = JoinStep {
                side: self.ast.text(join, "side").to_uppercase(),
                kind: self.ast.text(join, "kind").to_uppercase(),
                source_key,
                join_key,
                condition,
            };
            match joined.iter_mut().find(|(other, _)| *other == name) {
                Some(entry) => entry.1 = info,
                None => joined.push((name, info)),
            }
            if let Some(this) = self.ast.child(join, "this") {
                dependencies.push(self.scan(this, ctes)?);
            }
        }
        let mut step = Step::new(StepKind::Join {
            source_name: source_name.clone(),
            joins: joined,
        });
        step.name = source_name;
        let step = self.push(step);
        for dependency in dependencies {
            self.add_dependency(step, dependency);
        }
        Ok(step)
    }

    // py: planner.py::SetOperation.from_expression
    fn set_operation(&mut self, expression: NodeId, ctes: &Ctes) -> Result<StepId, SqlglotError> {
        let (Some(this), Some(other)) = (
            self.ast.child(expression, "this"),
            self.ast.child(expression, "expression"),
        ) else {
            return Err(SqlglotError::Value(
                "set operation without a side".to_owned(),
            ));
        };
        let side = |planner: &mut Self, query, default: &str| {
            let step = planner.step(query, ctes)?;
            let name = planner.steps[step]
                .name
                .take()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| default.to_owned());
            planner.steps[step].name = Some(name.clone());
            Ok::<_, SqlglotError>((step, name))
        };
        let (left, left_name) = side(self, this, "left")?;
        let (right, right_name) = side(self, other, "right")?;
        let flag = |key| self.ast.get(expression, key).truthy();
        if flag("by_name") && flag("on") {
            return Err(SqlglotError::Execute(
                "BY NAME ON is unsupported".to_owned(),
            ));
        }
        let by_name = flag("by_name").then(|| {
            let narrows = |key, value| self.ast.text(expression, key).eq_ignore_ascii_case(value);
            match (narrows("side", "LEFT"), narrows("kind", "INNER")) {
                (true, _) => "LEFT".to_owned(),
                (_, true) => "INNER".to_owned(),
                _ => String::new(),
            }
        });
        let step = self.push(Step::new(StepKind::SetOperation {
            op: self.ast[expression].kind,
            left: left_name,
            right: right_name,
            distinct: self.ast.get(expression, "distinct").truthy(),
            by_name,
        }));
        self.add_dependency(step, left);
        self.add_dependency(step, right);
        Ok(step)
    }
}

type Res = Result<NodeId, SqlglotError>;

/// Aggregations found so far, and the computations they take as input.
#[derive(Default)]
struct Aggs {
    operands: Vec<(NodeId, String)>,
    aggregations: Vec<NodeId>,
}
