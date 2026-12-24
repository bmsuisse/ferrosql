//! `sqlglot/executor/context.py`: the tables of one step, and evaluating code on their rows.

use std::rc::Rc;

use super::env::{self, PyError, PyErrorKind, Value, error};
use super::python::{Code, PythonExecutor};
use super::table::{Row, Table};

/// What a table name resolves to for a subquery: one row, or a range of rows.
#[derive(Debug, Clone)]
pub(crate) struct Reader {
    table: Table,
    rows: Rows,
}

#[derive(Debug, Clone)]
enum Rows {
    Row(Row),
    Range(usize, usize),
}

/// The `scope` of running code: table name to reader.
pub(crate) type Scope = Rc<[(Option<String>, Reader)]>;

impl Reader {
    // py: executor/table.py::RowReader.__getitem__
    // py: executor/table.py::RangeReader.__getitem__
    fn get(&self, column: &Value) -> Result<Value, PyError> {
        // A range reader is lazy: over no rows the column is never looked up
        if let Rows::Range(start, end) = self.rows
            && start >= end.min(self.table.len())
        {
            return Ok(Value::List(Rc::from([])));
        }
        let missing = || error(PyErrorKind::Key, column.repr());
        let index = self.table.position(column).ok_or_else(missing)?;
        let out_of_range = || error(PyErrorKind::Index, "tuple index out of range");
        match &self.rows {
            Rows::Row(row) => row.get(index).cloned().ok_or_else(out_of_range),
            Rows::Range(start, end) => {
                let rows = self.table.rows.borrow();
                let values: Result<Vec<_>, _> = rows
                    .get(*start..(*end).min(rows.len()))
                    .unwrap_or_default()
                    .iter()
                    .map(|row| row.get(index).cloned().ok_or_else(out_of_range))
                    .collect();
                Ok(Value::List(values?.into()))
            }
        }
    }
}

/// Execution context: the relevant tables, and the current row or range of each.
///
/// With a row set, column references are single values; with a range set they are lists,
/// which the aggregate functions take.
// py: executor/context.py::Context
pub(crate) struct Context {
    /// By name, in order; `None` is the unnamed table of computed operands.
    pub(crate) tables: Vec<(Option<String>, Table)>,
    cursors: Vec<Row>,
    range: Option<(usize, usize)>,
    outer: Option<Scope>,
}

impl Context {
    // py: executor/context.py::Context.__init__
    pub(crate) fn new(tables: Vec<(Option<String>, Table)>, outer: Option<Scope>) -> Self {
        let cursors = vec![Row::from([]); tables.len()];
        Self {
            tables,
            cursors,
            range: None,
            outer,
        }
    }

    pub(crate) fn table(&self, name: Option<&str>) -> Result<Table, PyError> {
        self.tables
            .iter()
            .find(|(other, _)| other.as_deref() == name)
            .map(|(_, table)| table.clone())
            .ok_or_else(|| {
                error(
                    PyErrorKind::Key,
                    name.map_or("None".to_owned(), |n| format!("'{n}'")),
                )
            })
    }

    /// The first table, after checking that all have its columns and length.
    // py: executor/context.py::Context.table
    pub(crate) fn first(&self) -> Result<Table, PyError> {
        let Some((_, first)) = self.tables.first() else {
            return Err(error(PyErrorKind::Index, "list index out of range"));
        };
        for (_, other) in &self.tables {
            let message = if first.columns() != other.columns() {
                "Columns are different."
            } else if first.len() != other.len() {
                "Rows are different."
            } else {
                continue;
            };
            return Err(error(PyErrorKind::Execute, message));
        }
        Ok(first.clone())
    }

    // py: executor/context.py::Context.columns
    pub(crate) fn columns(&self) -> Result<Vec<String>, PyError> {
        match self.tables.is_empty() {
            true => Ok(Vec::new()),
            false => Ok(self.first()?.columns().to_vec()),
        }
    }

    // py: executor/context.py::Context.add_columns
    pub(crate) fn add_columns(&mut self, columns: &[String]) {
        for (_, table) in &mut self.tables {
            table.add_columns(columns);
        }
    }

    fn row_of(&self, table: usize, index: usize) -> Result<Row, PyError> {
        let rows = self.tables[table].1.rows.borrow();
        rows.get(index)
            .cloned()
            .ok_or_else(|| error(PyErrorKind::Index, "list index out of range"))
    }

