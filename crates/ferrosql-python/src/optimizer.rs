//! `MappingSchema` and the optimizer rules of `ferrosql-core`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferrosql_core::ast::{Ast, DType, Handle, Kind, NodeId, Session};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::expressions::Name;
use ferrosql_core::optimizer::annotate_types::{TypeAnnotator, annotate_types};
use ferrosql_core::optimizer::canonicalize::canonicalize;
use ferrosql_core::optimizer::canonicalize_internal_names::canonicalize_internal_names;
use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
use ferrosql_core::optimizer::eliminate_joins::eliminate_joins;
use ferrosql_core::optimizer::eliminate_subqueries::eliminate_subqueries;
use ferrosql_core::optimizer::isolate_table_selects::isolate_table_selects;
use ferrosql_core::optimizer::merge_subqueries::{self, merge_subqueries};
use ferrosql_core::optimizer::normalize::{
    MAX_DISTANCE, normalization_distance, normalize, normalized,
};
use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql_core::optimizer::optimize_joins::{is_reorderable, optimize_joins, reorder_joins};
use ferrosql_core::optimizer::pushdown_predicates::pushdown_predicates;
use ferrosql_core::optimizer::pushdown_projections::pushdown_projections;
use ferrosql_core::optimizer::qualify;
use ferrosql_core::optimizer::qualify_columns::{
    self, pushdown_cte_alias_columns, qualify_columns, qualify_outputs, quote_identifiers,
    validate_qualify_columns,
};
use ferrosql_core::optimizer::qualify_tables::{self, qualify_tables};
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema, column_mapping};
use ferrosql_core::optimizer::scope::{
    Dict, ScopeId, ScopeType, Source, traverse_scope, walk_in_scope,
};
use ferrosql_core::optimizer::simplify::{Simplifier, flatten, generate, simplify};
use ferrosql_core::optimizer::unnest_subqueries::unnest_subqueries;
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PySet, PyString, PyTuple};

use super::{Node, handle, wrap};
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
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let new = fun(tree.ast, id)?;
        Ok::<_, SqlglotError>(tree.handle(new))
    });
    emit_logs(py)?;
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
    // A collection of column names, as in `visible`: Python only takes `list()` of it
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
pub struct PySchema(pub(crate) RefCell<MappingSchema>);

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

