//! Port of `sqlglot/parsers/starrocks.py`.

use super::doris::{matched_word, parse_composite_key_property, partition_by_range, wrapped_string};
use super::mysql::{self, Partitioned};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::generator::{Generator, GeneratorOptions};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_bracket",
        "_parse_create",
        "_parse_partition_property",
        "_parse_partitioned_by",
        "_parse_pivot",
        "_parse_refresh",
        "_parse_unnest",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_create = parse_create;
    hooks.ddl.parse_partitioned_by = parse_partitioned_by;
    hooks.ddl.parse_refresh = parse_refresh;
    hooks.primary.parse_bracket = parse_bracket;
    hooks.query.parse_unnest = parse_unnest;
    hooks.query.parse_pivot = parse_pivot;
}

// py: parsers/starrocks.py::StarRocksParser._parse_pivot
fn parse_pivot(p: &mut Parser) -> Res {
    let Some(pivot) = p.parse_pivot_base()? else {
        return Ok(None);
    };
    if p.ast.get(pivot, "unpivot").truthy() {
        return Ok(Some(pivot));
    }
    let aggregations: Vec<NodeId> = nodes(p.ast.expressions(pivot));
    let names: Vec<String> = match aggregations.len() > 1 {
        true => aggregations.iter().map(|&a| p.ast.alias(a).to_owned()).collect(),
        false => vec![String::new()],
    };
    if names.len() > 1 && names.iter().any(String::is_empty) {
        // Unaliased aggregate names depend on StarRocks' column resolution.
        p.ast.set(pivot, "columns", Vec::<NodeId>::new());
        return Ok(Some(pivot));
    }

    let mut columns = Vec::new();
    let field = p.ast.get(pivot, "fields").items().first().and_then(Value::as_node);
    let values: Vec<NodeId> = field.map_or_else(Vec::new, |f| nodes(p.ast.expressions(f)));
    for value in values {
        let name = if p.ast.is(value, Kind::PivotAlias) {
            p.ast.alias(value).to_owned()
        } else if p.ast.is(value, Kind::Tuple) {
            let parts: Vec<String> = nodes(p.ast.expressions(value))
                .into_iter()
                .map(|e| sql_without_comments(p, e))
                .collect::<Res<_>>()?;
            format!("{{{}}}", parts.join(","))
        } else {
            sql_without_comments(p, value)?
        };
        for agg in &names {
            let column = match agg.is_empty() {
                true => p.ast.identifier(&name, None),
                false => p.ast.identifier(&format!("{name}_{agg}"), None),
            };
            columns.push(column);
        }
    }
    p.ast.set(pivot, "columns", columns);
    Ok(Some(pivot))
}

fn nodes(values: &[Value]) -> Vec<NodeId> {
    values.iter().filter_map(Value::as_node).collect()
}

/// `node.sql(dialect=self.dialect, comments=False)`.
fn sql_without_comments(p: &Parser, node: NodeId) -> Res<String> {
    let mut ast = Ast::new();
    let root = ast.copy_from(&p.ast, node);
    let options = GeneratorOptions {
        comments: false,
        ..GeneratorOptions::default()
    };
    Generator::new(p.dialect.clone(), options, ast)?.generate(root)
}

// py: parsers/starrocks.py::StarRocksParser.PROPERTY_PARSERS
// py: parsers/starrocks.py::StarRocksParser.CONSTRAINT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Property, Key::Str("AGGREGATE")) => {
            |p| parse_composite_key_property(p, Kind::AggregateKeyProperty)
        }
        (Table::Property, Key::Str("UNIQUE")) => {
            |p| parse_composite_key_property(p, Kind::UniqueKeyProperty)
        }
        (Table::Property, Key::Str("ROLLUP")) => parse_rollup_property,
        (Table::Property, Key::Str("REFRESH")) => parse_refresh_property,
        (
            Table::Constraint,
            Key::Str("SUM" | "MAX" | "MIN" | "REPLACE" | "REPLACE_IF_NOT_NULL" | "HLL_UNION"),
        ) => |p| {
            let name = p.prev_upper();
            Ok(Some(p.ast.var(Name::Str(&name))?))
        },
        _ => return None,
    })
}

fn date_add(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    helpers::build_date_delta_with_interval(&mut p.ast, args, kind, Some("DAY"))
}

