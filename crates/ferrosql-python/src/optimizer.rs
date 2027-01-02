//! `MappingSchema` and the optimizer rules of `ferrosql-core`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrosql_core::ast::{Ast, DType, Handle, Kind, NodeId, Session, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::executor::python_code;
use ferrosql_core::expressions::{Name, find_tables};
use ferrosql_core::optimizer::annotate_types::{
    Memory, Ty, TypeAnnotator, annotate_types, binary_coercion, binary_coercion_pairs,
};
use ferrosql_core::optimizer::canonicalize::canonicalize;
use ferrosql_core::optimizer::canonicalize_internal_names::canonicalize_internal_names;
use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
use ferrosql_core::optimizer::eliminate_joins::eliminate_joins;
use ferrosql_core::optimizer::eliminate_subqueries::eliminate_subqueries;
use ferrosql_core::optimizer::isolate_table_selects::isolate_table_selects;
use ferrosql_core::optimizer::journal::Journal;
use ferrosql_core::optimizer::merge_subqueries::{self, merge_subqueries};
use ferrosql_core::optimizer::normalize::{
    MAX_DISTANCE, normalization_distance, normalize, normalized,
};
use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql_core::optimizer::optimize_joins::{is_reorderable, optimize_joins, reorder_joins};
use ferrosql_core::optimizer::pushdown_predicates::pushdown_predicates;
use ferrosql_core::optimizer::pushdown_projections::{
    Bits, projection_reachability, prune_projections, pushdown_projections,
};
use ferrosql_core::optimizer::qualify_columns::{
    self, pushdown_cte_alias_columns, qualify_columns, qualify_outputs, quote_identifiers,
    validate_qualify_columns,
};
use ferrosql_core::optimizer::qualify_tables::{self, qualify_tables};
use ferrosql_core::optimizer::resolver::{Context, Resolver};
use ferrosql_core::optimizer::schema::{
    Mapping, MappingSchema, SchemaCache, SchemaHost, column_mapping,
};
use ferrosql_core::optimizer::scope::{
    Dict, ScopeId, ScopeType, Scopes, Source, traverse_scope, walk_in_scope,
};
use ferrosql_core::optimizer::simplify::{Simplifier, flatten, generate, simplify};
use ferrosql_core::optimizer::unnest_subqueries::unnest_subqueries;
use ferrosql_core::optimizer::{self, Options as OptimizeOptions, Rule, qualify};
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::MutexExt;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PySet, PyString, PyTuple};

use super::{Nesting, Node, are_plain, handle, is_any, link, wrap};
use crate::api::{emit_logs, resolve};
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
    let found = run(expression, fun)?;
    finish(expression, found)
}

fn schema_rule<'py>(
    expression: &Object<'py>,
    schema: &Object<'py>,
    fun: impl FnOnce(&mut Ast, NodeId, &mut MappingSchema) -> Result<NodeId, SqlglotError>,
) -> PyResult<Bound<'py, Node>> {
    let found = with_schema(schema, false, |schema| {
        run(expression, |ast, id| fun(ast, id, schema))
    })?;
    finish(expression, found)
}

fn clone_node(node: &Bound<'_, Node>) -> PyResult<(Ast, NodeId)> {
    Ok(handle(node)?.with(&[], |tree, id, _| {
        if let Some(ast) = tree.ast.clone_root(id) {
            return (ast, id);
        }
        let mut ast = Ast::new();
        let root = ast.copy_from(tree.ast, id);
        (ast, root)
    }))
}

fn run(
    expression: &Object<'_>,
    fun: impl FnOnce(&mut Ast, NodeId) -> Result<NodeId, SqlglotError>,
) -> PyResult<Result<Handle, SqlglotError>> {
    Ok(handle(node(expression)?)?.with(&[], |tree, id, _| {
        let new = fun(tree.ast, id)?;
        Ok(tree.handle(new))
    }))
}

/// Logs what a rule reported. A schema must be unlocked: log handlers may use it.
fn finish<'py>(
    expression: &Object<'py>,
    found: Result<Handle, SqlglotError>,
) -> PyResult<Bound<'py, Node>> {
    let py = expression.py();
    emit_logs(py)?;
    handed_back(expression, &found.map_err(|error| to_py(py, &error))?)
}

/// The object of a rule's result, which may now hold the tree it was given.
fn handed_back<'py>(expression: &Object<'py>, found: &Handle) -> PyResult<Bound<'py, Node>> {
    let found = wrap(expression.py(), found)?;
    link(node(expression)?)?;
    Ok(found)
}

/// One value of a schema dict; data type nodes are copied into `types`.
fn mapping(value: &Object<'_>, types: &mut Ast) -> PyResult<Mapping> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        if let Ok(entries) = value.cast::<PyDict>() {
            let mut out = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                let key = match key.cast::<PyString>() {
                    Ok(s) => s.to_cow()?.into_owned(),
                    Err(_) => key.str()?.to_cow()?.into_owned(),
                };
                out.push((key, mapping(&value, types)?));
            }
            return Ok(Mapping::Dict(out));
        }
        if let Ok(sql) = value.cast::<PyString>() {
            return Ok(Mapping::Type(sql.to_cow()?.into_owned()));
        }
        if let Ok(node) = value.cast::<Node>() {
            let copy = handle(node)?.with(&[], |tree, id, _| types.copy_from(tree.ast, id));
            return Ok(Mapping::DataType(copy));
        }
        // A collection of column names; only the names are kept
        if value.is_instance_of::<PySet>()
            || value.is_instance_of::<PyFrozenSet>()
            || value.is_instance_of::<PyList>()
            || value.is_instance_of::<PyTuple>()
        {
            let names = value
                .try_iter()?
                .map(|name| Ok((name?.str()?.to_string(), Mapping::Other)));
            return Ok(Mapping::Dict(names.collect::<PyResult<_>>()?));
        }
        Ok(Mapping::Other)
    })
}

