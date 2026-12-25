//! The names and types of the columns a query returns, without running it. Not part of sqlglot.
//!
//! The column list and its gaps are those of [`crate::partial_lineage`], the types those of
//! sqlglot's `annotate_types`. Nothing is filled in: a type which is not known is `None`.

use std::collections::HashMap;

use ferrosql_sql::ast::nodes;

use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, single_statement};
use crate::errors::SqlglotError;
use crate::facts::cte_of;
use crate::optimizer::annotate_types::TypeAnnotator;
use crate::optimizer::normalize_identifiers::normalize_identifiers;
use crate::optimizer::qualify_columns::{self, qualify_columns};
use crate::optimizer::qualify_tables::{self, qualify_tables};
use crate::optimizer::schema::{Mapping, MappingSchema, data_type_from_str};
use crate::optimizer::scope::expr_error;
use crate::optimizer::scope::{ScopeId, Scopes, Source, build_scope};
use crate::parser::ParserOptions;
use crate::partial_lineage::{
    MAX_BYTES, MAX_NODES, OutputColumn, PartialLineage, TableSchema, check_size, check_tokens,
    inner_query, partial_lineage_of,
};

/// Names compared while inferring types: that is quadratic in the columns of a query.
const MAX_COMPARED: usize = 40_000_000;

/// A column of a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedColumn {
    /// `*` for columns whose number and names are not known.
    pub name: String,
    /// In the syntax of the dialect; `None` if it is not known.
    pub data_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSchema {
    pub columns: Vec<TypedColumn>,
    /// `false` if the query may return other columns than these: where a `*` stands in `columns`.
    pub complete: bool,
}

/// `(catalog, db, table)` of a table, as `schema` is asked for it.
type Asked = (Option<String>, Option<String>, String);
type Known = HashMap<Asked, Option<TableSchema>>;

/// The columns of `sql`, a query or a `CREATE ... AS` / `INSERT` of one. `schema` and the errors
/// are those of [`partial_lineage`](crate::partial_lineage::partial_lineage).
///
/// A column whose sources are not all known has no type.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::output_schema::output_schema;
///
/// let dialect = Dialect::get_or_raise("duckdb")?;
/// let found = output_schema("SELECT 1 AS n, x FROM t", &dialect, |_, _, _| None)?;
/// assert_eq!(found.columns[0].data_type.as_deref(), Some("INT"));
/// assert_eq!(found.columns[1].data_type, None);
/// assert!(found.complete);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn output_schema(
    sql: &str,
    dialect: &Dialect,
    mut schema: impl FnMut(Option<&str>, Option<&str>, &str) -> Option<TableSchema>,
) -> Result<OutputSchema, SqlglotError> {
    if sql.len() > MAX_BYTES {
        return Err(SqlglotError::Other(
            "Cannot build lineage, the SQL text is too large".to_owned(),
        ));
    }
    check_tokens(sql, dialect)?;
    let (ast, statements) = dialect.parse(sql, ParserOptions::default())?;
    let mut written = statements.iter().flatten().copied();
    let mut written = std::iter::from_fn(|| written.find(|&s| !ast.is(s, Kind::Semicolon)));
    let (ast, statement) = match (written.next(), written.next()) {
        (Some(only), None) => (ast, only),
        _ => single_statement(sql, (ast, statements))?,
    };
    check_size(&ast, statement)?;
    let copy = || {
        let mut copy = Ast::new();
        let root = copy.copy_from(&ast, statement);
        (copy, root)
    };

    let mut known = Known::new();
    let (tree, root) = copy();
    let PartialLineage { columns, .. } =
        partial_lineage_of(tree, root, dialect, |catalog, db, name| {
            let asked = (
                catalog.map(str::to_owned),
                db.map(str::to_owned),
                name.to_owned(),
            );
            let table = known
                .entry(asked)
                .or_insert_with(|| schema(catalog, db, name));
            table.clone()
        })?;

    // Below, the listed columns of an incomplete table are expanded like those of a complete one.
    // This pass bounds that: a `*` over self joins doubles at each level.
    let open = |t: &TableSchema| !t.complete && !t.columns.is_empty();
    let bounded = !known.values().flatten().any(open) || {
        let (tree, root) = copy();
        partial_lineage_of(tree, root, dialect, |catalog, db, name| {
            let asked = (
                catalog.map(str::to_owned),
                db.map(str::to_owned),
                name.to_owned(),
            );
            let mut table = known.get(&asked).cloned().flatten()?;
            table.complete = !table.columns.is_empty();
            Some(table)
        })
        .is_ok()
    };
    // A query the annotator cannot take has names all the same
    let typed = bounded
        .then(|| types(ast, statement, dialect, &known).ok())
        .flatten()
        .unwrap_or_default();
    Ok(merge(&columns, &typed))
}

