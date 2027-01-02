//! Column lineage graphs over `ferrosql_core::lineage`, with lazy Python AST wrapping.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ferrosql_core::ast::{Ast, Handle, NodeId};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::lineage::{
    Options, Query, graph_html, html_node, lineage_deferred, lineage_in, trim_source,
};
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::PyTypeError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use super::optimizer::{PySchema, with_schema};
use super::{Node, handle, wrap};
use crate::api::{emit_logs, resolve};
use crate::errors::to_py;

/// The trees of one graph. `trim_selects` copies the query at every step, so a graph over a tree
/// of its own makes the copies only when `expression` or `source` is first read. These are the only
/// ways to the tree, and all the copies are made then, so nothing can tell that they were late.
enum TreeStore {
    Owned(Ast, Vec<[NodeId; 2]>),
    Shared(Vec<[Handle; 2]>),
}

struct Trees {
    store: TreeStore,
    /// The nodes whose `source` is still the whole query.
    pending: Vec<usize>,
}

impl Trees {
    fn trim(&mut self) -> Result<(), SqlglotError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        match &mut self.store {
            TreeStore::Owned(ast, nodes) => {
                for i in self.pending.drain(..) {
                    let pair = nodes[i];
                    let source = trim_source(ast, pair[1], pair[0])?;
                    nodes[i][1] = source;
                }
            }
            TreeStore::Shared(nodes) => {
                let Some(&first) = self.pending.first() else {
                    return Ok(());
                };
                let pairs: Vec<Handle> = self
                    .pending
                    .iter()
                    .flat_map(|&i| nodes[i].clone())
                    .collect();
                let sources = nodes[first][0].with(&pairs, |tree, _, ids| {
                    let pairs = ids.as_chunks::<2>().0.iter();
                    pairs
                        .map(|pair| {
                            trim_source(tree.ast, pair[1], pair[0])
                                .map(|source| tree.handle(source))
                        })
                        .collect::<Result<Vec<_>, _>>()
                })?;
                for (node, source) in self.pending.drain(..).zip(sources) {
                    nodes[node][1] = source;
                }
            }
        }
        Ok(())
    }

    fn handle_of(&mut self, node: usize, side: usize) -> Result<Handle, SqlglotError> {
        self.trim()?;
        if matches!(self.store, TreeStore::Owned(..)) {
            let placeholder = TreeStore::Shared(Vec::new());
            let TreeStore::Owned(ast, nodes) = std::mem::replace(&mut self.store, placeholder)
            else {
                return Err(SqlglotError::Value("lineage tree missing".to_owned()));
            };
            let shared = if let Some(first) = nodes.first() {
                Handle::new(ast, first[0]).with(&[], |tree, _, _| {
                    nodes
                        .iter()
                        .map(|pair| [tree.handle(pair[0]), tree.handle(pair[1])])
                        .collect::<Vec<_>>()
                })
            } else {
                Vec::new()
            };
            self.store = TreeStore::Shared(shared);
        }
        match &self.store {
            TreeStore::Shared(nodes) => Ok(nodes[node][side].clone()),
            TreeStore::Owned(..) => Err(SqlglotError::Value("lineage tree missing".to_owned())),
        }
    }
}

enum LazyAst {
    Ready(Py<PyAny>),
    /// A node of the graph, and 0 for its `expression` or 1 for its `source`.
    Lazy(Arc<Mutex<Trees>>, usize, usize, OnceLock<Py<Node>>),
}

impl LazyAst {
    fn get(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self {
            Self::Ready(obj) => Ok(obj.clone_ref(py)),
            Self::Lazy(trees, node, side, cell) => {
                if let Some(obj) = cell.get() {
                    return Ok(obj.clone_ref(py).into_any());
                }
                let found = {
                    let mut trees = trees.lock().unwrap_or_else(PoisonError::into_inner);
                    trees.handle_of(*node, *side)
                };
                let built = wrap(py, &found.map_err(|error| to_py(py, &error))?)?.unbind();
                let _ = cell.set(built.clone_ref(py));
                Ok(cell.get().unwrap_or(&built).clone_ref(py).into_any())
            }
        }
    }
}

