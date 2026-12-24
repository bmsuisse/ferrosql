//! `MappingSchema` and the optimizer rules of `ferrosql-core`.

use std::cell::RefCell;

use ferrosql_core::ast::{Ast, DType, Handle, Kind, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::expressions::Name;
use ferrosql_core::optimizer::annotate_types::annotate_types;
use ferrosql_core::optimizer::normalize::{
    MAX_DISTANCE, normalization_distance, normalize, normalized,
};
use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql_core::optimizer::optimize_joins::optimize_joins;
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema, column_mapping};
use ferrosql_core::optimizer::simplify::simplify;
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use super::{Node, handle, wrap};
use crate::api::resolve;
use crate::errors::to_py;

type Object<'py> = Bound<'py, PyAny>;

fn node<'a, 'py>(value: &'a Object<'py>) -> PyResult<&'a Bound<'py, Node>> {
    value.cast::<Node>().map_err(|_| {
        PyTypeError::new_err(format!("expected an expression, got {}", value.get_type()))
    })
}

/// A new object for the tree under `root`.
fn owned(py: Python<'_>, ast: Ast, root: NodeId) -> PyResult<Bound<'_, Node>> {
    wrap(py, &Handle::new(ast, root))
}

/// Runs a rule on the node's tree and returns the object of the node it gives back.
fn rule<'py>(
    expression: &Object<'py>,
    fun: impl FnOnce(&mut Ast, NodeId) -> Result<NodeId, SqlglotError>,
) -> PyResult<Bound<'py, Node>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let new = fun(tree.ast, id)?;
        Ok::<_, SqlglotError>(tree.handle(new))
    });
    wrap(py, &found.map_err(|error| to_py(py, &error))?)
}

/// One value of a schema dict; data type nodes are copied into `types`.
fn mapping(value: &Object<'_>, types: &mut Ast) -> PyResult<Mapping> {
    if let Ok(entries) = value.cast::<PyDict>() {
        let entries = entries
            .iter()
            .map(|(key, value)| Ok((key.str()?.to_string(), mapping(&value, types)?)));
        return Ok(Mapping::Dict(entries.collect::<PyResult<_>>()?));
    }
    if let Ok(sql) = value.cast::<PyString>() {
        return Ok(Mapping::Type(sql.to_cow()?.into_owned()));
    }
    if let Ok(node) = value.cast::<Node>() {
        let copy = handle(node)?.with(&[], |tree, id, _| types.copy_from(tree.ast, id));
        return Ok(Mapping::DataType(copy));
    }
    Ok(Mapping::Other)
}

fn mapping_object<'py>(py: Python<'py>, value: &Mapping, types: &Ast) -> PyResult<Object<'py>> {
    Ok(match value {
        Mapping::Dict(entries) => {
            let dict = PyDict::new(py);
            for (key, value) in entries {
                dict.set_item(key, mapping_object(py, value, types)?)?;
            }
            dict.into_any()
        }
        Mapping::Type(sql) => PyString::new(py, sql).into_any(),
        Mapping::DataType(id) => data_type(py, types, Some(*id))?.into_any(),
        Mapping::Other => py.None().into_bound(py),
    })
}

/// A copy of a type of the schema, UNKNOWN for none.
fn data_type<'py>(py: Python<'py>, types: &Ast, id: Option<NodeId>) -> PyResult<Bound<'py, Node>> {
    let mut ast = Ast::new();
    let root = match id {
        Some(id) => ast.copy_from(types, id),
        None => ast.data_type(DType::UNKNOWN),
    };
    owned(py, ast, root)
}

/// The `dialect=` and `normalize=` of one method call.
type Call<'a, 'py> = (Option<&'a Object<'py>>, Option<bool>);

#[pyclass(name = "_MappingSchema", subclass, unsendable)]
pub(super) struct PySchema(pub(super) RefCell<MappingSchema>);

impl PySchema {
    fn fail<T>(py: Python<'_>, result: Result<T, SqlglotError>) -> PyResult<T> {
        result.map_err(|error| to_py(py, &error))
    }

