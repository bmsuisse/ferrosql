//! Port of `sqlglot/executor/`: run a query against tables in memory.
//!
//! ```
//! use ferrosql_core::executor::{Data, ExecuteOptions, Value, execute};
//!
//! let rows = [("a", 1), ("b", 2)]
//!     .map(|(name, n)| vec![("name".into(), name.into()), ("n".into(), Value::Int(n))]);
//! let tables = vec![("t".into(), Data::Records(rows.into()))];
//! let result = execute(
//!     "SELECT name, n * 10 AS tens FROM t WHERE n > 1",
//!     ExecuteOptions { tables, ..ExecuteOptions::default() },
//! )?;
//! assert_eq!(result.columns(), ["name", "tens"]);
//! assert_eq!(result.rows()[0].to_vec(), [Value::from("b"), Value::Int(20)]);
//! # Ok::<(), ferrosql_core::executor::ExecuteError>(())
//! ```

mod context;
pub mod env;
pub mod python;
mod python_generator;
pub mod table;

use std::fmt;

use crate::ast::{Ast, DType, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::GeneratorOptions;
use crate::optimizer::schema::{Mapping, MappingSchema};
use crate::optimizer::{Options, optimize};
use crate::parser::ParserOptions;
use crate::planner::Plan;

pub use env::{Clock, PyError, PyErrorKind, Temporal, Value};
pub use python::{Function, PythonExecutor, StepError};
pub use python_generator::python_code;
pub use table::{Data, Row, Table, Tables};

/// What `execute` raises.
#[derive(Debug)]
pub enum ExecuteError {
    /// Parsing, optimizing or planning failed.
    Sqlglot(SqlglotError),
    /// A step of the plan failed.
    Step(StepError),
}

impl fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExecuteError::Sqlglot(error) => error.fmt(f),
            ExecuteError::Step(error) => f.write_str(&error.message),
        }
    }
}

impl std::error::Error for ExecuteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ExecuteError::Sqlglot(error) => Some(error),
            ExecuteError::Step(error) => Some(&error.cause),
        }
    }
}

impl From<SqlglotError> for ExecuteError {
    fn from(error: SqlglotError) -> Self {
        ExecuteError::Sqlglot(error)
    }
}

/// The optional arguments of [`execute`].
#[derive(Default)]
pub struct ExecuteOptions {
    /// Column types by table. Inferred from the first row of each table when empty.
    pub schema: Vec<(String, Mapping)>,
    /// The SQL dialect of the query and the table names; `""` is the base dialect.
    pub dialect: String,
    pub tables: Vec<(String, Data)>,
    /// Functions added to, or replacing those of, the ones a query can call.
    pub functions: Vec<(String, Function)>,
}

/// Runs a query against `options.tables`.
// py: executor/__init__.py::execute
pub fn execute(sql: &str, options: ExecuteOptions) -> Result<Table, ExecuteError> {
    let dialect = Dialect::get_or_raise(&options.dialect)?;
    let (mut ast, root) = dialect.parse_one(sql, ParserOptions::default())?;
    execute_expression(&mut ast, root, options)
}

/// As [`execute`], for an expression already parsed or built.
pub fn execute_expression(
    ast: &mut Ast,
    expression: NodeId,
    options: ExecuteOptions,
) -> Result<Table, ExecuteError> {
    let dialect = Dialect::get_or_raise(&options.dialect)?;
    let tables = Tables::new(options.tables, &dialect)?;

    let mut mapping = options.schema;
    if mapping.is_empty() {
        mapping = infer_schema(&tables, &dialect)?;
    }
    let mut schema = MappingSchema::from_mapping(Mapping::Dict(mapping), dialect.clone(), true)
        .map_err(ExecuteError::Sqlglot)?;

    let supported = tables.supported_table_args()?;
    if supported != 0 && supported != schema.supported_table_args()?.len() {
        return Err(SqlglotError::Execute(
            "Tables must support the same table args as schema".to_owned(),
        )
        .into());
    }

    let copy = ast.copy(expression);
    let rules = Options {
        leave_tables_isolated: true,
        ..Options::default()
    };
    let optimized = optimize(ast, copy, &dialect, &mut schema, rules)?;
    let plan = Plan::new(ast, optimized)?;
    let mut executor = PythonExecutor::new(ast, tables);
    for (name, function) in options.functions {
        executor.set_function(name, function);
    }
    executor.execute(&plan).map_err(ExecuteError::Step)
}

/// The types of the first row of each table.
fn infer_schema(
    tables: &Tables,
    dialect: &Dialect,
) -> Result<Vec<(String, Mapping)>, SqlglotError> {
    let mut schema: Vec<(String, Mapping)> = Vec::new();
    for (path, table) in tables.flatten() {
        let rows = table.rows();
        for (i, column) in table.columns().iter().enumerate() {
            let value = rows
                .first()
                .and_then(|row| row.get(i))
                .ok_or_else(|| SqlglotError::Execute("list index out of range".to_owned()))?;
            let column_type = value_type(value, dialect)?;
            let mut at = &mut schema;
            for &key in &path {
                let position = match at.iter().position(|(name, _)| name == key) {
                    Some(position) => position,
                    None => {
                        at.push((key.to_owned(), Mapping::Dict(Vec::new())));
                        at.len() - 1
                    }
                };
                let Mapping::Dict(inner) = &mut at[position].1 else {
                    return Err(SqlglotError::Schema(format!("`{key}` is not a mapping")));
                };
                at = inner;
            }
            at.push((column.clone(), Mapping::from(column_type.as_str())));
        }
    }
    Ok(schema)
}

/// `annotate_types(exp.convert(value)).type or type(value).__name__`.
fn value_type(value: &Value, dialect: &Dialect) -> Result<String, SqlglotError> {
    let dtype = match value {
        Value::Str(_) => DType::VARCHAR,
        Value::Bool(_) => DType::BOOLEAN,
        Value::Float(f) if f.is_nan() => DType::UNKNOWN,
        Value::Float(_) | Value::Complex(..) => DType::DOUBLE,
        Value::Int(_) => DType::INT,
        Value::None | Value::Time(_) | Value::Tuple(_) => DType::UNKNOWN,
        Value::Temporal(t) if t.is_datetime() => DType::TIMESTAMP,
        Value::Temporal(_) => DType::DATE,
        Value::List(_) => DType::ARRAY,
        Value::Dict(_) => DType::MAP,
        Value::Set(_) | Value::Delta(_) => {
            return Err(SqlglotError::Value(format!("Cannot convert {value}")));
        }
        other => return Ok(other.type_name().to_owned()),
    };
    let mut ast = Ast::new();
    let node = ast.data_type(dtype);
    dialect.generate(&mut ast, node, GeneratorOptions::default())
}
