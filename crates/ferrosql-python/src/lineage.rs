//! Column lineage graphs over `ferrosql_core::lineage`.

use ferrosql_core::ast::{Ast, Handle, NodeId};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::lineage::{Graph, Options, Query, graph_html, html_node, lineage_in};
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use super::optimizer::PySchema;
use super::{Node, handle, wrap};
use crate::api::{emit_logs, resolve};
use crate::errors::to_py;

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

/// `(name, expression, source, downstream, source_name, reference_node_name)`.
type Row<'py> = (
    String,
    Bound<'py, Node>,
    Bound<'py, Node>,
    Vec<usize>,
    String,
    String,
);
type Rows<'py> = (Vec<Row<'py>>, Vec<(String, usize)>, Vec<usize>);

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(_lineage, module)?)?;
    module.add_function(wrap_pyfunction!(_lineage_html_node, module)?)?;
    module.add_function(wrap_pyfunction!(_graph_html, module)?)
}

/// The graph of `lineage`. `copy=False` rewrites the tree of `query` itself.
#[pyfunction]
#[pyo3(signature = (column, query, schema, sources, dialect, trim_selects, copy, qualified, qualify))]
#[expect(clippy::too_many_arguments)]
fn _lineage<'py>(
    py: Python<'py>,
    column: Option<&str>,
    query: &Bound<'py, PyAny>,
    schema: &Bound<'py, PySchema>,
    sources: Vec<(String, Bound<'py, PyAny>)>,
    dialect: Option<&Bound<'py, PyAny>>,
    trim_selects: bool,
    copy: bool,
    qualified: bool,
    qualify: &Bound<'py, PyDict>,
) -> PyResult<Rows<'py>> {
    let mut options = Options::default();
    options.trim_selects = trim_selects;
    options.qualified = qualified;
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
    let trees = sources
        .iter()
        .map(|(_, source)| tree(source, dialect))
        .collect::<PyResult<Vec<_>>>()?;
    let trees: Vec<_> = sources
        .iter()
        .zip(&trees)
        .map(|((name, _), (ast, root))| (name.as_str(), Query::Tree(ast, *root)))
        .collect();
    options.sources = &trees;

    // With `copy` or SQL text the query gets a tree of its own
    let target = match query.cast::<Node>() {
        Ok(node) if !copy => handle(node)?,
        _ => {
            let (ast, root) = tree(query, dialect)?;
            Handle::new(ast, root)
        }
    };
    let dialect = resolve(dialect)?;
    let schema = schema.borrow();
    let mut schema = schema.lock(py);
    let found = target.with(&[], |tree, id, _| {
        let graph: Graph = lineage_in(column, tree.ast, id, &mut schema, &dialect, options)?;
        let handles: Vec<_> = graph
            .nodes
            .iter()
            .map(|node| (tree.handle(node.expression), tree.handle(node.source)))
            .collect();
        Ok::<_, SqlglotError>((graph, handles))
    });
    drop(schema);
    emit_logs(py)?;
    let (graph, handles) = found.map_err(|error| to_py(py, &error))?;
    let rows = graph
        .nodes
        .into_iter()
        .zip(handles)
        .map(|(node, (expression, source))| {
            Ok((
                node.name,
                wrap(py, &expression)?,
                wrap(py, &source)?,
                node.downstream,
                node.source_name,
                node.reference_node_name,
            ))
        })
        .collect::<PyResult<_>>()?;
    Ok((rows, graph.roots, graph.finished))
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
