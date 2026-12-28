//! `ferrosql.AnalysisSchema` and the lineage and query block functions over
//! `ferrosql_core::{partial_lineage, join_lineage, blocks}`.

use std::sync::Arc;

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::batch::{Outcome, parallel};
use ferrosql_core::blocks::{self, JoinKind, QueryBlocks, RelationKind};
use ferrosql_core::check::{self, check};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::facts::{PredicateColumn, TableRef};
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::join_lineage::{JoinedColumn, join_lineage};
use ferrosql_core::output_schema::{OutputSchema, output_schema};
use ferrosql_core::partial_lineage::{
    LineageOptions, NamedTables, PartialLineage, SourceColumn, TableSchema, Unresolved,
    partial_lineage_of_with, partial_lineage_with,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedStr;
use pyo3::types::{PyDict, PyList, PyTuple};
use pyo3::{IntoPyObjectExt, create_exception};

use crate::api::{emit_logs, resolve};
use crate::batch::item;
use crate::check::{diagnostics, tables_of};
use crate::errors::to_py;
use crate::expressions::Node;
use crate::expressions::lineage::tree;
use crate::facts::facts;
use crate::output_schema::schema_dict;

create_exception!(ferrosql, NotPhysical, PyValueError);

fn tuple<'py, T: IntoPyObject<'py>>(
    py: Python<'py>,
    items: impl IntoIterator<Item = T>,
) -> PyResult<Py<PyTuple>> {
    let items = items.into_iter().map(|item| item.into_bound_py_any(py));
    Ok(PyTuple::new(py, items.collect::<PyResult<Vec<_>>>()?)?.unbind())
}

fn each<'py, S, T: IntoPyObject<'py>>(
    py: Python<'py>,
    items: &[S],
    convert: impl Fn(&S) -> PyResult<T>,
) -> PyResult<Py<PyTuple>> {
    let items = items.iter().map(convert);
    tuple(py, items.collect::<PyResult<Vec<_>>>()?)
}

/// A column of a physical table.
#[pyclass(name = "SourceColumn", frozen, eq, hash, module = "ferrosql")]
#[derive(Clone, PartialEq, Eq, Hash)]
struct PySource(SourceColumn);

#[pymethods]
impl PySource {
    #[getter]
    fn catalog(&self) -> Option<&str> {
        self.0.catalog.as_deref()
    }

    #[getter]
    fn db(&self) -> Option<&str> {
        self.0.db.as_deref()
    }

    #[getter]
    fn table(&self) -> &str {
        &self.0.table
    }

    #[getter]
    fn column(&self) -> &str {
        &self.0.column
    }

    #[getter]
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.0.fields)
    }

    fn __str__(&self) -> String {
        self.0.to_string()
    }

    fn __repr__(&self) -> String {
        format!("SourceColumn('{}')", self.0)
    }
}

fn sources(py: Python<'_>, found: &[SourceColumn]) -> PyResult<Py<PyTuple>> {
    tuple(py, found.iter().cloned().map(PySource))
}

/// Why a source is not known. `str()` is the message.
#[pyclass(name = "Unresolved", frozen, get_all, module = "ferrosql")]
struct PyUnresolved {
    kind: &'static str,
    message: String,
    column: Option<String>,
    table: Option<String>,
    candidates: Py<PyTuple>,
    sources: Py<PyTuple>,
    projection: Option<usize>,
}

#[pymethods]
impl PyUnresolved {
    fn __str__(&self) -> &str {
        &self.message
    }

    fn __repr__(&self) -> String {
        format!(
            "Unresolved(kind='{}', message={:?})",
            self.kind, self.message
        )
    }
}