/// `seq_get(args, index)`.
fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/starrocks.py::_build_time_slice
fn build_time_slice(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let interval = args.get(1).is_some_and(|&a| p.ast.is(a, Kind::Interval));
    let (slice, boundary) = if interval {
        let slice = helpers::build_date_delta_with_interval(&mut p.ast, &args, Kind::TimeSlice, None)?;
        (slice, args.get(2).copied())
    } else {
        let values = args.iter().copied().map(Value::Node).collect();
        let slice = p.ast.from_arg_list(Kind::TimeSlice, values);
        (slice, args.get(3).copied())
    };
    if let Some(amount) = p.ast.child(slice, "expression")
        && p.ast.is_string(amount)
        && p.ast.name(amount).trim().parse::<i128>().is_ok()
    {
        let text = p.ast.name(amount).to_owned();
        let number = p.ast.number(&text);
        p.ast.set(slice, "expression", number);
    }
    if let Some(boundary) = boundary {
        let ceil = p.ast.name(boundary).to_uppercase() == "CEIL";
        let kind = p.ast.string(if ceil { "END" } else { "START" });
        p.ast.set(slice, "kind", kind);
    }
    // StarRocks anchors slices at 0001-01-01, unlike Snowflake's 1970-01-01 epoch
    let origin = p.ast.string("0001-01-01");
    p.ast.set(slice, "origin", origin);
    Ok(slice)
}

// py: parsers/starrocks.py::StarRocksParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ADDDATE" | "DATE_ADD" => |p, args| date_add(p, &args, Kind::DateAdd),
        "DATE_SUB" | "SUBDATE" => |p, args| date_add(p, &args, Kind::DateSub),
        "DATE_TRUNC" => |p, args| Ok(helpers::build_timestamp_trunc(&mut p.ast, &args)),
        "DATE_DIFF" => |p, args| {
            Ok(p.ast.create(
                Kind::DateDiff,
                [
                    ("this", arg(&args, 1)),
                    ("expression", arg(&args, 2)),
                    ("unit", arg(&args, 0)),
                ],
            ))
        },
        "LIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, false)),
        "MAP" => crate::parser::port::var_map,
        "TABLE" => |p, args| {
            Ok(p.ast
                .create(Kind::TableFromRows, [("this", arg(&args, 0))]))
        },
        // `None` for fewer than two arguments is left to the validation of `TimeSlice`
        "TIME_SLICE" => build_time_slice,
        _ => return None,
    })
}

// py: parsers/starrocks.py::StarRocksParser._parse_rollup_property
fn parse_rollup_property(p: &mut Parser) -> Res {
    fn rollup_index(p: &mut Parser) -> Res {
        let this = p.parse_id_var_default()?;
        let expressions = p.parse_wrapped_id_vars(false)?;
        let from_index = match p.match_text_seq(&["FROM"]) {
            true => p.parse_id_var_default()?,
            false => None,
        };
        let properties = match p.match_text_seq(&["PROPERTIES"]) {
            true => {
                let items = p.parse_wrapped_properties()?;
                Some(p.expression(Kind::Properties, [("expressions", items.into())])?)
            }
            false => None,
        };
        p.expression(
            Kind::RollupIndex,
            [
                ("this", this.into()),
                ("expressions", expressions.into()),
                ("from_index", from_index.into()),
                ("properties", properties.into()),
            ],
        )
        .map(Some)
    }
    let expressions = p.parse_wrapped_csv(false, rollup_index)?;
    p.expression(Kind::RollupProperty, [("expressions", expressions.into())])
        .map(Some)
}

// py: parsers/starrocks.py::StarRocksParser._parse_create
fn parse_create(p: &mut Parser) -> Res {
    let create = p.parse_create_base()?;
    // Starrocks' primary key is defined outside of the schema, so we need to move it there
    if let Some(create) = create
        && p.ast.is(create, Kind::Create)
        && let Some(schema) = p.ast.child(create, "this")
        && p.ast.is(schema, Kind::Schema)
        && let Some(properties) = p.ast.child(create, "properties")
        && let Some(primary_key) = p.ast.find(properties, &[Kind::PrimaryKey], true)
    {
        p.ast.pop(primary_key);
        p.ast.append(schema, "expressions", primary_key);
    }
    Ok(create)
}

// py: parsers/starrocks.py::StarRocksParser._parse_bracket
fn parse_bracket(p: &mut Parser, this: Option<NodeId>) -> Res {
    let is_map_literal = this.is_some_and(|this| {
        p.ast.is(this, Kind::Column)
            && p.ast.child(this, "table").is_none()
            && p.ast.name(this).to_uppercase() == "MAP"
    }) && p.peek(TokenType::L_BRACE);

    let bracket = p.parse_bracket_base(this)?;
    let Some(bracket) = bracket.filter(|_| is_map_literal) else {
        return Ok(bracket);
    };

    // Wrap the literal itself, not any subscripts that follow it, e.g. map{...}[1]
    let mut literal = bracket;
    while p.ast.is(literal, Kind::Bracket)
        && let Some(inner) = p.ast.child(literal, "this")
    {
        literal = inner;
    }
    let copy = p.ast.copy(literal);
    let to_map = p.expression(Kind::ToMap, [("this", copy.into())])?;
    if literal == bracket {
        return Ok(Some(to_map));
    }
    p.ast.replace(literal, to_map);
    Ok(Some(bracket))
}