/// A column lineage node whose `expression`, `source`, and `payload` Python objects are built
/// lazily on first access.
#[pyclass(name = "Node", frozen, module = "ferrosql.lineage")]
pub struct LineageNode {
    #[pyo3(get)]
    name: String,
    expression: LazyAst,
    source: LazyAst,
    downstream: OnceLock<Py<PyList>>,
    #[pyo3(get)]
    source_name: String,
    #[pyo3(get)]
    reference_node_name: String,
    payload: OnceLock<Py<PyDict>>,
}

impl LineageNode {
    fn new_lazy(
        name: String,
        trees: &Arc<Mutex<Trees>>,
        node: usize,
        source_name: String,
        reference_node_name: String,
    ) -> Self {
        Self {
            name,
            expression: LazyAst::Lazy(trees.clone(), node, 0, OnceLock::new()),
            source: LazyAst::Lazy(trees.clone(), node, 1, OnceLock::new()),
            downstream: OnceLock::new(),
            source_name,
            reference_node_name,
            payload: OnceLock::new(),
        }
    }

    fn downstream_list(&self, py: Python<'_>) -> Py<PyList> {
        if let Some(list) = self.downstream.get() {
            return list.clone_ref(py);
        }
        let list = PyList::empty(py).unbind();
        let _ = self.downstream.set(list.clone_ref(py));
        self.downstream.get().unwrap_or(&list).clone_ref(py)
    }

    fn payload_dict(&self, py: Python<'_>) -> Py<PyDict> {
        if let Some(dict) = self.payload.get() {
            return dict.clone_ref(py);
        }
        let dict = PyDict::new(py).unbind();
        let _ = self.payload.set(dict.clone_ref(py));
        self.payload.get().unwrap_or(&dict).clone_ref(py)
    }
}

#[pymethods]
impl LineageNode {
    #[new]
    #[pyo3(signature = (name, expression, source, downstream=None, source_name="", reference_node_name="", payload=None))]
    #[expect(clippy::too_many_arguments)]
    fn py_new(
        _py: Python<'_>,
        name: String,
        expression: Py<PyAny>,
        source: Py<PyAny>,
        downstream: Option<&Bound<'_, PyAny>>,
        source_name: &str,
        reference_node_name: &str,
        payload: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let downstream_cell = OnceLock::new();
        if let Some(list) = downstream {
            let _ = downstream_cell.set(list.cast::<PyList>()?.clone().unbind());
        }
        let cell = OnceLock::new();
        if let Some(dict) = payload {
            let _ = cell.set(dict.clone().unbind());
        }
        Ok(Self {
            name,
            expression: LazyAst::Ready(expression),
            source: LazyAst::Ready(source),
            downstream: downstream_cell,
            source_name: source_name.to_owned(),
            reference_node_name: reference_node_name.to_owned(),
            payload: cell,
        })
    }

    #[getter]
    fn downstream(&self, py: Python<'_>) -> Py<PyList> {
        self.downstream_list(py)
    }

    #[getter]
    fn expression(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.expression.get(py)
    }

    #[getter]
    fn source(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.source.get(py)
    }

    #[getter]
    fn payload(&self, py: Python<'_>) -> Py<PyDict> {
        self.payload_dict(py)
    }

