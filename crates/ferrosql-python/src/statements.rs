//! The statement builders: `delete`, `insert`, `update`, `merge` and the methods of those nodes.
//! A child module of `builders`, for its parsing and node helpers.

use ferrosql_core::ast::{Ast, Handle, Kind, NodeId, Value};
use ferrosql_core::dialects::Identify;
use ferrosql_core::expressions::{Convert, ExprError, Name};
use ferrosql_core::generator::GeneratorOptions;
use pyo3::exceptions::{PyAssertionError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PySet, PyString, PyTuple};

use super::{
    Built, Ident, Object, Options, build, convert_value, expr_error, handle, is_placed, link,
    parse, resolve, to_column, to_table,
};
use super::{Node, wrap};

/// A value for a core builder: `None` stays `None`, the rest was converted to a node.
fn converted<'py>(value: &Object<'py>) -> PyResult<Option<Bound<'py, Node>>> {
    match value.is_none() {
        true => Ok(None),
        false => convert_value(value, false).map(Some),
    }
}

fn values_of(ids: &mut impl Iterator<Item = NodeId>, found: &[bool]) -> Vec<Convert<'static>> {
    found
        .iter()
        .map(|&given| match given.then(|| ids.next()).flatten() {
            Some(id) => Convert::Node(id),
            None => Convert::Null,
        })
        .collect()
}

/// Parses an argument that may be left out; a falsy value counts as absent.
fn optional<'py>(
    value: Option<&Object<'py>>,
    into: Option<Kind>,
    prefix: &str,
    options: &Options<'py>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let value = value.filter(|value| value.is_truthy().unwrap_or(true));
    value
        .map(|value| options.parse(value, into, prefix))
        .transpose()
}

/// The `returning=` of `insert` and `merge`, which sqlglot does not copy.
fn returned<'py>(
    value: Option<&Object<'py>>,
    options: &Options<'py>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let value = value.filter(|value| value.is_truthy().unwrap_or(true));
    value
        .map(|value| options.take_in(value, Some(Kind::Returning), "RETURNING"))
        .transpose()
}

/// Creates an update statement.
///
/// Example:
///     >>> update("my_table", {"x": 1, "y": "2", "z": None}, from_="baz_cte", where="baz_cte.id > 1 and my_table.id = baz_cte.id", with_={"baz_cte": "SELECT id FROM foo"}).sql()
///     "WITH baz_cte AS (SELECT id FROM foo) UPDATE my_table SET x = 1, y = '2', z = NULL FROM baz_cte WHERE baz_cte.id > 1 AND my_table.id = baz_cte.id"
///
/// Args:
///     properties: dictionary of properties to SET which are
///         auto converted to sql objects eg None -> NULL
///     where: sql conditional parsed into a WHERE statement
///     from_: sql statement parsed into a FROM statement
///     with_: dictionary of CTE aliases / select statements to include in a WITH clause.
///     dialect: the dialect used to parse the input expressions.
///     copy: whether to copy the input expressions.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     Update: the syntax tree for the UPDATE statement.
#[pyfunction]
#[pyo3(signature = (table, properties=None, r#where=None, from_=None, with_=None, **kwargs))]
fn update<'py>(
    table: &Object<'py>,
    properties: Option<&Bound<'py, PyDict>>,
    r#where: Option<&Object<'py>>,
    from_: Option<&Object<'py>>,
    with_: Option<&Bound<'py, PyDict>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = table.py();
    let options = Options::new(py, kwargs, true)?;
    let table = options.parse(table, Some(Kind::Table), "")?;
    let mut nodes = vec![table];
    let mut given = Vec::new();
    for (key, value) in properties.into_iter().flatten() {
        nodes.push(options.parse(&key, None, "")?);
        let value = converted(&value)?;
        given.push(value.is_some());
        nodes.extend(value);
    }
    let from_ = optional(from_, Some(Kind::From), "FROM", &options)?;
    // A condition is wrapped by the core
    let where_ = match r#where.filter(|w| w.is_truthy().unwrap_or(true)) {
        Some(found) => Some(options.parse(found, Some(Kind::Where), "WHERE")?),
        None => None,
    };
    let has = (from_.is_some(), where_.is_some());
    nodes.extend(from_);
    nodes.extend(where_);
    let mut aliases = Vec::new();
    for (alias, query) in with_.into_iter().flatten() {
        aliases.push(alias.extract::<String>()?);
        nodes.push(options.parse(&query, None, "")?);
    }
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        let mut ids = ids.iter().copied();
        let mut next = || ids.next().ok_or(ExprError::NoAttribute("this"));
        let table = next()?;
        let mut entries = Vec::new();
        for &given in &given {
            let key = next()?;
            let value = match given {
                true => Convert::Node(next()?),
                false => Convert::Null,
            };
            entries.push((key, value));
        }
        let from_ = has.0.then(&mut next).transpose()?;
        let where_ = has.1.then(&mut next).transpose()?;
        let mut ctes = Vec::new();
        for alias in &aliases {
            ctes.push((Name::Str(alias), next()?));
        }
        ast.update(table, &entries, where_, from_, &ctes, false)
    })
}