/// [`output_schema`] against `tables`, named as [`check_tables`](crate::check::check_tables) has
/// them: a query may leave the catalog and db out, a name several tables could be has no columns.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::output_schema::output_schema_tables;
/// use ferrosql_core::partial_lineage::TableSchema;
///
/// let dialect = Dialect::get_or_raise("databricks")?;
/// let columns = vec![("id".to_owned(), Some("bigint".to_owned()))];
/// let tables = [("sales.orders".to_owned(), TableSchema { columns, complete: true })];
/// let found = output_schema_tables("SELECT * FROM Orders", &dialect, &tables)?;
/// assert_eq!(found.columns[0].data_type.as_deref(), Some("BIGINT"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// ponytail: the matching of `check_tables` a second time; make the two one helper
pub fn output_schema_tables(
    sql: &str,
    dialect: &Dialect,
    tables: &[(String, TableSchema)],
) -> Result<OutputSchema, SqlglotError> {
    let tables: Vec<(Asked, &TableSchema)> = tables
        .iter()
        .filter_map(|(written, schema)| Some((table_parts(written, dialect)?, schema)))
        .collect();
    output_schema(sql, dialect, |catalog, db, name| {
        let fits = |part: Option<&str>, asked: Option<&str>| {
            part.is_none() || asked.is_none() || part == asked
        };
        let found: Vec<_> = tables
            .iter()
            .filter(|((c, d, n), _)| {
                n == name && fits(c.as_deref(), catalog) && fits(d.as_deref(), db)
            })
            .collect();
        let exact = found
            .iter()
            .find(|((c, d, _), _)| c.as_deref() == catalog && d.as_deref() == db);
        match (exact, found.as_slice()) {
            (Some((_, schema)), _) | (None, [(_, schema)]) => Some((*schema).clone()),
            (None, []) => None,
            (None, _) => Some(TableSchema::default()),
        }
    })
}

/// A table name, normalized as those of a query are.
fn table_parts(written: &str, dialect: &Dialect) -> Option<Asked> {
    let parsed = dialect.parse_into(Kind::Table, written, ParserOptions::default());
    let parsed = parsed.ok().and_then(|(ast, table)| {
        let table = table.into_iter().next().flatten()?;
        Some((ast, table))
    });
    let Some((mut ast, table)) = parsed else {
        // Such as `my-project.sales.orders`, written without quotes
        let mut parts = written.rsplit('.').map(str::to_lowercase);
        let [name, db, catalog] = std::array::from_fn(|_| parts.next());
        return Some((catalog, db, name?));
    };
    let table = normalize_identifiers(&mut ast, table, dialect, false);
    let part = |key| Some(ast.text(table, key).to_owned()).filter(|part| !part.is_empty());
    Some((part("catalog"), part("db"), part("this")?))
}

/// Gives each column of the lineage its type: by position where both lists agree on the width, by
/// a name only one column has otherwise.
fn merge(columns: &[OutputColumn], typed: &[(String, Option<String>)]) -> OutputSchema {
    let complete = columns.iter().all(|column| column.name != "*");
    let aligned = complete && columns.len() == typed.len();
    // How many columns have a name, and how many types with the last of them
    let mut named: HashMap<&str, (usize, usize, &Option<String>)> = HashMap::new();
    for column in columns {
        named.entry(&column.name).or_insert((0, 0, &None)).0 += 1;
    }
    for (name, data_type) in typed {
        if let Some((_, types, last)) = named.get_mut(name.as_str()) {
            *types += 1;
            *last = data_type;
        }
    }
    let columns = columns
        .iter()
        .enumerate()
        .map(|(i, column)| {
            let data_type = match aligned {
                true => typed.get(i).map(|(_, data_type)| data_type),
                false => match named.get(column.name.as_str()) {
                    Some(&(1, 1, data_type)) => Some(data_type),
                    _ => None,
                },
            };
            TypedColumn {
                name: column.name.clone(),
                data_type: data_type
                    .filter(|_| column.is_complete() && column.name != "*")
                    .and_then(Clone::clone),
            }
        })
        .collect();
    OutputSchema { columns, complete }
}