fn gaps(py: Python<'_>, found: &[Unresolved]) -> PyResult<Py<PyTuple>> {
    each(py, found, |gap| {
        let mut out = PyUnresolved {
            kind: "other",
            message: gap.to_string(),
            column: None,
            table: None,
            candidates: PyTuple::empty(py).unbind(),
            sources: PyTuple::empty(py).unbind(),
            projection: None,
        };
        match gap {
            Unresolved::Ambiguous { column, candidates } => {
                out.kind = "ambiguous";
                out.column = Some(column.clone());
                out.candidates = tuple(py, candidates)?;
            }
            Unresolved::LateralAlias {
                column,
                candidates,
                projection,
                sources: found,
            } => {
                out.kind = "lateral_alias";
                out.column = Some(column.clone());
                out.candidates = tuple(py, candidates)?;
                out.sources = sources(py, found)?;
                out.projection = Some(*projection);
            }
            Unresolved::UnknownColumn { column } => {
                out.kind = "unknown_column";
                out.column = Some(column.clone());
            }
            Unresolved::AllColumns { table } => {
                out.kind = "all_columns";
                out.table = Some(table.clone());
            }
            Unresolved::Unsupported { .. } => out.kind = "unsupported",
            _ => {}
        }
        Py::new(py, out)
    })
}

/// The tree a result's nodes are in.
#[derive(Clone)]
enum Owner {
    Lineage(Arc<PartialLineage>, Arc<Dialect>),
    /// The blocks and the number of the block.
    Blocks(Arc<QueryBlocks>, Arc<Dialect>, usize),
}

/// A part of the analyzed query, written only when asked for.
#[pyclass(frozen, module = "ferrosql")]
struct SqlPart {
    owner: Owner,
    node: NodeId,
}

#[pymethods]
impl SqlPart {
    /// In the dialect of the schema, with the names as the analysis normalized them.
    #[getter]
    fn sql(&self, py: Python<'_>) -> PyResult<String> {
        let (ast, dialect) = match &self.owner {
            Owner::Lineage(found, dialect) => (&found.graph.ast, dialect),
            Owner::Blocks(found, dialect, _) => (&found.ast, dialect),
        };
        let written = py.detach(|| {
            let mut copy = Ast::new();
            let root = copy.copy_from(ast, self.node);
            dialect.generate_in_place(&mut copy, root, GeneratorOptions::default())
        });
        emit_logs(py)?;
        written.map_err(|error| to_py(py, &error))
    }

    /// The expression over physical columns; `name` gives the text of each. Raises `NotPhysical`
    /// unless every column is a plain rename of exactly one. Only for parts of `query_blocks`.
    fn render_physical(&self, name: &Bound<'_, PyAny>) -> PyResult<String> {
        let Owner::Blocks(found, _, block) = &self.owner else {
            return Err(NotPhysical::new_err(
                "only parts of query_blocks can be rendered",
            ));
        };
        let mut raised = None;
        let written = blocks::render_physical(found, *block, self.node, |column| {
            if raised.is_some() {
                return None;
            }
            let answer = name.call1((PySource(column.clone()),));
            let answer = answer.and_then(|answer| answer.extract::<Option<String>>());
            answer.unwrap_or_else(|error| {
                raised = Some(error);
                None
            })
        });
        match raised {
            Some(error) => Err(error),
            None => written.map_err(|error| NotPhysical::new_err(error.to_string())),
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!("SqlPart({:?})", self.sql(py)?))
    }
}

fn part(py: Python<'_>, owner: &Owner, node: NodeId) -> PyResult<Py<SqlPart>> {
    let owner = owner.clone();
    Py::new(py, SqlPart { owner, node })
}

#[pyclass(name = "OutputColumn", frozen, get_all, module = "ferrosql")]
struct PyOutputColumn {
    name: String,
    node: usize,
    sources: Py<PyTuple>,
    unresolved: Py<PyTuple>,
    complete: bool,
}

#[pyclass(frozen, get_all, module = "ferrosql")]
struct LineageNode {
    name: String,
    expression: Py<SqlPart>,
    source: Py<SqlPart>,
    downstream: Py<PyTuple>,
    source_name: String,
    reference_node_name: String,
}

#[pyclass(name = "PartialLineage", frozen, get_all, module = "ferrosql")]
struct PyPartialLineage {
    columns: Py<PyTuple>,
    nodes: Py<PyTuple>,
}