/// Builds a delete statement.
///
/// Example:
///     >>> delete("my_table", where="id > 1").sql()
///     'DELETE FROM my_table WHERE id > 1'
///
/// Args:
///     where: sql conditional parsed into a WHERE statement
///     returning: sql conditional parsed into a RETURNING statement
///     dialect: the dialect used to parse the input expressions.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     Delete: the syntax tree for the DELETE statement.
#[pyfunction]
#[pyo3(signature = (table, r#where=None, returning=None, **kwargs))]
fn delete<'py>(
    table: &Object<'py>,
    r#where: Option<&Object<'py>>,
    returning: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = table.py();
    let options = Options::new(py, kwargs, false)?;
    let table = options.take_in(table, Some(Kind::Table), "")?;
    let where_ = optional(r#where, Some(Kind::Condition), "", &options)?;
    let returning = optional(returning, Some(Kind::Returning), "RETURNING", &options)?;
    let has = (where_.is_some(), returning.is_some());
    let mut nodes = vec![table];
    nodes.extend(where_);
    nodes.extend(returning);
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        let mut rest = ids[1..].iter().copied();
        let where_ = has.0.then(|| rest.next()).flatten();
        let returning = has.1.then(|| rest.next()).flatten();
        ast.delete(ids[0], where_, returning)
    })
}

/// Builds an INSERT statement.
///
/// Example:
///     >>> insert("VALUES (1, 2, 3)", "tbl").sql()
///     'INSERT INTO tbl VALUES (1, 2, 3)'
///
/// Args:
///     expression: the sql string or expression of the INSERT statement
///     into: the tbl to insert data to.
///     columns: optionally the table's column names.
///     overwrite: whether to INSERT OVERWRITE or not.
///     returning: sql conditional parsed into a RETURNING statement
///     dialect: the dialect used to parse the input expressions.
///     copy: whether to copy the expression.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     Insert: the syntax tree for the INSERT statement.
#[pyfunction]
#[pyo3(signature = (expression, into, columns=None, overwrite=None, returning=None, **kwargs))]
fn insert<'py>(
    expression: &Object<'py>,
    into: &Object<'py>,
    columns: Option<Vec<Object<'py>>>,
    overwrite: Option<bool>,
    returning: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = into.py();
    let options = Options::new(py, kwargs, true)?;
    let expression = options.parse(expression, None, "")?;
    let into = options.parse(into, Some(Kind::Table), "")?;
    let columns = columns.unwrap_or_default();
    let columns: PyResult<Vec<_>> = columns.iter().map(|c| Ident::new(Some(c))).collect();
    let columns = columns?;
    let returning = returned(returning, &options)?;
    let has_returning = returning.is_some();
    let mut nodes = vec![expression, into];
    nodes.extend(returning);
    nodes.extend(columns.iter().filter_map(|column| match column {
        Ident::Node(node) => Some(node.clone()),
        _ => None,
    }));
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        let mut rest = ids[2..].iter().copied();
        let returning = has_returning.then(|| rest.next()).flatten();
        let names: Vec<_> = columns.iter().filter_map(|c| c.name(&mut rest)).collect();
        ast.insert(ids[0], ids[1], &names, overwrite, returning, false)
    })
}