    /// Runs `fun` on a table given as a node or as SQL.
    fn with_table<R>(
        &self,
        table: &Object<'_>,
        call: Call<'_, '_>,
        fun: impl FnOnce(&mut MappingSchema, &mut Ast, NodeId) -> Result<R, SqlglotError>,
    ) -> PyResult<R> {
        let py = table.py();
        let (dialect, normalize) = call;
        let dialect = dialect
            .filter(|dialect| !dialect.is_none())
            .map(|dialect| resolve(Some(dialect)))
            .transpose()?;
        let mut schema = self.0.borrow_mut();
        if let Ok(node) = table.cast::<Node>() {
            let found = handle(node)?.with(&[], |tree, id, _| {
                schema.call_with(dialect, normalize, |schema| fun(schema, tree.ast, id))
            });
            return Self::fail(py, found);
        }
        let sql: String = table.extract()?;
        let parsed = dialect.as_ref().unwrap_or(&schema.dialect).parse_into(
            Kind::Table,
            &sql,
            ParserOptions::default(),
        );
        let (mut ast, statements) = Self::fail(py, parsed)?;
        let root = statements.first().copied().flatten();
        let root = root.ok_or_else(|| PyValueError::new_err(format!("no table in '{sql}'")))?;
        let found = schema.call_with(dialect, normalize, |schema| fun(schema, &mut ast, root));
        Self::fail(py, found)
    }

    /// Runs `fun` with `column`, a node or a name, in the arena of the table.
    fn with_column<R>(
        &self,
        table: &Object<'_>,
        column: &Object<'_>,
        call: Call<'_, '_>,
        fun: impl FnOnce(&mut MappingSchema, &mut Ast, NodeId, NodeId) -> Result<R, SqlglotError>,
    ) -> PyResult<R> {
        let (from, root) = match column.cast::<Node>() {
            Ok(node) => handle(node)?.with(&[], |tree, id, _| {
                let mut ast = Ast::new();
                let root = ast.copy_from(tree.ast, id);
                (ast, root)
            }),
            Err(_) => {
                let mut ast = Ast::new();
                let name: String = column.extract()?;
                let root = self.0.borrow().parse_column(&mut ast, &name);
                let root = Self::fail(column.py(), root)?;
                (ast, root)
            }
        };
        self.with_table(table, call, |schema, ast, table| {
            let column = ast.copy_from(&from, root);
            fun(schema, ast, table, column)
        })
    }
}

