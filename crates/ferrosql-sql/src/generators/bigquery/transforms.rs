use super::{cast_zoneless_operand, required, value, week_start_unit};
use crate::ast::nodes;
use crate::ast::{Ast, DType, Kind, NodeId};
use crate::dialects::helpers::{self, GroupConcat, StrPosition};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Generator, Sql, SqlFn};
use crate::generators::func_of;
use crate::transforms::{self, preprocess};

type Res<T = NodeId> = Result<T, SqlglotError>;

fn extract_part(g: &mut Generator, id: NodeId, part: &str) -> Sql {
    let part = g.ast.var(Name::Str(part))?;
    let this = value(g, id, "this");
    let extract = make!(g.ast, Kind::Extract, this = part, expression = this);
    g.sql(extract)
}

fn comparison(g: &mut Generator, id: NodeId, op: &str) -> Sql {
    cast_zoneless_operand(g, id)?;
    g.binary(id, op)
}

fn interval(g: &mut Generator, id: NodeId, data_type: &str, kind: &str) -> Sql {
    helpers::date_add_interval_sql(g, id, data_type, kind)
}

fn cast_entry(g: &mut Generator, id: NodeId) -> Sql {
    preprocess(
        g,
        id,
        &[
            widen_decimal,
            transforms::remove_precision_parameterized_types,
        ],
        None,
    )
}

