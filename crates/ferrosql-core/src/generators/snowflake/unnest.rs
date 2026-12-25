//! The `SELECT` steps of `SnowflakeGenerator` that rewrite `UNNEST`.

use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, helpers};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Generator, Sql};
use crate::optimizer::scope::{Dict, build_scope, find_all_in_scope, find_new_name, walk_in_scope};

type Res<T = NodeId> = Result<T, SqlglotError>;

fn identifiers(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    helpers::nodes(ast, id, key)
}

fn map_unit(ast: &mut Ast, unit: NodeId) -> Res {
    let snowflake = Dialect::get_or_raise("snowflake")?;
    Ok(helpers::map_date_part(ast, unit, &snowflake))
}

// py: generators/snowflake.py::_unnest_generate_date_array
fn unnest_generate_date_array(ast: &mut Ast, unnest: NodeId, array: NodeId) -> Res<()> {
    let (Some(start), Some(end), Some(step)) = (
        ast.child(array, "start"),
        ast.child(array, "end"),
        ast.child(array, "step"),
    ) else {
        return Ok(());
    };
    if !ast.is(step, Kind::Interval) || ast.name(step) != "1" {
        return Ok(());
    }
    let unit = ast.child(step, "unit");

    let value = match ast.child(unnest, "alias") {
        Some(alias) => {
            let alias = ast.copy(alias);
            identifiers(ast, alias, "columns").first().copied()
        }
        None => None,
    };
    let value_name = value.map_or_else(|| "value".to_owned(), |id| ast.name(id).to_owned());
    let value = match value {
        Some(value) => ast.copy(value),
        None => ast.column(Name::Str("value"), [None, None, None], &[], None, false)?,
    };

    // The next value of the sequence is added to the start date
    let step_unit = match unit {
        Some(unit) => Some(map_unit(ast, unit)?),
        None => None,
    };
    let int = ast.cast(value, &DType::INT.into(), &[], true)?;
    let date = ast.cast(start, &DType::DATE.into(), &[], true)?;
    let args = [
        ("this", date.into()),
        ("expression", int.into()),
        ("unit", step_unit.into()),
    ];
    let date_add = ast.create(Kind::DateAdd, args);

    // `DATEDIFF` counts the values of the sequence
    let diff_unit = match unit {
        Some(unit) => Some(map_unit(ast, unit)?),
        None => None,
    };
    let args = [
        ("this", end.into()),
        ("expression", start.into()),
        ("unit", diff_unit.into()),
        ("date_part_boundary", true.into()),
    ];
    let diff = ast.create(Kind::DateDiff, args);
    let one = ast.number("1");
    let count = ast.binop(diff, Kind::Add, &Convert::Node(one), false);
    let zero = ast.number("0");
    let args = [
        ("start", zero.into()),
        ("end", count.into()),
        ("is_end_exclusive", true.into()),
    ];
    let sequence = ast.create(Kind::GenerateSeries, args);
    ast.set(unnest, "expressions", vec![sequence]);

    let parent = ast[unnest].parent;
    if let Some(join) = parent.filter(|&parent| ast.is(parent, Kind::Join)) {
        let Some(select) = ast[join].parent.filter(|&p| ast.is(p, Kind::Select)) else {
            return Ok(());
        };
        if let Some((mut scopes, root)) = build_scope(ast, select)? {
            for column in scopes.columns(ast, root)? {
                if ast.name(column).to_lowercase() != value_name.to_lowercase() {
                    continue;
                }
                let projected = ast[column]
                    .parent
                    .is_some_and(|parent| ast.is(parent, Kind::Select));
                let replacement = match projected {
                    true => ast.alias_(date_add, Some(Name::Str(&value_name)), None, None, true)?,
                    false => date_add,
                };
                ast.replace(column, replacement);
            }
        }
        if let Some(this) = ast.child(join, "this") {
            ast.pop(this);
            let lateral = ast.create(Kind::Lateral, [("this", this.into())]);
            let joined = ast.create(Kind::Join, [("this", lateral.into())]);
            ast.replace(join, joined);
        }
    } else {
        let aliased = ast.alias_(date_add, Some(Name::Str(&value_name)), None, None, true)?;
        let select = ast.select(&[aliased], false)?;
        let source = ast.copy(unnest);
        let select = ast.from_(select, source, false);
        let alias = ast.child(unnest, "alias").map(|alias| ast.copy(alias));
        let subquery = ast.subquery(select, None, false)?;
        ast.set(subquery, "alias", Value::from(alias));
        ast.replace(unnest, subquery);
    }
    Ok(())
}