/// Builds a MERGE statement.
///
/// Example:
///     >>> merge("WHEN MATCHED THEN UPDATE SET col1 = source_table.col1",
///     ...       "WHEN NOT MATCHED THEN INSERT (col1) VALUES (source_table.col1)",
///     ...       into="my_table",
///     ...       using="source_table",
///     ...       on="my_table.id = source_table.id").sql()
///     'MERGE INTO my_table USING source_table ON my_table.id = source_table.id WHEN MATCHED THEN UPDATE SET col1 = source_table.col1 WHEN NOT MATCHED THEN INSERT (col1) VALUES (source_table.col1)'
///
/// Args:
///     *when_exprs: The WHEN clauses specifying actions for matched and unmatched rows.
///     into: The target table to merge data into.
///     using: The source table to merge data from.
///     on: The join condition for the merge.
///     returning: The columns to return from the merge.
///     dialect: The dialect used to parse the input expressions.
///     copy: Whether to copy the expression.
///     **opts: Other options to use to parse the input expressions.
///
/// Returns:
///     Merge: The syntax tree for the MERGE statement.
#[pyfunction]
#[pyo3(signature = (*when_exprs, into, using, on, returning=None, **kwargs))]
fn merge<'py>(
    when_exprs: &Bound<'py, PyTuple>,
    into: &Object<'py>,
    using: &Object<'py>,
    on: &Object<'py>,
    returning: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = into.py();
    let options = Options::new(py, kwargs, true)?;
    let whens: PyResult<Vec<_>> = when_exprs
        .iter()
        .map(|when| options.parse(&when, Some(Kind::Whens), ""))
        .collect();
    let whens = whens?;
    let count = whens.len();
    let mut nodes = whens;
    for value in [into, using, on] {
        nodes.push(options.parse(value, None, "")?);
    }
    let returning = returned(returning, &options)?;
    nodes.extend(returning);
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        let (whens, rest) = ids.split_at(count);
        ast.merge(
            whens,
            rest[0],
            rest[1],
            rest[2],
            rest.get(3).copied(),
            false,
        )
    })
}

/// Build VALUES statement.
///
/// Example:
///     >>> values([(1, '2')]).sql()
///     "VALUES (1, '2')"
///
/// Args:
///     values: values statements that will be converted to SQL
///     alias: optional alias
///     columns: Optional list of ordered column names or ordered dictionary of column names to types.
///      If either are provided then an alias is also required.
///
/// Returns:
///     Values: the Values expression object
#[pyfunction]
#[pyo3(signature = (values, alias=None, columns=None))]
fn values<'py>(
    py: Python<'py>,
    values: &Object<'py>,
    alias: Option<&Object<'py>>,
    columns: Option<&Object<'py>>,
) -> Built<'py> {
    let rows: PyResult<Vec<_>> = values
        .try_iter()?
        .map(|row| convert_value(&row?, false))
        .collect();
    let rows = rows?;
    let count = rows.len();
    let alias = Ident::new(alias)?;
    let columns = columns.filter(|c| c.is_truthy().unwrap_or(true));
    let columns: Vec<_> = match columns {
        Some(columns) => {
            let columns = columns.try_iter()?;
            let columns = columns.map(|column| Ident::new(Some(&column?)));
            columns.collect::<PyResult<_>>()?
        }
        None => Vec::new(),
    };
    let mut nodes = rows;
    for name in std::iter::once(&alias).chain(&columns) {
        if let Ident::Node(node) = name {
            nodes.push(node.clone());
        }
    }
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        let rows: Vec<_> = ids[..count].iter().map(|&id| Convert::Node(id)).collect();
        let mut rest = ids[count..].iter().copied();
        let alias = alias.name(&mut rest);
        let columns: Vec<_> = columns.iter().filter_map(|c| c.name(&mut rest)).collect();
        ast.values(&rows, alias, &columns)
    })
}

#[pyfunction]
#[pyo3(signature = (expression=None, **kwargs))]
fn case<'py>(
    py: Python<'py>,
    expression: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let options = Options::new(py, kwargs, true)?;
    let this = expression
        .map(|expression| options.parse(expression, None, ""))
        .transpose()?;
    let nodes: Vec<_> = this.iter().collect();
    build(py, &nodes, |ast, ids| {
        Ok(ast.case(ids.first().copied(), false))
    })
}

fn collection<'py>(
    kind: Kind,
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = expressions.py();
    let options = Options::new(py, kwargs, true)?;
    let found: PyResult<Vec<_>> = expressions
        .iter()
        .map(|value| options.parse(&value, None, ""))
        .collect();
    let found = found?;
    build(py, &found.iter().collect::<Vec<_>>(), |ast, ids| {
        Ok(ast.array(kind, ids, false))
    })
}

