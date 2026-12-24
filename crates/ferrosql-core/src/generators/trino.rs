//! Port of `sqlglot/generators/trino.py`.

use super::GeneratorPort;
use super::presto::{amend_exploded_column_table, jsonextract_sql};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::generator::{Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["set_operation"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.query.set_operation = set_operation;
}

// py: generators/trino.py::TrinoGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArraySum => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("REDUCE({this}, 0, (acc, x) -> acc + x, acc -> acc)"))
        },
        Kind::ArrayUniqueAgg => {
            |g, id| Ok(format!("ARRAY_AGG(DISTINCT {})", g.sql_key(id, "this")?))
        }
        Kind::CurrentPath => |_, _| Ok("CURRENT_PATH".to_owned()),
        Kind::GroupConcat => |g, id| {
            let options = helpers::GroupConcat {
                on_overflow: true,
                ..Default::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::LocationProperty => |g, id| g.property_sql(id),
        Kind::Merge => super::postgres::merge_without_target,
        Kind::Select => |g, id| {
            let steps: [transforms::Transform; 5] = [
                transforms::eliminate_qualify,
                transforms::eliminate_distinct_on,
                |ast, id| transforms::explode_projection_to_unnest(ast, id, 1, true),
                transforms::eliminate_semi_and_anti_joins,
                amend_exploded_column_table,
            ];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::StabilityProperty => |g, id| {
            Ok(match g.ast.name(id) == "IMMUTABLE" {
                true => "DETERMINISTIC",
                false => "NOT DETERMINISTIC",
            }
            .to_owned())
        },
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, true),
        Kind::Trim => |g, id| helpers::trim_sql(g, id, ""),
        _ => return None,
    })
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Unnest => unnest_sql,
        // `unsupported_args("this")`
        Kind::CurrentSchema => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("CURRENT_SCHEMA".to_owned())
        },
        Kind::ConcatWs => concatws_sql,
        Kind::FunctionSpecification => functionspecification_sql,
        Kind::IfBlock => ifblock_sql,
        Kind::CaseStatement => casestatement_sql,
        Kind::WhileBlock => |g, id| {
            let condition = g.sql_key(id, "this")?;
            let body = g.sql_key(id, "body")?;
            labelled(g, id, format!("WHILE {condition} DO {body}; END WHILE"))
        },
        Kind::LoopBlock => |g, id| {
            let body = g.sql_key(id, "body")?;
            labelled(g, id, format!("LOOP {body}; END LOOP"))
        },
        Kind::RepeatBlock => |g, id| {
            let body = g.sql_key(id, "body")?;
            let until = g.sql_key(id, "until")?;
            labelled(g, id, format!("REPEAT {body}; UNTIL {until} END REPEAT"))
        },
        Kind::Leave => |g, id| Ok(format!("LEAVE {}", g.sql_key(id, "this")?)),
        Kind::Iterate => |g, id| Ok(format!("ITERATE {}", g.sql_key(id, "this")?)),
        Kind::JSONExtract => json_query_sql,
        _ => return None,
    })
}

fn labelled(g: &mut Generator, id: NodeId, statement: String) -> Sql {
    let label = g.sql_key(id, "label")?;
    Ok(match g.flag(id, "label") {
        true => format!("{label}: {statement}"),
        false => statement,
    })
}

// py: generators/trino.py::TrinoGenerator.set_operation
fn set_operation(g: &mut Generator, id: NodeId) -> Sql {
    if g.flags.supports_corresponding == Some(true) && g.flag(id, "by_name") {
        let inner = g.ast.text(id, "kind").to_uppercase() == "INNER";
        if inner && g.ast.text(id, "side").is_empty() && !g.flag(id, "on") {
            let all = match g.ast.get(id, "distinct") == &Value::Bool(false) {
                true => " ALL",
                false => "",
            };
            let key = g.ast[id].kind.info().key.to_uppercase();
            return Ok(format!("{key}{all} CORRESPONDING"));
        }
        g.unsupported("CORRESPONDING only supports INNER BY NAME without an ON clause")?;
    }
    g.set_operation_base(id)
}

// py: generators/trino.py::TrinoGenerator.unnest_sql
fn unnest_sql(g: &mut Generator, id: NodeId) -> Sql {
    let columns = Some(("_value", "_ordinality"));
    let Some(query) = transforms::unnest_with_offset(&mut g.ast, id, false, columns)? else {
        return g.unnest_sql(id);
    };
    if g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Join))
    {
        let lateral = g.ast.create(Kind::Lateral, [("this", query.into())]);
        return g.sql(lateral);
    }
    g.sql(query)
}