    // py: executor/context.py::Context.set_row
    pub(crate) fn set_row(&mut self, row: &Row) {
        self.cursors
            .iter_mut()
            .for_each(|cursor| *cursor = row.clone());
        self.range = None;
    }

    // py: executor/context.py::Context.set_index
    pub(crate) fn set_index(&mut self, index: usize) -> Result<(), PyError> {
        for i in 0..self.tables.len() {
            self.cursors[i] = self.row_of(i, index)?;
        }
        self.range = None;
        Ok(())
    }

    /// One step of `table_iter`: only that table moves, under all the names it has.
    // py: executor/context.py::Context.table_iter
    pub(crate) fn set_table_index(&mut self, table: usize, index: usize) -> Result<(), PyError> {
        let row = self.row_of(table, index)?;
        let moved = self.tables[table].1.clone();
        for ((_, other), cursor) in self.tables.iter().zip(&mut self.cursors) {
            if Rc::ptr_eq(&other.rows, &moved.rows) && other.column_range == moved.column_range {
                *cursor = row.clone();
            }
        }
        self.range = None;
        Ok(())
    }

    /// The row of the last table, which iteration yields.
    pub(crate) fn current(&self, table: usize) -> Row {
        self.cursors
            .get(table)
            .cloned()
            .unwrap_or_else(|| Row::from([]))
    }

    // py: executor/context.py::Context.set_range
    pub(crate) fn set_range(&mut self, start: usize, end: usize) {
        self.range = Some((start, end));
    }

    // py: executor/context.py::Context.__contains__
    pub(crate) fn contains(&self, table: &str) -> bool {
        self.tables
            .iter()
            .any(|(name, _)| name.as_deref() == Some(table))
    }

    fn reader(&self, i: usize) -> Reader {
        Reader {
            table: self.tables[i].1.clone(),
            rows: match self.range {
                Some((start, end)) => Rows::Range(start, end),
                None => Rows::Row(self.cursors[i].clone()),
            },
        }
    }

    /// The `scope` to hand to a subquery: own tables shadow the outer ones.
    pub(crate) fn scope(&self) -> Scope {
        let own = (0..self.tables.len()).map(|i| (self.tables[i].0.clone(), self.reader(i)));
        let outer = self.outer.iter().flat_map(|outer| outer.iter());
        let outer = outer
            .filter(|(name, _)| !self.tables.iter().any(|(own, _)| own == name))
            .cloned();
        outer.chain(own).collect()
    }

    /// `scope[table][column]`.
    fn column(&self, table: Option<&str>, column: &Value) -> Result<Value, PyError> {
        if let Some(i) = self
            .tables
            .iter()
            .position(|(name, _)| name.as_deref() == table)
        {
            return self.reader(i).get(column);
        }
        self.outer
            .iter()
            .flat_map(|outer| outer.iter())
            .find(|(name, _)| name.as_deref() == table)
            .ok_or_else(|| {
                error(
                    PyErrorKind::Key,
                    table.map_or("None".to_owned(), |t| format!("'{t}'")),
                )
            })?
            .1
            .get(column)
    }

    // py: executor/context.py::Context.eval_tuple
    pub(crate) fn eval_tuple(
        &self,
        executor: &mut PythonExecutor<'_>,
        codes: &[Code],
    ) -> Result<Vec<Value>, PyError> {
        codes.iter().map(|code| self.eval(executor, code)).collect()
    }

    // py: executor/context.py::Context.eval
    #[recursive::recursive]
    pub(crate) fn eval(
        &self,
        executor: &mut PythonExecutor<'_>,
        code: &Code,
    ) -> Result<Value, PyError> {
        self.eval_in(executor, code, &[])
    }