/// Returns an array.
///
/// Examples:
///     >>> array(1, 'x').sql()
///     'ARRAY(1, x)'
///
/// Args:
///     expressions: the expressions to add to the array.
///     copy: whether to copy the argument expressions.
///     dialect: the source dialect.
///     kwargs: the kwargs used to instantiate the function of interest.
///
/// Returns:
///     An array expression.
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn array<'py>(
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    collection(Kind::Array, expressions, kwargs)
}

/// Returns an tuple.
///
/// Examples:
///     >>> tuple_(1, 'x').sql()
///     '(1, x)'
///
/// Args:
///     expressions: the expressions to add to the tuple.
///     copy: whether to copy the argument expressions.
///     dialect: the source dialect.
///     kwargs: the kwargs used to instantiate the function of interest.
///
/// Returns:
///     A tuple expression.
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn tuple_<'py>(
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    collection(Kind::Tuple, expressions, kwargs)
}

/// Build a subquery expression that's selected from.
///
/// Example:
///     >>> subquery('select x from tbl', 'bar').select('x').sql()
///     'SELECT x FROM (SELECT x FROM tbl) AS bar'
///
/// Args:
///     expression: the SQL code strings to parse.
///         If an Expr instance is passed, this is used as-is.
///     alias: the alias name to use.
///     dialect: the dialect used to parse the input expression.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     A new Select instance with the subquery expression included.
#[pyfunction]
#[pyo3(signature = (expression, alias=None, **kwargs))]
fn subquery<'py>(
    expression: &Object<'py>,
    alias: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = expression.py();
    let options = Options::new(py, kwargs, true)?;
    let query = parse(expression, None, "", options.dialect.as_ref(), false)?;
    let alias = Ident::new(alias)?;
    let mut nodes = vec![query];
    if let Ident::Node(node) = &alias {
        nodes.push(node.clone());
    }
    build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
        ast.assert_is(ids[0], Kind::Query)?;
        let mut rest = ids[1..].iter().copied();
        let subquery = ast.subquery(ids[0], alias.name(&mut rest), options.copy)?;
        let select = ast.create(Kind::Select, []);
        let from = ast.create(Kind::From, [("this", subquery.into())]);
        Ok(ast.from_(select, from, false))
    })
}

#[pyfunction]
#[pyo3(signature = (old_name, new_name, dialect=None))]
fn rename_table<'py>(
    old_name: &Object<'py>,
    new_name: &Object<'py>,
    dialect: Option<&Object<'py>>,
) -> Built<'py> {
    let old = to_table(old_name, dialect, true, None)?;
    let new = to_table(new_name, dialect, true, None)?;
    build(old_name.py(), &[&old, &new], |ast, ids| {
        Ok(ast.rename_table(ids[0], ids[1]))
    })
}

#[pyfunction]
#[pyo3(signature = (table_name, old_column_name, new_column_name, exists=None, dialect=None))]
fn rename_column<'py>(
    table_name: &Object<'py>,
    old_column_name: &Object<'py>,
    new_column_name: &Object<'py>,
    exists: Option<bool>,
    dialect: Option<&Object<'py>>,
) -> Built<'py> {
    let table = to_table(table_name, dialect, true, None)?;
    let old = to_column(old_column_name, None, dialect, true, None)?;
    let new = to_column(new_column_name, None, dialect, true, None)?;
    build(table_name.py(), &[&table, &old, &new], |ast, ids| {
        Ok(ast.rename_column(ids[0], ids[1], ids[2], exists))
    })
}

/// Get the full name of a table as a string.
///
/// Args:
///     table: Table expression node or string.
///     dialect: The dialect to generate the table name for.
///     identify: Determines when an identifier should be quoted. Possible values are:
///         False (default): Never quote, except in cases where it's mandatory by the dialect.
///         True: Always quote.
///
/// Examples:
///     >>> from sqlglot import exp, parse_one
///     >>> table_name(parse_one("select * from a.b.c").find(exp.Table))
///     'a.b.c'
///
/// Returns:
///     The table name.
#[pyfunction]
#[pyo3(signature = (table, dialect=None, identify=false))]
fn table_name(
    table: &Object<'_>,
    dialect: Option<&Object<'_>>,
    identify: bool,
) -> PyResult<String> {
    let table = parse(table, Some(Kind::Table), "", dialect, false)?;
    let dialect = resolve(dialect)?;
    let mut failed = None;
    let found = handle(&table)?.with(&[], |tree, id, _| {
        tree.ast.table_name(id, identify, |ast, part| {
            let mut copy = Ast::new();
            let root = copy.copy_from(ast, part);
            let mut options = GeneratorOptions::default();
            options.identify = Identify::Always;
            options.comments = false;
            dialect
                .generate(&mut copy, root, options)
                .unwrap_or_else(|error| {
                    failed = Some(error.to_string());
                    String::new()
                })
        })
    });
    match failed {
        Some(message) => Err(PyRuntimeError::new_err(message)),
        None => found.map_err(expr_error),
    }
}