fn mapping_object<'py>(py: Python<'py>, value: &Mapping, types: &Ast) -> PyResult<Object<'py>> {
    ferrosql_core::helper::maybe_grow(|| {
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

/// No Python code may run while the schema is locked: it could use the schema again.
#[pyclass(name = "_MappingSchema", subclass)]
pub struct PySchema(
    Mutex<MappingSchema>,
    /// `visible` as it was given, which the property gives back.
    Option<Py<PyAny>>,
);

impl PySchema {
    pub(crate) fn lock(&self, py: Python<'_>) -> MutexGuard<'_, MappingSchema> {
        let found = self.0.lock_py_attached(py);
        found.unwrap_or_else(PoisonError::into_inner)
    }

    fn fail<T>(py: Python<'_>, result: Result<T, SqlglotError>) -> PyResult<T> {
        result.map_err(|error| to_py(py, &error))
    }

    fn export_mapping<'py>(
        &self,
        py: Python<'py>,
        select: impl FnOnce(&MappingSchema) -> &Mapping,
    ) -> PyResult<Object<'py>> {
        let (found, types) = {
            let schema = self.lock(py);
            copy_mapping(select(&schema), &schema.types)
        };
        mapping_object(py, &found, &types)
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
        let mut schema = self.lock(py);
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
            Ok(node) => clone_node(node)?,
            Err(_) => {
                let mut ast = Ast::new();
                let name: String = column.extract()?;
                let root = self.lock(column.py()).parse_column(&mut ast, &name);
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
        py: Python<'_>,
        schema: Option<&Object<'_>>,
        visible: Option<&Object<'_>>,
        dialect: Option<&Object<'_>>,
        normalize: bool,
        udf_mapping: Option<&Object<'_>>,
    ) -> PyResult<Self> {
        let visible_given = visible.filter(|value| !value.is_none());
        let dialect = resolve(dialect)?;
        let mut types = Ast::new();
        let mut read = |value: Option<&Object<'_>>| match value.filter(|value| !value.is_none()) {
            Some(value) => mapping(value, &mut types),
            None => Ok(Mapping::Dict(Vec::new())),
        };
        let (tables, udfs, visible) = (read(schema)?, read(udf_mapping)?, read(visible)?);
        let mut found = Self::fail(
            py,
            MappingSchema::new(tables, udfs, types, dialect, normalize),
        )?;
        found.visible = visible;
        let given = visible_given.map(|value| value.clone().unbind());
        Ok(Self(Mutex::new(found), given))
    }

    fn _cache_len(&self, py: Python<'_>, name: &str) -> usize {
        self.lock(py).cache_len(cache(name))
    }

    fn _cache_clear(&self, py: Python<'_>, name: &str) {
        self.lock(py).clear_cache(cache(name));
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
                    // Read into a tree of their own: reading runs Python code
                    let mut types = Ast::new();
                    let entries = entries
                        .iter()
                        .map(|(key, value)| Ok((key.extract()?, mapping(&value, &mut types)?)));
                    let mut entries: Vec<(String, Mapping)> = entries.collect::<PyResult<_>>()?;
                    let mut schema = self.lock(table.py());
                    for (_, value) in &mut entries {
                        adopt(value, &types, &mut schema.types);
                    }
                    entries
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
        let py = table.py();
        let call = (dialect, normalize);
        let found = self.with_column(table, column, call, |schema, ast, table, column| {
            schema.get_column_type(ast, table, column)
        })?;
        let (types, found) = {
            let schema = self.lock(py);
            let mut types = Ast::new();
            let copied = found.map(|id| types.copy_from(&schema.types, id));
            (types, copied)
        };
        data_type(py, &types, found)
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
        let (types, found) = {
            let mut schema = self.lock(py);
            let found = match udf.cast::<PyString>() {
                Ok(sql) => {
                    let (mut ast, root) = Self::fail(py, schema.parse_udf(&sql.to_cow()?))?;
                    schema.get_udf_type(&mut ast, root)
                }
                Err(_) => {
                    handle(node(udf)?)?.with(&[], |tree, id, _| schema.get_udf_type(tree.ast, id))
                }
            };
            let found = Self::fail(py, found)?;
            let mut types = Ast::new();
            let copied = found.map(|id| types.copy_from(&schema.types, id));
            (types, copied)
        };
        data_type(py, &types, found)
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
            let Some(found) = found else {
                return Ok(None);
            };
            let (found, types) = {
                let schema = self.lock(py);
                copy_mapping(&found, &schema.types)
            };
            return mapping_object(py, &found, &types).map(Some);
        }
        let found = self.with_table(table, (None, None), |schema, ast, table| {
            schema.find(ast, table, raise_on_missing)
        })?;
        let Some(columns) = found else {
            return Ok(None);
        };
        let (columns, types) = {
            let schema = self.lock(py);
            let mut types = Ast::new();
            let columns: Vec<(String, Option<NodeId>)> = columns
                .into_iter()
                .map(|(name, kind)| (name, kind.map(|id| types.copy_from(&schema.types, id))))
                .collect();
            (columns, types)
        };
        let dict = PyDict::new(py);
        for (name, kind) in columns {
            let kind = kind.map(|kind| data_type(py, &types, Some(kind)));
            dict.set_item(name, kind.transpose()?)?;
        }
        Ok(Some(dict.into_any()))
    }

    #[getter]
    fn empty(&self, py: Python<'_>) -> bool {
        self.lock(py).is_empty()
    }

    fn depth(&self, py: Python<'_>) -> usize {
        self.lock(py).depth()
    }

    #[getter]
    fn supported_table_args<'py>(
        &self,
        py: Python<'py>,
    ) -> PyResult<Bound<'py, pyo3::types::PyTuple>> {
        let found = self.lock(py).supported_table_args();
        pyo3::types::PyTuple::new(py, Self::fail(py, found)?)
    }

    #[getter]
    fn mapping<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        self.export_mapping(py, |schema| &schema.mapping)
    }

    #[getter]
    fn udf_mapping<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        self.export_mapping(py, |schema| &schema.udf_mapping)
    }

    #[getter]
    fn visible<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        if let Some(given) = &self.1 {
            return Ok(given.bind(py).clone());
        }
        self.export_mapping(py, |schema| &schema.visible)
    }

    #[getter]
    fn normalize(&self, py: Python<'_>) -> bool {
        self.lock(py).normalize
    }

    #[getter]
    fn _dialect_name(&self, py: Python<'_>) -> &'static str {
        self.lock(py).dialect.data.name
    }
}

/// Moves the data types of a mapping from their tree into the schema's.
fn adopt(mapping: &mut Mapping, from: &Ast, into: &mut Ast) {
    ferrosql_core::helper::maybe_grow(|| match mapping {
        Mapping::Dict(entries) => entries
            .iter_mut()
            .for_each(|(_, value)| adopt(value, from, into)),
        Mapping::DataType(id) => *id = into.copy_from(from, *id),
        _ => {}
    })
}

fn copy_mapping(mapping: &Mapping, from: &Ast) -> (Mapping, Ast) {
    let mut out = mapping.clone();
    let mut types = Ast::new();
    adopt(&mut out, from, &mut types);
    (out, types)
}

fn cache(name: &str) -> SchemaCache {
    match name {
        "find" => SchemaCache::Find,
        _ => SchemaCache::NormalizedTable,
    }
}

/// Calls the methods of a Python schema. Its first exception is kept for the caller.
#[derive(Debug)]
struct PyHost {
    schema: Py<PyAny>,
    /// Whether it is no `MappingSchema`, so that column types are its own too.
    custom: bool,
    error: Arc<Mutex<Option<PyErr>>>,
}

impl PyHost {
    fn catch<T>(&self, result: PyResult<T>) -> Result<T, SqlglotError> {
        result.map_err(|error| {
            let message = error.to_string();
            let mut first = self.error.lock().unwrap_or_else(PoisonError::into_inner);
            first.get_or_insert(error);
            SqlglotError::Schema(message)
        })
    }
}

impl SchemaHost for PyHost {
    fn column_names(
        &self,
        ast: &Ast,
        table: NodeId,
        only_visible: bool,
    ) -> Result<Vec<String>, SqlglotError> {
        self.catch(Python::attach(|py| {
            let kwargs = PyDict::new(py);
            if only_visible {
                kwargs.set_item("only_visible", true)?;
            }
            let args = (copied(py, ast, table)?,);
            let schema = self.schema.bind(py);
            let found = schema.call_method("column_names", args, Some(&kwargs))?;
            found.try_iter()?.map(|name| name?.extract()).collect()
        }))
    }

    fn column_type(
        &self,
        ast: &Ast,
        table: NodeId,
        column: NodeId,
    ) -> Option<Result<(Ast, NodeId), SqlglotError>> {
        self.custom.then(|| {
            self.catch(Python::attach(|py| {
                let args = (copied(py, ast, table)?, copied(py, ast, column)?);
                let found = self.schema.bind(py).call_method1("get_column_type", args)?;
                clone_node(node(&found)?)
            }))
        })
    }
}

/// A new object for a copy of a node.
fn copied<'py>(py: Python<'py>, source: &Ast, id: NodeId) -> PyResult<Bound<'py, Node>> {
    let mut ast = Ast::new();
    let root = ast.copy_from(source, id);
    owned(py, ast, root)
}