// py: generators/snowflake.py::_transform_generate_date_array
pub(super) fn generate_date_array(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    // Lazy, as `find_all` is: a replaced array is copied and visited again
    let mut done = Vec::new();
    loop {
        let next = ast
            .walk(expression, true)
            .find(|&node| ast.is(node, Kind::GenerateDateArray) && !done.contains(&node));
        let Some(array) = next else {
            break;
        };
        done.push(array);
        let Some(parent) = ast[array].parent else {
            continue;
        };
        if !ast.is(parent, Kind::Unnest) {
            let copy = ast.copy(array);
            let unnest = ast.create(Kind::Unnest, [("expressions", vec![copy].into())]);
            let star = ast.create(Kind::Star, []);
            let aggregate = ast.create(Kind::ArrayAgg, [("this", star.into())]);
            let select = ast.select(&[aggregate], false)?;
            let select = ast.from_(select, unnest, false);
            let subquery = ast.subquery(select, None, false)?;
            ast.replace(array, subquery);
        } else if ast[parent]
            .parent
            .is_some_and(|outer| ast.is_any(outer, &[Kind::From, Kind::Join]))
            && let [first] = helpers::nodes(ast, parent, "expressions")[..]
        {
            unnest_generate_date_array(ast, parent, first)?;
        }
    }
    Ok(expression)
}

/// The column names an unnest of a literal array of structs produces.
fn struct_columns(ast: &Ast, unnest: NodeId) -> Vec<String> {
    for array in helpers::nodes(ast, unnest, "expressions") {
        if !ast.is(array, Kind::Array) {
            continue;
        }
        for item in helpers::nodes(ast, array, "expressions") {
            let fields = helpers::nodes(ast, item, "expressions");
            if ast.is(item, Kind::Struct)
                && !fields.is_empty()
                && fields.iter().all(|&field| ast.is(field, Kind::PropertyEQ))
            {
                return fields
                    .iter()
                    .filter_map(|&field| ast.child(field, "this"))
                    .map(|this| ast.name(this).to_lowercase())
                    .collect();
            }
        }
    }
    Vec::new()
}