// py: parsers/starrocks.py::StarRocksParser._parse_unnest
fn parse_unnest(p: &mut Parser, with_alias: bool) -> Res {
    let unnest = p.parse_unnest_base(with_alias)?;
    if let Some(unnest) = unnest {
        let alias = match p.ast.child(unnest, "alias") {
            Some(alias) => alias,
            None => {
                // Starrocks defaults to naming the table alias as "unnest"
                let this = p.ast.to_identifier(Name::Str("unnest"), None, true)?;
                let alias = p.ast.create(Kind::TableAlias, [("this", this.into())]);
                p.ast.set(unnest, "alias", alias);
                alias
            }
        };
        // Starrocks defaults to naming the UNNEST column as "unnest" if it's not otherwise
        // specified. With several arrays every column is named "unnest", so none is added.
        if p.ast.get(alias, "columns").items().is_empty() && p.ast.expressions(unnest).len() == 1 {
            let column = p.ast.to_identifier(Name::Str("unnest"), None, true)?;
            p.ast.set(alias, "columns", vec![Value::Node(column)]);
        }
    }
    Ok(unnest)
}

// py: parsers/starrocks.py::StarRocksParser._parse_partitioned_by
fn parse_partitioned_by(p: &mut Parser) -> Res<NodeId> {
    let expressions = p.parse_wrapped_csv(true, |p| p.parse_assignment())?;
    let schema = p
        .ast
        .create(Kind::Schema, [("expressions", expressions.into())]);
    p.expression(Kind::PartitionedByProperty, [("this", schema.into())])
}

// py: parsers/starrocks.py::StarRocksParser._parse_partition_property
pub(super) fn parse_partition_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    match mysql::partition_property(p, mysql::parse_partition_range_value)? {
        Partitioned::Nothing => Ok(vec![p.parse_partitioned_by()?]),
        Partitioned::Property(property) => Ok(vec![property]),
        Partitioned::Expressions(expressions) => {
            let dynamic = parse_partitioning_granularity_dynamic;
            let property = partition_by_range(p, expressions, "START", dynamic)?;
            Ok(property.into_iter().collect())
        }
    }
}

// py: parsers/starrocks.py::StarRocksParser._parse_partitioning_granularity_dynamic
fn parse_partitioning_granularity_dynamic(p: &mut Parser) -> Res {
    p.match_text_seq(&["START"]);
    let start = wrapped_string(p)?;
    p.match_text_seq(&["END"]);
    let end = wrapped_string(p)?;
    p.match_text_seq(&["EVERY"]);
    let every = p.parse_wrapped(false, |p| match p.parse_interval(true, true)? {
        Some(interval) => Ok(Some(interval)),
        None => p.parse_number(),
    })?;
    p.expression(
        Kind::PartitionByRangePropertyDynamic,
        [
            ("start", start.into()),
            ("end", end.into()),
            ("every", every.into()),
        ],
    )
    .map(Some)
}

// py: parsers/starrocks.py::StarRocksParser._parse_refresh_property
fn parse_refresh_property(p: &mut Parser) -> Res {
    let method = matched_word(p, &["DEFERRED", "IMMEDIATE"]);
    let kind = matched_word(p, &["ASYNC", "MANUAL"]);
    let start: Value = match p.match_text_seq(&["START"]) {
        true => wrapped_string(p)?.into(),
        false => false.into(),
    };
    let (mut every, mut unit) = (None, None);
    if p.match_text_seq(&["EVERY"]) {
        p.match_l_paren(None)?;
        p.match_text_seq(&["INTERVAL"]);
        every = p.parse_number()?;
        unit = p.parse_var(true, None, false)?;
        p.match_r_paren(None)?;
    }
    p.expression(
        Kind::RefreshTriggerProperty,
        [
            ("method", method),
            ("kind", kind),
            ("starts", start),
            ("every", every.into()),
            ("unit", unit.into()),
        ],
    )
    .map(Some)
}

// py: parsers/starrocks.py::StarRocksParser._parse_refresh
fn parse_refresh(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["MATERIALIZED", "VIEW"]) {
        return p.parse_refresh_base();
    }
    // _parse_table would read PARTITION and FORCE as partition selection and an index hint
    let this = p.parse_table_parts_default()?;
    let (mut partition_start, mut partition_end) = (None, None);
    if p.match_text_seq(&["PARTITION", "START"]) {
        partition_start = wrapped_string(p)?;
        p.match_text_seq(&["END"]);
        partition_end = wrapped_string(p)?;
    }
    let force = p.match_text_seq(&["FORCE"]);
    let mode = if p.match_text_seq(&["WITH", "SYNC", "MODE"]) {
        Some("SYNC")
    } else if p.match_text_seq(&["WITH", "ASYNC", "MODE"]) {
        Some("ASYNC")
    } else {
        None
    };
    p.expression(
        Kind::Refresh,
        [
            ("this", this.into()),
            ("kind", "MATERIALIZED VIEW".into()),
            ("partition_start", partition_start.into()),
            ("partition_end", partition_end.into()),
            ("force", force.into()),
            ("mode", mode.into()),
        ],
    )
    .map(Some)
}