/// Runs `fun` on the `MappingSchema` of a schema object, on a copy if Python may call back into it.
pub(crate) fn with_schema<R>(
    schema: &Object<'_>,
    calls_back: bool,
    fun: impl FnOnce(&mut MappingSchema) -> PyResult<R>,
) -> PyResult<R> {
    let py = schema.py();
    let own = schema.cast::<PySchema>().ok();
    let (replaced, custom) = match own {
        None => (true, true),
        Some(_) if super::schema_ingest::is_plain_mapping_schema(schema)? => (false, false),
        Some(_) => {
            let overridden = |method: &str| -> PyResult<bool> {
                let base = py.get_type::<PySchema>().getattr(method)?;
                Ok(!schema.get_type().getattr(method)?.is(&base)
                    || schema.getattr("__dict__")?.contains(method)?)
            };
            let custom = overridden("get_column_type")?;
            (custom || overridden("column_names")?, custom)
        }
    };
    let calls_back =
        calls_back || own.is_some_and(|own| own.borrow().lock(py).dialect.user.is_some());
    if let Some(own) = own
        && !replaced
        && !calls_back
    {
        return fun(&mut own.borrow().lock(py));
    }
    let mut stand_in = match own {
        Some(own) => own.borrow().lock(py).clone(),
        None => PySchema::fail(py, MappingSchema::empty(resolve(None)?))?,
    };
    let error = Arc::new(Mutex::new(None));
    if replaced {
        stand_in.host = Some(Arc::new(PyHost {
            schema: schema.clone().unbind(),
            custom,
            error: Arc::clone(&error),
        }));
    }
    let result = fun(&mut stand_in);
    let raised = error.lock().unwrap_or_else(PoisonError::into_inner).take();
    match raised {
        Some(error) => Err(error),
        None => result,
    }
}

/// The `_TypeAnnotator` behind `TypeAnnotator`: what it remembers between calls.
#[pyclass(name = "_TypeAnnotator", subclass)]
#[derive(Default)]
pub struct PyAnnotator(Mutex<Remembered>);

#[derive(Default)]
struct Remembered {
    memory: Memory,
    /// The nodes `memory` names, under the ids it uses.
    nodes: Vec<(NodeId, Handle)>,
}

impl PyAnnotator {
    /// Never waits: the holder may be further up this thread, calling a `binary_coercions` entry.
    fn state(&self) -> PyResult<MutexGuard<'_, Remembered>> {
        let found = self.0.try_lock();
        found.map_err(|_| PyValueError::new_err("the type annotator is in use"))
    }

    /// Runs `fun` on the tree of `expression`, with the memory in its ids.
    fn with<R>(
        &self,
        expression: &Object<'_>,
        fun: impl FnOnce(&mut Session, NodeId, &mut Memory) -> R,
    ) -> PyResult<R> {
        let target = handle(node(expression)?)?;
        let mut state = self.state()?;
        let Remembered { memory, nodes } = &mut *state;
        let (ids, others): (Vec<NodeId>, Vec<Handle>) = nodes.drain(..).unzip();
        Ok(target.with(&others, |tree, id, current| {
            let moved: HashMap<NodeId, NodeId> =
                ids.iter().copied().zip(current.iter().copied()).collect();
            memory.remap(|id| moved.get(&id).copied().unwrap_or(id));
            let result = fun(tree, id, memory);
            let named = memory.nodes().into_iter();
            nodes.extend(named.map(|id| (id, tree.handle(id))));
            result
        }))
    }
}

/// A `BINARY_COERCIONS` entry written in Python, run on copies of the operands.
fn coerce(ast: &mut Ast, function: &Object<'_>, left: NodeId, right: NodeId) -> PyResult<Ty> {
    let py = function.py();
    let found = function.call1((copied(py, ast, left)?, copied(py, ast, right)?))?;
    if found.is_none() {
        return Ok(Ty::D(DType::UNKNOWN));
    }
    if let Ok(found) = node(&found) {
        let copy = handle(found)?.with(&[], |tree, id, _| ast.copy_from(tree.ast, id));
        return Ok(Ty::N(copy));
    }
    let value: String = found.getattr("value")?.extract()?;
    let dtype = DType::from_value(&value)
        .ok_or_else(|| PyValueError::new_err(format!("unknown data type: {value}")))?;
    Ok(Ty::D(dtype))
}

#[pymethods]
impl PyAnnotator {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self::default()
    }

    /// `step` names the method: `annotate`, `expression`, `scope`, `binary` or `div`; `node` is the
    /// `expression_metadata` annotator of one node.
    /// `coercions` maps the values of two types to a callable, or to None for the built in one.
    fn _run<'py>(
        &self,
        step: &str,
        expression: &Object<'py>,
        schema: &Object<'py>,
        overwrite_types: bool,
        coercions: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<()> {
        let mut raised = None;
        let calls_back = coercions.is_some_and(|table| table.values().iter().any(|f| !f.is_none()));
        let found = with_schema(schema, calls_back, |schema| {
            self.with(expression, |tree, id, memory| {
                let mut annotator = TypeAnnotator::new(tree.ast, schema, overwrite_types);
                if let Some(table) = coercions {
                    let raised = &mut raised;
                    annotator.binary_coercions = Some(Box::new(move |ast, left, right, types| {
                        let key = (types.0.value(), types.1.value());
                        let entry = table.get_item(key).and_then(|entry| match entry {
                            None => Ok(None),
                            Some(function) if function.is_none() => {
                                Ok(binary_coercion(ast, left, right, types))
                            }
                            Some(function) => coerce(ast, &function, left, right).map(Some),
                        });
                        entry.map_err(|error| {
                            let message = error.to_string();
                            *raised = Some(error);
                            SqlglotError::Value(message)
                        })
                    }));
                }
                annotator.swap(memory);
                let result = match step {
                    "annotate" => annotator.annotate(id, true),
                    "expression" => annotator.annotate(id, false),
                    "scope" => annotator.annotate_scope_of(id),
                    "binary" => annotator.annotate_binary(id),
                    "node" => annotator.apply(id),
                    _ => annotator.annotate_div(id, false),
                };
                annotator.swap(memory);
                result
            })
        });
        emit_logs(expression.py())?;
        if let Some(error) = raised {
            return Err(error);
        }
        found?.map_err(|error| to_py(expression.py(), &error))
    }

    /// `_visited`: the annotated nodes by the `id` of their objects.
    #[getter]
    fn _visited<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let state = self.state()?;
        let visited: Vec<NodeId> = state.memory.visited().collect();
        let dict = PyDict::new(py);
        for (id, found) in &state.nodes {
            if visited.contains(id) {
                let found = wrap(py, found)?;
                dict.set_item(found.as_ptr() as usize, found)?;
            }
        }
        Ok(dict)
    }

    fn clear(&self) -> PyResult<()> {
        *self.state()? = Remembered::default();
        Ok(())
    }
}

/// The pairs of types of `TypeAnnotator.BINARY_COERCIONS`, by value.
#[pyfunction]
fn _binary_coercion_pairs() -> Vec<(&'static str, &'static str)> {
    let pairs = binary_coercion_pairs().into_iter();
    pairs.map(|(l, r)| (l.value(), r.value())).collect()
}

/// A built in `BINARY_COERCIONS` entry: a data type node, the value of a type, or None.
#[pyfunction]
fn _binary_coercion<'py>(left: &Object<'py>, right: &Object<'py>) -> PyResult<Object<'py>> {
    let py = left.py();
    let mut ast = Ast::new();
    let mut operand = |value: &Object<'py>| {
        let copy = handle(node(value)?)?.with(&[], |tree, id, _| {
            let copy = ast.copy_from(tree.ast, id);
            (
                copy,
                tree.ast.type_of(id).map(|t| ast.copy_from(tree.ast, t)),
            )
        });
        PyResult::Ok(copy)
    };
    let ((left, left_type), (right, right_type)) = (operand(left)?, operand(right)?);
    let kind = |ast: &Ast, t: Option<NodeId>| t.and_then(|t| ast.this(t).as_dtype());
    let types = kind(&ast, left_type).zip(kind(&ast, right_type));
    Ok(
        match types.and_then(|t| binary_coercion(&ast, left, right, t)) {
            Some(Ty::D(dtype)) => PyString::new(py, dtype.value()).into_any(),
            Some(Ty::N(id)) => copied(py, &ast, id)?.into_any(),
            None => py.None().into_bound(py),
        },
    )
}