/// The name and type of each projection of the statement's query.
fn types(
    mut tree: Ast,
    statement: NodeId,
    dialect: &Dialect,
    known: &Known,
) -> Result<Vec<(String, Option<String>)>, SqlglotError> {
    let ast = &mut tree;
    // Aliases, `USING`, positions and struct types copy what they stand for, over and over
    ast.set_limit(ast.walk(statement, true).count() + 2 * MAX_NODES);
    let (query, _) = inner_query(ast, statement)?;
    let query = normalize_identifiers(ast, query, dialect, false);
    expand_renamed_ctes(ast, query)?;
    let query = qualify_tables(ast, query, dialect, qualify_tables::Options::default())?;

    // Each table gets a one part name of its own: `MappingSchema` wants one depth for all
    let mut mapping = MappingSchema::empty(dialect.clone())?;
    if let Some((mut scopes, root)) = build_scope(ast, query)? {
        if names_compared(ast, &mut scopes, root, known) > MAX_COMPARED {
            return Err(too_large());
        }
        let mut tables = Vec::new();
        for scope in scopes.traverse(root) {
            for (_, source) in scopes[scope].sources.0.iter() {
                if let Source::Table(table) = *source {
                    tables.push(table);
                }
            }
        }
        let mut renamed: HashMap<Asked, String> = HashMap::new();
        for table in tables {
            let part = |key| Some(ast.text(table, key).to_owned()).filter(|p| !p.is_empty());
            let asked = (part("catalog"), part("db"), ast.name(table).to_owned());
            let Some(Some(found)) = known.get(&asked) else {
                continue;
            };
            let next = format!("__table_{}", renamed.len());
            let name = renamed.entry(asked).or_insert(next).clone();
            let identifier = ast.create(Kind::Identifier, [("this", Value::Str(name))]);
            ast.set(table, "this", identifier);
            ast.set(table, "db", Value::None);
            ast.set(table, "catalog", Value::None);
            let columns = found.columns.iter().map(|(column, data_type)| {
                let data_type = data_type
                    .as_deref()
                    .filter(|t| data_type_from_str(dialect, t, false).is_ok());
                (
                    column.clone(),
                    Mapping::from(data_type.unwrap_or("UNKNOWN")),
                )
            });
            mapping.add_table(ast, table, columns.collect(), true)?;
        }
    }

    let options = qualify_columns::Options {
        allow_partial_qualification: true,
        ..Default::default()
    };
    let query = qualify_columns(ast, query, &mut mapping, options)?;
    let mut annotator = TypeAnnotator::new(ast, &mut mapping, true);
    annotator.annotate(query, true)?;
    // A set operation has its types in the annotator, a select on its projections
    let found: Vec<(String, Option<NodeId>)> = if annotator.ast.is(query, Kind::SetOperation) {
        let columns = annotator.get_setop_column_types(query);
        columns
            .into_iter()
            .map(|(name, ty)| (name, Some(annotator.data_type(ty))))
            .collect()
    } else {
        let selects = annotator.ast.selects(query).map_err(expr_error)?;
        selects
            .into_iter()
            .map(|s| (annotator.ast.alias_or_name(s).to_owned(), annotator.ty(s)))
            .collect()
    };
    drop(annotator);
    if ast.over_limit() {
        return Err(too_large());
    }
    let mut left = MAX_NODES;
    Ok(found
        .into_iter()
        .map(|(name, ty)| (name, ty.and_then(|ty| written(ast, dialect, ty, &mut left))))
        .collect())
}

fn too_large() -> SqlglotError {
    SqlglotError::Other("the query is too large to infer types".to_owned())
}