// py: generators/bigquery.py::BigQueryGenerator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArgMax => |g, id| helpers::arg_max_or_min_no_count(g, id, "MAX_BY"),
        Kind::ArgMin => |g, id| helpers::arg_max_or_min_no_count(g, id, "MIN_BY"),
        Kind::Array => helpers::inline_array_unless_query,
        Kind::ArrayContains => array_contains_sql,
        Kind::ArrayDistinct | Kind::ArraySort => super::array_agg::fold_sql,
        Kind::ArrayFilter | Kind::ArrayRemove => helpers::filter_array_using_unnest,
        Kind::Cast | Kind::TryCast => cast_entry,
        Kind::CollateProperty => |g, id| {
            let default = match g.ast.get(id, "default").truthy() {
                true => "DEFAULT ",
                false => "",
            };
            Ok(format!("{default}COLLATE {}", g.sql_key(id, "this")?))
        },
        Kind::Commit => |_, _| Ok("COMMIT TRANSACTION".to_owned()),
        Kind::Create => create_sql,
        Kind::CTE | Kind::Subquery => {
            |g, id| preprocess(g, id, &[transforms::pushdown_alias_column_names], None)
        }
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::DatetimeAdd => |g, id| interval(g, id, "DATETIME", "ADD"),
        Kind::DatetimeSub => |g, id| interval(g, id, "DATETIME", "SUB"),
        Kind::DatetimeTrunc | Kind::TimestampTrunc => trunc_sql,
        Kind::Day | Kind::DayOfMonth => |g, id| extract_part(g, id, "DAY"),
        Kind::DayOfWeekIso => day_of_week_iso_sql,
        Kind::DayOfYear => |g, id| extract_part(g, id, "DAYOFYEAR"),
        Kind::Filter => helpers::no_filter_sql,
        Kind::FromTimeZone => |g, id| {
            let timestamp = func_of(g, id, "TIMESTAMP", &["this", "zone"])?;
            g.func("DATETIME", &[timestamp.into(), "'UTC'".into()])
        },
        Kind::GenerateSeries => |g, id| helpers::generate_series_sql(g, id, "GENERATE_ARRAY", None),
        Kind::GroupConcat => |g, id| {
            let options = GroupConcat {
                func_name: "STRING_AGG",
                sep: None,
                within_group: false,
                ..GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::GT => |g, id| comparison(g, id, ">"),
        Kind::GTE => |g, id| comparison(g, id, ">="),
        Kind::Hex => |g, id| {
            let this = g.sql_key(id, "this")?;
            let hex = g.func("TO_HEX", &[this.into()])?;
            g.func("UPPER", &[hex.into()])
        },
        Kind::HexString => hexstring_sql,
        Kind::Hour => |g, id| extract_part(g, id, "HOUR"),
        Kind::If => |g, id| helpers::if_sql(g, id, "IF", "NULL".into()),
        Kind::ILike => helpers::no_ilike_sql,
        Kind::JSONExtract | Kind::JSONExtractArray | Kind::JSONExtractScalar => json_extract_sql,
        Kind::JSONFormat => |g, id| {
            let name = match g.ast.get(id, "to_json").truthy() {
                true => "TO_JSON",
                false => "TO_JSON_STRING",
            };
            func_of(g, id, name, &["this", "options"])
        },
        Kind::Levenshtein => levenshtein_sql,
        Kind::LT => |g, id| comparison(g, id, "<"),
        Kind::LTE => |g, id| comparison(g, id, "<="),
        Kind::Max => helpers::max_or_greatest,
        Kind::MD5 => |g, id| {
            let digest = func_of(g, id, "MD5", &["this"])?;
            g.func("TO_HEX", &[digest.into()])
        },
        Kind::Min => helpers::min_or_least,
        Kind::Month => |g, id| extract_part(g, id, "MONTH"),
        Kind::NEQ => |g, id| comparison(g, id, "<>"),
        Kind::Normalize => |g, id| {
            let name = match g.ast.get(id, "is_casefold").truthy() {
                true => "NORMALIZE_AND_CASEFOLD",
                false => "NORMALIZE",
            };
            func_of(g, id, name, &["this", "form"])
        },
        Kind::NullSafeEQ => |g, id| comparison(g, id, "IS NOT DISTINCT FROM"),
        Kind::NullSafeNEQ => |g, id| comparison(g, id, "IS DISTINCT FROM"),
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::Quarter => |g, id| extract_part(g, id, "QUARTER"),
        Kind::RegexpExtract => |g, id| {
            let keys = ["this", "expression", "position", "occurrence"];
            func_of(g, id, "REGEXP_EXTRACT", &keys)
        },
        Kind::RegexpExtractAll => {
            |g, id| func_of(g, id, "REGEXP_EXTRACT_ALL", &["this", "expression"])
        }
        Kind::RegexpReplace => helpers::regexp_replace_sql,
        Kind::ReturnsProperty => returnsproperty_sql,
        Kind::Rollback => |_, _| Ok("ROLLBACK TRANSACTION".to_owned()),
        Kind::ParseTime => |g, id| parse_sql(g, id, "PARSE_TIME"),
        Kind::ParseDatetime => |g, id| parse_sql(g, id, "PARSE_DATETIME"),
        Kind::Select => select_sql,
        Kind::SHA2 => helpers::sha256_sql,
        Kind::SHA2Digest => helpers::sha2_digest_sql,
        Kind::StabilityProperty => |g, id| {
            Ok(match g.ast.name(id) == "IMMUTABLE" {
                true => "DETERMINISTIC",
                false => "NOT DETERMINISTIC",
            }
            .to_owned())
        },
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "INSTR",
                supports_position: true,
                supports_occurrence: true,
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => |g, id| str_to_datetime_sql(g, id, "DATE"),
        Kind::StrToTime => |g, id| str_to_datetime_sql(g, id, "TIMESTAMP"),
        Kind::SessionUser => |_, _| Ok("SESSION_USER()".to_owned()),
        Kind::Table => |g, id| {
            let steps = [drop_taken_series_column, transforms::unnest_generate_series];
            preprocess(g, id, &steps, None)
        },
        Kind::TimeAdd => |g, id| interval(g, id, "TIME", "ADD"),
        Kind::TimeSub => |g, id| interval(g, id, "TIME", "SUB"),
        Kind::TimestampAdd => |g, id| interval(g, id, "TIMESTAMP", "ADD"),
        Kind::TimestampDiff => |g, id| {
            let unit = crate::dialects::helpers::unit_node(&mut g.ast, id);
            let args = [
                value(g, id, "this"),
                value(g, id, "expression"),
                unit.into(),
            ];
            g.func("TIMESTAMP_DIFF", &args)
        },
        Kind::TimestampSub => |g, id| interval(g, id, "TIMESTAMP", "SUB"),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::Transaction => |_, _| Ok("BEGIN TRANSACTION".to_owned()),
        Kind::TsOrDsAdd => |g, id| {
            let id = helpers::ts_or_ds_add_cast(&mut g.ast, id)?;
            interval(g, id, "DATE", "ADD")
        },
        Kind::TsOrDsDiff => ts_or_ds_diff_sql,
        Kind::UnixToTime => unix_to_time_sql,
        Kind::Uuid => |_, _| Ok("GENERATE_UUID()".to_owned()),
        Kind::Values => derived_table_values_to_unnest,
        Kind::WeekOfYear => |g, id| extract_part(g, id, "ISOWEEK"),
        Kind::Year => |g, id| extract_part(g, id, "YEAR"),
        _ => return None,
    })
}