// py: generators/snowflake.py::_qualify_unnested_columns
pub(super) fn qualify_unnested_columns(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    let Some((mut scopes, root)) = build_scope(ast, expression)? else {
        return Ok(expression);
    };
    let unnests = find_all_in_scope(ast, expression, Kind::Unnest);
    if unnests.is_empty() {
        return Ok(expression);
    }

    let mut taken: Dict<()> = Dict::default();
    for (name, _) in &scopes[root].sources.0 {
        taken.set(name, ());
    }
    let mut column_source: Dict<NodeId> = Dict::default();
    let mut qualified: Vec<(NodeId, NodeId)> = Vec::new();
    let mut identifier = None;
    let mut offset = String::new();
    let original = ast.copy(expression);

    for unnest in unnests {
        let parent = ast[unnest].parent;
        if !parent.is_some_and(|parent| ast.is_any(parent, &[Kind::From, Kind::Join])) {
            continue;
        }
        let mut columns = struct_columns(ast, unnest);
        identifier = match ast.child(unnest, "alias") {
            None => {
                let name = find_new_name(&taken, "value");
                taken.set(&name, ());
                // The same shape as BigQuery's, corrected when the `Unnest` is generated
                let table = [Name::Str(&name)];
                let aliased = ast.alias_(unnest, None, Some(&table), None, true)?;
                scopes.replace(ast, root, unnest, aliased);
                ast.child(aliased, "alias")
                    .and_then(|alias| identifiers(ast, alias, "columns").first().copied())
            }
            Some(alias) => ast
                .child(alias, "this")
                .or_else(|| identifiers(ast, alias, "columns").first().copied()),
        };
        let Some(name) = identifier.filter(|&id| ast.is(id, Kind::Identifier)) else {
            return Ok(original);
        };
        // An offset alias takes precedence over an implicit struct field of the same name
        offset = ast.text(unnest, "offset").to_lowercase();
        columns.retain(|column| *column != offset);
        qualified.push((unnest, name));
        for column in columns {
            column_source.set(&column.to_lowercase(), name);
        }
    }

    for column in scopes.columns(ast, root)? {
        if !ast.text(column, "table").is_empty() {
            continue;
        }
        let name = ast.name(column).to_lowercase();
        let mut table = column_source.get(&name).copied();
        if let Some(last) = identifier
            && table.is_none()
            && scopes[root].sources.0.len() == 1
            && name != ast.name(last).to_lowercase()
            && name != offset
        {
            let ancestor = ast.find_ancestor(column, &[Kind::Unnest, Kind::Select]);
            if let Some(ancestor) = ancestor.filter(|&node| ast.is(node, Kind::Unnest))
                && let Some(&(_, own)) = qualified
                    .iter()
                    .rev()
                    .find(|&&(unnest, _)| ast.eq(unnest, ancestor))
                && ast.name(own).to_lowercase() == ast.name(last).to_lowercase()
            {
                continue;
            }
            table = Some(last);
        }
        let table = table.map(|table| ast.copy(table));
        ast.set(column, "table", Value::from(table));
    }
    Ok(expression)
}

/// `find_all_in_scope(expression, exp.Column, include_udtfs=True)`.
#[recursive::recursive]
fn columns_with_udtfs(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    let mut found = Vec::new();
    for node in walk_in_scope(ast, expression) {
        if ast.is(node, Kind::Column) {
            found.push(node);
        }
        // The walk yields a `FROM` or `JOIN` table function but not what is inside it
        let skipped = node != expression
            && ast.is(node, Kind::UDTF)
            && ast[node].parent.is_some_and(|parent| {
                ast.is_any(parent, &[Kind::From, Kind::Join]) || ast[node].kind == Kind::Lateral
            });
        if skipped {
            for child in ast.iter_expressions(node) {
                found.extend(columns_with_udtfs(ast, child));
            }
        }
    }
    found
}

// py: generators/snowflake.py::_eliminate_dot_variant_lookup
pub(super) fn dot_variant_lookup(ast: &mut Ast, expression: NodeId) -> Res {
    if !ast.is(expression, Kind::Select) {
        return Ok(expression);
    }
    // Only BigQuery's `UNNEST` has a `TableAlias` with columns and no name
    let mut aliases = Vec::new();
    for unnest in find_all_in_scope(ast, expression, Kind::Unnest) {
        if let Some(alias) = ast.child(unnest, "alias")
            && ast.is(alias, Kind::TableAlias)
            && ast.child(alias, "this").is_none()
            && let [column] = identifiers(ast, alias, "columns")[..]
        {
            aliases.push(ast.name(column).to_owned());
        }
    }
    if aliases.is_empty() {
        return Ok(expression);
    }
    for column in columns_with_udtfs(ast, expression) {
        let Some(table) = ast.child(column, "table") else {
            continue;
        };
        if !aliases.iter().any(|alias| alias == ast.name(table)) {
            continue;
        }
        let key = ast.name(column).to_owned();
        let key = ast.string(&key);
        let args = [("this", table.into()), ("expressions", vec![key].into())];
        let projected = ast[column].parent == Some(expression);
        let this = ast.child(column, "this");
        let bracket = ast.create(Kind::Bracket, args);
        let replacement = match this.filter(|_| projected) {
            // The projection keeps its name
            Some(this) => {
                let this = ast.copy(this);
                ast.alias_(bracket, Some(Name::Node(this)), None, None, true)?
            }
            None => bracket,
        };
        ast.replace(column, replacement);
    }
    Ok(expression)
}