/// `annotator.expression_metadata[type(e)]["annotator"](annotator, e)`.
#[pyfunction]
fn _annotate_node<'py>(
    expression: &Object<'py>,
    schema: &Bound<'py, PySchema>,
    overwrite_types: bool,
) -> PyResult<Bound<'py, Node>> {
    let schema = schema.borrow();
    let mut schema = schema.0.borrow_mut();
    rule(expression, |ast, id| {
        TypeAnnotator::new(ast, &mut schema, overwrite_types).apply(id)?;
        Ok(id)
    })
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
    can_be_correlated: bool,
    outer_columns: Vec<String>,
    sources: [(&'static str, Vec<(String, From)>); 3],
    children: [(&'static str, Vec<usize>); 6],
    nodes: [(&'static str, Vec<Handle>); 7],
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

fn handles(tree: &mut Session<'_>, nodes: Vec<NodeId>) -> Vec<Handle> {
    nodes.into_iter().map(|node| tree.handle(node)).collect()
}

fn source_of(tree: &mut Session<'_>, positions: &HashMap<ScopeId, usize>, source: Source) -> From {
    match source {
        Source::Table(table) => From::Table(tree.handle(table)),
        Source::Scope(scope) => From::Scope(positions.get(&scope).copied().unwrap_or(0)),
    }
}

fn snapshot(tree: &mut Session<'_>, expression: NodeId) -> Result<Vec<Found>, SqlglotError> {
    let (mut scopes, order) = traverse_scope(tree.ast, expression)?;
    let positions = positions(&order);
    let at = |ids: &[ScopeId]| -> Vec<usize> {
        ids.iter()
            .filter_map(|id| positions.get(id).copied())
            .collect()
    };
    let mut found = Vec::with_capacity(order.len());
    for &id in &order {
        let collected = scopes.collected(tree.ast, id);
        let nodes = [
            ("tables", collected.tables.clone()),
            ("ctes", collected.ctes.clone()),
            ("derived_tables", collected.derived_tables.clone()),
            ("udtfs", collected.udtfs.clone()),
            ("subqueries", collected.subqueries.clone()),
            ("stars", collected.stars.clone()),
            ("join_hints", collected.join_hints.clone()),
        ];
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
            can_be_correlated: scope.can_be_correlated,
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
    Ok(found)
}

fn members(
    tree: &mut Session<'_>,
    expression: NodeId,
    at: usize,
) -> Result<Option<Members>, SqlglotError> {
    let (mut scopes, order) = traverse_scope(tree.ast, expression)?;
    let positions = positions(&order);
    let Some(&id) = order.get(at) else {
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

/// The attributes of each scope of `expression`, root last. A scope is named by its position;
/// a source which is a number is a scope.
#[pyfunction]
fn _traverse_scope<'py>(expression: &Object<'py>) -> PyResult<Vec<Bound<'py, PyDict>>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| snapshot(tree, id));
    emit_logs(py)?;
    let found = found.map_err(|error| to_py(py, &error))?;
    found
        .into_iter()
        .map(|scope| {
            let dict = PyDict::new(py);
            dict.set_item("expression", wrap(py, &scope.expression)?)?;
            dict.set_item("scope_type", scope.scope_type)?;
            dict.set_item("parent", scope.parent)?;
            dict.set_item("can_be_correlated", scope.can_be_correlated)?;
            dict.set_item("outer_columns", scope.outer_columns)?;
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
        .collect()
}

/// The lazy attributes of the scope at position `at` of `_traverse_scope(expression)`.
/// `Scope.ref_count` of the scope at `at`, as (position of a source scope, count). Table sources
/// are left out: Python keys them by `id`, and each wrapper of a node is a new object.
#[pyfunction]
fn _ref_count(expression: &Object<'_>, at: usize) -> PyResult<Vec<(usize, usize)>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let (mut scopes, order) = traverse_scope(tree.ast, id)?;
        let positions = positions(&order);
        let Some(&scope) = order.get(at) else {
            return Ok(Vec::new());
        };
        let counts = scopes.ref_count(tree.ast, scope)?.into_iter();
        Ok::<_, SqlglotError>(
            counts
                .filter_map(|(source, count)| match source {
                    Source::Scope(child) => positions.get(&child).map(|&at| (at, count)),
                    Source::Table(_) => None,
                })
                .collect(),
        )
    });
    found.map_err(|error| to_py(py, &error))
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
    wrap(py, &new.map_err(|error| to_py(py, &error))?)
}

fn columns_options(
    expand_alias_refs: bool,
    expand_stars: bool,
    allow_partial_qualification: bool,
    max_nodes: i64,
) -> qualify_columns::Options {
    qualify_columns::Options {
        expand_alias_refs,
        expand_stars,
        allow_partial_qualification,
        max_nodes: usize::try_from(max_nodes).ok(),
    }
}

#[pyfunction]
fn _qualify<'py>(
    expression: &Object<'py>,
    schema: &Bound<'py, PySchema>,
    dialect: Option<&Object<'py>>,
    // db, catalog
    names: (Option<String>, Option<String>),
    // expand_alias_refs, expand_stars, allow_partial_qualification, max_nodes
    columns: (bool, bool, bool, i64),
    // isolate_tables, qualify_columns, validate_qualify_columns, quote_identifiers, identify,
    // canonicalize_table_aliases
    steps: (bool, bool, bool, bool, bool, bool),
    // on_qualify, sql
    extra: (Option<Object<'py>>, Option<String>),
) -> PyResult<Bound<'py, Node>> {
    let ((db, catalog), (on_qualify, sql)) = (names, extra);
    let dialect = resolve(dialect)?;
    let schema = schema.borrow();
    let mut schema = schema.0.borrow_mut();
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
    rule(named.as_any(), |ast, id| {
        let options = qualify::Options {
            tables: Default::default(),
            columns: columns_options(columns.0, columns.1, columns.2, columns.3),
            isolate_tables: steps.0,
            qualify_columns: steps.1,
            validate_qualify_columns: steps.2,
            quote_identifiers: steps.3,
            identify: steps.4,
            sql: sql.as_deref(),
        };
        qualify::qualify_rest(ast, id, &dialect, &mut schema, options)
    })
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
    schema: &Bound<'py, PySchema>,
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
    let schema = schema.borrow();
    let mut schema = schema.0.borrow_mut();
    rule(expression, |ast, id| {
        qualify_columns(ast, id, &mut schema, options)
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
    schema: &Bound<'py, PySchema>,
) -> PyResult<Bound<'py, Node>> {
    let schema = schema.borrow();
    let mut schema = schema.0.borrow_mut();
    rule(expression, |ast, id| {
        isolate_table_selects(ast, id, &mut schema)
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
    let fun = match name {
        "canonicalize_internal_names" => canonicalize_internal_names,
        "eliminate_ctes" => eliminate_ctes,
        "eliminate_joins" => eliminate_joins,
        "eliminate_subqueries" => eliminate_subqueries,
        "pushdown_projections" => pushdown_projections,
        "unnest_subqueries" => unnest_subqueries,
        _ => return Err(PyValueError::new_err(format!("unknown rule: {name}"))),
    };
    rule(expression, fun)
}

#[pyfunction]
fn _reorder_joins<'py>(expression: &Object<'py>) -> PyResult<Bound<'py, Node>> {
    rule(expression, reorder_joins)
}

// py: optimizer/optimize_joins.py::_is_reorderable
#[pyfunction]
fn _is_reorderable(joins: Vec<Object<'_>>) -> PyResult<bool> {
    for join in &joins {
        let free = super::read(node(join)?, |ast, id| is_reorderable(ast, &[id]))?;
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
fn _walk_in_scope<'py>(expression: &Object<'py>) -> PyResult<Vec<Bound<'py, Node>>> {
    let py = expression.py();
    let found = handle(node(expression)?)?.with(&[], |tree, id, _| {
        let found = walk_in_scope(tree.ast, id).into_iter();
        found.map(|id| tree.handle(id)).collect::<Vec<_>>()
    });
    found.iter().map(|found| wrap(py, found)).collect()
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PySchema>()?;
    module.add_function(wrap_pyfunction!(_annotate_types, module)?)?;
    module.add_function(wrap_pyfunction!(_annotate_node, module)?)?;
    module.add_function(wrap_pyfunction!(_simplify, module)?)?;
    module.add_function(wrap_pyfunction!(_normalize, module)?)?;
    module.add_function(wrap_pyfunction!(normalized_, module)?)?;
    module.add_function(wrap_pyfunction!(_normalization_distance, module)?)?;
    module.add_function(wrap_pyfunction!(_normalize_identifiers, module)?)?;
    macro_rules! add {
        ($($name:ident),*) => {
            $(module.add_function(wrap_pyfunction!($name, module)?)?;)*
        };
    }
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
        _scope_members,
        _ref_count
    );
    add!(_merge_subqueries, _pushdown_predicates, _tree_rule);
    Ok(())
}
