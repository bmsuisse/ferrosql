//! Port of `sqlglot/parsers/clickhouse.py`.

use std::sync::Arc;

use super::{
    ColumnOperatorFn, FunctionFn, Key, ModifierFn, ParseFn, ParserPort, RangeFn, Table,
};
use crate::ast::{DType, Host, Kind, NodeId, Value};
use crate::dialects::{TokenSet, helpers};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::parser::port::{trim, var_map};
use crate::parser::query::TableArgs;
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_alias",
        "_parse_alter_table_alter",
        "_parse_assignment",
        "_parse_bracket",
        "_parse_check_constraint",
        "_parse_column_def",
        "_parse_constraint",
        "_parse_cte",
        "_parse_definer",
        "_parse_expression",
        "_parse_extract",
        "_parse_function",
        "_parse_group_concat",
        "_parse_join",
        "_parse_join_parts",
        "_parse_on_property",
        "_parse_ordered",
        "_parse_partition",
        "_parse_partitioned_by",
        "_parse_position",
        "_parse_primary_key",
        "_parse_table",
        "_parse_types",
        "_parse_user_defined_function_expression",
        "_parse_value",
        "_parse_wrapped_id_vars",
    ],
    hooks,
    parser,
    function,
    range,
    modifier,
    column_operator,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_alter_table_alter = parse_alter_table_alter;
    hooks.ddl.parse_check_constraint = parse_check_constraint;
    hooks.ddl.parse_constraint = parse_constraint;
    hooks.ddl.parse_definer = parse_definer;
    hooks.ddl.parse_on_property = parse_on_property;
    // ClickHouse allows custom expressions as partition key
    hooks.ddl.parse_partitioned_by = |p| {
        // py: parsers/clickhouse.py::ClickHouseParser._parse_partitioned_by
        let this = p.parse_assignment()?;
        p.expression(Kind::PartitionedByProperty, [("this", this.into())])
    };
    // py: parsers/clickhouse.py::ClickHouseParser._parse_primary_key
    hooks.ddl.parse_primary_key = |p, wrapped_optional, in_props, named| {
        p.parse_primary_key_base(wrapped_optional || in_props, in_props, named)
    };
    // py: parsers/clickhouse.py::ClickHouseParser._parse_user_defined_function_expression
    hooks.ddl.parse_user_defined_function_expression = |p| p.parse_lambda(false);
    hooks.expr.parse_alias = parse_alias;
    hooks.expr.parse_assignment = parse_assignment;
    hooks.expr.parse_expression = parse_expression;
    hooks.functions.parse_extract = parse_extract;
    hooks.functions.parse_function = parse_function;
    // py: parsers/clickhouse.py::ClickHouseParser._parse_position
    hooks.functions.parse_position = |p, _| p.parse_position_base(true);
    hooks.primary.parse_bracket = parse_bracket;
    hooks.primary.parse_column_def = parse_column_def;
    // py: parsers/clickhouse.py::ClickHouseParser._parse_wrapped_id_vars
    hooks.primary.parse_wrapped_id_vars = |p, _| p.parse_wrapped_id_vars_base(true);
    hooks.query.parse_join = parse_join;
    hooks.query.parse_join_parts = parse_join_parts;
    hooks.query.parse_ordered = parse_ordered;
    hooks.query.parse_partition = parse_partition;
    hooks.query.parse_table = parse_table;
    hooks.query.parse_value = parse_value;
    hooks.statement.parse_cte = parse_cte;
    hooks.types.parse_types = parse_types;
}

// py: parsers/clickhouse.py::ClickHouseParser.STATEMENT_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.UNARY_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.PLACEHOLDER_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.FUNCTION_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.PROPERTY_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.CONSTRAINT_PARSERS
// py: parsers/clickhouse.py::ClickHouseParser.ALTER_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::DETACH)) => parse_detach,
        (Table::Unary, Key::Token(TokenType::PLUS)) => parse_unary_plus,
        (Table::Placeholder, Key::Token(TokenType::L_BRACE)) => parse_query_parameter,
        (Table::FunctionParser, Key::Str(name)) => function_parser(name)?,
        (Table::Property, Key::Str("ENGINE")) => parse_engine_property,
        (Table::Property, Key::Str("REFRESH")) => parse_auto_refresh_property,
        (Table::Property, Key::Str("UUID")) => |p| {
            let this = p.parse_string()?;
            node(p, Kind::UuidProperty, this)
        },
        (Table::Constraint, Key::Str("INDEX")) => parse_index_constraint,
        (Table::Constraint, Key::Str("CODEC")) => |p| p.run_constraint("COMPRESS"),
        (Table::Constraint, Key::Str("ASSUME")) => parse_assume_constraint,
        (Table::Alter, Key::Str("MODIFY")) => |p| p.parse_alter_table_alter(),
        (Table::Alter, Key::Str("REPLACE")) => parse_alter_table_replace,
        _ => return None,
    })
}

fn function_parser(name: &str) -> Option<ParseFn> {
    Some(match name {
        "GROUPCONCAT" | "GROUP_CONCAT" => parse_group_concat,
        "ARRAYJOIN" => |p| {
            let this = p.parse_expression()?;
            node(p, Kind::Explode, this)
        },
        "QUANTILE" | "MEDIAN" => |p| parse_quantile(p, Kind::ApproxQuantile),
        "QUANTILEEXACT" | "MEDIANEXACT" => |p| parse_quantile(p, Kind::Quantile),
        "COLUMNS" => parse_columns,
        "TUPLE" => |p| {
            let args = p.parse_function_args(true)?;
            Ok(Some(from_args(p, Kind::Struct, &args)))
        },
        "AND" => |p| parse_connector_function(p, Kind::And),
        "OR" => |p| parse_connector_function(p, Kind::Or),
        "XOR" => parse_xor,
        "VIEW" => |p| {
            let select = p.parse_select(SelectArgs::default())?;
            let args = [("this", "view".into()), ("expressions", vec![Value::from(select)].into())];
            p.expression(Kind::Anonymous, args).map(Some)
        },
        _ => return None,
    })
}