fn lineage_to_py<'py>(
    py: Python<'py>,
    found: PartialLineage,
    dialect: &Arc<Dialect>,
) -> PyResult<Bound<'py, PyAny>> {
    let found = Arc::new(found);
    let owner = Owner::Lineage(Arc::clone(&found), Arc::clone(dialect));
    let columns = each(py, &found.columns, |column| {
        Py::new(
            py,
            PyOutputColumn {
                name: column.name.clone(),
                node: column.node,
                sources: sources(py, &column.sources)?,
                unresolved: gaps(py, &column.unresolved)?,
                complete: column.is_complete(),
            },
        )
    })?;
    let nodes = each(py, &found.graph.nodes, |node| {
        Py::new(
            py,
            LineageNode {
                name: node.name.clone(),
                expression: part(py, &owner, node.expression)?,
                source: part(py, &owner, node.source)?,
                downstream: tuple(py, &node.downstream)?,
                source_name: node.source_name.clone(),
                reference_node_name: node.reference_node_name.clone(),
            },
        )
    })?;
    PyPartialLineage { columns, nodes }.into_bound_py_any(py)
}

type Table<'a> = (&'a Option<String>, &'a Option<String>, &'a str);

fn table(table: &TableRef) -> Table<'_> {
    (&table.catalog, &table.db, &table.name)
}

#[pyclass(name = "JoinedColumn", frozen, get_all, module = "ferrosql")]
struct PyJoinedColumn {
    table: (Option<String>, Option<String>, String),
    column: String,
    sources: Py<PyTuple>,
    unresolved: Py<PyTuple>,
    cyclic: bool,
    complete: bool,
}

fn joined_to_py<'py>(py: Python<'py>, found: Vec<JoinedColumn>) -> PyResult<Bound<'py, PyAny>> {
    let columns = found.into_iter().map(|column| {
        let complete = column.is_complete();
        Py::new(
            py,
            PyJoinedColumn {
                sources: sources(py, &column.sources)?,
                unresolved: gaps(py, &column.unresolved)?,
                table: (column.table.catalog, column.table.db, column.table.name),
                column: column.column,
                cyclic: column.cyclic,
                complete,
            },
        )
    });
    Ok(PyList::new(py, columns.collect::<PyResult<Vec<_>>>()?)?.into_any())
}

#[pyclass(name = "PredicateColumn", frozen, get_all, module = "ferrosql")]
struct PyPredicateColumn {
    name: String,
    sources: Py<PyTuple>,
    unresolved: Py<PyTuple>,
    /// `None` for a key of `USING`.
    direct: Option<bool>,
}

fn predicate_column(
    py: Python<'_>,
    column: &PredicateColumn,
    direct: Option<bool>,
) -> PyResult<Py<PyPredicateColumn>> {
    Py::new(
        py,
        PyPredicateColumn {
            name: column.name.clone(),
            sources: sources(py, &column.sources)?,
            unresolved: gaps(py, &column.unresolved)?,
            direct,
        },
    )
}

#[pyclass(name = "Condition", frozen, get_all, module = "ferrosql")]
struct PyCondition {
    expression: Py<SqlPart>,
    relations: Py<PyTuple>,
    columns: Py<PyTuple>,
    complete: bool,
}

#[pyclass(name = "BlockRelation", frozen, get_all, module = "ferrosql")]
struct PyRelation {
    alias: String,
    expression: Py<SqlPart>,
    kind: &'static str,
    tables: Py<PyTuple>,
    complete: bool,
}

#[pyclass(name = "Join", frozen, get_all, module = "ferrosql")]
struct PyJoin {
    kind: &'static str,
    expression: Py<SqlPart>,
    relation: Option<usize>,
    on: Py<PyTuple>,
    using: Py<PyTuple>,
}

#[pyclass(name = "Projection", frozen, get_all, module = "ferrosql")]
struct PyProjection {
    name: String,
    expression: Py<SqlPart>,
    aggregate: bool,
    subquery: bool,
}

#[pyclass(name = "Block", frozen, get_all, module = "ferrosql")]
struct PyBlock {
    expression: Py<SqlPart>,
    name: Option<String>,
    is_root: bool,
    parent: Option<usize>,
    set_branch: Option<usize>,
    relations: Py<PyTuple>,
    joins: Py<PyTuple>,
    #[pyo3(name = "where")]
    where_: Py<PyTuple>,
    having: Py<PyTuple>,
    qualify: Py<PyTuple>,
    group_by: Py<PyTuple>,
    grouping_sets: bool,
    projections: Py<PyTuple>,
    distinct: bool,
    limit: Option<Py<SqlPart>>,
    has_windows: bool,
    lateral_views: bool,
    pivot: bool,
    unresolved: Py<PyTuple>,
}