    // py: lineage.py::Node.walk
    fn walk<'py>(slf: PyRef<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let mut visited = std::collections::HashSet::<usize>::new();
        let mut stack: Vec<Py<LineageNode>> = vec![slf.into_pyobject(py)?.unbind()];
        let out = PyList::empty(py);
        while let Some(node) = stack.pop() {
            let ptr = node.as_ptr() as usize;
            if !visited.insert(ptr) {
                continue;
            }
            if let Some(children) = node.borrow(py).downstream.get() {
                let children = children.bind(py);
                let len = children.len();
                for i in (0..len).rev() {
                    if let Ok(child) = children.get_item(i)?.cast_into::<LineageNode>() {
                        stack.push(child.unbind());
                    }
                }
            }
            out.append(node)?;
        }
        out.call_method0(intern!(py, "__iter__"))
    }

    // py: lineage.py::Node.to_html
    #[pyo3(signature = (dialect=None, **opts))]
    fn to_html<'py>(
        slf: PyRef<'py, Self>,
        dialect: Option<&Bound<'py, PyAny>>,
        opts: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let nodes_dict = PyDict::new(py);
        let edges = PyList::empty(py);
        for item in Self::walk(slf)?.try_iter()? {
            let node = item?.cast_into::<LineageNode>()?;
            let node_id = node.as_ptr() as usize;
            let (name, expr, src, downstream) = {
                let borrowed = node.borrow();
                (
                    borrowed.name.clone(),
                    borrowed.expression.get(py)?,
                    borrowed.source.get(py)?,
                    borrowed.downstream.get().map(|l| l.clone_ref(py)),
                )
            };
            let expr_bound = expr.bind(py).cast::<Node>()?;
            let src_bound = src.bind(py).cast::<Node>()?;
            let (label, title, group) = _lineage_html_node(&name, expr_bound, src_bound, dialect)?;
            let entry = PyDict::new(py);
            entry.set_item("id", node_id)?;
            entry.set_item("label", label)?;
            entry.set_item("title", title)?;
            entry.set_item("group", group)?;
            nodes_dict.set_item(node_id, entry)?;
            if let Some(downstream) = downstream {
                for child in downstream.bind(py).iter() {
                    let edge = PyDict::new(py);
                    edge.set_item("from", node_id)?;
                    edge.set_item("to", child.as_ptr() as usize)?;
                    edges.append(edge)?;
                }
            }
        }
        let graph_html_cls = py.import("ferrosql.lineage")?.getattr("GraphHTML")?;
        graph_html_cls.call((nodes_dict, edges), opts)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = other.cast::<LineageNode>() else {
            return Ok(false);
        };
        let other = other.borrow();
        if self.name != other.name
            || self.source_name != other.source_name
            || self.reference_node_name != other.reference_node_name
        {
            return Ok(false);
        }
        let eq = |a: &Bound<'_, PyAny>, b: &Bound<'_, PyAny>| a.eq(b);
        Ok(eq(
            self.expression.get(py)?.bind(py),
            other.expression.get(py)?.bind(py),
        )? && eq(
            self.source.get(py)?.bind(py),
            other.source.get(py)?.bind(py),
        )? && eq(
            self.downstream_list(py).bind(py),
            other.downstream_list(py).bind(py),
        )? && eq(
            self.payload_dict(py).bind(py),
            other.payload_dict(py).bind(py),
        )?)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let expr = self.expression.get(py)?;
        let src = self.source.get(py)?;
        Ok(format!(
            "Node(name={:?}, expression={}, source={}, downstream={}, source_name={:?}, reference_node_name={:?}, payload={})",
            self.name,
            expr.bind(py).repr()?,
            src.bind(py).repr()?,
            self.downstream_list(py).bind(py).repr()?,
            self.source_name,
            self.reference_node_name,
            self.payload_dict(py).bind(py).repr()?,
        ))
    }
}

/// A tree of its own for a query given as SQL or as a node.
pub(crate) fn tree(
    query: &Bound<'_, PyAny>,
    dialect: Option<&Bound<'_, PyAny>>,
) -> PyResult<(Ast, NodeId)> {
    if let Ok(node) = query.cast::<Node>() {
        return Ok(handle(node)?.with(&[], |tree, id, _| {
            let mut ast = Ast::new();
            let root = ast.copy_from(tree.ast, id);
            (ast, root)
        }));
    }
    let sql: String = query.extract()?;
    resolve(dialect)?
        .parse_one(&sql, ParserOptions::default())
        .map_err(|error| to_py(query.py(), &error))
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("_LineageNode", module.py().get_type::<LineageNode>())?;
    module.add_function(wrap_pyfunction!(_lineage, module)?)?;
    module.add_function(wrap_pyfunction!(_lineage_html_node, module)?)?;
    module.add_function(wrap_pyfunction!(_graph_html, module)?)
}