// py: parsers/clickhouse.py::ClickHouseParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    (token == TokenType::GLOBAL).then_some(parse_global_in as RangeFn)
}

// py: parsers/clickhouse.py::ClickHouseParser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<ColumnOperatorFn> {
    let nested_json: ColumnOperatorFn = |p, this, field| {
        let args = [("this", this.into()), ("expression", field.into())];
        p.expression(Kind::NestedJSONSelect, args).map(Some)
    };
    (token == TokenType::DOTCARET).then_some(nested_json)
}

// py: parsers/clickhouse.py::ClickHouseParser.QUERY_MODIFIER_PARSERS
fn modifier(token: TokenType) -> Option<ModifierFn> {
    Some(match token {
        TokenType::SETTINGS => |p| {
            p.advance();
            let settings = p.parse_csv(|p| p.parse_assignment())?;
            Ok(("settings", settings.into()))
        },
        TokenType::FORMAT => |p| {
            p.advance();
            Ok(("format", p.parse_id_var(true, None)?.into()))
        },
        _ => return None,
    })
}

// py: parsers/clickhouse.py::ClickHouseParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    if let Some(unit) = name.strip_prefix("TOSTARTOF") {
        return timestamp_trunc(unit);
    }
    Some(match name {
        "REGEXPEXTRACT" | "REGEXP_EXTRACT" | "REGEXP_SUBSTR" => |p, args| {
            let keys = ["this", "expression", "group"];
            Ok(positional(p, Kind::RegexpExtract, keys, &args))
        },
        "ARRAYMAX" => |p, args| {
            Ok(build_without_extra_args(p, &args, Kind::ArrayMax, "arrayMax", false))
        },
        "ARRAYMIN" => |p, args| {
            Ok(build_without_extra_args(p, &args, Kind::ArrayMin, "arrayMin", false))
        },
        "ARRAYREVERSESORT" => {
            |p, args| Ok(build_array_sort(p, &args, "arrayReverseSort", false))
        }
        "ARRAYSORT" => |p, args| Ok(build_array_sort(p, &args, "arraySort", true)),
        "ARRAYFILTER" => |p, args| {
            let kind = Kind::ArrayFilter;
            Ok(helpers::build_array_lambda_func(&mut p.ast, &args, kind, "arrayFilter", false))
        },
        "ARRAYMAP" => |p, args| {
            let kind = Kind::Transform;
            Ok(helpers::build_array_lambda_func(&mut p.ast, &args, kind, "arrayMap", false))
        },
        "COUNTIF" => |p, args| Ok(build_count_if(p, args)),
        "DATE_ADD" | "DATEADD" => |p, args| Ok(date_delta(p, &args, Kind::DateAdd)),
        "DATE_SUB" | "DATESUB" => |p, args| Ok(date_delta(p, &args, Kind::DateSub)),
        "TIMESTAMP_SUB" | "TIMESTAMPSUB" => {
            |p, args| Ok(date_delta(p, &args, Kind::TimestampSub))
        }
        "TIMESTAMP_ADD" | "TIMESTAMPADD" => {
            |p, args| Ok(date_delta(p, &args, Kind::TimestampAdd))
        }
        "DATE_DIFF" | "DATEDIFF" | "TIMESTAMP_DIFF" | "TIMESTAMPDIFF" => build_date_diff,
        "DATE_FORMAT" | "FORMATDATETIME" => {
            |p, args| Ok(build_datetime_format(p, &args, Kind::TimeToStr))
        }
        "PARSEDATETIME" => |p, args| Ok(build_datetime_format(p, &args, Kind::ParseDatetime)),
        "ILIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::ILike, false)),
        "LIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, false)),
        "NOTLIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, true)),
        "JSONEXTRACTRAW" => |p, args| json_path(p, &args, Kind::JSONExtract),
        "JSONEXTRACTSTRING" => |p, args| json_path(p, &args, Kind::JSONExtractScalar),
        "LENGTH" => |p, args| {
            let this = args.first().copied();
            let args = [("this", this.into()), ("binary", true.into())];
            Ok(p.ast.create(Kind::Length, args))
        },
        "MAP" => var_map,
        "STR_TO_DATE" => build_str_to_date,
        "DAYOFWEEK" | "DAY_OF_WEEK" | "TODAYOFWEEK" => |p, args| {
            let kind = Kind::DayOfWeekIso;
            Ok(build_without_extra_args(p, &args, kind, "toDayOfWeek", true))
        },
        "TOISOWEEK" => |p, args| {
            Ok(build_without_extra_args(p, &args, Kind::WeekOfYear, "toISOWeek", true))
        },
        "TOISOYEAR" => |p, args| {
            Ok(build_without_extra_args(p, &args, Kind::YearOfWeekIso, "toISOYear", true))
        },
        "TOMONDAY" => |p, args| build_timestamp_trunc(p, &args, "WEEK"),
        "SHA256" => |p, args| Ok(sha2(p, &args, "256")),
        "SHA512" => |p, args| Ok(sha2(p, &args, "512")),
        "SPLITBYCHAR" => |p, args| Ok(build_split_by_char(p, args)),
        "SPLITBYREGEXP" => |p, args| Ok(build_split(p, &args, Kind::RegexpSplit)),
        "SPLITBYSTRING" => |p, args| Ok(build_split(p, &args, Kind::Split)),
        "TRIMLEFT" => |p, args| Ok(trim(p, args, "LEADING")),
        "TRIMRIGHT" => |p, args| Ok(trim(p, args, "TRAILING")),
        _ => return None,
    })
}