#[pyclass(name = "QueryBlocks", frozen, get_all, module = "ferrosql")]
struct PyQueryBlocks {
    blocks: Py<PyTuple>,
    left_out: Py<PyTuple>,
    incomplete: Py<PyTuple>,
}

fn block_to_py(py: Python<'_>, owner: &Owner, block: &blocks::Block) -> PyResult<Py<PyBlock>> {
    let part = |node| part(py, owner, node);
    let conditions = |found: &[blocks::Condition]| {
        each(py, found, |condition| {
            let columns = each(py, &condition.columns, |c| {
                predicate_column(py, &c.column, Some(c.direct))
            })?;
            Py::new(
                py,
                PyCondition {
                    expression: part(condition.node)?,
                    relations: tuple(py, &condition.relations)?,
                    columns,
                    complete: condition.complete,
                },
            )
        })
    };
    let relations = each(py, &block.relations, |relation| {
        Py::new(
            py,
            PyRelation {
                alias: relation.alias.clone(),
                expression: part(relation.node)?,
                kind: match relation.kind {
                    RelationKind::Table => "table",
                    RelationKind::Cte => "cte",
                    RelationKind::Derived => "derived",
                    _ => "other",
                },
                tables: each(py, &relation.tables, |t| table(t).into_bound_py_any(py))?,
                complete: relation.complete,
            },
        )
    })?;
    let joins = each(py, &block.joins, |join| {
        Py::new(
            py,
            PyJoin {
                kind: match join.kind {
                    JoinKind::Inner => "inner",
                    JoinKind::Left => "left",
                    JoinKind::Right => "right",
                    JoinKind::Full => "full",
                    JoinKind::Cross => "cross",
                    JoinKind::Semi => "semi",
                    JoinKind::Anti => "anti",
                    _ => "other",
                },
                expression: part(join.node)?,
                relation: join.relation,
                on: conditions(&join.on)?,
                using: each(py, &join.using, |c| predicate_column(py, c, None))?,
            },
        )
    })?;
    let projections = each(py, &block.projections, |projection| {
        Py::new(
            py,
            PyProjection {
                name: projection.name.clone(),
                expression: part(projection.node)?,
                aggregate: projection.aggregate,
                subquery: projection.subquery,
            },
        )
    })?;
    Py::new(
        py,
        PyBlock {
            expression: part(block.node)?,
            name: block.name.clone(),
            is_root: block.is_root,
            parent: block.parent,
            set_branch: block.set_branch,
            relations,
            joins,
            where_: conditions(&block.where_)?,
            having: conditions(&block.having)?,
            qualify: conditions(&block.qualify)?,
            group_by: each(py, &block.group_by, |&node| part(node))?,
            grouping_sets: block.grouping_sets,
            projections,
            distinct: block.distinct,
            limit: block.limit.map(part).transpose()?,
            has_windows: block.has_windows,
            lateral_views: block.lateral_views,
            pivot: block.pivot,
            unresolved: gaps(py, &block.unresolved)?,
        },
    )
}

fn blocks_to_py<'py>(
    py: Python<'py>,
    found: QueryBlocks,
    dialect: &Arc<Dialect>,
) -> PyResult<Bound<'py, PyAny>> {
    let found = Arc::new(found);
    let owner = |block| Owner::Blocks(Arc::clone(&found), Arc::clone(dialect), block);
    let blocks = found.blocks.iter().enumerate();
    let blocks = blocks.map(|(number, block)| block_to_py(py, &owner(number), block));
    let blocks = tuple(py, blocks.collect::<PyResult<Vec<_>>>()?)?;
    // No block to render them in
    let left_out = owner(usize::MAX);
    PyQueryBlocks {
        blocks,
        left_out: each(py, &found.left_out, |&node| part(py, &left_out, node))?,
        incomplete: tuple(py, found.incomplete.iter().map(ToString::to_string))?,
    }
    .into_bound_py_any(py)
}