/// The graph of `lineage`, returning a lazy `Node` (or `{name: Node}` when `column` is `None`).
/// `copy=False` rewrites the tree of `query` itself.
#[pyfunction]
#[pyo3(signature = (column, query, schema, sources, dialect, trim_selects, copy, qualified, on_node, qualify))]
#[expect(clippy::too_many_arguments)]
fn _lineage<'py>(
    py: Python<'py>,
    column: Option<&str>,
    query: &Bound<'py, PyAny>,
    schema: &Bound<'py, PyAny>,
    sources: Vec<(String, Bound<'py, PyAny>)>,
    dialect: Option<&Bound<'py, PyAny>>,
    trim_selects: bool,
    copy: bool,
    qualified: bool,
    on_node: Option<&Bound<'py, PyAny>>,
    qualify: &Bound<'py, PyDict>,
) -> PyResult<Py<PyAny>> {
    let mut options = Options::default();
    options.trim_selects = trim_selects;
    options.qualified = qualified;
    if !qualify.is_empty() {
        for (key, value) in qualify {
            let flags = &mut options.qualify;
            let flag = match key.extract::<&str>()? {
                "validate_qualify_columns" => &mut flags.validate_qualify_columns,
                "identify" => &mut flags.identify,
                "isolate_tables" => &mut flags.isolate_tables,
                "qualify_columns" => &mut flags.qualify_columns,
                "quote_identifiers" => &mut flags.quote_identifiers,
                "expand_stars" => &mut flags.columns.expand_stars,
                key => return Err(PyTypeError::new_err(format!("lineage(): unknown {key}="))),
            };
            *flag = value.is_truthy()?;
        }
    }
    let source_trees = sources
        .iter()
        .map(|(_, source)| tree(source, dialect))
        .collect::<PyResult<Vec<_>>>()?;
    let source_names: Vec<&str> = sources.iter().map(|(name, _)| name.as_str()).collect();
    let trees: Vec<_> = sources
        .iter()
        .zip(&source_trees)
        .map(|((name, _), (ast, root))| (name.as_str(), Query::Tree(ast, *root)))
        .collect();
    options.sources = &trees;

    let resolved_dialect = resolve(dialect)?;
    let (graph, trees) = match query.cast::<Node>() {
        Ok(node) if !copy => {
            let ensured;
            let schema_bound: &Bound<'py, PyAny> = if schema.cast::<PySchema>().is_ok() {
                schema
            } else {
                let kwargs = PyDict::new(py);
                kwargs.set_item("dialect", dialect)?;
                ensured = py
                    .import("ferrosql.schema")?
                    .getattr("ensure_schema")?
                    .call((schema,), Some(&kwargs))?;
                &ensured
            };
            let target = handle(node)?;
            let found = with_schema(schema_bound, false, |schema| {
                Ok(target.with(&[], |tree, id, _| {
                    let graph =
                        lineage_in(column, tree.ast, id, schema, &resolved_dialect, options)?;
                    let nodes = graph
                        .nodes
                        .iter()
                        .map(|node| [tree.handle(node.expression), tree.handle(node.source)])
                        .collect();
                    Ok::<_, SqlglotError>((
                        graph,
                        Trees {
                            store: TreeStore::Shared(nodes),
                            pending: Vec::new(),
                        },
                    ))
                }))
            })?;
            emit_logs(py)?;
            found.map_err(|error| to_py(py, &error))?
        }
        _ => {
            let (mut ast, root) = tree(query, dialect)?;
            let fast_schema = if schema.cast::<PySchema>().is_err() {
                let need_types = resolved_dialect.supports_struct_star_expansion
                    || resolved_dialect.annotate_all_scopes;
                super::schema_ingest::schema_from_pydict_for_ast(
                    schema,
                    &ast,
                    root,
                    &source_trees,
                    &source_names,
                    &resolved_dialect,
                    need_types,
                )?
            } else {
                None
            };
            let found = if let Some(mut fast_schema) = fast_schema {
                lineage_deferred(
                    column,
                    &mut ast,
                    root,
                    &mut fast_schema,
                    &resolved_dialect,
                    options,
                )
            } else if schema.cast::<PySchema>().is_ok() {
                with_schema(schema, false, |s| {
                    Ok(lineage_deferred(
                        column,
                        &mut ast,
                        root,
                        s,
                        &resolved_dialect,
                        options,
                    ))
                })?
            } else {
                let kwargs = PyDict::new(py);
                kwargs.set_item("dialect", dialect)?;
                let ensured = py
                    .import("ferrosql.schema")?
                    .getattr("ensure_schema")?
                    .call((schema,), Some(&kwargs))?;
                with_schema(&ensured, false, |s| {
                    Ok(lineage_deferred(
                        column,
                        &mut ast,
                        root,
                        s,
                        &resolved_dialect,
                        options,
                    ))
                })?
            };
            emit_logs(py)?;
            let (graph, pending) = found.map_err(|error| to_py(py, &error))?;
            let nodes = graph
                .nodes
                .iter()
                .map(|node| [node.expression, node.source])
                .collect();
            (
                graph,
                Trees {
                    store: TreeStore::Owned(ast, nodes),
                    pending,
                },
            )
        }
    };
    let trees = Arc::new(Mutex::new(trees));

    let mut nodes: Vec<Py<LineageNode>> = Vec::with_capacity(graph.nodes.len());
    let mut downstream_idx: Vec<Vec<usize>> = Vec::with_capacity(graph.nodes.len());
    for (i, node) in graph.nodes.into_iter().enumerate() {
        downstream_idx.push(node.downstream);
        nodes.push(Py::new(
            py,
            LineageNode::new_lazy(
                node.name,
                &trees,
                i,
                node.source_name,
                node.reference_node_name,
            ),
        )?);
    }
    for (node, children) in nodes.iter().zip(downstream_idx) {
        if !children.is_empty() {
            let list = node.borrow(py).downstream_list(py);
            let list = list.bind(py);
            for idx in children {
                list.append(nodes[idx].clone_ref(py))?;
            }
        }
    }
    if let Some(callback) = on_node.filter(|cb| cb.is_truthy().unwrap_or(false)) {
        for idx in graph.finished {
            callback.call1((nodes[idx].clone_ref(py),))?;
        }
    }
    if column.is_some() {
        Ok(nodes[graph.roots[0].1].clone_ref(py).into_any())
    } else {
        let out = PyDict::new(py);
        for (name, idx) in graph.roots {
            out.set_item(name, nodes[idx].clone_ref(py))?;
        }
        Ok(out.into_any().unbind())
    }
}

#[pyfunction]
fn _lineage_html_node(
    name: &str,
    expression: &Bound<'_, Node>,
    source: &Bound<'_, Node>,
    dialect: Option<&Bound<'_, PyAny>>,
) -> PyResult<(String, String, u8)> {
    let py = expression.py();
    let dialect = resolve(dialect)?;
    let expression = handle(expression)?;
    let found = handle(source)?.with(&[expression], |tree, source, ids| {
        html_node(tree.ast, name, ids[0], source, &dialect)
    });
    emit_logs(py)?;
    found.map_err(|error| to_py(py, &error))
}

#[pyfunction]
fn _graph_html(nodes: &str, edges: &str, options: &str, imports: bool) -> String {
    graph_html(nodes, edges, options, imports)
}