/// How many names the qualifier and the annotator look through: for each column of a query, those
/// of its sources and all which its own source has. An estimate, in units of about 50 ns.
fn names_compared(ast: &Ast, scopes: &mut Scopes, root: ScopeId, known: &Known) -> usize {
    let mut widths: HashMap<ScopeId, usize> = HashMap::new();
    let mut compared = 0_usize;
    for scope in scopes.traverse(root) {
        let query = scopes[scope].expression;
        let columns = scopes.collected(ast, scope).raw_columns.len();
        let relations = scopes.references(ast, scope);
        // Of each relation, and of all by the name "": how many columns, and what a `*` compares
        let mut stars: HashMap<&str, (usize, usize)> = HashMap::new();
        let mut widest = 0;
        for (name, _) in &relations {
            let width = match scopes[scope].sources.get(name) {
                Some(Source::Scope(child)) => widths.get(child).copied().unwrap_or(1),
                Some(&Source::Table(table)) => {
                    let part = |key| Some(ast.text(table, key).to_owned());
                    let part = |key| part(key).filter(|p| !p.is_empty());
                    let asked = (part("catalog"), part("db"), ast.name(table).to_owned());
                    known
                        .get(&asked)
                        .and_then(|table| table.as_ref())
                        .map_or(1, |t| t.columns.len())
                }
                None => 1,
            };
            widest = widest.max(width);
            for name in [name.as_str(), ""] {
                let (all, compared) = stars.entry(name).or_default();
                *all = all.saturating_add(width);
                let each = width.saturating_add(4 * relations.len());
                *compared = compared.saturating_add(width.saturating_mul(each));
            }
        }
        let mut width = 0_usize;
        let projections = nodes(ast, query, "expressions");
        for &projection in &projections {
            let star = ast.is_star(projection);
            let star = star.then(|| stars.get(ast.text(projection, "table")));
            let (all, each) = star.flatten().copied().unwrap_or((1, 0));
            width = width.saturating_add(all);
            compared = compared.saturating_add(each);
        }
        if let Some(left) = scopes[scope].set_operation_scopes.first() {
            width = widths.get(left).copied().unwrap_or(1);
        }
        widths.insert(scope, width);
        // The select list is looked through too, which is quicker
        let each = widest.saturating_add(4 * relations.len() + projections.len() / 16);
        compared = compared.saturating_add(columns.saturating_mul(each));
    }
    compared
}

/// Makes `FROM cte AS r(b, a)` a `FROM (SELECT * FROM cte) AS r(b, a)`: the annotator, like
/// sqlglot, takes the column list of a derived table only.
fn expand_renamed_ctes(ast: &mut Ast, query: NodeId) -> Result<(), SqlglotError> {
    let renamed: Vec<NodeId> = ast
        .walk(query, true)
        .filter(|&node| {
            ast.is(node, Kind::Table)
                && !ast.alias_column_names(node).is_empty()
                && ast.text(node, "db").is_empty()
                && cte_of(ast, node, ast.name(node)).is_some()
        })
        .collect();
    for table in renamed {
        let (Some(name), Some(alias)) = (ast.child(table, "this"), ast.child(table, "alias"))
        else {
            continue;
        };
        let mut copy = Ast::new();
        let root = copy.copy_from(ast, name);
        let name = ast.copy_from(&copy, root);
        let inner = ast.create(Kind::Table, [("this", Value::Node(name))]);
        let star = ast.create(Kind::Star, []);
        let select = ast.select(&[star], false).map_err(expr_error)?;
        ast.from_(select, inner, false);
        let subquery = ast.create(Kind::Subquery, [("this", Value::Node(select))]);
        ast.replace(table, Value::Node(subquery));
        ast.set(subquery, "alias", Value::Node(alias));
    }
    Ok(())
}

/// The SQL of a data type, unless a part of it is not known or it has more than `left` nodes.
fn written(
    ast: &mut Ast,
    dialect: &Dialect,
    data_type: NodeId,
    left: &mut usize,
) -> Option<String> {
    let size = ast.walk(data_type, true).take(*left + 1).count();
    *left = left.checked_sub(size)?;
    let known = ast.walk(data_type, true).all(|node| {
        let unknown = |t| matches!(t, DType::UNKNOWN | DType::NULL);
        !(ast.is(node, Kind::DataType) && ast.this(node).as_dtype().is_some_and(unknown))
    });
    if !known {
        return None;
    }
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, data_type);
    dialect
        .generate_in_place(&mut copy, root, Default::default())
        .ok()
}