/// A query given as SQL, or a statement already parsed.
enum Input {
    Sql(PyBackedStr),
    Tree(Ast, NodeId),
}

fn input(query: &Bound<'_, PyAny>, dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Input> {
    Ok(match query.cast::<Node>() {
        Ok(_) => {
            let (ast, root) = tree(query, dialect)?;
            Input::Tree(ast, root)
        }
        Err(_) => Input::Sql(query.extract()?),
    })
}

/// Tables loaded once, for any number of calls. The names are those of `check`: table name to its
/// column names, a `dict` of them to their types, or `None` if they are not known. The tables in
/// `incomplete` may have more. Queries are read in `dialect`.
#[pyclass(frozen, module = "ferrosql")]
struct AnalysisSchema {
    dialect: Arc<Dialect>,
    /// The dialect as given, to copy a parsed query with.
    given: Option<Py<PyAny>>,
    tables: NamedTables,
    names: Vec<String>,
}

impl AnalysisSchema {
    fn lookup(&self) -> impl Fn(Option<&str>, Option<&str>, &str) -> Option<TableSchema> + '_ {
        |catalog, db, name| self.tables.get(catalog, db, name)
    }

    fn input(&self, query: &Bound<'_, PyAny>) -> PyResult<Input> {
        let dialect = self.given.as_ref().map(|d| d.bind(query.py()));
        input(query, dialect)
    }

    fn inputs(&self, queries: &[Bound<'_, PyAny>]) -> PyResult<Vec<Input>> {
        queries.iter().map(|query| self.input(query)).collect()
    }

    /// `run` without the GIL.
    fn one<'py, T: Send>(
        &self,
        py: Python<'py>,
        run: impl FnOnce() -> Result<T, SqlglotError> + Send,
        convert: impl FnOnce(T) -> PyResult<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let found = py.detach(|| Outcome::of(run)).into_result();
        match found {
            Ok(found) => item(py, Ok(found), false, convert),
            Err(error) => item(py, Err(&error), false, convert),
        }
    }

    /// `run` of every input on all cores without the GIL; a result or an exception for each.
    fn many<'py, I: Sync, T: Send>(
        &self,
        py: Python<'py>,
        inputs: &[I],
        threads: usize,
        return_errors: bool,
        run: impl Fn(&I) -> Result<T, SqlglotError> + Sync,
        convert: impl Fn(T) -> PyResult<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        // Overrides of a custom dialect call into Python, in order
        let threads = match self.dialect.user {
            Some(_) => 1,
            None => threads,
        };
        let outcomes = py.detach(|| parallel(inputs, threads, |input| Outcome::of(|| run(input))));
        let items = outcomes
            .into_iter()
            .map(|outcome| match outcome.into_result() {
                Ok(found) => item(py, Ok(found), return_errors, &convert),
                Err(error) => item(py, Err(&error), return_errors, &convert),
            });
        PyList::new(py, items.collect::<PyResult<Vec<_>>>()?)
    }

    fn lineage_of(
        &self,
        input: &Input,
        options: LineageOptions,
    ) -> Result<PartialLineage, SqlglotError> {
        match input {
            Input::Sql(sql) => partial_lineage_with(sql, &self.dialect, self.lookup(), options),
            Input::Tree(ast, root) => {
                partial_lineage_of_with(ast.clone(), *root, &self.dialect, self.lookup(), options)
            }
        }
    }

    fn blocks_of(
        &self,
        input: &Input,
        options: LineageOptions,
    ) -> Result<QueryBlocks, SqlglotError> {
        match input {
            Input::Sql(sql) => {
                blocks::query_blocks_with(sql, &self.dialect, self.lookup(), options)
            }
            Input::Tree(ast, root) => blocks::query_blocks_of_with(
                ast.clone(),
                *root,
                &self.dialect,
                self.lookup(),
                options,
            ),
        }
    }

    fn joined<S: AsRef<str>>(&self, scripts: &[S]) -> Result<Vec<JoinedColumn>, SqlglotError> {
        let scripts: Vec<&str> = scripts.iter().map(AsRef::as_ref).collect();
        join_lineage(&scripts, &self.dialect, self.lookup())
    }

    fn checked(&self, sql: &str) -> Vec<check::Diagnostic> {
        check(sql, &self.dialect, &self.names, self.lookup())
    }

    fn typed(&self, sql: &str) -> Result<OutputSchema, SqlglotError> {
        output_schema(sql, &self.dialect, self.lookup())
    }
}