/// `find_tables`: the table objects of a query.
#[pyfunction]
fn _find_tables<'py>(expression: &Object<'py>) -> PyResult<Bound<'py, PySet>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let found = find_tables(tree.ast, id)?.into_iter();
        Ok::<_, SqlglotError>(found.map(|id| tree.handle(id)).collect::<Vec<_>>())
    });
    let found = found.map_err(|error| to_py(py, &error))?;
    let tables: PyResult<Vec<_>> = found.iter().map(|found| wrap(py, found)).collect();
    PySet::new(py, tables?)
}

/// `Python().generate(expression)`.
#[pyfunction]
fn _python_code(expression: &Object<'_>) -> PyResult<String> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| python_code(tree.ast, id));
    found.map_err(|error| to_py(py, &error))
}

/// `eliminate_ctes` or `pushdown_projections` with a `journal`, which gets the entries.
#[pyfunction]
fn _journaled<'py>(
    name: &str,
    expression: &Object<'py>,
    journal: &Bound<'py, PyList>,
) -> PyResult<Bound<'py, Node>> {
    journaled(expression, Some(journal), |ast, id, entries| match name {
        "eliminate_ctes" => eliminate_ctes(ast, id, entries),
        _ => pushdown_projections(ast, id, entries),
    })
}

/// Runs a rule which can record what it changes, and appends that to a Python journal.
fn journaled<'py>(
    expression: &Object<'py>,
    journal: Option<&Bound<'py, PyList>>,
    fun: impl FnOnce(&mut Ast, NodeId, Option<&mut Journal>) -> Result<NodeId, SqlglotError>,
) -> PyResult<Bound<'py, Node>> {
    enum Before {
        Node(Handle),
        List(Vec<Handle>),
        Other(Option<String>),
    }
    let py = expression.py();
    let (found, entries) = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let mut entries = Journal::new();
        let found = fun(tree.ast, id, journal.is_some().then_some(&mut entries));
        let entries: Vec<_> = entries
            .into_iter()
            .map(|(node, key, value)| {
                let before = match value {
                    Value::Node(id) => Before::Node(tree.handle(id)),
                    Value::List(items) => {
                        let items = items.iter().filter_map(Value::as_node);
                        Before::List(items.map(|id| tree.handle(id)).collect())
                    }
                    other => Before::Other(other.as_str().map(str::to_owned)),
                };
                (tree.handle(node), key, before)
            })
            .collect();
        (found.map(|id| tree.handle(id)), entries)
    });
    for (node, key, before) in entries {
        let before = match before {
            Before::Node(found) => wrap(py, &found)?.into_any(),
            Before::List(items) => {
                let items: PyResult<Vec<_>> = items.iter().map(|item| wrap(py, item)).collect();
                PyList::new(py, items?)?.into_any()
            }
            Before::Other(text) => text.into_pyobject(py)?.into_any(),
        };
        if let Some(journal) = journal {
            journal.append((wrap(py, &node)?, key, before))?;
        }
    }
    handed_back(expression, &found.map_err(|error| to_py(py, &error))?)
}

/// `SUPPORTS_FORWARD_ALIAS_REFS` and `PREFER_PROJECTION_ALIASES_IN_DOT_PATHS` of a dialect.
#[pyfunction]
fn _alias_flags(dialect: &Object<'_>) -> PyResult<(bool, bool)> {
    let dialect = resolve(Some(dialect))?;
    Ok((
        dialect.supports_forward_alias_refs,
        dialect.prefer_projection_aliases_in_dot_paths,
    ))
}

/// The alias flags as the dialect object has them, which tests patch.
fn alias_flags(dialect: Option<&Object<'_>>) -> PyResult<Option<(bool, bool)>> {
    let Some(dialect) = dialect else {
        return Ok(None);
    };
    let flag = |name| dialect.getattr_opt(name)?.map(|v| v.extract()).transpose();
    let forward: Option<bool> = flag("SUPPORTS_FORWARD_ALIAS_REFS")?;
    let dotted: Option<bool> = flag("PREFER_PROJECTION_ALIASES_IN_DOT_PATHS")?;
    Ok(forward.zip(dotted))
}

#[pyfunction]
fn _annotate_types<'py>(
    expression: &Object<'py>,
    schema: &Object<'py>,
    overwrite_types: bool,
) -> PyResult<Bound<'py, Node>> {
    schema_rule(expression, schema, |ast, id, schema| {
        annotate_types(ast, id, schema, overwrite_types)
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

/// A source of a scope: a table node, or the position of a scope in the traversal.
enum From {
    Table(Handle),
    Scope(usize),
}

impl From {
    fn object<'py>(&self, py: Python<'py>) -> PyResult<Object<'py>> {
        Ok(match self {
            From::Table(table) => wrap(py, table)?.into_any(),
            From::Scope(at) => at.into_pyobject(py)?.into_any(),
        })
    }
}