// py: expressions/builders.py::column_table_names
/// Return all table names referenced through columns in an expression.
///
/// Example:
///     >>> import sqlglot
///     >>> sorted(column_table_names(sqlglot.parse_one("a.b AND c.d AND c.e")))
///     ['a', 'c']
///
/// Args:
///     expression: expression to find table names.
///     exclude: a table name to exclude
///
/// Returns:
///     A list of unique names.
#[pyfunction]
#[pyo3(signature = (expression, exclude=""))]
fn column_table_names<'py>(
    expression: &Bound<'py, Node>,
    exclude: &str,
) -> PyResult<Bound<'py, PySet>> {
    let names = handle(expression)?.with(&[], |tree, id, _| {
        let names = tree.ast.column_table_names(id, exclude);
        names.into_iter().map(str::to_owned).collect::<Vec<_>>()
    });
    PySet::new(expression.py(), names)
}

// py: expressions/builders.py::normalize_table_name
/// Returns a case normalized table name without quotes.
///
/// Args:
///     table: the table to normalize
///     dialect: the dialect to use for normalization rules
///     copy: whether to copy the expression.
///
/// Examples:
///     >>> normalize_table_name("`A-B`.c", dialect="bigquery")
///     'A-B.c'
#[pyfunction]
#[pyo3(signature = (table, dialect=None, copy=true))]
fn normalize_table_name(
    table: &Object<'_>,
    dialect: Option<&Object<'_>>,
    copy: bool,
) -> PyResult<String> {
    // to_table also splits dotted names that do not parse as one table
    let table = to_table(table, dialect, copy, None)?;
    let dialect = resolve(dialect)?;
    let found = handle(&table)?.with(&[], |tree, id, _| {
        tree.ast.normalize_table_name(id, &dialect, false)
    });
    found.map_err(expr_error)
}

// py: expressions/query.py::Pivot.output_columns
#[pyfunction]
fn _output_columns<'py>(
    pivot: &Bound<'py, Node>,
    pre_pivot_columns: &Object<'py>,
) -> PyResult<Bound<'py, PyDict>> {
    let columns: PyResult<Vec<String>> = pre_pivot_columns
        .try_iter()?
        .map(|column| column?.extract())
        .collect();
    let columns = columns?;
    let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
    let found = handle(pivot)?.with(&[], |tree, id, _| tree.ast.output_columns(id, &columns));
    let renames = PyDict::new(pivot.py());
    for (output, source) in found {
        renames.set_item(output, source)?;
    }
    Ok(renames)
}

/// The object of the node a core rewrite gives back.
fn rewritten<'py>(
    node: &Bound<'py, Node>,
    others: &[Bound<'py, Node>],
    fun: impl FnOnce(&mut Ast, NodeId, &[NodeId]) -> Result<Value, ExprError>,
) -> Built<'py> {
    let handles: PyResult<Vec<Handle>> = others.iter().map(handle).collect();
    let found = handle(node)?.with(&handles?, |tree, id, ids| {
        let found = fun(tree.ast, id, ids)?;
        let found = found.as_node().ok_or(ExprError::NoAttribute("this"))?;
        Ok(tree.handle(found))
    });
    let found = wrap(node.py(), &found.map_err(expr_error)?)?;
    std::iter::once(node).chain(others).try_for_each(link)?;
    Ok(found)
}