#[pymethods]
impl AnalysisSchema {
    #[new]
    #[pyo3(signature = (tables=None, dialect=None, *, incomplete=Vec::new()))]
    fn new(
        py: Python<'_>,
        tables: Option<&Bound<'_, PyDict>>,
        dialect: Option<&Bound<'_, PyAny>>,
        incomplete: Vec<String>,
    ) -> PyResult<Self> {
        let given = dialect.map(|d| d.clone().unbind());
        let dialect = resolve(dialect)?;
        let tables = match tables {
            Some(tables) => tables_of(tables, &incomplete, true)?,
            None => Vec::new(),
        };
        Ok(py.detach(|| {
            let names = tables.iter().map(|(name, _)| name.clone()).collect();
            Self {
                tables: NamedTables::new(tables, &dialect),
                dialect: Arc::new(dialect),
                given,
                names,
            }
        }))
    }

    fn __len__(&self) -> usize {
        self.names.len()
    }

    fn check<'py>(&self, py: Python<'py>, sql: &str) -> PyResult<Bound<'py, PyAny>> {
        self.one(py, || Ok(self.checked(sql)), |found| diagnostics(py, found))
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false))]
    fn check_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<PyBackedStr>,
        threads: usize,
        return_errors: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let run = |sql: &PyBackedStr| Ok(self.checked(sql));
        self.many(py, &sqls, threads, return_errors, run, |found| {
            diagnostics(py, found)
        })
    }

    fn output_schema<'py>(&self, py: Python<'py>, sql: &str) -> PyResult<Bound<'py, PyAny>> {
        self.one(py, || self.typed(sql), |found| schema_dict(py, found))
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false))]
    fn output_schema_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<PyBackedStr>,
        threads: usize,
        return_errors: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let run = |sql: &PyBackedStr| self.typed(sql);
        self.many(py, &sqls, threads, return_errors, run, |found| {
            schema_dict(py, found)
        })
    }

    #[pyo3(signature = (sql, *, strict_shadowing=false))]
    fn partial_lineage<'py>(
        &self,
        py: Python<'py>,
        sql: &Bound<'py, PyAny>,
        strict_shadowing: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = self.input(sql)?;
        let options = LineageOptions { strict_shadowing };
        self.one(
            py,
            || self.lineage_of(&input, options),
            |found| lineage_to_py(py, found, &self.dialect),
        )
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false, strict_shadowing=false))]
    fn partial_lineage_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<Bound<'py, PyAny>>,
        threads: usize,
        return_errors: bool,
        strict_shadowing: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let inputs = self.inputs(&sqls)?;
        let options = LineageOptions { strict_shadowing };
        let run = |input: &Input| self.lineage_of(input, options);
        self.many(py, &inputs, threads, return_errors, run, |found| {
            lineage_to_py(py, found, &self.dialect)
        })
    }

    #[pyo3(signature = (sql, *, strict_shadowing=false))]
    fn query_blocks<'py>(
        &self,
        py: Python<'py>,
        sql: &Bound<'py, PyAny>,
        strict_shadowing: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = self.input(sql)?;
        let options = LineageOptions { strict_shadowing };
        self.one(
            py,
            || self.blocks_of(&input, options),
            |found| blocks_to_py(py, found, &self.dialect),
        )
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false, strict_shadowing=false))]
    fn query_blocks_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<Bound<'py, PyAny>>,
        threads: usize,
        return_errors: bool,
        strict_shadowing: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let inputs = self.inputs(&sqls)?;
        let options = LineageOptions { strict_shadowing };
        let run = |input: &Input| self.blocks_of(input, options);
        self.many(py, &inputs, threads, return_errors, run, |found| {
            blocks_to_py(py, found, &self.dialect)
        })
    }

    fn join_lineage<'py>(
        &self,
        py: Python<'py>,
        scripts: Vec<PyBackedStr>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.one(
            py,
            || self.joined(&scripts),
            |found| joined_to_py(py, found),
        )
    }

    /// One result for each list of scripts.
    #[pyo3(signature = (pipelines, *, threads=0, return_errors=false))]
    fn join_lineage_many<'py>(
        &self,
        py: Python<'py>,
        pipelines: Vec<Vec<PyBackedStr>>,
        threads: usize,
        return_errors: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let run = |scripts: &Vec<PyBackedStr>| self.joined(scripts);
        self.many(py, &pipelines, threads, return_errors, run, |found| {
            joined_to_py(py, found)
        })
    }

    #[pyo3(signature = (sql, *, redact=true, known_functions=None))]
    fn query_facts<'py>(
        &self,
        py: Python<'py>,
        sql: &str,
        redact: bool,
        known_functions: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        facts(
            py,
            sql,
            &self.dialect,
            Some(&self.tables),
            redact,
            known_functions,
        )
    }
}