// py: generators/trino.py::TrinoGenerator.concatws_sql
fn concatws_sql(g: &mut Generator, id: NodeId) -> Sql {
    let items = helpers::nodes(&g.ast, id, "expressions");
    if !g.flag(id, "flatten") || items.is_empty() {
        return g.concatws_sql(id);
    }
    let (mut arrays, mut has_array, mut has_unknown) = (Vec::new(), false, false);
    for &arg in &items[1..] {
        let arg = if g.ast.is(arg, Kind::Array) || g.ast.is_type(arg, &[DType::ARRAY]) {
            has_array = true;
            let text = g.ast.data_type(DType::TEXT);
            let parts = [
                ("this", Value::DType(DType::ARRAY)),
                ("expressions", vec![text].into()),
                ("nested", true.into()),
            ];
            let array_of_text = g.ast.create(Kind::DataType, parts);
            let cast = g.ast.cast(arg, &array_of_text.into(), &[], true)?;
            let empty = g.ast.create(Kind::Array, []);
            let parts = [("this", cast.into()), ("expressions", vec![empty].into())];
            g.ast.create(Kind::Coalesce, parts)
        } else {
            let untyped = g.ast.type_of(arg).is_none() || g.ast.is_type(arg, &[DType::UNKNOWN]);
            if untyped && !g.ast.is_any(arg, &[Kind::Literal, Kind::Boolean, Kind::Null]) {
                has_unknown = true;
            }
            let text = helpers::cast(&mut g.ast, arg, DType::TEXT)?;
            g.ast
                .create(Kind::Array, [("expressions", vec![text].into())])
        };
        arrays.push(arg);
    }
    if has_unknown {
        g.unsupported("Cannot transpile CONCAT_WS with unknown argument types to Trino.")?;
    }
    if !has_array {
        return g.concatws_sql(id);
    }
    let array = match arrays[..] {
        [only] => only,
        [first, ref rest @ ..] => {
            let parts = [("this", first.into()), ("expressions", rest.to_vec().into())];
            g.ast.create(Kind::ArrayConcat, parts)
        }
        [] => return Err(SqlglotError::Value("list index out of range".to_owned())),
    };
    g.func("CONCAT_WS", &[items[0].into(), array.into()])
}

// py: generators/trino.py::TrinoGenerator.functionspecification_sql
fn functionspecification_sql(g: &mut Generator, id: NodeId) -> Sql {
    let characteristics = match g.ast.child(id, "characteristics") {
        Some(characteristics) => g.properties(characteristics, " ", " ", false)?,
        None => String::new(),
    };
    let with = match g.ast.child(id, "properties") {
        Some(properties) => format!(" {}", g.with_properties(properties)?),
        None => String::new(),
    };
    let body = g.sql_key(id, "expression")?;
    let this = g.sql_key(id, "this")?;
    Ok(format!("FUNCTION {this}{characteristics}{with} {body}"))
}

// py: generators/trino.py::TrinoGenerator.ifblock_sql
fn ifblock_sql(g: &mut Generator, id: NodeId) -> Sql {
    // ELSEIF chains are nested into `false`; this flattens them back out
    let mut branches: Vec<String> = Vec::new();
    let mut node = Some(id);
    while let Some(block) = node.filter(|&block| g.ast.is(block, Kind::IfBlock)) {
        let keyword = if branches.is_empty() { "IF" } else { "ELSEIF" };
        let condition = g.sql_key(block, "this")?;
        let then = g.sql_key(block, "true")?;
        branches.push(format!("{keyword} {condition} THEN {then};"));
        node = g.ast.child(block, "false");
    }
    if let Some(node) = node {
        branches.push(format!("ELSE {};", g.sql(node)?));
    }
    Ok(format!("{} END IF", branches.join(" ")))
}

// py: generators/trino.py::TrinoGenerator.casestatement_sql
fn casestatement_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut branches = vec![match this.is_empty() {
        true => "CASE".to_owned(),
        false => format!("CASE {this}"),
    }];
    for node in helpers::nodes(&g.ast, id, "ifs") {
        let condition = g.sql_key(node, "this")?;
        let then = g.sql_key(node, "true")?;
        branches.push(format!("WHEN {condition} THEN {then};"));
    }
    if let Some(default) = g.ast.child(id, "default") {
        branches.push(format!("ELSE {};", g.sql(default)?));
    }
    branches.push("END CASE".to_owned());
    Ok(branches.join(" "))
}

// py: generators/trino.py::TrinoGenerator.jsonextract_sql
fn json_query_sql(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "json_query") {
        return jsonextract_sql(g, id);
    }
    let mut json_path = g.sql_key(id, "expression")?;
    // JSON_QUERY requires a mode specifier; a parsed JSONPath has none, so `lax` is added
    if g
        .ast
        .child(id, "expression")
        .is_some_and(|path| g.ast.is(path, Kind::JSONPath))
    {
        let quote = g.dialect.quote_start;
        let path = json_path.strip_prefix(quote).unwrap_or(&json_path);
        json_path = format!("{quote}lax {path}");
    }
    for key in ["option", "quote", "on_condition"] {
        let part = g.sql_key(id, key)?;
        if !part.is_empty() {
            json_path = format!("{json_path} {part}");
        }
    }
    let this = g.ast.get(id, "this").clone();
    g.func("JSON_QUERY", &[this, json_path.into()])
}