/// Replace placeholders in an expression.
///
/// Args:
///     expression: expression node to be transformed and replaced.
///     args: positional names that will substitute unnamed placeholders in the given order.
///     kwargs: keyword arguments that will substitute named placeholders.
///
/// Examples:
///     >>> from sqlglot import exp, parse_one
///     >>> replace_placeholders(
///     ...     parse_one("select * from :tbl where ? = ?"),
///     ...     exp.to_identifier("str_col"), "b", tbl=exp.to_identifier("foo")
///     ... ).sql()
///     "SELECT * FROM foo WHERE str_col = 'b'"
///
/// Returns:
///     The mapped expression.
#[pyfunction]
#[pyo3(signature = (expression, *args, **kwargs))]
fn replace_placeholders<'py>(
    expression: &Bound<'py, Node>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let mut nodes = Vec::new();
    let mut positional = Vec::new();
    for value in args {
        let value = converted(&value)?;
        positional.push(value.is_some());
        nodes.extend(value);
    }
    let mut names = Vec::new();
    let mut named = Vec::new();
    for (name, value) in kwargs.into_iter().flatten() {
        names.push(name.extract::<String>()?);
        let value = converted(&value)?;
        named.push(value.is_some());
        nodes.extend(value);
    }
    rewritten(expression, &nodes, |ast, id, ids| {
        let mut ids = ids.iter().copied();
        let args = values_of(&mut ids, &positional);
        let values = values_of(&mut ids, &named);
        let kwargs: Vec<_> = names.iter().map(String::as_str).zip(values).collect();
        Ok(ast.replace_placeholders(id, &args, &kwargs))
    })
}

/// The tables of a `{name: value}` argument, by their normalized names, and the values.
fn by_table<'py>(
    mapping: &Bound<'py, PyDict>,
    dialect: Option<&Object<'py>>,
    mut value: impl FnMut(Object<'py>) -> Built<'py>,
) -> PyResult<(Vec<String>, Vec<Bound<'py, Node>>)> {
    let core = resolve(dialect)?;
    let mut names = Vec::new();
    let mut nodes = Vec::new();
    for (key, found) in mapping {
        let table = to_table(&key, dialect, true, None)?;
        let name = handle(&table)?.with(&[], |tree, id, _| {
            tree.ast.normalize_table_name(id, &core, true)
        });
        names.push(name.map_err(expr_error)?);
        nodes.push(value(found)?);
    }
    Ok((names, nodes))
}

/// Replace all FROM sources (tables, views, table functions...) in expression according to the mapping.
///
/// Args:
///     expression: expression node to be transformed and replaced.
///     mapping: mapping of table names.
///     dialect: the dialect of the mapping table
///     copy: whether to copy the expression.
///
/// Examples:
///     >>> from sqlglot import exp, parse_one
///     >>> replace_tables(parse_one("select * from a.b"), {"a.b": "c"}).sql()
///     'SELECT * FROM c /* a.b */'
///
/// Returns:
///     The mapped expression.
#[pyfunction]
#[pyo3(signature = (expression, mapping, dialect=None, copy=true))]
fn replace_tables<'py>(
    expression: &Bound<'py, Node>,
    mapping: &Bound<'py, PyDict>,
    dialect: Option<&Object<'py>>,
    copy: bool,
) -> Built<'py> {
    let (names, tables) = by_table(mapping, dialect, |value| {
        to_table(&value, dialect, true, None)
    })?;
    let core = resolve(dialect)?;
    rewritten(expression, &tables, |ast, id, ids| {
        let mapping: Vec<_> = names.into_iter().zip(ids.iter().copied()).collect();
        ast.replace_tables(id, &mapping, &core, copy)
    })
}

/// Transforms an expression by expanding all referenced sources into subqueries.
///
/// Examples:
///     >>> from sqlglot import parse_one
///     >>> expand(parse_one("select * from x AS z"), {"x": parse_one("select * from y")}).sql()
///     'SELECT * FROM (SELECT * FROM y) AS z /* source: x */'
///
///     >>> expand(parse_one("select * from x AS z"), {"x": parse_one("select * from y"), "y": parse_one("select * from z")}).sql()
///     'SELECT * FROM (SELECT * FROM (SELECT * FROM z) AS y /* source: y */) AS z /* source: x */'
///
/// Args:
///     expression: The expression to expand.
///     sources: A dict of name to query or a callable that provides a query on demand.
///     dialect: The dialect of the sources dict or the callable.
///     copy: Whether to copy the expression during transformation. Defaults to True.
///
/// Returns:
///     The transformed expression.
#[pyfunction]
#[pyo3(signature = (expression, sources, dialect=None, copy=true))]
fn expand<'py>(
    expression: &Bound<'py, Node>,
    sources: &Bound<'py, PyDict>,
    dialect: Option<&Object<'py>>,
    copy: bool,
) -> Built<'py> {
    // A callable is asked for its query up front: no Python runs while the tree is locked
    let (names, queries) = by_table(sources, dialect, |value| {
        let value = match value.is_callable() && value.cast::<Node>().is_err() {
            true => value.call0()?,
            false => value,
        };
        Ok(value.cast_into()?)
    })?;
    let core = resolve(dialect)?;
    rewritten(expression, &queries, |ast, id, ids| {
        let sources: Vec<_> = names.into_iter().zip(ids.iter().copied()).collect();
        ast.expand(id, &sources, &core, copy)
    })
}