// py: generators/snowflake.py::SnowflakeGenerator.unnest_sql
pub(super) fn unnest_sql(g: &mut Generator, id: NodeId) -> Sql {
    let alias = g.ast.child(id, "alias");
    let offset = g.ast.child(id, "offset");
    let columns = alias.map_or_else(Vec::new, |alias| identifiers(&g.ast, alias, "columns"));
    let value = match columns.first() {
        Some(&column) => column,
        None => g.ast.to_identifier(Name::Str("value"), None, false)?,
    };
    let mut names = Vec::with_capacity(6);
    for name in ["seq", "key", "path"] {
        names.push(g.ast.to_identifier(Name::Str(name), None, false)?);
    }
    names.push(match offset {
        Some(offset) => {
            g.ast.pop(offset);
            offset
        }
        None => g.ast.to_identifier(Name::Str("index"), None, false)?,
    });
    names.push(value);
    names.push(g.ast.to_identifier(Name::Str("this"), None, false)?);
    let alias = match alias {
        Some(alias) => {
            g.ast.set(alias, "columns", names);
            alias
        }
        None => {
            let this = g.ast.to_identifier(Name::Str("_u"), None, false)?;
            let args = [("this", this.into()), ("columns", names.into())];
            g.ast.create(Kind::TableAlias, args)
        }
    };

    let input = match helpers::nodes(&g.ast, id, "expressions").first() {
        Some(&input) => g.sql(input)?,
        None => return Err(SqlglotError::Value("UNNEST without an input".to_owned())),
    };
    let input = match input.starts_with("INPUT =>") {
        true => input,
        false => format!("INPUT => {input}"),
    };
    let parent = g.ast[id].parent;
    let parent_is = |g: &Generator, kind| parent.is_some_and(|parent| g.ast.is(parent, kind));
    let explode = match parent_is(g, Kind::Lateral) {
        true => format!("FLATTEN({input})"),
        false => format!("TABLE(FLATTEN({input}))"),
    };
    let alias = g.sql(alias)?;
    let alias = match alias.is_empty() {
        true => alias,
        false => format!(" AS {alias}"),
    };
    let in_source = [Kind::From, Kind::Join, Kind::Lateral]
        .into_iter()
        .any(|kind| parent_is(g, kind));
    let value = match in_source {
        true => String::new(),
        false => format!("{} FROM ", g.sql(value)?),
    };
    Ok(format!("{value}{explode}{alias}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generator::GeneratorOptions;

    #[test]
    fn select_steps_leave_other_nodes_alone() {
        let mut ast = Ast::new();
        let node = ast.number("1");
        for step in [
            generate_date_array,
            qualify_unnested_columns,
            dot_variant_lookup,
        ] {
            assert_eq!(step(&mut ast, node), Ok(node));
        }
    }

    // sqlglot raises an `IndexError` here
    #[test]
    fn unnest_without_an_input_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
        let mut ast = Ast::new();
        let unnest = ast.create(Kind::Unnest, []);
        let dialect = Dialect::get_or_raise("snowflake")?;
        let mut generator = Generator::new(dialect, GeneratorOptions::default(), ast)?;
        assert!(matches!(
            generator.sql(unnest),
            Err(SqlglotError::Value(_))
        ));
        Ok(())
    }
}