    #[recursive::recursive]
    fn eval_in(
        &self,
        executor: &mut PythonExecutor<'_>,
        code: &Code,
        locals: &[(String, Value)],
    ) -> Result<Value, PyError> {
        macro_rules! eval {
            ($code:expr) => {
                self.eval_in(executor, $code, locals)?
            };
        }
        Ok(match code {
            Code::Const(value) => value.clone(),
            Code::Column(table, column) => {
                let column = eval!(column);
                self.column(table.as_deref(), &column)?
            }
            Code::Name(name) => locals
                .iter()
                .rev()
                .find(|(local, _)| local == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| error(PyErrorKind::Name, format!("name '{name}' is not defined")))?,
            Code::Raise(raised) => return Err(raised.clone()),
            Code::Call(name, args) => {
                let function = executor.functions.get(name.as_str()).cloned();
                if function.is_none() && !env::is_function(name) {
                    return Err(error(
                        PyErrorKind::Name,
                        format!("name '{name}' is not defined"),
                    ));
                }
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(eval!(arg));
                }
                match function {
                    Some(function) => function(&values)?,
                    None => env::call(name, &values)?,
                }
            }
            // py: executor/env.py::sql_and
            // py: executor/env.py::sql_or
            Code::Logic { or, left, right } => {
                let left = eval!(left);
                if !left.is_none() && left.truthy() == *or {
                    return Ok(Value::Bool(*or));
                }
                let right = eval!(right);
                if !right.is_none() && right.truthy() == *or {
                    Value::Bool(*or)
                } else if left.is_none() || right.is_none() {
                    Value::None
                } else {
                    Value::Bool(!*or)
                }
            }
            Code::Is {
                this,
                other,
                negate,
                identity,
            } => {
                let this = eval!(this);
                let other = eval!(other);
                let same = match identity {
                    // `is` holds for the same singleton only
                    true => match (&this, &other) {
                        (Value::None, Value::None) => true,
                        (Value::Bool(a), Value::Bool(b)) => a == b,
                        _ => false,
                    },
                    false => this == other,
                };
                Value::Bool(same != *negate)
            }
            Code::Case(ifs, default) => {
                for (condition, then) in ifs {
                    if eval!(condition).truthy() {
                        return Ok(eval!(then));
                    }
                }
                eval!(default)
            }
            Code::Or(first, second) => {
                let first = eval!(first);
                match first.truthy() {
                    true => first,
                    false => eval!(second),
                }
            }
            Code::Neg(this) => env::neg(&eval!(this))?,
            Code::Invert(this) => env::invert(&eval!(this))?,
            Code::Tuple(items) | Code::List(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(eval!(item));
                }
                match code {
                    Code::Tuple(_) => Value::Tuple(values.into()),
                    _ => Value::List(values.into()),
                }
            }
            Code::SetOf(items) => {
                let items = eval!(items);
                Value::Set(env::py_set(items.items()?)?.into())
            }
            Code::Index(this, key) => {
                let this = eval!(this);
                let key = eval!(key);
                env::index(&this, &key)?
            }
            Code::Slice(this, bounds) => {
                let this = eval!(this);
                let mut values = [None; 3];
                for (slot, bound) in values.iter_mut().zip(bounds.iter()) {
                    let bound = eval!(bound);
                    *slot = match bound {
                        Value::None => None,
                        _ => Some(bound.int().ok_or_else(|| {
                            error(PyErrorKind::Type, "slice indices must be integers or None")
                        })?),
                    };
                }
                let [start, end, step] = values;
                match &this {
                    Value::Str(text) => {
                        let chars: Vec<char> = text.chars().collect();
                        let cut = env::slice_items(&chars, start, end, step)?;
                        Value::from(cut.into_iter().collect::<String>())
                    }
                    Value::List(items) => {
                        Value::List(env::slice_items(items, start, end, step)?.into())
                    }
                    Value::Tuple(items) => {
                        Value::Tuple(env::slice_items(items, start, end, step)?.into())
                    }
                    other => {
                        return Err(error(
                            PyErrorKind::Type,
                            format!("'{}' object is not subscriptable", other.type_name()),
                        ));
                    }
                }
            }
            // py: executor/env.py::ENV (ARRAYANY)
            Code::ArrayAny(array, params, body) => {
                let array = eval!(array);
                if array.is_none() {
                    return Ok(Value::None);
                }
                let mut found = false;
                for item in array.items()? {
                    let [param] = &params[..] else {
                        return Err(error(
                            PyErrorKind::Type,
                            "<lambda>() takes a different number of arguments",
                        ));
                    };
                    let mut inner = locals.to_vec();
                    inner.push((param.clone(), item));
                    if self.eval_in(executor, body, &inner)?.truthy() {
                        found = true;
                        break;
                    }
                }
                Value::Bool(found)
            }
            Code::Subquery(subquery) => {
                let scope = self.scope();
                let mut outer = Vec::with_capacity(subquery.outer.len());
                for column in &subquery.outer {
                    outer.push(eval!(column));
                }
                let value = match &subquery.value {
                    Some(value) => eval!(value),
                    None => Value::None,
                };
                executor.subquery(subquery, value, scope, outer)?
            }
        })
    }
}