/// What Python reads of one scope, taken while the tree is locked.
struct Found {
    expression: Handle,
    scope_type: &'static str,
    parent: Option<usize>,
    can_be_correlated: Option<bool>,
    scans_all_subscope_columns: bool,
    outer_columns: Vec<String>,
    sources: [(&'static str, Vec<(String, From)>); 3],
    children: [(&'static str, Vec<usize>); 6],
    nodes: [(&'static str, Vec<Handle>); 9],
    semi_or_anti_join_tables: Vec<String>,
}

/// The members of one scope which Python computes on first use: some cost a walk of every child,
/// so taking them for each scope of a long chain of unions would be quadratic.
struct Members {
    nodes: [(&'static str, Vec<Handle>); 5],
    references: Vec<(String, Handle)>,
    selected_sources: Result<Vec<(String, Handle, From)>, SqlglotError>,
}

fn scope_type_name(scope_type: ScopeType) -> &'static str {
    match scope_type {
        ScopeType::Root => "ROOT",
        ScopeType::Subquery => "SUBQUERY",
        ScopeType::DerivedTable => "DERIVED_TABLE",
        ScopeType::Cte => "CTE",
        ScopeType::SetOperation => "SET_OPERATION",
        ScopeType::Udtf => "UDTF",
    }
}

fn positions(order: &[ScopeId]) -> HashMap<ScopeId, usize> {
    order.iter().enumerate().map(|(at, id)| (*id, at)).collect()
}

/// `order`, then the scopes it names without listing them: a DML or DDL statement's query parents
/// and a recursive CTE's first branch.
fn with_unlisted(scopes: &Scopes, order: &[ScopeId]) -> Vec<ScopeId> {
    let mut all = order.to_vec();
    let mut known: HashSet<ScopeId> = all.iter().copied().collect();
    let mut at = 0;
    while at < all.len() {
        let scope = &scopes[all[at]];
        let sources = [&scope.sources, &scope.lateral_sources, &scope.cte_sources];
        let named = sources
            .into_iter()
            .flat_map(|sources| &sources.0)
            .filter_map(|(_, source)| match source {
                Source::Scope(scope) => Some(*scope),
                Source::Table(_) => None,
            });
        for found in scope.parent.into_iter().chain(named) {
            if known.insert(found) {
                all.push(found);
            }
        }
        at += 1;
    }
    all
}

fn handles(tree: &mut Session<'_>, nodes: Vec<NodeId>) -> Vec<Handle> {
    nodes.into_iter().map(|node| tree.handle(node)).collect()
}

fn source_of(tree: &mut Session<'_>, positions: &HashMap<ScopeId, usize>, source: Source) -> From {
    match source {
        Source::Table(table) => From::Table(tree.handle(table)),
        Source::Scope(scope) => From::Scope(positions.get(&scope).copied().unwrap_or(0)),
    }
}

/// Snapshots every scope of `expression`, and how many of them are listed in traversal order.
fn snapshot(
    tree: &mut Session<'_>,
    expression: NodeId,
) -> Result<(Vec<Found>, usize), SqlglotError> {
    let (mut scopes, order) = traverse_scope(tree.ast, expression)?;
    let all = with_unlisted(&scopes, &order);
    let positions = positions(&all);
    let at = |ids: &[ScopeId]| -> Vec<usize> {
        ids.iter()
            .filter_map(|id| positions.get(id).copied())
            .collect()
    };
    let mut found = Vec::with_capacity(all.len());
    for &id in &all {
        let collected = scopes.collected(tree.ast, id);
        let nodes = [
            ("tables", collected.tables.clone()),
            ("ctes", collected.ctes.clone()),
            ("derived_tables", collected.derived_tables.clone()),
            ("udtfs", collected.udtfs.clone()),
            ("subqueries", collected.subqueries.clone()),
            ("stars", collected.stars.clone()),
            ("join_hints", collected.join_hints.clone()),
            ("table_columns", collected.table_columns.clone()),
            ("comprehensions", collected.comprehensions.clone()),
        ];
        let scans_all_subscope_columns = collected.scans_all_subscope_columns;
        let semi = collected.semi_anti_join_tables.iter().cloned().collect();
        let scope = &scopes[id];
        let mut named = |sources: &Dict<Source>| -> Vec<(String, From)> {
            let sources = sources.0.iter();
            sources
                .map(|(name, source)| (name.clone(), source_of(tree, &positions, *source)))
                .collect()
        };
        found.push(Found {
            sources: [
                ("sources", named(&scope.sources)),
                ("lateral_sources", named(&scope.lateral_sources)),
                ("cte_sources", named(&scope.cte_sources)),
            ],
            expression: tree.handle(scope.expression),
            scope_type: scope_type_name(scope.scope_type),
            parent: scope.parent.and_then(|id| positions.get(&id).copied()),
            // Only a scope with a parent has a correlation flag; the others stay None
            can_be_correlated: scope.parent.map(|_| scope.can_be_correlated),
            scans_all_subscope_columns,
            outer_columns: scope.outer_columns.clone(),
            children: [
                ("subquery_scopes", at(&scope.subquery_scopes)),
                ("derived_table_scopes", at(&scope.derived_table_scopes)),
                ("table_scopes", at(&scope.table_scopes)),
                ("cte_scopes", at(&scope.cte_scopes)),
                ("set_operation_scopes", at(&scope.set_operation_scopes)),
                ("udtf_scopes", at(&scope.udtf_scopes)),
            ],
            nodes: nodes.map(|(name, nodes)| (name, handles(tree, nodes))),
            semi_or_anti_join_tables: semi,
        });
    }
    Ok((found, order.len()))
}

fn members(
    tree: &mut Session<'_>,
    expression: NodeId,
    at: usize,
) -> Result<Option<Members>, SqlglotError> {
    let (mut scopes, order) = traverse_scope(tree.ast, expression)?;
    let all = with_unlisted(&scopes, &order);
    let positions = positions(&all);
    let Some(&id) = all.get(at) else {
        return Ok(None);
    };
    let nodes = [
        ("columns", scopes.columns(tree.ast, id)?),
        ("external_columns", scopes.external_columns(tree.ast, id)?),
        ("local_columns", scopes.local_columns(tree.ast, id)?),
        (
            "unqualified_columns",
            scopes.unqualified_columns(tree.ast, id)?,
        ),
        ("pivots", scopes.pivots(tree.ast, id)),
    ];
    let references = scopes.references(tree.ast, id);
    let selected = scopes.selected_sources(tree.ast, id);
    let selected_sources = selected.map(|selected| {
        let selected = selected.0.into_iter();
        selected
            .map(|(name, (node, source))| {
                let source = source_of(tree, &positions, source);
                (name, tree.handle(node), source)
            })
            .collect()
    });
    Ok(Some(Members {
        nodes: nodes.map(|(name, nodes)| (name, handles(tree, nodes))),
        references: references
            .into_iter()
            .map(|(name, node)| (name, tree.handle(node)))
            .collect(),
        selected_sources,
    }))
}

fn set_nodes(dict: &Bound<'_, PyDict>, name: &str, nodes: &[Handle]) -> PyResult<()> {
    let py = dict.py();
    let nodes: PyResult<Vec<_>> = nodes.iter().map(|node| wrap(py, node)).collect();
    dict.set_item(name, nodes?)
}

/// The attributes of each scope of `expression`, root last, then of the unlisted ones, and
/// the number of listed ones. A scope is named by its position; a source which is a number is a scope.
#[pyfunction]
fn _traverse_scope<'py>(expression: &Object<'py>) -> PyResult<(Vec<Bound<'py, PyDict>>, usize)> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| snapshot(tree, id));
    emit_logs(py)?;
    let (found, listed) = found.map_err(|error| to_py(py, &error))?;
    let scopes = found
        .into_iter()
        .map(|scope| {
            let dict = PyDict::new(py);
            dict.set_item("expression", wrap(py, &scope.expression)?)?;
            dict.set_item("scope_type", scope.scope_type)?;
            dict.set_item("parent", scope.parent)?;
            dict.set_item("can_be_correlated", scope.can_be_correlated)?;
            dict.set_item("outer_columns", scope.outer_columns)?;
            dict.set_item(
                "scans_all_subscope_columns",
                scope.scans_all_subscope_columns,
            )?;
            for (name, sources) in scope.sources {
                let entries = PyDict::new(py);
                for (key, source) in sources {
                    entries.set_item(key, source.object(py)?)?;
                }
                dict.set_item(name, entries)?;
            }
            for (name, children) in scope.children {
                dict.set_item(name, children)?;
            }
            for (name, nodes) in scope.nodes {
                set_nodes(&dict, name, &nodes)?;
            }
            let semi = PySet::new(py, scope.semi_or_anti_join_tables)?;
            dict.set_item("semi_or_anti_join_tables", semi)?;
            Ok(dict)
        })
        .collect::<PyResult<_>>()?;
    Ok((scopes, listed))
}

/// `Scope.ref_count` of the scope at `at`, as (source, count). Python keys it by `id`: a node has
/// one Python object while any is alive, and the scopes of the caller keep theirs.
#[pyfunction]
fn _ref_count<'py>(
    expression: &Object<'py>,
    at: usize,
) -> PyResult<Vec<(Bound<'py, PyAny>, usize)>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let (mut scopes, order) = traverse_scope(tree.ast, id)?;
        let all = with_unlisted(&scopes, &order);
        let positions = positions(&all);
        let Some(&scope) = all.get(at) else {
            return Ok(Vec::new());
        };
        let counts = scopes.ref_count(tree.ast, scope)?.into_iter();
        Ok::<_, SqlglotError>(
            counts
                .map(|(source, count)| (source_of(tree, &positions, source), count))
                .collect(),
        )
    });
    found
        .map_err(|error| to_py(py, &error))?
        .into_iter()
        .map(|(source, count)| Ok((source.object(py)?, count)))
        .collect()
}

#[pyfunction]
fn _is_null_extended(expression: &Object<'_>, at: usize, source_name: &str) -> PyResult<bool> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let (mut scopes, order) = traverse_scope(tree.ast, id)?;
        let all = with_unlisted(&scopes, &order);
        let scope = all.get(at);
        Ok::<_, SqlglotError>(
            scope.is_some_and(|&scope| scopes.is_null_extended(tree.ast, scope, source_name)),
        )
    });
    emit_logs(py)?;
    found.map_err(|error| to_py(py, &error))
}

type Resolving<'a> =
    dyn FnMut(&mut Resolver, &mut Context<'_>, &[NodeId]) -> Result<(), SqlglotError> + 'a;

/// Runs `fun` with a `Resolver` of the scope at position `at` of `_traverse_scope(expression)`.
// ponytail: the scopes are traversed again for every call; keep them if that shows up
fn resolving(
    expression: &Object<'_>,
    at: usize,
    schema: &Object<'_>,
    column: Option<&Object<'_>>,
    // A `dyn`, so that the traversal is compiled once
    fun: &mut Resolving<'_>,
) -> PyResult<()> {
    let py = expression.py();
    let root = handle(node(expression)?)?;
    let column = column.map(|column| handle(node(column)?)).transpose()?;
    with_schema(schema, false, |schema| {
        let found = root.with(column.as_slice(), |tree, id, columns| {
            let (scopes, order) = traverse_scope(tree.ast, id)?;
            let Some(&scope) = with_unlisted(&scopes, &order).get(at) else {
                return Err(SqlglotError::Optimize("the scope is gone".to_owned()));
            };
            let dialect = schema.dialect.clone();
            let mut context = Context {
                ast: tree.ast,
                schema,
                scopes,
                dialect,
            };
            fun(&mut Resolver::new(scope), &mut context, columns)
        });
        found.map_err(|error| to_py(py, &error))
    })
}

/// `Resolver.get_source_columns` of each name.
#[pyfunction]
fn _source_columns(
    expression: &Object<'_>,
    at: usize,
    schema: &Object<'_>,
    names: Vec<String>,
    only_visible: bool,
) -> PyResult<Vec<Vec<String>>> {
    let mut found = Vec::with_capacity(names.len());
    resolving(expression, at, schema, None, &mut |resolver, context, _| {
        for name in &names {
            found.push(resolver.get_source_columns(context, name, only_visible)?);
        }
        Ok(())
    })?;
    Ok(found)
}

/// `Resolver.get_source_columns_from_set_op`.
#[pyfunction]
fn _set_op_columns(
    expression: &Object<'_>,
    at: usize,
    schema: &Object<'_>,
    set_op: &Object<'_>,
) -> PyResult<Vec<String>> {
    let mut found = Vec::new();
    let set_op = Some(set_op);
    resolving(expression, at, schema, set_op, &mut |_, context, set_op| {
        if let Some(&set_op) = set_op.first() {
            found = Resolver::get_source_columns_from_set_op(context, set_op)?;
        }
        Ok(())
    })?;
    Ok(found)
}

/// `Resolver.get_table`, as the identifier's name and whether it is quoted.
#[pyfunction]
fn _resolve_table(
    expression: &Object<'_>,
    at: usize,
    schema: &Object<'_>,
    column: &Object<'_>,
    source_columns: Option<&Bound<'_, PyDict>>,
) -> PyResult<Option<(String, bool)>> {
    let given = source_columns
        .map(|given| {
            let mut found = Dict::default();
            for (name, columns) in given {
                found.set(&name.extract::<String>()?, columns.extract()?);
            }
            Ok::<_, PyErr>(found)
        })
        .transpose()?;
    let mut found = None;
    let column = Some(column);
    resolving(
        expression,
        at,
        schema,
        column,
        &mut |resolver, context, columns| {
            let Some(&column) = columns.first() else {
                return Ok(());
            };
            let table = resolver.get_table(context, column, given.as_ref())?;
            found = table.map(|table| {
                let quoted = context.ast.get(table, "quoted").truthy();
                (context.ast.name(table).to_owned(), quoted)
            });
            Ok(())
        },
    )?;
    Ok(found)
}

#[pyfunction]
fn _scope_members<'py>(expression: &Object<'py>, at: usize) -> PyResult<Bound<'py, PyDict>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| members(tree, id, at));
    let found = found.map_err(|error| to_py(py, &error))?;
    let found = found.ok_or_else(|| PyValueError::new_err("the scope is gone"))?;
    let dict = PyDict::new(py);
    for (name, nodes) in found.nodes {
        set_nodes(&dict, name, &nodes)?;
    }
    let references: PyResult<Vec<_>> = found
        .references
        .iter()
        .map(|(name, node)| Ok((name, wrap(py, node)?)))
        .collect();
    dict.set_item("references", references?)?;
    match found.selected_sources {
        Ok(selected) => {
            let entries = PyDict::new(py);
            for (name, node, source) in selected {
                entries.set_item(name, (wrap(py, &node)?, source.object(py)?))?;
            }
            dict.set_item("_selected_sources", entries)?;
        }
        Err(error) => dict.set_item("_error", to_py(py, &error).into_value(py))?,
    }
    Ok(dict)
}