// py: generators/bigquery.py::_trunc_sql
fn trunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = match crate::dialects::helpers::unit_node(&mut g.ast, id) {
        Some(unit) => Some(week_start_unit(g, unit)?),
        None => None,
    };
    let name = g.ast[id].kind.info().sql_names.first().copied();
    let args = [value(g, id, "this"), unit.into(), value(g, id, "zone")];
    g.func(name.unwrap_or_default(), &args)
}

// py: generators/bigquery.py::_derived_table_values_to_unnest
fn derived_table_values_to_unnest(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.find_ancestor(id, &[Kind::From, Kind::Join]).is_none() {
        return g.values_sql(id);
    }

    let alias = g.ast.child(id, "alias");
    let columns = alias.map_or_else(Vec::new, |alias| nodes(&g.ast, alias, "columns"));
    let tuples: Vec<NodeId> = g.ast.find_all(id, &[Kind::Tuple], true).collect();
    let mut structs = Vec::with_capacity(tuples.len());
    for tuple in tuples {
        let fields = nodes(&g.ast, tuple, "expressions");
        let mut pairs = Vec::with_capacity(fields.len());
        for (i, field) in fields.into_iter().enumerate() {
            let name = match columns.get(i) {
                Some(&column) => g.ast.to_identifier(Name::Node(column), None, true)?,
                None if columns.is_empty() => g.ast.identifier(&format!("_c{i}"), None),
                None => break,
            };
            pairs.push(make!(
                g.ast,
                Kind::PropertyEQ,
                this = name,
                expression = field
            ));
        }
        structs.push(make!(g.ast, Kind::Struct, expressions = pairs));
    }

    // `UNNEST_COLUMN_ONLY` expects the table alias among the columns
    let alias_name = alias.map(|alias| {
        let name = g.ast.child(alias, "this");
        let columns: Vec<NodeId> = name.into_iter().collect();
        make!(g.ast, Kind::TableAlias, columns)
    });
    let array = make!(g.ast, Kind::Array, expressions = structs);
    let unnest = make!(
        g.ast,
        Kind::Unnest,
        expressions = vec![array],
        alias = alias_name
    );
    g.unnest_sql(unnest)
}

// py: generators/bigquery.py::_returnsproperty_sql
fn returnsproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let schema = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Schema));
    let this = match schema {
        Some(schema) => {
            let name = g.sql_key(schema, "this")?;
            let columns = g.expressions(schema, Default::default())?;
            format!("{name} <{columns}>")
        }
        None => g.sql_key(id, "this")?,
    };
    Ok(format!("RETURNS {this}"))
}

// py: generators/bigquery.py::_create_sql
fn create_sql(g: &mut Generator, id: NodeId) -> Sql {
    let table_function = g.ast.text(id, "kind").eq_ignore_ascii_case("FUNCTION")
        && g.ast
            .find(id, &[Kind::ReturnsProperty], true)
            .is_some_and(|returns| g.ast.get(returns, "is_table").truthy());
    if table_function {
        g.ast.set(id, "kind", "TABLE FUNCTION");
        if let Some(body) = g.ast.child(id, "expression")
            && g.ast.is_any(body, &[Kind::Subquery, Kind::Literal])
        {
            let inner = value(g, body, "this");
            g.ast.set(id, "expression", inner);
        }
    }
    g.create_sql(id)
}

// py: generators/bigquery.py::_alias_ordered_group
fn alias_ordered_group(ast: &mut Ast, id: NodeId) -> Res {
    if !ast.is(id, Kind::Select) || ast.child(id, "order").is_none() {
        return Ok(id);
    }
    let Some(group) = ast.child(id, "group") else {
        return Ok(id);
    };
    let aliases: Vec<(NodeId, NodeId)> = nodes(ast, id, "expressions")
        .into_iter()
        .filter(|&select| ast.is(select, Kind::Alias))
        .filter_map(|select| Some((ast.child(select, "this")?, ast.child(select, "alias")?)))
        .collect();
    for grouped in nodes(ast, group, "expressions") {
        if ast.is_int(grouped) {
            continue;
        }
        let alias = aliases
            .iter()
            .rev()
            .find(|(this, _)| ast.eq(*this, grouped));
        if let Some(&(_, alias)) = alias {
            let name = ast.to_identifier(Name::Node(alias), None, true)?;
            let column = make!(ast, Kind::Column, this = name);
            ast.replace(grouped, column);
        }
    }
    Ok(id)
}