#[pymethods]
impl PySchema {
    #[new]
    #[pyo3(signature = (schema=None, visible=None, dialect=None, normalize=true, udf_mapping=None))]
    fn new(
        schema: Option<&Object<'_>>,
        visible: Option<&Object<'_>>,
        dialect: Option<&Object<'_>>,
        normalize: bool,
        udf_mapping: Option<&Object<'_>>,
    ) -> PyResult<Self> {
        let dialect = resolve(dialect)?;
        let mut types = Ast::new();
        let mut read = |value: Option<&Object<'_>>| match value.filter(|value| !value.is_none()) {
            Some(value) => mapping(value, &mut types),
            None => Ok(Mapping::Dict(Vec::new())),
        };
        let (tables, udfs, visible) = (read(schema)?, read(udf_mapping)?, read(visible)?);
        let mut found = Python::attach(|py| {
            Self::fail(
                py,
                MappingSchema::new(tables, udfs, types, dialect, normalize),
            )
        })?;
        found.visible = visible;
        Ok(Self(RefCell::new(found)))
    }

    #[pyo3(signature = (table, column_mapping=None, dialect=None, normalize=None, match_depth=true))]
    fn add_table<'py>(
        &self,
        table: &Object<'py>,
        column_mapping: Option<&Object<'py>>,
        dialect: Option<&Object<'py>>,
        normalize: Option<bool>,
        match_depth: bool,
    ) -> PyResult<()> {
        let columns = match column_mapping.filter(|value| !value.is_none()) {
            None => Vec::new(),
            Some(value) => {
                if let Ok(spec) = value.cast::<PyString>() {
                    Self::fail(table.py(), self::column_mapping(&spec.to_cow()?))?
                } else if let Ok(names) = value.cast::<PyList>() {
                    let names = names.iter().map(|name| {
                        let name: String = name.extract()?;
                        Ok((name.trim().to_owned(), Mapping::Other))
                    });
                    names.collect::<PyResult<_>>()?
                } else {
                    let entries = value.cast::<PyDict>().map_err(|_| {
                        PyValueError::new_err(format!(
                            "Invalid mapping provided: {}",
                            value.get_type()
                        ))
                    })?;
                    let mut schema = self.0.borrow_mut();
                    let entries = entries.iter().map(|(key, value)| {
                        Ok((key.extract()?, mapping(&value, &mut schema.types)?))
                    });
                    entries.collect::<PyResult<_>>()?
                }
            }
        };
        self.with_table(table, (dialect, normalize), |schema, ast, table| {
            schema.add_table(ast, table, columns, match_depth)
        })
    }

    #[pyo3(signature = (table, only_visible=false, dialect=None, normalize=None))]
    fn column_names<'py>(
        &self,
        table: &Object<'py>,
        only_visible: bool,
        dialect: Option<&Object<'py>>,
        normalize: Option<bool>,
    ) -> PyResult<Vec<String>> {
        self.with_table(table, (dialect, normalize), |schema, ast, table| {
            schema.column_names(ast, table, only_visible)
        })
    }

    #[pyo3(signature = (table, column, dialect=None, normalize=None))]
    fn get_column_type<'py>(
        &self,
        table: &Object<'py>,
        column: &Object<'py>,
        dialect: Option<&Object<'py>>,
        normalize: Option<bool>,
    ) -> PyResult<Bound<'py, Node>> {
        let call = (dialect, normalize);
        let found = self.with_column(table, column, call, |schema, ast, table, column| {
            schema.get_column_type(ast, table, column)
        })?;
        data_type(table.py(), &self.0.borrow().types, found)
    }

    #[pyo3(signature = (table, column, dialect=None, normalize=None))]
    fn has_column<'py>(
        &self,
        table: &Object<'py>,
        column: &Object<'py>,
        dialect: Option<&Object<'py>>,
        normalize: Option<bool>,
    ) -> PyResult<bool> {
        let call = (dialect, normalize);
        self.with_column(table, column, call, |schema, ast, table, column| {
            schema.has_column(ast, table, column)
        })
    }

    fn get_udf_type<'py>(&self, udf: &Object<'py>) -> PyResult<Bound<'py, Node>> {
        let py = udf.py();
        let mut schema = self.0.borrow_mut();
        let found = handle(node(udf)?)?.with(&[], |tree, id, _| schema.get_udf_type(tree.ast, id));
        let found = Self::fail(py, found)?;
        data_type(py, &schema.types, found)
    }

    #[pyo3(signature = (table, raise_on_missing=true, ensure_data_types=false))]
    fn find<'py>(
        &self,
        table: &Object<'py>,
        raise_on_missing: bool,
        ensure_data_types: bool,
    ) -> PyResult<Option<Object<'py>>> {
        let py = table.py();
        if !ensure_data_types {
            let found = self.with_table(table, (None, None), |schema, ast, table| {
                schema.find_mapping(ast, table, raise_on_missing)
            })?;
            let types = &self.0.borrow().types;
            return found
                .map(|found| mapping_object(py, &found, types))
                .transpose();
        }
        let found = self.with_table(table, (None, None), |schema, ast, table| {
            schema.find(ast, table, raise_on_missing)
        })?;
        let Some(columns) = found else {
            return Ok(None);
        };
        let schema = self.0.borrow();
        let dict = PyDict::new(py);
        for (name, kind) in columns {
            let kind = kind.map(|kind| data_type(py, &schema.types, Some(kind)));
            dict.set_item(name, kind.transpose()?)?;
        }
        Ok(Some(dict.into_any()))
    }

    #[getter]
    fn empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    fn depth(&self) -> usize {
        self.0.borrow_mut().depth()
    }

    #[getter]
    fn supported_table_args<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<Bound<'py, pyo3::types::PyTuple>> {
        let found = self.0.borrow_mut().supported_table_args();
        pyo3::types::PyTuple::new(py, Self::fail(py, found)?)
    }

    #[getter]
    fn mapping<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        let schema = self.0.borrow();
        mapping_object(py, &schema.mapping, &schema.types)
    }

    #[getter]
    fn udf_mapping<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        let schema = self.0.borrow();
        mapping_object(py, &schema.udf_mapping, &schema.types)
    }

    #[getter]
    fn visible<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        let schema = self.0.borrow();
        mapping_object(py, &schema.visible, &schema.types)
    }

    #[getter]
    fn normalize(&self) -> bool {
        self.0.borrow().normalize
    }

    #[getter]
    fn _dialect_name(&self) -> &'static str {
        self.0.borrow().dialect.data.name
    }
}