// Skip the 'week' unit since ClickHouse's toStartOfWeek
// uses an extra mode argument to specify the first day of the week
// py: parsers/clickhouse.py::TIMESTAMP_TRUNC_UNITS
fn timestamp_trunc(unit: &str) -> Option<FunctionFn> {
    Some(match unit {
        "MICROSECOND" => |p, args| build_timestamp_trunc(p, &args, "MICROSECOND"),
        "MILLISECOND" => |p, args| build_timestamp_trunc(p, &args, "MILLISECOND"),
        "SECOND" => |p, args| build_timestamp_trunc(p, &args, "SECOND"),
        "MINUTE" => |p, args| build_timestamp_trunc(p, &args, "MINUTE"),
        "HOUR" => |p, args| build_timestamp_trunc(p, &args, "HOUR"),
        "DAY" => |p, args| build_timestamp_trunc(p, &args, "DAY"),
        "MONTH" => |p, args| build_timestamp_trunc(p, &args, "MONTH"),
        "QUARTER" => |p, args| build_timestamp_trunc(p, &args, "QUARTER"),
        "YEAR" => |p, args| build_timestamp_trunc(p, &args, "YEAR"),
        _ => return None,
    })
}

// py: parsers/clickhouse.py::DATE_DIFF_UNIT_MAPPING
const DATE_DIFF_UNITS: &[(&str, &[&str])] = &[
    ("NANOSECOND", &["NS"]),
    ("MICROSECOND", &["US", "U"]),
    ("MILLISECOND", &["MS"]),
    ("SECOND", &["SS", "S"]),
    ("MINUTE", &["MI", "N"]),
    ("HOUR", &["HH", "H"]),
    ("DAY", &["DD", "D"]),
    ("WEEK", &["WK", "WW"]),
    ("MONTH", &["MM", "M"]),
    ("QUARTER", &["QQ", "Q"]),
    ("YEAR", &["YYYY", "YY"]),
];

fn date_diff_unit(name: &str) -> Option<&'static str> {
    let found = DATE_DIFF_UNITS.iter().find(|(unit, aliases)| {
        name == *unit || name.strip_suffix('S') == Some(unit) || aliases.contains(&name)
    });
    found.map(|(unit, _)| *unit)
}

// py: parsers/clickhouse.py::_AGG_FUNCTIONS
const AGG_FUNCTIONS: &str = "count min max sum avg any stddevPop stddevSamp varPop varSamp corr \
    covarPop covarSamp entropy exponentialMovingAverage intervalLengthSum kolmogorovSmirnovTest \
    mannWhitneyUTest median rankCorr sumKahan studentTTest welchTTest anyHeavy anyLast \
    boundingRatio first_value last_value argMin argMax avgWeighted topK approx_top_sum \
    topKWeighted deltaSum deltaSumTimestamp groupArray groupArrayLast groupConcat groupUniqArray \
    groupArrayInsertAt groupArrayMovingAvg groupArrayMovingSum groupArraySample groupBitAnd \
    groupBitOr groupBitXor groupBitmap groupBitmapAnd groupBitmapOr groupBitmapXor \
    sumWithOverflow sumMap minMap maxMap skewSamp skewPop kurtSamp kurtPop uniq uniqExact \
    uniqCombined uniqCombined64 uniqHLL12 uniqTheta quantile quantiles quantileExact \
    quantileExactInclusive quantilesExact quantilesExactExclusive quantileExactLow \
    quantilesExactLow quantileExactHigh quantilesExactHigh quantileExactWeighted \
    quantilesExactWeighted quantileTiming quantilesTiming quantileTimingWeighted \
    quantilesTimingWeighted quantileDeterministic quantilesDeterministic quantileTDigest \
    quantilesTDigest quantileTDigestWeighted quantilesTDigestWeighted quantileBFloat16 \
    quantilesBFloat16 quantileBFloat16Weighted quantilesBFloat16Weighted simpleLinearRegression \
    stochasticLinearRegression stochasticLogisticRegression categoricalInformationValue \
    contingency cramersV cramersVBiasCorrected theilsU maxIntersections \
    maxIntersectionsPosition meanZTest quantileInterpolatedWeighted \
    quantilesInterpolatedWeighted quantileGK quantilesGK sparkBar sumCount \
    largestTriangleThreeBuckets histogram sequenceMatch sequenceCount windowFunnel retention \
    uniqUpTo sequenceNextNode exponentialTimeDecayedAvg";

// py: parsers/clickhouse.py::_AGG_FUNCTIONS_SUFFIXES
/// Longest first.
const AGG_FUNCTIONS_SUFFIXES: [&str; 15] = [
    "SimpleState",
    "MergeState",
    "OrDefault",
    "Distinct",
    "Resample",
    "ArrayIf",
    "ForEach",
    "OrNull",
    "ArgMin",
    "ArgMax",
    "Array",
    "State",
    "Merge",
    "Map",
    "If",
];

fn is_agg_function(name: &str) -> bool {
    AGG_FUNCTIONS.split_ascii_whitespace().any(|f| f == name)
}

/// Whether `name` is an aggregate function, and if so whether it has combinator suffixes.
// py: parsers/clickhouse.py::ClickHouseParser._resolve_clickhouse_agg
fn resolve_clickhouse_agg(mut name: &str) -> Option<bool> {
    let mut suffixed = false;
    loop {
        if is_agg_function(name) {
            return Some(suffixed);
        }
        if AGG_FUNCTIONS_SUFFIXES
            .iter()
            .any(|suffix| name.strip_suffix(suffix).is_some_and(is_agg_function))
        {
            return Some(true);
        }
        name = AGG_FUNCTIONS_SUFFIXES
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix).filter(|rest| !rest.is_empty()))?;
        suffixed = true;
    }
}

fn node(p: &mut Parser, kind: Kind, this: Option<NodeId>) -> Res {
    p.expression(kind, [("this", this.into())]).map(Some)
}

