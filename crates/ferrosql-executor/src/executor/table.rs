//! Columns and rows, and the tables a query can read.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::optimizer::schema::MappingSchema;

use super::env::Value;

pub type Row = Rc<[Value]>;

/// A list of rows with column names. Clones share the rows.
#[derive(Debug, Clone)]
pub struct Table {
    columns: Vec<String>,
    /// The columns a name may refer to; the others belong to another table of a join.
    pub(crate) column_range: Option<(usize, usize)>,
    pub(crate) rows: Rc<RefCell<Vec<Row>>>,
}

impl Table {
    // py: executor/table.py::Table.__init__
    pub fn new(columns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            columns: columns.into_iter().map(Into::into).collect(),
            column_range: None,
            rows: Rc::default(),
        }
    }

    /// A table of `columns` holding `rows`, each as wide as the columns.
    pub fn with_rows(
        columns: impl IntoIterator<Item = impl Into<String>>,
        rows: impl IntoIterator<Item = Vec<Value>>,
    ) -> Result<Self, SqlglotError> {
        let mut table = Self::new(columns);
        for row in rows {
            table.append(row)?;
        }
        Ok(table)
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn rows(&self) -> Vec<Row> {
        self.rows.borrow().clone()
    }

    // py: executor/table.py::Table.add_columns
    pub(crate) fn add_columns(&mut self, columns: &[String]) {
        // Unlike sqlglot, a range stays: growing it reaches into the next joined table.
        self.columns.extend_from_slice(columns);
    }

    // py: executor/table.py::Table.append
    pub fn append(&mut self, row: Vec<Value>) -> Result<(), SqlglotError> {
        if row.len() != self.columns.len() {
            return Err(SqlglotError::Execute(format!(
                "a row of {} values for {} columns",
                row.len(),
                self.columns.len()
            )));
        }
        self.rows.borrow_mut().push(row.into());
        Ok(())
    }

    // py: executor/table.py::Table.pop
    pub fn pop(&mut self) {
        self.rows.borrow_mut().pop();
    }

    // py: executor/table.py::Table.to_pylist
    pub fn to_pylist(&self) -> Vec<Vec<(String, Value)>> {
        let rows = self.rows.borrow();
        rows.iter()
            .map(|row| {
                self.columns
                    .iter()
                    .cloned()
                    .zip(row.iter().cloned())
                    .collect()
            })
            .collect()
    }

    // py: executor/table.py::Table.width
    pub fn width(&self) -> usize {
        self.columns.len()
    }

    // py: executor/table.py::Table.__len__
    pub fn len(&self) -> usize {
        self.rows.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The index a row reader gives `column`: the last of that name in the column range.
    // py: executor/table.py::RowReader.__init__
    pub(crate) fn position(&self, column: &Value) -> Option<usize> {
        let Value::Str(column) = column else {
            return None;
        };
        let (start, stop) = self.column_range.unwrap_or((0, self.columns.len()));
        (start..stop.min(self.columns.len()))
            .rev()
            .find(|&i| *self.columns[i] == **column)
    }
}

// py: executor/table.py::Table.__repr__
impl fmt::Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (start, stop) = self.column_range.unwrap_or((0, self.columns.len()));
        let columns: Vec<_> = (start..stop.min(self.columns.len())).collect();
        let names: Vec<_> = columns.iter().map(|&i| self.columns[i].as_str()).collect();
        f.write_str(&names.join(" "))?;
        for row in self.rows.borrow().iter().take(11) {
            let cells: Vec<_> = columns
                .iter()
                .map(|&i| {
                    let width = self.columns[i].chars().count();
                    let value = row.get(i).map_or_else(String::new, Value::to_string);
                    format!("{value:>width$}")
                        .chars()
                        .take(width)
                        .collect::<String>()
                })
                .collect();
            write!(f, "\n{}", cells.join(" "))?;
        }
        Ok(())
    }
}

/// Tables by name, or nested by catalog and database.
#[derive(Debug, Clone)]
pub enum Data {
    Table(Table),
    /// A table as rows of `(column, value)` pairs.
    Records(Vec<Vec<(String, Value)>>),
    /// A database or a catalog, in the order given.
    Nested(Vec<(String, Data)>),
}

/// The tables of a query, with their names normalized.
// py: executor/table.py::Tables
#[derive(Debug, Clone, Default)]
pub struct Tables {
    pub(crate) mapping: Vec<(String, Node)>,
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    Table(Table),
    Nested(Vec<(String, Node)>),
}