// py: generators/bigquery.py::_is_value_window
pub(super) fn is_value_window(ast: &Ast, window: NodeId) -> bool {
    let mut function = ast.child(window, "this");
    if let Some(node) = function
        && ast.is_any(node, &[Kind::IgnoreNulls, Kind::RespectNulls])
    {
        function = ast.child(node, "this");
    }
    function
        .is_some_and(|node| ast.is_any(node, &[Kind::FirstValue, Kind::LastValue, Kind::NthValue]))
}

pub(super) fn nondefault_null_order(ast: &Ast, ordered: NodeId) -> bool {
    ast.is(ordered, Kind::Ordered)
        && ast.get(ordered, "nulls_first").truthy() == ast.get(ordered, "desc").truthy()
}

// py: generators/bigquery.py::_inline_value_window_order
fn inline_value_window_order(ast: &Ast, window: NodeId, inherited: NodeId) -> bool {
    let order = ast
        .child(inherited, "order")
        .or_else(|| ast.child(window, "order"));
    let spec = ast
        .child(window, "spec")
        .or_else(|| ast.child(inherited, "spec"));
    order.is_some_and(|order| {
        is_value_window(ast, window)
            && spec.is_none_or(|spec| ast.text(spec, "kind").to_uppercase() == "RANGE")
            && nodes(ast, order, "expressions")
                .iter()
                .any(|&key| nondefault_null_order(ast, key))
    })
}

/// BigQuery names the source after the column of `AS g(i)`. Where `i` already names another
/// source, the column goes and `g` stays (docs/fixes.md).
fn drop_taken_series_column(ast: &mut Ast, id: NodeId) -> Res {
    let is_series = |ast: &Ast, node| {
        ast.child(node, "this")
            .is_some_and(|this| ast.is(this, Kind::GenerateSeries))
    };
    let Some(alias) = ast.child(id, "alias").filter(|_| is_series(ast, id)) else {
        return Ok(id);
    };
    let [column] = nodes(ast, alias, "columns")[..] else {
        return Ok(id);
    };
    let name = ast.name(column).to_owned();
    let mut root = id;
    while let Some(parent) = ast[root].parent {
        root = parent;
    }
    let same = |other: &str| other.eq_ignore_ascii_case(&name);
    let taken = ast.walk(root, true).any(|node| {
        if node == alias {
            false
        } else if ast.is(node, Kind::TableAlias) {
            same(ast.name(node))
                || nodes(ast, node, "columns")
                    .iter()
                    .any(|&column| same(ast.name(column)))
        } else {
            ast.is(node, Kind::Table) && ast.child(node, "alias").is_none() && same(ast.name(node))
        }
    });
    if !taken {
        return Ok(id);
    }
    // A copy, so that the next series still sees this column
    let copy = ast.copy(id);
    if let Some(alias) = ast.child(copy, "alias") {
        ast.set(alias, "columns", crate::generators::Value::None);
    }
    Ok(copy)
}

// py: generators/bigquery.py::_unnest_explode_generate_series
fn unnest_explode_generate_series(ast: &mut Ast, id: NodeId) -> Res {
    if !ast.is(id, Kind::Select) {
        return Ok(id);
    }
    for projection in nodes(ast, id, "expressions") {
        let series = ast.unalias(projection);
        if !ast.is(series, Kind::ExplodingGenerateSeries) {
            continue;
        }
        let mut name = ast.output_name(projection).to_owned();
        if name.is_empty() {
            "_gen_series_value".clone_into(&mut name);
        }
        let identifier = ast.identifier(&name, None);
        let column = make!(ast, Kind::Column, this = identifier);
        ast.replace(projection, column);
        let identifier = ast.identifier(&name, None);
        let alias = make!(ast, Kind::TableAlias, this = identifier);
        let table = make!(ast, Kind::Table, this = series, alias);
        if ast.child(id, "from_").is_some() {
            let join = make!(ast, Kind::Join, this = table, kind = "CROSS");
            ast.append(id, "joins", join);
        } else {
            let from = make!(ast, Kind::From, this = table);
            ast.set(id, "from_", from);
        }
    }
    Ok(id)
}