/// A rule which calls `on_qualify` for tables. The calls happen after it, unlocked.
fn with_on_qualify<'py>(
    expression: &Object<'py>,
    on_qualify: Option<&Object<'py>>,
    fun: impl FnOnce(&mut Ast, NodeId, &mut qualify_tables::OnQualify) -> Result<NodeId, SqlglotError>,
) -> PyResult<Bound<'py, Node>> {
    let py = expression.py();
    let (new, tables) = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let tables = Rc::new(RefCell::new(Vec::new()));
        let found = Rc::clone(&tables);
        let mut push = move |_: &mut Ast, table| found.borrow_mut().push(table);
        let new = fun(tree.ast, id, &mut push);
        let tables: Vec<Handle> = tables.take().into_iter().map(|t| tree.handle(t)).collect();
        (new.map(|new| tree.handle(new)), tables)
    });
    if let Some(callback) = on_qualify.filter(|callback| !callback.is_none()) {
        for table in tables {
            callback.call1((wrap(py, &table)?,))?;
        }
    }
    handed_back(expression, &new.map_err(|error| to_py(py, &error))?)
}

fn columns_options(
    expand_alias_refs: bool,
    expand_stars: bool,
    allow_partial_qualification: bool,
    max_nodes: i64,
) -> qualify_columns::Options<'static> {
    qualify_columns::Options {
        expand_alias_refs,
        expand_stars,
        allow_partial_qualification,
        max_nodes: usize::try_from(max_nodes).ok(),
        ..Default::default()
    }
}

#[pyfunction]
fn _qualify<'py>(
    expression: &Object<'py>,
    schema: &Object<'py>,
    dialect: Option<&Object<'py>>,
    names: (Option<String>, Option<String>),
    columns: (bool, bool, bool, i64),
    steps: (bool, bool, bool, bool, bool, bool),
    extra: (
        Option<Object<'py>>,
        Option<String>,
        Option<Bound<'py, PyAnnotator>>,
    ),
) -> PyResult<Bound<'py, Node>> {
    let ((db, catalog), (on_qualify, sql, annotator)) = (names, extra);
    let alias_flags = alias_flags(dialect)?;
    let dialect = resolve(dialect)?;
    // In two parts, so that what `on_qualify` changes reaches the rest of the rule
    let named = with_on_qualify(expression, on_qualify.as_ref(), |ast, id, on_qualify| {
        let options = qualify_tables::Options {
            db: db.as_deref(),
            catalog: catalog.as_deref(),
            canonicalize_table_aliases: steps.5,
            on_qualify: Some(on_qualify),
        };
        qualify::qualify_names(ast, id, &dialect, options)
    })?;
    let own = PyAnnotator::default();
    let borrowed = annotator.as_ref().map(|found| found.borrow());
    let annotator = borrowed.as_deref().unwrap_or(&own);
    let fast_schema = if db.is_none()
        && catalog.is_none()
        && dialect.user.is_none()
        && schema.cast::<PySchema>().is_err()
    {
        handle(&named)?.with(&[], |tree, id, _| {
            super::schema_ingest::schema_from_pydict_for_ast(
                schema,
                tree.ast,
                id,
                &[],
                &[],
                &dialect,
                true,
            )
        })?
    } else {
        None
    };
    let run_rest = |schema: &mut MappingSchema| {
        annotator.with(named.as_any(), |tree, id, memory| {
            let cell = RefCell::new(std::mem::take(memory));
            let options = qualify::Options {
                tables: Default::default(),
                columns: qualify_columns::Options {
                    memory: Some(&cell),
                    alias_flags,
                    ..columns_options(columns.0, columns.1, columns.2, columns.3)
                },
                isolate_tables: steps.0,
                qualify_columns: steps.1,
                validate_qualify_columns: steps.2,
                quote_identifiers: steps.3,
                identify: steps.4,
                sql: sql.as_deref(),
            };
            // The handle is taken here: ids move once the tree is unlocked
            let result = qualify::qualify_rest(tree.ast, id, &dialect, schema, options)
                .map(|id| tree.handle(id));
            *memory = cell.into_inner();
            result
        })
    };
    let found = match fast_schema {
        Some(mut schema) => run_rest(&mut schema)?,
        None => with_schema(schema, dialect.user.is_some(), run_rest)?,
    };
    let py = expression.py();
    emit_logs(py)?;
    let found = found.map_err(|error| to_py(py, &error))?;
    wrap(py, &found)
}