fn positional(p: &mut Parser, kind: Kind, keys: [&'static str; 3], args: &[NodeId]) -> NodeId {
    let [a, b, c] = [0, 1, 2].map(|i| (keys[i], Value::from(args.get(i).copied())));
    p.ast.create(kind, [a, b, c])
}

fn from_args(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let args = args.iter().map(|&arg| Value::Node(arg)).collect();
    p.ast.from_arg_list(kind, args)
}

fn anonymous(p: &mut Parser, name: &str, args: Vec<NodeId>) -> NodeId {
    helpers::anonymous(&mut p.ast, name, args.into())
}

// py: parsers/clickhouse.py::_build_datetime_format
fn build_datetime_format(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let expr = helpers::build_formatted_time(&mut p.ast, args, kind, &p.dialect, None);
    if let Some(&timezone) = args.get(2) {
        p.ast.set(expr, "zone", timezone);
    }
    expr
}

// py: parsers/clickhouse.py::_build_count_if
fn build_count_if(p: &mut Parser, args: Vec<NodeId>) -> NodeId {
    if let [this] = args[..] {
        return p.ast.create(Kind::CountIf, [("this", this.into())]);
    }
    let args = [("this", "countIf".into()), ("expressions", args.into())];
    p.ast.create(Kind::CombinedAggFunc, args)
}

// py: parsers/clickhouse.py::_build_date_diff
fn build_date_diff(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() < 3 {
        return Ok(from_args(p, Kind::DateDiff, &args));
    }
    let mut unit = args[0];
    let name = p.ast.name(unit).to_uppercase();
    // U and US are microsecond aliases only in strings. Quoted identifiers are always columns.
    let bare_column = p.ast.is(unit, Kind::Column)
        && p.ast.text(unit, "table").is_empty()
        && !p
            .ast
            .child(unit, "this")
            .is_some_and(|this| p.ast.get(this, "quoted").truthy())
        && !matches!(name.as_str(), "U" | "US");
    if (p.ast.is_string(unit) || bare_column)
        && let Some(mapped) = date_diff_unit(&name)
    {
        unit = p.ast.var(Name::Str(mapped))?;
    }
    let diff = p.ast.create(
        Kind::DateDiff,
        [
            ("this", args[2].into()),
            ("expression", args[1].into()),
            ("zone", args.get(3).copied().into()),
            ("date_part_boundary", true.into()),
        ],
    );
    // TimeUnit would otherwise turn an unqualified column into a Var.
    p.ast.set(diff, "unit", unit);
    Ok(diff)
}

// py: parsers/clickhouse.py::_build_str_to_date
fn build_str_to_date(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 3 {
        return Ok(anonymous(p, "STR_TO_DATE", args));
    }
    let strtodate = from_args(p, Kind::StrToDate, &args);
    helpers::cast(&mut p.ast, strtodate, DType::DATETIME)
}

// py: parsers/clickhouse.py::_build_timestamp_trunc
fn build_timestamp_trunc(p: &mut Parser, args: &[NodeId], unit: &str) -> Res<NodeId> {
    let unit = p.ast.var(Name::Str(unit))?;
    Ok(p.ast.create(
        Kind::TimestampTrunc,
        [
            ("this", args.first().copied().into()),
            ("unit", unit.into()),
            ("zone", args.get(1).copied().into()),
        ],
    ))
}

// py: parsers/clickhouse.py::_build_array_sort
fn build_array_sort(p: &mut Parser, args: &[NodeId], name: &str, asc: bool) -> NodeId {
    // Both sorts put NULLs last; the lambda form sorts by a key, which ArraySort can't represent
    let &[this] = args else {
        return anonymous(p, name, args.to_vec());
    };
    let mut false_node = || p.ast.create(Kind::Boolean, [("this", false.into())]);
    let asc = (!asc).then(&mut false_node);
    let nulls_first = false_node();
    p.ast.create(
        Kind::ArraySort,
        [
            ("this", this.into()),
            ("asc", asc.into()),
            ("nulls_first", nulls_first.into()),
        ],
    )
}

// py: parsers/clickhouse.py::_build_without_extra_args
fn build_without_extra_args(
    p: &mut Parser,
    args: &[NodeId],
    kind: Kind,
    name: &str,
    allow_empty: bool,
) -> NodeId {
    // The shared expression only represents the single-argument form.
    if args.len() > 1 || (allow_empty && args.is_empty()) {
        return anonymous(p, name, args.to_vec());
    }
    from_args(p, kind, args)
}

// py: parsers/clickhouse.py::_build_split_by_char
fn build_split_by_char(p: &mut Parser, args: Vec<NodeId>) -> NodeId {
    let one_byte = args
        .first()
        .is_some_and(|&sep| p.ast.is_string(sep) && p.ast.name(sep).len() == 1);
    match one_byte {
        true => build_split(p, &args, Kind::Split),
        false => anonymous(p, "splitByChar", args),
    }
}

// py: parsers/clickhouse.py::_build_split
fn build_split(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let arg = |i: usize| Value::from(args.get(i).copied());
    let args = [("this", arg(1)), ("expression", arg(0)), ("limit", arg(2))];
    p.ast.create(kind, args)
}

fn date_delta(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_date_delta(&mut p.ast, args, kind, &[], None, false)
}

fn json_path(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    helpers::build_json_extract_path(&mut p.ast, args, kind, false, true, None)
}

fn sha2(p: &mut Parser, args: &[NodeId], length: &str) -> NodeId {
    let length = p.ast.number(length);
    let this = args.first().copied();
    let args = [("this", this.into()), ("length", length.into())];
    p.ast.create(Kind::SHA2Digest, args)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_unary_plus
fn parse_unary_plus(p: &mut Parser) -> Res {
    let operand = p.parse_unary()?;
    if let Some(operand) = operand {
        let inner = p.ast.unnest(operand);
        if p.ast.is_number(inner) {
            return node(p, Kind::Pos, Some(operand));
        }
    }
    Ok(operand)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_ordered
fn parse_ordered(p: &mut Parser) -> Res {
    let Some(ordered) = p.parse_ordered_base()? else {
        return Ok(None);
    };
    if let Some(this) = p.ast.child(ordered, "this") {
        let pos = p.ast.unnest(this);
        if p.ast.is(pos, Kind::Pos)
            && let Some(inner) = p.ast.child(pos, "this")
        {
            let literal = p.ast.unnest(inner);
            if p.ast.is(literal, Kind::Literal)
                && p.ast.is_int(literal)
                && !p.ast.name(literal).starts_with('-')
                && p.ast.name(literal).chars().any(|c| matches!(c, '1'..='9'))
            {
                // Expose ORDER BY +1 to the optimizer as a positional reference.
                p.ast.set(ordered, "this", literal);
            }
        }
    }
    Ok(Some(ordered))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_wrapped_select_or_assignment
fn parse_wrapped_select_or_assignment(p: &mut Parser) -> Res {
    p.parse_wrapped(true, |p| match p.parse_select(SelectArgs::default())? {
        Some(select) => Ok(Some(select)),
        None => p.parse_assignment(),
    })
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_check_constraint
fn parse_check_constraint(p: &mut Parser) -> Res {
    let this = parse_wrapped_select_or_assignment(p)?;
    node(p, Kind::CheckColumnConstraint, this)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_assume_constraint
fn parse_assume_constraint(p: &mut Parser) -> Res {
    let this = parse_wrapped_select_or_assignment(p)?;
    node(p, Kind::AssumeColumnConstraint, this)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_engine_property
fn parse_engine_property(p: &mut Parser) -> Res {
    p.match_(TokenType::EQ);
    let this = p.parse_field(true, None, true)?;
    node(p, Kind::EngineProperty, this)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_types
fn parse_types(
    p: &mut Parser,
    check_func: bool,
    schema: bool,
    allow_identifiers: bool,
    with_collation: bool,
) -> Res {
    let dtype = p.parse_types_base(check_func, schema, allow_identifiers, with_collation)?;
    if let Some(dtype) = dtype
        && p.ast.is(dtype, Kind::DataType)
        && *p.ast.get(dtype, "nullable") != Value::Bool(true)
    {
        // Mark every type as non-nullable which is ClickHouse's default, unless it's
        // already marked as nullable.
        p.ast.set(dtype, "nullable", false);
    }
    Ok(dtype)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_extract
fn parse_extract(p: &mut Parser) -> Res {
    let index = p.index;
    let this = p.parse_bitwise()?;
    if p.match_(TokenType::FROM) {
        p.retreat(index);
        return p.parse_extract_base();
    }
    // `extract` and `regexpExtract` have different semantics, so this stays anonymous
    p.match_(TokenType::COMMA);
    let second = p.parse_bitwise()?;
    let expressions = vec![Value::from(this), second.into()];
    let args = [("this", "extract".into()), ("expressions", expressions.into())];
    p.expression(Kind::Anonymous, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_assignment
fn parse_assignment(p: &mut Parser) -> Res {
    let this = p.parse_assignment_base()?;
    if !p.match_(TokenType::PLACEHOLDER) {
        return Ok(this);
    }
    let then = p.parse_assignment()?;
    let other: Value = match p.match_(TokenType::COLON) {
        true => p.parse_assignment()?.into(),
        false => false.into(),
    };
    let args = [("this", this.into()), ("true", then.into()), ("false", other)];
    p.expression(Kind::If, args).map(Some)
}

/// Parse a placeholder expression like SELECT {abc: UInt32} or FROM {table: Identifier}.
// py: parsers/clickhouse.py::ClickHouseParser._parse_query_parameter
fn parse_query_parameter(p: &mut Parser) -> Res {
    let index = p.index;
    let mut this = p.parse_id_var(true, None)?;
    p.match_(TokenType::COLON);
    let kind: Value = match p.parse_types(false, false, false, false)? {
        Some(kind) => kind.into(),
        None if p.match_text_seq(&["IDENTIFIER"]) => "Identifier".into(),
        None => {
            p.retreat(index);
            return Ok(None);
        }
    };
    if !p.match_(TokenType::R_BRACE) {
        p.raise_error("Expecting }")?;
    }
    if let Some(identifier) = this
        && p.ast.is(identifier, Kind::Identifier)
        && !p.ast.get(identifier, "quoted").truthy()
    {
        let name = p.ast.name(identifier).to_owned();
        this = Some(p.ast.var(Name::Str(&name))?);
    }
    let args = [("this", this.into()), ("kind", kind)];
    p.expression(Kind::Placeholder, args).map(Some)
}

/// `self.dialect`, which `_parse_bracket` stores in the `JSON` type: only its `repr` shows. The
/// address is left out, as in the recorded cases.
fn dialect_object() -> Value {
    let text = "<sqlglot.dialects.clickhouse.ClickHouse object at 0x?>";
    Value::Host(Arc::new(Host {
        object: Box::new(()),
        hash: 0,
        text: text.to_owned(),
        truthy: true,
    }))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_bracket
fn parse_bracket(p: &mut Parser, this: Option<NodeId>) -> Res {
    if let Some(this) = this {
        let mut json_type = None;
        while p.match_pair(TokenType::L_BRACKET, TokenType::R_BRACKET) {
            let inner = match json_type {
                Some(inner) => inner,
                None => {
                    let json = p.ast.data_type(DType::JSON);
                    p.ast.set(json, "dialect", dialect_object());
                    p.ast.set(json, "nullable", false);
                    json
                }
            };
            json_type = Some(p.ast.create(
                Kind::DataType,
                [
                    ("this", DType::ARRAY.into()),
                    ("expressions", vec![inner].into()),
                    ("nested", true.into()),
                ],
            ));
        }
        if let Some(to) = json_type {
            let args = [("this", this.into()), ("to", to.into())];
            return p.expression(Kind::JSONCast, args).map(Some);
        }
    }

    let l_brace = p.peek(TokenType::L_BRACE);
    let bracket = p.parse_bracket_base(this)?;
    let Some(found) = bracket.filter(|&node| l_brace && p.ast.is(node, Kind::Struct)) else {
        return Ok(bracket);
    };
    let keys = p.ast.create(Kind::Array, []);
    let values = p.ast.create(Kind::Array, []);
    let varmap = p.ast.create(
        Kind::VarMap,
        [("keys", keys.into()), ("values", values.into())],
    );
    for expression in helpers::nodes(&p.ast, found, "expressions") {
        if !p.ast.is(expression, Kind::PropertyEQ) {
            break;
        }
        let name = p.ast.name(expression).to_owned();
        let key = p.ast.literal_string(&name);
        p.ast.append(keys, "expressions", key);
        let value = p.ast.get(expression, "expression").clone();
        p.ast.append(values, "expressions", value);
    }
    Ok(Some(varmap))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_global_in
fn parse_global_in(p: &mut Parser, this: Option<NodeId>) -> Res {
    let index = p.index - 1;
    let is_negated = p.match_(TokenType::NOT);
    if !p.match_(TokenType::IN) {
        p.retreat(index);
        return Ok(None);
    }
    let Some(in_expr) = p.parse_in(this, false)? else {
        return Ok(None);
    };
    p.ast.set(in_expr, "is_global", true);
    match is_negated {
        true => node(p, Kind::Not, Some(in_expr)),
        false => Ok(Some(in_expr)),
    }
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_table
fn parse_table(p: &mut Parser, args: TableArgs) -> Res {
    let mut this = p.parse_table_base(TableArgs {
        parse_partition: false,
        consume_pipe: false,
        ..args
    })?;

    if let Some(table) = this.filter(|&table| p.ast.is(table, Kind::Table))
        && let Some(alias) = p.ast.child(table, "alias")
        && p.ast
            .child(table, "this")
            .is_some_and(|inner| p.ast.is(inner, Kind::GenerateSeries))
        && !p.ast.get(alias, "columns").truthy()
    {
        let column = p.ast.identifier("generate_series", Some(false));
        p.ast.set(alias, "columns", vec![column]);
    }

    if p.match_(TokenType::FINAL) {
        this = node(p, Kind::Final, this)?;
    }
    Ok(this)
}

// https://clickhouse.com/docs/en/sql-reference/statements/select/with/
// py: parsers/clickhouse.py::ClickHouseParser._parse_cte
fn parse_cte(p: &mut Parser) -> Res {
    // WITH <identifier> AS <subquery expression>
    if let Some(cte) = p.try_parse(false, Option::is_some, Parser::parse_cte_base)? {
        return Ok(Some(cte));
    }
    // WITH <expression> AS <identifier>
    let this = p.parse_assignment()?;
    let alias = p.parse_table_alias(None)?;
    let args = [
        ("this", this.into()),
        ("alias", alias.into()),
        ("scalar", true.into()),
    ];
    p.expression(Kind::CTE, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_join_parts
fn parse_join_parts(p: &mut Parser) -> (Option<Token>, Option<Token>, Option<Token>) {
    let flags = p.flags;
    let matched = |p: &mut Parser, types: &TokenSet| p.match_set(types).then(|| p.prev().clone());
    let method = p
        .match_any(&[TokenType::GLOBAL, TokenType::NATURAL])
        .then(|| p.prev().clone());
    let kind_pre = matched(p, &flags.join_kinds);
    let side = matched(p, &flags.join_sides);
    let kind = matched(p, &flags.join_kinds);

    if kind.as_ref().is_some_and(|kind| kind.token_type == TokenType::ARRAY) {
        return (method, side.or(kind_pre), kind);
    }
    (method, side.or_else(|| kind.clone()), kind_pre.or(kind))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_join
fn parse_join(
    p: &mut Parser,
    skip_join_token: bool,
    _: bool,
    alias_tokens: Option<TokenSet>,
) -> Res {
    let join = p.parse_join_base(skip_join_token, true, alias_tokens)?;
    if let Some(join) = join
        && p.ast.text(join, "method").eq_ignore_ascii_case("GLOBAL")
    {
        p.ast.set(join, "method", Value::None);
        p.ast.set(join, "global_", "GLOBAL");
    }
    Ok(join)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_xor
fn parse_xor(p: &mut Parser) -> Res {
    let args = p.parse_function_args(false)?;
    if args.is_empty() {
        return p.expression(Kind::Xor, []).map(Some);
    }
    Ok(Some(p.ast.xor(&args, true, true)?))
}

/// The base parser's method, which only ClickHouse reaches in the port so far.
// py: parser.py::Parser._parse_connector_function
fn parse_connector_function(p: &mut Parser, connector: Kind) -> Res {
    let args = p.parse_function_args(false)?;
    if args.is_empty() {
        p.raise_error("Expected at least one argument")?;
    }
    // Wrapped so the connector keeps its precedence in the parent context
    let this = match connector {
        Kind::And => p.ast.and_(&args, false, true)?,
        _ => p.ast.or_(&args, false, true)?,
    };
    Ok(Some(p.ast.create(Kind::Paren, [("this", this.into())])))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_function
fn parse_function(p: &mut Parser, anonymous: bool, optional_parens: bool, any_token: bool) -> Res {
    let Some(expr) = p.parse_function_base(anonymous, optional_parens, any_token)? else {
        return Ok(None);
    };
    let is_window = p.ast.is(expr, Kind::Window);
    let func = match is_window {
        true => p.ast.child(expr, "this"),
        false => Some(expr),
    };

    // Aggregate functions can be split in 2 parts: <func_name><suffix[es]>
    let Some(func) = func.filter(|&func| p.ast.is(func, Kind::Anonymous)) else {
        return Ok(Some(expr));
    };
    let Some(suffixed) = resolve_clickhouse_agg(p.ast.name(func)) else {
        return Ok(Some(expr));
    };

    let params = parse_func_params(p, Some(func))?.filter(|params| !params.is_empty());
    let kind = match (suffixed, params.is_some()) {
        (true, true) => Kind::CombinedParameterizedAgg,
        (true, false) => Kind::CombinedAggFunc,
        (false, true) => Kind::ParameterizedAgg,
        (false, false) => Kind::AnonymousAggFunc,
    };
    let args = [
        ("this", p.ast.this(func).clone()),
        ("expressions", p.ast.get(func, "expressions").clone()),
    ];
    let instance = p.ast.create(kind, args);
    let has_params = params.is_some();
    if let Some(params) = params {
        p.ast.set(instance, "params", params);
    }
    let func = p.finish(instance, Vec::new())?;

    if is_window {
        // The window's func was parsed as Anonymous in base parser
        p.ast.set(expr, "this", func);
        Ok(Some(expr))
    } else if has_params {
        // Params have blocked the base method from parsing a following window
        p.parse_window(Some(func), false)
    } else {
        Ok(Some(func))
    }
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_func_params
fn parse_func_params(p: &mut Parser, this: Option<NodeId>) -> Res<Option<Vec<NodeId>>> {
    if p.match_pair(TokenType::R_PAREN, TokenType::L_PAREN) {
        return p.parse_csv(|p| p.parse_lambda(false)).map(Some);
    }
    if p.match_(TokenType::L_PAREN) {
        let params = p.parse_csv(|p| p.parse_lambda(false))?;
        p.match_r_paren(this)?;
        return Ok(Some(params));
    }
    Ok(None)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_group_concat
fn parse_group_concat(p: &mut Parser) -> Res {
    let args = p.parse_csv(|p| p.parse_lambda(false))?;
    let params = parse_func_params(p, None)?.filter(|params| !params.is_empty());
    let first = args.first().copied();
    let second = args.get(1).copied();

    let (this, separator) = match params {
        // groupConcat(sep [, limit])(expr)
        Some(params) => {
            let mut this = params.first().copied();
            if let Some(limit) = second {
                let args = [("this", this.into()), ("expression", limit.into())];
                this = Some(p.ast.create(Kind::Limit, args));
            }
            (this, first)
        }
        // groupConcat([DISTINCT] expr [, sep])
        None => {
            let mut separator = second;
            if let Some(distinct) = first.filter(|&node| p.ast.is(node, Kind::Distinct)) {
                let mut expressions = helpers::nodes(&p.ast, distinct, "expressions");
                if expressions.len() == 2 {
                    separator = expressions.pop();
                    p.ast.set(distinct, "expressions", expressions);
                }
            }
            (first, separator)
        }
    };
    let args = [("this", this.into()), ("separator", separator.into())];
    p.expression(Kind::GroupConcat, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_quantile
fn parse_quantile(p: &mut Parser, kind: Kind) -> Res {
    let mut this = p.parse_lambda(false)?;
    let mut level = None;
    if p.match_pair(TokenType::R_PAREN, TokenType::L_PAREN) {
        level = this;
        this = p.parse_lambda(false)?;
    }
    let level = match level {
        Some(level) => level,
        None => p.ast.number("0.5"),
    };
    let args = [("this", this.into()), ("quantile", level.into())];
    p.expression(kind, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_column_def
fn parse_column_def(p: &mut Parser, this: Option<NodeId>, computed_column: bool) -> Res {
    if p.match_(TokenType::DOT) {
        let field = p.parse_id_var(true, None)?;
        let args = [("this", this.into()), ("expression", field.into())];
        return Ok(Some(p.ast.create(Kind::Dot, args)));
    }
    p.parse_column_def_base(this, computed_column)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_on_property
fn parse_on_property(p: &mut Parser) -> Res {
    let index = p.index;
    if p.match_text_seq(&["CLUSTER"]) {
        let this = match p.parse_string()? {
            Some(this) => Some(this),
            None => p.parse_id_var(true, None)?,
        };
        if this.is_some() {
            return node(p, Kind::OnCluster, this);
        }
        p.retreat(index);
    }
    Ok(None)
}

fn optional_interval(p: &mut Parser) -> Res {
    p.parse_interval(false, false)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_auto_refresh_property
fn parse_auto_refresh_property(p: &mut Parser) -> Res {
    let index = p.index - 1;
    let cadence = p
        .match_texts(&["EVERY", "AFTER"])
        .then(|| p.prev_upper());
    let interval = match cadence {
        Some(_) => optional_interval(p)?,
        None => None,
    };
    if cadence.is_some() && interval.is_none() {
        p.retreat(index);
        return Ok(None);
    }

    let mut offset = None;
    if p.match_text_seq(&["OFFSET"]) {
        offset = optional_interval(p)?;
        if offset.is_none() {
            p.retreat(index);
            return Ok(None);
        }
    }

    let mut randomize = None;
    if p.match_text_seq(&["RANDOMIZE", "FOR"]) {
        randomize = optional_interval(p)?;
        if randomize.is_none() {
            p.retreat(index);
            return Ok(None);
        }
    }

    let mut dependencies = None;
    if p.match_text_seq(&["DEPENDS", "ON"]) {
        let found = p.parse_csv(|p| p.parse_table_parts(true, false, false))?;
        if found.is_empty() {
            p.retreat(index);
            return Ok(None);
        }
        dependencies = Some(found);
    }

    if cadence.is_none() && dependencies.is_none() {
        p.retreat(index);
        return Ok(None);
    }

    let settings = match p.match_text_seq(&["SETTINGS"]) {
        true => Some(p.parse_settings_property()?),
        false => None,
    };
    let append = p.match_text_seq(&["APPEND"]);
    let args = [
        ("this", interval.into()),
        ("cadence", cadence.into()),
        ("offset", offset.into()),
        ("randomize", randomize.into()),
        ("expressions", dependencies.into()),
        ("settings", settings.into()),
        ("append", append.into()),
    ];
    p.expression(Kind::AutoRefreshProperty, args).map(Some)
}

// INDEX name1 expr TYPE type1(args) GRANULARITY value
// py: parsers/clickhouse.py::ClickHouseParser._parse_index_constraint
fn parse_index_constraint(p: &mut Parser) -> Res {
    let this = p.parse_id_var(true, None)?;
    let expression = p.parse_assignment()?;
    let index_type: Value = match p.match_text_seq(&["TYPE"]) {
        true => match p.parse_function(false, true, false)? {
            Some(function) => Some(function),
            None => p.parse_var(false, None, false)?,
        }
        .into(),
        false => false.into(),
    };
    let granularity: Value = match p.match_text_seq(&["GRANULARITY"]) {
        true => p.parse_term(true)?.into(),
        false => false.into(),
    };
    let args = [
        ("this", this.into()),
        ("expression", expression.into()),
        ("index_type", index_type),
        ("granularity", granularity),
    ];
    p.expression(Kind::IndexColumnConstraint, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_partition
fn parse_partition(p: &mut Parser) -> Res {
    if !p.match_(TokenType::PARTITION) {
        return Ok(None);
    }
    let expressions = match p.match_text_seq(&["ID"]) {
        // Corresponds to the PARTITION ID <string_value> syntax
        true => {
            let id = p.parse_string()?;
            vec![p.expression(Kind::PartitionId, [("this", id.into())])?]
        }
        false => p.parse_expressions()?,
    };
    let args = [("expressions", expressions.into())];
    p.expression(Kind::Partition, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_alter_table_replace
fn parse_alter_table_replace(p: &mut Parser) -> Res {
    let Some(partition) = p.parse_partition()? else {
        return Ok(None);
    };
    if !p.match_(TokenType::FROM) {
        return Ok(None);
    }
    let source = p.parse_table_parts(false, false, false)?;
    let args = [("expression", partition.into()), ("source", source.into())];
    p.expression(Kind::ReplacePartition, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_alter_table_alter
fn parse_alter_table_alter(p: &mut Parser) -> Res {
    // MODIFY forms other than MODIFY COLUMN (SQL SECURITY, ORDER BY, TTL, COMMENT, ...)
    // are parsed as properties, since ALTER can now reach this path too
    if p.prev_upper() == "MODIFY" && !p.peek(TokenType::COLUMN) {
        let Some(properties) = p.parse_properties(false)? else {
            return Ok(None);
        };
        let expressions = p.ast.get(properties, "expressions").clone();
        let args = [("expressions", expressions)];
        return p.expression(Kind::AlterModifySqlSecurity, args).map(Some);
    }
    // https://clickhouse.com/docs/sql-reference/statements/alter/column#modify-column
    let alter = p.parse_alter_table_alter_base()?;
    Ok(alter.filter(|_| !p.has_curr()))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_definer
fn parse_definer(p: &mut Parser) -> Res {
    p.match_(TokenType::EQ);
    let this = if p.match_(TokenType::CURRENT_USER) {
        let name = p.prev_upper();
        Some(p.ast.create(Kind::Var, [("this", name.into())]))
    } else {
        match p.parse_string()? {
            Some(this) => Some(this),
            None => p.parse_id_var(true, None)?,
        }
    };
    let args = [("this", this.into())];
    Ok(Some(p.ast.create(Kind::DefinerProperty, args)))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_projection_def
fn parse_projection_def(p: &mut Parser) -> Res {
    if !p.match_(TokenType::PROJECTION) {
        return Ok(None);
    }
    let this = p.parse_id_var(true, None)?;
    let expression = p.parse_wrapped(false, |p| p.parse_statement())?;
    let args = [("this", this.into()), ("expression", expression.into())];
    p.expression(Kind::ProjectionDef, args).map(Some)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_constraint
fn parse_constraint(p: &mut Parser) -> Res {
    match p.parse_constraint_base()? {
        Some(constraint) => Ok(Some(constraint)),
        None => parse_projection_def(p),
    }
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_alias
fn parse_alias(p: &mut Parser, this: Option<NodeId>, explicit: bool) -> Res {
    // "SELECT <expr> APPLY(...)" is a query modifier, while "SELECT <expr> apply" is an alias
    if p.peek_pair(TokenType::APPLY, TokenType::L_PAREN) {
        return Ok(this);
    }
    p.parse_alias_base(this, explicit)
}

fn apply(p: &mut Parser, this: Option<NodeId>) -> Res {
    let function = p.parse_var(true, None, false)?;
    let args = [("this", this.into()), ("expression", function.into())];
    Ok(Some(p.ast.create(Kind::Apply, args)))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_expression
fn parse_expression(p: &mut Parser) -> Res {
    let mut this = p.parse_expression_base()?;
    // "SELECT <expr> [APPLY(func)] [...]]" modifier
    while p.match_pair(TokenType::APPLY, TokenType::L_PAREN) {
        this = apply(p, this)?;
        p.match_(TokenType::R_PAREN);
    }
    Ok(this)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_columns
fn parse_columns(p: &mut Parser) -> Res {
    let lambda = p.parse_lambda(false)?;
    let mut this = node(p, Kind::Columns, lambda)?;
    while p.has_next() && p.match_text_seq(&[")", "APPLY", "("]) {
        p.match_(TokenType::R_PAREN);
        this = apply(p, this)?;
    }
    Ok(this)
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_value
fn parse_value(p: &mut Parser, values: bool) -> Res {
    let Some(value) = p.parse_value_base(values)? else {
        return Ok(None);
    };
    // "SELECT * FROM VALUES (1, 2, 3)" generates a table with a single column, so canonicalize
    // the values into a tuple of tuples
    let expressions = helpers::nodes(&p.ast, value, "expressions");
    if values {
        let Some(&last) = expressions.last() else {
            return Err(SqlglotError::Value("list index out of range".to_owned()));
        };
        if !p.ast.is(last, Kind::Tuple) {
            let mut tuples = Vec::new();
            for expression in expressions {
                let inner = p.ast.unnest(expression);
                let args = [("expressions", vec![inner].into())];
                tuples.push(p.expression(Kind::Tuple, args)?);
            }
            p.ast.set(value, "expressions", tuples);
        }
    }
    Ok(Some(value))
}

// py: parsers/clickhouse.py::ClickHouseParser._parse_detach
fn parse_detach(p: &mut Parser) -> Res {
    let flags = p.flags;
    let kind: Value = match p.match_set(&flags.db_creatables) {
        true => p.prev_upper().into(),
        false => false.into(),
    };
    let exists = p.parse_exists(false);
    let this = p.parse_table_parts(false, false, false)?;
    let cluster = match p.match_(TokenType::ON) {
        true => p.parse_on_property()?,
        false => None,
    };
    let permanent = p.match_text_seq(&["PERMANENTLY"]);
    let sync = p.match_text_seq(&["SYNC"]);
    let args = [
        ("this", this.into()),
        ("kind", kind),
        ("exists", exists.into()),
        ("cluster", cluster.into()),
        ("permanent", permanent.into()),
        ("sync", sync.into()),
    ];
    p.expression(Kind::Detach, args).map(Some)
}