fn select_one(ast: &mut Ast) -> NodeId {
    let one = ast.number("1");
    make!(ast, Kind::Select, expressions = vec![one])
}

// py: generators/bigquery.py::_add_single_row_source
fn add_single_row_source(ast: &mut Ast, id: NodeId) -> Res {
    if !ast.is(id, Kind::Select) || ast.child(id, "from_").is_some() {
        return Ok(id);
    }
    let clauses = [
        "where", "group", "having", "qualify", "order", "distinct", "windows",
    ];
    let needed = clauses.iter().any(|key| ast.get(id, key).truthy())
        || nodes(ast, id, "expressions").iter().any(|&p| {
            transforms::find_in_scope(ast, p, Kind::AggFunc).is_some()
                || transforms::find_in_scope(ast, p, Kind::Window).is_some()
        });
    if needed {
        let select = select_one(ast);
        let subquery = make!(ast, Kind::Subquery, this = select);
        let from = make!(ast, Kind::From, this = subquery);
        ast.set(id, "from_", from);
    }
    Ok(id)
}

fn select_sql(g: &mut Generator, id: NodeId) -> Sql {
    preprocess(
        g,
        id,
        &[
            unnest_explode_generate_series,
            |ast, id| transforms::explode_projection_to_unnest(ast, id, 0, false),
            transforms::unqualify_unnest,
            transforms::eliminate_distinct_on,
            alias_ordered_group,
            |ast, id| transforms::eliminate_window_clause(ast, id, Some(inline_value_window_order)),
            transforms::eliminate_semi_and_anti_joins,
            add_single_row_source,
        ],
        None,
    )
}

// py: generators/bigquery.py::_array_contains_sql
fn array_contains_sql(g: &mut Generator, id: NodeId) -> Sql {
    let left = required(g, id, "this")?;
    let right = required(g, id, "expression")?;
    let unnest = make!(g.ast, Kind::Unnest, expressions = vec![left]);
    let source = g.ast.alias_(
        unnest,
        Some(Name::Str("_unnest")),
        Some(&[Name::Str("_col")]),
        None,
        true,
    )?;
    let from = make!(g.ast, Kind::From, this = source);
    let name = g.ast.identifier("_col", None);
    let column = make!(g.ast, Kind::Column, this = name);
    let equal = g.ast.binop(column, Kind::EQ, &Convert::Node(right), false);
    let condition = make!(g.ast, Kind::Where, this = equal);
    let select = select_one(&mut g.ast);
    g.ast.set(select, "from_", from);
    g.ast.set(select, "where", condition);
    let exists = make!(g.ast, Kind::Exists, this = select);
    g.sql(exists)
}

// py: generators/bigquery.py::_widen_decimal
fn widen_decimal(ast: &mut Ast, id: NodeId) -> Res {
    let types: Vec<NodeId> = ast.find_all(id, &[Kind::DataType], true).collect();
    for node in types {
        if !ast.is_type(node, &[DType::DECIMAL]) {
            continue;
        }
        let params: Vec<NodeId> = nodes(ast, node, "expressions")
            .into_iter()
            .filter_map(|param| ast.child(param, "this"))
            .collect();
        let int = |param: NodeId| {
            ast.is_int(param)
                .then(|| ast.name(param).parse::<i64>().ok())
                .flatten()
        };
        let Some((&precision, rest)) = params.split_first() else {
            continue;
        };
        let scale = rest.first().map_or(Some(0), |&scale| int(scale));
        if let (Some(precision), Some(scale)) = (int(precision), scale)
            && (precision - scale > 29 || scale > 9)
        {
            ast.set(node, "this", DType::BIGDECIMAL);
        }
    }
    Ok(id)
}

// py: generators/bigquery.py::_day_of_week_iso_sql
fn day_of_week_iso_sql(g: &mut Generator, id: NodeId) -> Sql {
    let template = "(MOD(EXTRACT(DAYOFWEEK FROM :this) + 5, 7) + 1)";
    let tree = helpers::maybe_parse(&mut g.ast, template)?;
    let placeholder = g.ast.find(tree, &[Kind::Placeholder], true);
    if let Some(placeholder) = placeholder {
        let this = required(g, id, "this")?;
        let this = g.ast.copy(this);
        g.ast.replace(placeholder, this);
    }
    g.sql(tree)
}