#[pyfunction]
fn to_interval<'py>(interval: &Object<'py>) -> Built<'py> {
    let py = interval.py();
    let mut text = interval.clone();
    if let Ok(node) = interval.cast::<Node>() {
        let literal = handle(node)?.with(&[], |tree, id, _| {
            let ast = &*tree.ast;
            ast.is(id, Kind::Literal)
                .then(|| (ast.is_string(id), ast.name(id).to_owned()))
        });
        if let Some((is_string, name)) = literal {
            if !is_string {
                return Err(PyValueError::new_err("Invalid interval string."));
            }
            text = PyString::new(py, &name).into_any();
        }
    }
    let sql = PyString::new(py, &format!("INTERVAL {}", text.str()?)).into_any();
    let found = parse(&sql, None, "", None, false)?;
    match crate::expressions::read(&found, |ast, id| ast.is(id, Kind::Interval))? {
        true => Ok(found),
        false => Err(PyAssertionError::new_err("")),
    }
}

/// A method's call into the core: the node, then the parsed arguments.
type Rewrite<'a> = dyn Fn(&mut Ast, NodeId, &[NodeId]) -> Result<NodeId, ExprError> + 'a;

/// The methods of statement, join and case nodes; `None` for any other name.
pub(super) fn method<'py>(
    node: &Bound<'py, Node>,
    name: &str,
    args: &Bound<'py, PyTuple>,
    kwargs: &Bound<'py, PyDict>,
) -> PyResult<Option<Bound<'py, Node>>> {
    const METHODS: [&str; 12] = [
        "delete",
        "returning",
        "on",
        "using",
        "ctas",
        "lock",
        "hint",
        "when",
        "else_",
        "set_",
        "table",
        "to_dot",
    ];
    if !METHODS.contains(&name) {
        return Ok(None);
    }
    let py = node.py();
    let mut options = Options::new(py, Some(kwargs), true)?;
    let (append, copy) = (options.append, options.copy);
    let argument = |at: usize, key: &str, options: &mut Options<'py>| match args.get_item(at) {
        Ok(found) => Ok::<_, PyErr>(Some(found)),
        Err(_) => options.take(key),
    };
    // Every positional argument, parsed; `None` and empty strings are dropped
    let parsed = |into: Option<Kind>, prefix: &str, keeps: bool| {
        args.iter()
            .filter(|arg| !arg.is_none() && !arg.extract::<&str>().is_ok_and(str::is_empty))
            .map(|arg| {
                let copy = copy && (!keeps || is_placed(&arg)?);
                parse(&arg, into, prefix, options.dialect.as_ref(), copy)
            })
            .collect::<PyResult<Vec<_>>>()
    };
    let with = |found: Vec<Bound<'py, Node>>, fun: &Rewrite| {
        let mut nodes = vec![node.clone()];
        nodes.extend(found);
        build(py, &nodes.iter().collect::<Vec<_>>(), |ast, ids| {
            fun(ast, ids[0], &ids[1..])
        })
    };
    let found = match name {
        "delete" | "table" => {
            let table = argument(0, "table", &mut options)?;
            let table = argument_of(table.or(options.take("expression")?), name)?;
            let table = options.take_in(&table, Some(Kind::Table), "")?;
            with(vec![table], &|ast, id, rest| {
                Ok(ast.update_table(id, rest[0], copy))
            })
        }
        "returning" => {
            let value = argument(0, "expression", &mut options)?;
            let value = argument_of(value, name)?;
            let value = options.take_in(&value, Some(Kind::Returning), "RETURNING")?;
            with(vec![value], &|ast, id, rest| {
                Ok(ast.returning(id, rest[0], copy))
            })
        }
        "on" => {
            let found = parsed(Some(Kind::Condition), "", false)?;
            with(found, &|ast, id, rest| ast.on(id, rest, append, copy))
        }
        "using" => {
            let found = parsed(Some(Kind::Identifier), "", true)?;
            with(
                found,
                &|ast, id, rest| Ok(ast.using(id, rest, append, copy)),
            )
        }
        "set_" => {
            let found = parsed(None, "", true)?;
            with(found, &|ast, id, rest| Ok(ast.set_(id, rest, append, copy)))
        }
        "hint" => {
            let found = parsed(None, "", false)?;
            with(found, &|ast, id, rest| Ok(ast.hint(id, rest, copy)))
        }
        "lock" => {
            let update = argument(0, "update", &mut options)?;
            let update = update.map(|u| u.is_truthy()).transpose()?.unwrap_or(true);
            with(Vec::new(), &|ast, id, _| Ok(ast.lock(id, update, copy)))
        }
        "ctas" => {
            let table = argument(0, "table", &mut options)?;
            let table = argument_of(table, name)?;
            let table = options.take_in(&table, Some(Kind::Table), "")?;
            let properties = argument(1, "properties", &mut options)?;
            let properties = properties
                .filter(|p| p.is_truthy().unwrap_or(true))
                .map(|p| properties_from_dict(p.cast()?))
                .transpose()?;
            let mut found = vec![table];
            found.extend(properties);
            with(found, &|ast, id, rest| {
                Ok(ast.ctas(id, rest[0], rest.get(1).copied(), copy))
            })
        }
        "when" => {
            let condition = argument_of(argument(0, "condition", &mut options)?, name)?;
            let then = argument_of(argument(1, "then", &mut options)?, name)?;
            let found = vec![
                options.parse(&condition, None, "")?,
                options.parse(&then, None, "")?,
            ];
            with(found, &|ast, id, rest| {
                Ok(ast.when(id, rest[0], rest[1], copy))
            })
        }
        "else_" => {
            let condition = argument_of(argument(0, "condition", &mut options)?, name)?;
            let found = vec![options.parse(&condition, None, "")?];
            with(found, &|ast, id, rest| Ok(ast.else_(id, rest[0], copy)))
        }
        _ => {
            let include_dots = argument(0, "include_dots", &mut options)?;
            let include_dots = include_dots.map(|v| v.is_truthy()).transpose()?;
            with(Vec::new(), &|ast, id, _| {
                ast.to_dot(id, include_dots.unwrap_or(true))
            })
        }
    };
    found.map(Some)
}