/// `partial_lineage(sql, ...)` of a schema loaded for this call.
#[pyfunction]
#[pyo3(name = "partial_lineage", signature = (sql, schema=None, dialect=None, *, incomplete=Vec::new(), strict_shadowing=false))]
fn lineage_once<'py>(
    py: Python<'py>,
    sql: &Bound<'py, PyAny>,
    schema: Option<&Bound<'py, PyDict>>,
    dialect: Option<&Bound<'py, PyAny>>,
    incomplete: Vec<String>,
    strict_shadowing: bool,
) -> PyResult<Bound<'py, PyAny>> {
    AnalysisSchema::new(py, schema, dialect, incomplete)?.partial_lineage(py, sql, strict_shadowing)
}

#[pyfunction]
#[pyo3(name = "query_blocks", signature = (sql, schema=None, dialect=None, *, incomplete=Vec::new(), strict_shadowing=false))]
fn blocks_once<'py>(
    py: Python<'py>,
    sql: &Bound<'py, PyAny>,
    schema: Option<&Bound<'py, PyDict>>,
    dialect: Option<&Bound<'py, PyAny>>,
    incomplete: Vec<String>,
    strict_shadowing: bool,
) -> PyResult<Bound<'py, PyAny>> {
    AnalysisSchema::new(py, schema, dialect, incomplete)?.query_blocks(py, sql, strict_shadowing)
}

#[pyfunction]
#[pyo3(name = "join_lineage", signature = (scripts, schema=None, dialect=None, *, incomplete=Vec::new()))]
fn joined_once<'py>(
    py: Python<'py>,
    scripts: Vec<PyBackedStr>,
    schema: Option<&Bound<'py, PyDict>>,
    dialect: Option<&Bound<'py, PyAny>>,
    incomplete: Vec<String>,
) -> PyResult<Bound<'py, PyAny>> {
    AnalysisSchema::new(py, schema, dialect, incomplete)?.join_lineage(py, scripts)
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<AnalysisSchema>()?;
    module.add_class::<PySource>()?;
    module.add_class::<PyUnresolved>()?;
    module.add_class::<SqlPart>()?;
    module.add_class::<PyOutputColumn>()?;
    module.add_class::<LineageNode>()?;
    module.add_class::<PyPartialLineage>()?;
    module.add_class::<PyJoinedColumn>()?;
    module.add_class::<PyPredicateColumn>()?;
    module.add_class::<PyCondition>()?;
    module.add_class::<PyRelation>()?;
    module.add_class::<PyJoin>()?;
    module.add_class::<PyProjection>()?;
    module.add_class::<PyBlock>()?;
    module.add_class::<PyQueryBlocks>()?;
    module.add("NotPhysical", module.py().get_type::<NotPhysical>())?;
    module.add_function(wrap_pyfunction!(lineage_once, module)?)?;
    module.add_function(wrap_pyfunction!(blocks_once, module)?)?;
    module.add_function(wrap_pyfunction!(joined_once, module)?)
}