#[pyfunction]
fn _annotate_types<'py>(
    expression: &Object<'py>,
    schema: &Bound<'py, PySchema>,
    overwrite_types: bool,
) -> PyResult<Bound<'py, Node>> {
    let schema = schema.borrow();
    let mut schema = schema.0.borrow_mut();
    rule(expression, |ast, id| {
        annotate_types(ast, id, &mut schema, overwrite_types)
    })
}

#[pyfunction]
fn _simplify<'py>(
    expression: &Object<'py>,
    constant_propagation: bool,
    coalesce_simplification: bool,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let dialect: Dialect = resolve(dialect)?;
    rule(expression, |ast, id| {
        simplify(
            ast,
            id,
            constant_propagation,
            coalesce_simplification,
            &dialect,
        )
    })
}

#[pyfunction]
#[pyo3(signature = (expression, dnf=false, max_distance=MAX_DISTANCE))]
fn _normalize<'py>(
    expression: &Object<'py>,
    dnf: bool,
    max_distance: u64,
) -> PyResult<Bound<'py, Node>> {
    rule(expression, |ast, id| normalize(ast, id, dnf, max_distance))
}

#[pyfunction]
#[pyo3(signature = (expression, dnf=false))]
fn normalized_(expression: &Object<'_>, dnf: bool) -> PyResult<bool> {
    super::read(node(expression)?, |ast, id| normalized(ast, id, dnf))
}

#[pyfunction]
#[pyo3(signature = (expression, dnf=false, max_=f64::INFINITY))]
fn _normalization_distance(expression: &Object<'_>, dnf: bool, max_: f64) -> PyResult<i128> {
    let max = max_ as u64;
    super::read(node(expression)?, |ast, id| {
        normalization_distance(ast, id, dnf, max)
    })
}

#[pyfunction]
fn _normalize_identifiers<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
    store_original_column_identifiers: bool,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    if let Ok(name) = expression.cast::<PyString>() {
        let mut ast = Ast::new();
        let name = name.to_cow()?;
        let root = ast.to_identifier(Name::Str(&name), None, false);
        let root = root.map_err(|error| PyValueError::new_err(error.to_string()))?;
        normalize_identifiers(&mut ast, root, &dialect, store_original_column_identifiers);
        return owned(expression.py(), ast, root);
    }
    rule(expression, |ast, id| {
        Ok(normalize_identifiers(
            ast,
            id,
            &dialect,
            store_original_column_identifiers,
        ))
    })
}

#[pyfunction]
fn _optimize_joins<'py>(expression: &Object<'py>) -> PyResult<Bound<'py, Node>> {
    rule(expression, optimize_joins)
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PySchema>()?;
    module.add_function(wrap_pyfunction!(_annotate_types, module)?)?;
    module.add_function(wrap_pyfunction!(_simplify, module)?)?;
    module.add_function(wrap_pyfunction!(_normalize, module)?)?;
    module.add_function(wrap_pyfunction!(normalized_, module)?)?;
    module.add_function(wrap_pyfunction!(_normalization_distance, module)?)?;
    module.add_function(wrap_pyfunction!(_normalize_identifiers, module)?)?;
    module.add_function(wrap_pyfunction!(_optimize_joins, module)?)?;
    Ok(())
}