// py: generators/bigquery.py::_ts_or_ds_diff_sql
fn ts_or_ds_diff_sql(g: &mut Generator, id: NodeId) -> Sql {
    for key in ["this", "expression"] {
        let side = required(g, id, key)?;
        let copy = g.ast.copy(side);
        let cast = helpers::cast(&mut g.ast, copy, DType::TIMESTAMP)?;
        g.ast.replace(side, cast);
    }
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let args = [
        value(g, id, "this"),
        value(g, id, "expression"),
        unit.into(),
    ];
    g.func("DATE_DIFF", &args)
}

// py: generators/bigquery.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = value(g, id, "this");
    let Some(scale) = g.ast.child(id, "scale") else {
        return g.func("TIMESTAMP_SECONDS", &[timestamp]);
    };
    let number = g.ast.is_number(scale).then(|| g.ast.name(scale));
    let name = match number {
        Some("0") => Some("TIMESTAMP_SECONDS"),
        Some("3") => Some("TIMESTAMP_MILLIS"),
        Some("6") => Some("TIMESTAMP_MICROS"),
        _ => None,
    };
    if let Some(name) = name {
        return g.func(name, &[timestamp]);
    }
    let ten = g.ast.number("10");
    let power = make!(g.ast, Kind::Pow, this = ten, expression = scale);
    let quotient = make!(g.ast, Kind::Div, this = timestamp, expression = power);
    let seconds = helpers::cast(&mut g.ast, quotient, DType::BIGINT)?;
    g.func("TIMESTAMP_SECONDS", &[seconds.into()])
}

// py: generators/bigquery.py::_str_to_datetime_sql
fn str_to_datetime_sql(g: &mut Generator, id: NodeId, dtype: &str) -> Sql {
    let this = g.sql_key(id, "this")?;
    if g.ast.get(id, "safe").truthy() {
        let format = g.sql_key(id, "format")?;
        let mapping = match g.dialect.inverse_format_mapping {
            [] => g.dialect.inverse_time_mapping,
            mapping => mapping,
        };
        let mapping = mapping
            .iter()
            .map(|&(from, to)| (from.to_owned(), to.to_owned()))
            .collect();
        let format =
            crate::time::format_time(&format, &mapping, None).unwrap_or_else(|| "None".to_owned());
        return Ok(format!("SAFE_CAST({this} AS {dtype} FORMAT {format})"));
    }
    let format = helpers::generator_format_time(g, id)?;
    let args = [format.into(), this.into(), value(g, id, "zone")];
    g.func(&format!("PARSE_{dtype}"), &args)
}

fn parse_sql(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let this = value(g, id, "this");
    g.func(name, &[format.into(), this])
}

// py: generators/bigquery.py::_levenshtein_sql
fn levenshtein_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["ins_cost", "del_cost", "sub_cost"])?;
    let distance = match g.ast.child(id, "max_dist") {
        Some(distance) => {
            let name = g.ast.var(Name::Str("max_distance"))?;
            Some(make!(
                g.ast,
                Kind::Kwarg,
                this = name,
                expression = distance
            ))
        }
        None => None,
    };
    let args = [
        value(g, id, "this"),
        value(g, id, "expression"),
        distance.into(),
    ];
    g.func("EDIT_DISTANCE", &args)
}

// py: generators/bigquery.py::_json_extract_sql
fn json_extract_sql(g: &mut Generator, id: NodeId) -> Sql {
    let upper = g.function_name(id).to_uppercase();
    // These functions escape a JSON path key with double quotes
    if ["JSON_QUERY", "JSON_VALUE", "JSON_QUERY_ARRAY"].contains(&upper.as_str()) {
        g.quote_json_path_keys = false;
        let sql = g.rename_func_sql(&upper, id);
        g.quote_json_path_keys = true;
        return sql;
    }
    g.rename_func_sql(&upper, id)
}

fn hexstring_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.get(id, "is_character").truthy() || g.ast.get(id, "is_integer").truthy() {
        return g.hexstring_sql(id);
    }
    let this = g.sql_key(id, "this")?;
    let literal = g.ast.string(&this);
    g.func("FROM_HEX", &[literal.into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_selects_are_rewritten() {
        let mut ast = crate::ast::Ast::new();
        let node = ast.number("1");
        assert_eq!(unnest_explode_generate_series(&mut ast, node), Ok(node));
    }
}