/// The nesting depth of a mapping.
fn depth(mapping: &[(String, Node)]) -> usize {
    ferrosql_sql::helper::maybe_grow(|| match mapping.first() {
        Some((_, Node::Nested(inner))) => 1 + depth(inner),
        _ => 1,
    })
}

impl Tables {
    // py: executor/table.py::ensure_tables
    pub fn new(data: Vec<(String, Data)>, dialect: &Dialect) -> Result<Self, SqlglotError> {
        let mut names = MappingSchema::empty(dialect.clone())?;
        Ok(Self {
            mapping: ensure(data, &mut names)?,
        })
    }

    /// The number of parts a table name can have, from the mapping's depth.
    pub(crate) fn supported_table_args(&self) -> Result<usize, SqlglotError> {
        if self.mapping.is_empty() {
            return Ok(0);
        }
        match depth(&self.mapping) {
            depth @ 1..=3 => Ok(depth),
            depth => Err(SqlglotError::Schema(format!(
                "Invalid mapping shape. Depth: {depth}"
            ))),
        }
    }

    /// Every table with its path, outermost first.
    pub(crate) fn flatten(&self) -> Vec<(Vec<&str>, &Table)> {
        fn walk<'a>(
            mapping: &'a [(String, Node)],
            path: &mut Vec<&'a str>,
            out: &mut Vec<(Vec<&'a str>, &'a Table)>,
        ) {
            for (name, node) in mapping {
                path.push(name);
                match node {
                    Node::Table(table) => out.push((path.clone(), table)),
                    Node::Nested(inner) => walk(inner, path, out),
                }
                path.pop();
            }
        }
        let mut out = Vec::new();
        walk(&self.mapping, &mut Vec::new(), &mut out);
        out
    }

    /// The table named `parts`, the table name first. A name with fewer parts than the
    /// tables are nested matches the only table it can.
    // py: schema.py::AbstractMappingSchema.find
    pub fn find(&self, parts: &[&str]) -> Result<Option<Table>, SqlglotError> {
        let parts = &parts[..parts.len().min(self.supported_table_args()?)];
        let tables = self.flatten();
        let found: Vec<_> = tables
            .iter()
            .filter(|(path, _)| {
                path.len() >= parts.len() && path.iter().rev().zip(parts).all(|(a, b)| a == b)
            })
            .collect();
        match found[..] {
            [] => Ok(None),
            [(_, table)] => Ok(Some((*table).clone())),
            _ => {
                let names: Vec<_> = found
                    .iter()
                    .map(|(path, _)| {
                        path.iter()
                            .rev()
                            .skip(parts.len())
                            .copied()
                            .collect::<Vec<_>>()
                            .join(".")
                    })
                    .collect();
                Err(SqlglotError::Schema(format!(
                    "Ambiguous mapping for {}: {}.",
                    parts.join("."),
                    names.join(", ")
                )))
            }
        }
    }
}

// py: executor/table.py::_ensure_tables
fn ensure(
    data: Vec<(String, Data)>,
    names: &mut MappingSchema,
) -> Result<Vec<(String, Node)>, SqlglotError> {
    ferrosql_sql::helper::maybe_grow(|| {
        let nested = matches!(data.first(), Some((_, Data::Nested(_))));
        let mut result: Vec<(String, Node)> = Vec::new();
        for (name, data) in data {
            let name = names.normalize_name(&name, nested);
            let node = match data {
                Data::Table(table) => Node::Table(table),
                Data::Nested(inner) => Node::Nested(ensure(inner, names)?),
                Data::Records(records) => {
                    let records: Vec<Vec<(String, Value)>> = records
                        .into_iter()
                        .map(|row| {
                            row.into_iter()
                                .map(|(column, value)| {
                                    (names.normalize_name(&column, false), value)
                                })
                                .collect()
                        })
                        .collect();
                    let columns: Vec<String> = records
                        .first()
                        .map(|row| row.iter().map(|(column, _)| column.clone()).collect())
                        .unwrap_or_default();
                    let mut table = Table::new(columns.clone());
                    for row in &records {
                        let values = columns.iter().map(|column| {
                            row.iter()
                                .rev()
                                .find(|(name, _)| name == column)
                                .map(|(_, value)| value.clone())
                                .ok_or_else(|| SqlglotError::Execute(format!("'{column}'")))
                        });
                        table.append(values.collect::<Result<_, _>>()?)?;
                    }
                    Node::Table(table)
                }
            };
            match result.iter_mut().find(|(other, _)| *other == name) {
                Some(entry) => entry.1 = node,
                None => result.push((name, node)),
            }
        }
        Ok(result)
    })
}