#[pyfunction]
fn _qualify_tables<'py>(
    expression: &Object<'py>,
    db: Option<&str>,
    catalog: Option<&str>,
    dialect: Option<&Object<'py>>,
    on_qualify: Option<&Object<'py>>,
    canonicalize_table_aliases: bool,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    with_on_qualify(expression, on_qualify, |ast, id, on_qualify| {
        let options = qualify_tables::Options {
            db,
            catalog,
            canonicalize_table_aliases,
            on_qualify: Some(on_qualify),
        };
        qualify_tables(ast, id, &dialect, options)
    })
}

#[pyfunction]
fn _qualify_columns<'py>(
    expression: &Object<'py>,
    schema: &Object<'py>,
    expand_alias_refs: bool,
    expand_stars: bool,
    allow_partial_qualification: bool,
    max_nodes: i64,
) -> PyResult<Bound<'py, Node>> {
    let options = columns_options(
        expand_alias_refs,
        expand_stars,
        allow_partial_qualification,
        max_nodes,
    );
    schema_rule(expression, schema, |ast, id, schema| {
        qualify_columns(ast, id, schema, options)
    })
}

#[pyfunction]
fn _quote_identifiers<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
    identify: bool,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    rule(expression, |ast, id| {
        Ok(quote_identifiers(ast, id, &dialect, identify))
    })
}

#[pyfunction]
fn _validate_qualify_columns<'py>(
    expression: &Object<'py>,
    sql: Option<&str>,
) -> PyResult<Bound<'py, Node>> {
    rule(expression, |ast, id| validate_qualify_columns(ast, id, sql))
}

#[pyfunction]
fn _qualify_outputs<'py>(expression: &Object<'py>, dialect: Option<&Object<'py>>) -> PyResult<()> {
    let dialect = resolve(dialect)?;
    rule(expression, |ast, id| {
        qualify_outputs(ast, id, &dialect).map(|()| id)
    })?;
    Ok(())
}

#[pyfunction]
fn _pushdown_cte_alias_columns(ctes: Vec<Object<'_>>) -> PyResult<()> {
    for cte in &ctes {
        rule(cte, |ast, id| {
            pushdown_cte_alias_columns(ast, &[id]).map(|()| id)
        })?;
    }
    Ok(())
}

#[pyfunction]
fn _isolate_table_selects<'py>(
    expression: &Object<'py>,
    schema: &Object<'py>,
) -> PyResult<Bound<'py, Node>> {
    schema_rule(expression, schema, |ast, id, schema| {
        isolate_table_selects(ast, id, schema)
    })
}

#[pyfunction]
fn _canonicalize<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    rule(expression, |ast, id| canonicalize(ast, id, &dialect))
}

#[pyfunction]
fn _merge_subqueries<'py>(
    expression: &Object<'py>,
    leave_tables_isolated: bool,
    max_copy_factor: Option<usize>,
    min_copy_budget: usize,
) -> PyResult<Bound<'py, Node>> {
    let options = merge_subqueries::Options {
        leave_tables_isolated,
        max_copy_factor,
        min_copy_budget,
    };
    rule(expression, |ast, id| merge_subqueries(ast, id, options))
}

#[pyfunction]
fn _pushdown_predicates<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    rule(expression, |ast, id| pushdown_predicates(ast, id, &dialect))
}

/// The rules which take only the tree.
#[pyfunction]
fn _tree_rule<'py>(name: &str, expression: &Object<'py>) -> PyResult<Bound<'py, Node>> {
    let fun: fn(&mut Ast, NodeId) -> Result<NodeId, SqlglotError> = match name {
        "canonicalize_internal_names" => canonicalize_internal_names,
        "eliminate_ctes" => |ast, id| eliminate_ctes(ast, id, None),
        "eliminate_joins" => eliminate_joins,
        "eliminate_subqueries" => eliminate_subqueries,
        "pushdown_projections" => |ast, id| pushdown_projections(ast, id, None),
        "unnest_subqueries" => unnest_subqueries,
        _ => return Err(PyValueError::new_err(format!("unknown rule: {name}"))),
    };
    rule(expression, fun)
}

/// Per scope: the live and selected word sets, `is_agg`, the GROUP BY ordinals and the
/// set-operation names.
type Reached<'py> = (
    Vec<u64>,
    Vec<Vec<u64>>,
    Option<bool>,
    Option<Vec<(Bound<'py, Node>, Bound<'py, Node>)>>,
    Option<Vec<String>>,
);

#[pyfunction]
fn _projection_reachability<'py>(
    expression: &Object<'py>,
    whole_query: bool,
) -> PyResult<Vec<Reached<'py>>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let found = projection_reachability(tree.ast, id, whole_query)?;
        let words = |bits: &Bits| bits.words().to_vec();
        let scopes = found.order.iter().map(|scope| {
            let ordinals = found.group_by_ordinals.get(scope).map(|refs| {
                let refs = refs.iter();
                refs.map(|&(literal, select)| (tree.handle(literal), tree.handle(select)))
                    .collect::<Vec<_>>()
            });
            (
                words(&found.live[scope]),
                found.selections[scope].iter().map(words).collect(),
                found.is_agg.get(scope).copied(),
                ordinals,
                found.set_names.get(scope).cloned(),
            )
        });
        Ok::<_, SqlglotError>(scopes.collect::<Vec<_>>())
    });
    emit_logs(py)?;
    found
        .map_err(|error| to_py(py, &error))?
        .into_iter()
        .map(|(live, selections, is_agg, ordinals, names)| {
            let ordinals = ordinals.map(|refs| {
                let refs = refs.iter();
                refs.map(|(literal, select)| Ok((wrap(py, literal)?, wrap(py, select)?)))
                    .collect::<PyResult<_>>()
            });
            Ok((live, selections, is_agg, ordinals.transpose()?, names))
        })
        .collect()
}

/// `prune_projections`, on a fresh analysis of the tree.
// ponytail: sqlglot prunes from the analysis it is given; they differ only if the tree was edited
// since and not reverted. Holding the Rust analysis would need its node ids pinned.
#[pyfunction]
fn _prune_projections(
    expression: &Object<'_>,
    whole_query: bool,
    root: usize,
    remove_ctes: bool,
    journal: Option<&Bound<'_, PyList>>,
) -> PyResult<()> {
    journaled(expression, journal, |ast, id, entries| {
        let reachability = projection_reachability(ast, id, whole_query)?;
        prune_projections(ast, &reachability, root, remove_ctes, entries)?;
        Ok(id)
    })?;
    Ok(())
}