fn argument_of<'py>(value: Option<Object<'py>>, method: &str) -> PyResult<Object<'py>> {
    value.ok_or_else(|| PyValueError::new_err(format!("{method}() is missing an argument")))
}

#[pyfunction]
fn properties_from_dict<'py>(properties: &Bound<'py, PyDict>) -> Built<'py> {
    let mut names = Vec::new();
    let mut nodes = Vec::new();
    let mut given = Vec::new();
    for (name, value) in properties {
        names.push(name.extract::<String>()?);
        let value = converted(&value)?;
        given.push(value.is_some());
        nodes.extend(value);
    }
    build(
        properties.py(),
        &nodes.iter().collect::<Vec<_>>(),
        |ast, ids| {
            let mut ids = ids.iter().copied();
            let values = values_of(&mut ids, &given);
            let entries: Vec<_> = names.iter().map(String::as_str).zip(values).collect();
            Ok(ast.properties_from_dict(&entries))
        },
    )
}

#[pyfunction]
fn _unwrap<'py>(node: &Bound<'py, Node>) -> Built<'py> {
    build(node.py(), &[node], |ast, ids| {
        Ok(ast.unwrap_subquery(ids[0]))
    })
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($function:ident),*) => {
            $(module.add_function(wrap_pyfunction!($function, module)?)?;)*
        };
    }
    add!(
        update, delete, insert, merge, values, case, array, tuple_, subquery
    );
    add!(
        rename_table,
        rename_column,
        table_name,
        replace_placeholders,
        replace_tables,
        column_table_names,
        normalize_table_name,
        _output_columns
    );
    add!(expand, to_interval, properties_from_dict, _unwrap);
    Ok(())
}