#[pyfunction]
fn _reorder_joins<'py>(expression: &Object<'py>) -> PyResult<Bound<'py, Node>> {
    rule(expression, reorder_joins)
}

// py: optimizer/optimize_joins.py::_is_reorderable
#[pyfunction]
fn _is_reorderable(joins: Vec<Object<'_>>) -> PyResult<bool> {
    let mut seen = HashSet::new();
    for join in &joins {
        let free = super::read(node(join)?, |ast, id| {
            is_reorderable(ast, &[id]) && seen.insert(ast.alias_or_name(id).to_owned())
        })?;
        if !free {
            return Ok(false);
        }
    }
    Ok(true)
}

// py: optimizer/simplify.py::Simplifier.simplify_startswith
#[pyfunction]
#[pyo3(signature = (expression, dialect=None, annotate_new_expressions=true))]
fn _simplify_startswith<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
    annotate_new_expressions: bool,
) -> PyResult<Bound<'py, Node>> {
    let dialect: Dialect = resolve(dialect)?;
    let simplifier = Simplifier::new(&dialect, annotate_new_expressions);
    rule(expression, |ast, id| {
        simplifier.simplify_startswith(ast, id)
    })
}

#[pyfunction]
fn _flatten<'py>(expression: &Object<'py>) -> PyResult<Bound<'py, Node>> {
    rule(expression, |ast, id| Ok(flatten(ast, id)))
}

#[pyfunction]
fn _gen(expression: &Object<'_>, comments: bool) -> PyResult<String> {
    let py = expression.py();
    super::read(node(expression)?, |ast, id| generate(ast, id, comments))?
        .map_err(|error| to_py(py, &error))
}

#[pyfunction]
#[pyo3(signature = (expression, types=None))]
fn _walk_in_scope<'py>(
    expression: &Object<'py>,
    types: Option<&Bound<'py, PyTuple>>,
) -> PyResult<Vec<Bound<'py, Node>>> {
    let py = expression.py();
    // Other types are left to the caller's `isinstance`
    let types = types.filter(|types| are_plain(types));
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let mut found = Vec::new();
        for id in walk_in_scope(tree.ast, id) {
            if match types {
                Some(types) => is_any(types, tree.ast, id)?,
                None => true,
            } {
                found.push(tree.handle(id));
            }
        }
        Ok::<_, PyErr>(found)
    })?;
    found.iter().map(|found| wrap(py, found)).collect()
}

#[pyfunction]
fn _optimize<'py>(
    py: Python<'py>,
    expression: &Object<'py>,
    schema: &Object<'py>,
    dialect: Option<&Object<'py>>,
    names: (Option<String>, Option<String>, Option<String>),
    flags: (bool, bool, bool, bool, bool, bool),
    rules: Option<Vec<String>>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let dialect = resolve(dialect)?;
    if dialect.user.is_some() {
        return Ok(None);
    }
    let (db, catalog, sql) = names;
    let (
        isolate_tables,
        quote_identifiers,
        identify,
        validate_qualify_columns,
        leave_tables_isolated,
        copy,
    ) = flags;
    let parsed_rules: Option<Vec<Rule>> = match rules {
        Some(names) => {
            let Some(out) = names
                .iter()
                .map(|n| Rule::from_name(n))
                .collect::<Option<Vec<_>>>()
            else {
                return Ok(None);
            };
            Some(out)
        }
        None => None,
    };
    let rule_slice = parsed_rules.as_deref().unwrap_or(&optimizer::RULES);
    let mut opts = OptimizeOptions::default();
    opts.db = db.as_deref();
    opts.catalog = catalog.as_deref();
    opts.rules = rule_slice;
    opts.sql = sql.as_deref();
    opts.isolate_tables = isolate_tables;
    opts.quote_identifiers = quote_identifiers;
    opts.identify = identify;
    opts.validate_qualify_columns = validate_qualify_columns;
    opts.leave_tables_isolated = leave_tables_isolated;

    if let Ok(text) = expression.extract::<&str>() {
        let (mut ast, root) = dialect
            .parse_one(text, ParserOptions::default())
            .map_err(|error| to_py(py, &error))?;
        let raw_schema = if db.is_none() && catalog.is_none() && schema.cast::<PySchema>().is_err()
        {
            super::schema_ingest::schema_from_pydict_for_ast(
                schema,
                &ast,
                root,
                &[],
                &[],
                &dialect,
                true,
            )?
        } else {
            None
        };
        let result: Result<(Ast, NodeId), SqlglotError> = match raw_schema {
            Some(mut fast_schema) => {
                optimizer::optimize(&mut ast, root, &dialect, &mut fast_schema, opts)
                    .map(|root| (ast, root))
            }
            None if schema.cast::<PySchema>().is_ok() => with_schema(schema, false, |schema| {
                Ok(optimizer::optimize(&mut ast, root, &dialect, schema, opts)
                    .map(|root| (ast, root)))
            })?,
            None => {
                let _ = ferrosql_core::log::take();
                return Ok(None);
            }
        };
        emit_logs(py)?;
        let (ast, root) = result.map_err(|error| to_py(py, &error))?;
        return Ok(Some(owned(py, ast, root)?));
    }

    let expr_node = node(expression)?;
    if copy && db.is_none() && catalog.is_none() && schema.cast::<PySchema>().is_err() {
        let (mut ast, root) = clone_node(expr_node)?;
        let Some(mut fast_schema) = super::schema_ingest::schema_from_pydict_for_ast(
            schema,
            &ast,
            root,
            &[],
            &[],
            &dialect,
            true,
        )?
        else {
            return Ok(None);
        };
        let found = optimizer::optimize(&mut ast, root, &dialect, &mut fast_schema, opts)
            .map(|root| Handle::new(ast, root));
        return Ok(Some(finish(expression, found)?));
    }
    if schema.cast::<PySchema>().is_err() {
        return Ok(None);
    }
    let found: Result<Handle, SqlglotError> = with_schema(schema, false, |schema| {
        if copy {
            let (mut ast, root) = clone_node(expr_node)?;
            Ok(optimizer::optimize(&mut ast, root, &dialect, schema, opts)
                .map(|root| Handle::new(ast, root)))
        } else {
            run(expression, |ast, id| {
                optimizer::optimize(ast, id, &dialect, schema, opts)
            })
        }
    })?;
    Ok(Some(finish(expression, found)?))
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($name:ident),*) => {
            $(module.add_function(wrap_pyfunction!($name, module)?)?;)*
        };
    }
    module.add_class::<PySchema>()?;
    add!(
        _annotate_types,
        _simplify,
        _normalize,
        normalized_,
        _normalization_distance,
        _normalize_identifiers
    );
    add!(
        _optimize_joins,
        _reorder_joins,
        _is_reorderable,
        _simplify_startswith,
        _flatten,
        _gen,
        _walk_in_scope
    );
    add!(
        _qualify,
        _qualify_tables,
        _qualify_columns,
        _qualify_outputs
    );
    add!(
        _quote_identifiers,
        _validate_qualify_columns,
        _pushdown_cte_alias_columns
    );
    add!(
        _isolate_table_selects,
        _canonicalize,
        _traverse_scope,
        _source_columns,
        _set_op_columns,
        _resolve_table,
        _scope_members,
        _ref_count,
        _is_null_extended,
        _projection_reachability,
        _prune_projections
    );
    add!(
        _merge_subqueries,
        _pushdown_predicates,
        _tree_rule,
        _optimize
    );
    module.add_class::<PyAnnotator>()?;
    add!(
        _binary_coercion_pairs,
        _binary_coercion,
        _find_tables,
        _python_code,
        _journaled,
        _alias_flags
    );
    Ok(())
}
