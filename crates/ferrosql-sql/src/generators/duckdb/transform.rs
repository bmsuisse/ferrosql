use super::*;
use super::{arrays, build, scalar, temporal};
use crate::ast::Ast;
use crate::ast::nodes;
use crate::expressions::{Convert, JoinOptions, Name};
use crate::helper::find_new_name;
use crate::optimizer::scope::{find_all_in_scope, walk_scope};

type Res<T = NodeId> = Result<T, crate::errors::SqlglotError>;

pub(super) fn call(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| arg(&g.ast, id, key)).collect();
    g.func(name, &args)
}

pub(super) fn select_transform(g: &mut Generator, id: NodeId) -> Sql {
    transforms::preprocess(g, id, &[connect_by_to_recursive_cte, seq_to_range], None)
}

// py: generators/duckdb.py::DuckDBGenerator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Pivot => |g, id| transforms::preprocess(g, id, &[unqualify_pivot_columns], None),
        Kind::DateDiff | Kind::DatetimeDiff => date_diff,
        Kind::Select => select_transform,
        Kind::AnyValue => any_value,
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::Array => |g, id| {
            transforms::preprocess(
                g,
                id,
                &[transforms::inherit_struct_field_names],
                Some(helpers::inline_array_unless_query),
            )
        },
        Kind::ArrayAppend => |g, id| helpers::array_append_sql(g, id, "LIST_APPEND", false),
        Kind::ArrayPrepend => |g, id| helpers::array_append_sql(g, id, "LIST_PREPEND", true),
        Kind::ArrayCompact => helpers::array_compact_sql,
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "LIST_CONCAT"),
        Kind::ArraySort => array_sort,
        Kind::ArrayContains => arrays::array_contains,
        Kind::ArrayRemove => |g, id| helpers::remove_from_array_using_filter(g, id, None, true),
        Kind::BitwiseAnd => |g, id| bitwise_op(g, id, "&"),
        Kind::BitwiseOr => |g, id| bitwise_op(g, id, "|"),
        Kind::CommentColumnConstraint => helpers::no_comment_column_constraint_sql,
        Kind::CurrentTime => |_, _| Ok("CURRENT_TIME".to_owned()),
        Kind::CurrentTimestamp => current_timestamp,
        Kind::Localtime => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("LOCALTIME".to_owned())
        },
        Kind::Dayname => |g, id| name_of(g, id, "DAYNAME", "%a"),
        Kind::Monthname => |g, id| name_of(g, id, "MONTHNAME", "%b"),
        Kind::DateAdd
        | Kind::DateSub
        | Kind::DatetimeSub
        | Kind::DatetimeAdd
        | Kind::TimeAdd
        | Kind::TimeSub
        | Kind::TimestampAdd
        | Kind::TimestampSub
        | Kind::TsOrDsAdd => date_delta,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::Datetime => helpers::no_datetime_sql,
        Kind::DateToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!("CAST(STRFTIME({this}, {format}) AS INT)"))
        },
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!(
                "CAST(STRPTIME(CAST({this} AS TEXT), {format}) AS DATE)"
            ))
        },
        Kind::Decode => |g, id| helpers::encode_decode_sql(g, id, "DECODE", false),
        Kind::Encode => |g, id| helpers::encode_decode_sql(g, id, "ENCODE", false),
        Kind::GenerateSeries => {
            |g, id| helpers::generate_series_sql(g, id, "GENERATE_SERIES", Some("RANGE"))
        }
        Kind::Getbit => helpers::getbit_sql,
        Kind::IcebergProperty => |_, _| Ok(String::new()),
        Kind::JSONExtract => arrow_json_extract,
        Kind::JSONFormat => |g, id| {
            let sql = call(g, id, "TO_JSON", &["this", "options"])?;
            Ok(format!("CAST({sql} AS TEXT)"))
        },
        Kind::LogicalOr => |g, id| boolean_aggregate(g, id, "BOOL_OR"),
        Kind::LogicalAnd => |g, id| boolean_aggregate(g, id, "BOOL_AND"),
        Kind::MakeInterval => make_interval,
        Kind::MonthsBetween => months_between,
        Kind::RegexpILike => |g, id| {
            let flag = g.ast.string("i");
            let args = [
                arg(&g.ast, id, "this"),
                arg(&g.ast, id, "expression"),
                flag.into(),
            ];
            g.func("REGEXP_MATCHES", &args)
        },
        Kind::Return => |g, id| g.sql_key(id, "this"),
        Kind::ReturnsProperty => |g, id| {
            let table = g
                .ast
                .child(id, "this")
                .is_some_and(|this| g.ast.is(this, Kind::Schema));
            Ok(if table { "TABLE" } else { "" }.to_owned())
        },
        Kind::StrToUnix => |g, id| {
            let format = temporal::format_value(g, id)?;
            let args = [arg(&g.ast, id, "this"), format];
            let parsed = g.func("STRPTIME", &args)?;
            g.func("EPOCH", &[parsed.into()])
        },
        Kind::Struct => struct_sql,
        Kind::Time => helpers::no_time_sql,
        Kind::TimeStrToDate => |g, id| cast_this(g, id, DType::DATE),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimeStrToUnix => |g, id| {
            let this = required(&mut g.ast, id, "this")?;
            let time = cast(&mut g.ast, this, DType::TIMESTAMP)?;
            g.func("EPOCH", &[time.into()])
        },
        Kind::TimeToStr => |g, id| {
            let format = temporal::format_value(g, id)?;
            let args = [arg(&g.ast, id, "this"), format];
            g.func("STRFTIME", &args)
        },
        Kind::TsOrDiToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "CAST(SUBSTR(REPLACE(CAST({this} AS TEXT), '-', ''), 1, 8) AS INT)"
            ))
        },
        Kind::UnixToStr => |g, id| {
            let time = call(g, id, "TO_TIMESTAMP", &["this"])?;
            let format = temporal::format_value(g, id)?;
            g.func("STRFTIME", &[time.into(), format])
        },
        Kind::UnixToTime => unix_to_time,
        Kind::UnixToTimeStr => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CAST(TO_TIMESTAMP({this}) AS TEXT)"))
        },
        Kind::YearOfWeek | Kind::YearOfWeekIso => |g, id| {
            let part = g.ast.var(Name::Str("ISOYEAR"))?;
            let extract = make!(
                g.ast,
                Kind::Extract,
                this = part,
                expression = arg(&g.ast, id, "this")
            );
            g.sql(extract)
        },
        _ => return more(kind),
    })
}

fn cast_this(g: &mut Generator, id: NodeId, to: DType) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let node = cast(&mut g.ast, this, to)?;
    g.sql(node)
}

fn name_of(g: &mut Generator, id: NodeId, name: &str, format: &str) -> Sql {
    if g.flag(id, "abbreviated") {
        let format = g.ast.string(format);
        let args = [arg(&g.ast, id, "this"), format.into()];
        return g.func("STRFTIME", &args);
    }
    call(g, id, name, &["this"])
}

// py: generators/duckdb.py::_anyvalue_sql
fn any_value(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(having) = g.ast.child(id, "this")
        && g.ast.is(having, Kind::HavingMax)
    {
        let name = match g.flag(having, "max") {
            true => "ARG_MAX_NULL",
            false => "ARG_MIN_NULL",
        };
        return call(g, having, name, &["this", "expression"]);
    }
    g.function_fallback_sql(id)
}

// py: generators/duckdb.py::_array_sort_sql
fn array_sort(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.get(id, "expression").truthy() {
        g.unsupported("DuckDB's LIST_SORT does not support a comparator.")?;
    }
    let Some((asc, nulls_first)) = helpers::array_sort_order(&g.ast, id) else {
        g.unsupported("LIST_SORT only takes literal orders")?;
        return call(g, id, "LIST_SORT", &["this"]);
    };
    if nulls_first != Some(true) {
        let name = if asc {
            "LIST_SORT"
        } else {
            "ARRAY_REVERSE_SORT"
        };
        return call(g, id, name, &["this"]);
    }
    let order = g.ast.string(if asc { "ASC" } else { "DESC" });
    let nulls = g.ast.string("NULLS FIRST");
    let args = [arg(&g.ast, id, "this"), order.into(), nulls.into()];
    g.func("LIST_SORT", &args)
}

// py: generators/duckdb.py::DuckDBGenerator._bitwise_op
fn bitwise_op(g: &mut Generator, id: NodeId, op: &str) -> Sql {
    prepare_binary_bitwise_args(g, id)?;
    let sql = g.binary(id, op)?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::_is_binary
pub(super) fn is_binary(ast: &Ast, id: NodeId) -> bool {
    ast.is_type(id, &[DType::BINARY, DType::VARBINARY, DType::BLOB])
}

// py: generators/duckdb.py::_cast_to_bit
pub(super) fn cast_to_bit(ast: &mut Ast, mut id: NodeId) -> Res {
    if !is_binary(ast, id) {
        return Ok(id);
    }
    if ast.is(id, Kind::HexString) {
        let text = ast.this(id).as_str().unwrap_or("").to_owned();
        let text = ast.string(&text);
        id = make!(ast, Kind::Unhex, this = text);
    }
    cast(ast, id, DType::BIT)
}

// py: generators/duckdb.py::_prepare_binary_bitwise_args
pub(super) fn prepare_binary_bitwise_args(g: &mut Generator, id: NodeId) -> Res<()> {
    for key in ["this", "expression"] {
        if let Some(side) = g.ast.child(id, key)
            && is_binary(&g.ast, side)
        {
            let bits = cast_to_bit(&mut g.ast, side)?;
            g.ast.set(id, key, bits);
        }
    }
    Ok(())
}

// py: generators/duckdb.py::_gen_with_cast_to_blob
pub(super) fn gen_with_cast_to_blob(g: &mut Generator, id: NodeId, sql: String) -> Sql {
    if !is_binary(&g.ast, id) {
        return Ok(sql);
    }
    Ok(format!("CAST({sql} AS BLOB)"))
}

// py: generators/duckdb.py::_cast_to_varchar
pub(super) fn cast_to_varchar(ast: &mut Ast, id: NodeId) -> Res {
    let typed = !ast.is_type(id, TEXT_TYPES) && !ast.is_type(id, &[DType::UNKNOWN]);
    match typed && ast.type_of(id).is_some() {
        true => cast(ast, id, DType::VARCHAR),
        false => Ok(id),
    }
}

fn boolean_aggregate(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    if !is_missing(&g.ast, this) && !g.ast.is_type(this, &[DType::BOOLEAN]) {
        this = cast(&mut g.ast, this, DType::BOOLEAN)?;
    }
    g.func(name, &[this.into()])
}

fn current_timestamp(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "sysdate") {
        return Ok("CURRENT_TIMESTAMP".to_owned());
    }
    let this = g.ast.var(Name::Str("CURRENT_TIMESTAMP"))?;
    let zone = g.ast.string("UTC");
    let shifted = make!(g.ast, Kind::AtTimeZone, this, zone);
    g.sql(shifted)
}

// py: generators/duckdb.py::_date_delta_to_binary_interval_op
fn date_delta(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    let value = g.ast.child(id, "expression");
    if temporal::is_nanosecond(&g.ast, unit) {
        let mut value = required(&mut g.ast, id, "expression")?;
        if g.ast.is(value, Kind::Interval) {
            value = required(&mut g.ast, value, "this")?;
        }
        let this = required(&mut g.ast, id, "this")?;
        let this = cast(&mut g.ast, this, DType::TIMESTAMPNS)?;
        let epoch = build::template(&mut g.ast, "EPOCH_NS(:x)", &[("x", this)])?;
        let sum = build::node2(&mut g.ast, Kind::Add, epoch, value);
        return build::sql_of(g, "MAKE_TIMESTAMP_NS(:x)", &[("x", sum)]);
    }
    if let Some(value) = value
        && !g.ast.is(value, Kind::Interval)
        && g.ast.is_type(value, REAL_TYPES)
    {
        let rounded = build::template(&mut g.ast, "CAST(ROUND(:x) AS INT)", &[("x", value)])?;
        g.ast.set(id, "expression", rounded);
    }
    helpers::date_delta_to_binary_interval_op(g, id, true)
}

// py: expressions/datatypes.py::DataType.REAL_TYPES
pub(super) const REAL_TYPES: &[DType] = &[
    DType::DOUBLE,
    DType::FLOAT,
    DType::BIGDECIMAL,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::DECFLOAT,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::UDECIMAL,
    DType::UDOUBLE,
];

// py: generators/duckdb.py::_arrow_json_extract_sql
pub(super) fn arrow_json_extract(g: &mut Generator, id: NodeId) -> Sql {
    let paths = nodes(&g.ast, id, "expressions");
    if g.ast.is(id, Kind::JSONExtract) && !paths.is_empty() {
        // Exasol builds the node with `expressions` alone
        let mut all: Vec<NodeId> = g.ast.child(id, "expression").into_iter().collect();
        all.extend(paths);
        let list = make!(g.ast, Kind::Array, expressions = all);
        let args = [arg(&g.ast, id, "this"), list.into()];
        let extract = g.func("JSON_EXTRACT", &args)?;
        return g.func("TO_JSON", &[extract.into()]);
    }
    let sql = helpers::arrow_json_extract_sql(g, id, None)?;
    let wrap = !g.flag(id, "same_parent")
        && g.ast[id].parent.is_some_and(|parent| {
            g.ast
                .is_any(parent, &[Kind::Binary, Kind::Bracket, Kind::In, Kind::Not])
        });
    Ok(match wrap {
        true => g.wrap_sql(&sql),
        false => sql,
    })
}

// py: generators/duckdb.py::_struct_sql
fn struct_sql(g: &mut Generator, id: NodeId) -> Sql {
    let ancestor = g
        .ast
        .find_ancestor(id, &[Kind::Cast, Kind::Select])
        .filter(|&node| !g.ast.is(node, Kind::Select));
    let items = nodes(&g.ast, id, "expressions");
    if items.is_empty()
        && let Some(cast) = ancestor
        && let Some(to) = g.ast.child(cast, "to")
        && g.ast.is_type(to, &[DType::MAP])
    {
        return Ok("MAP()".to_owned());
    }
    // `STRUCT<a STRING>('x')` of BigQuery becomes `ROW('x') AS STRUCT(a TEXT)`
    let inline = g.ast.find(id, &[Kind::PropertyEQ], true).is_none()
        && ancestor.is_some_and(|cast| {
            g.ast
                .walk(cast, true)
                .any(|node| g.ast.is(node, Kind::DataType) && g.ast.is_type(node, &[DType::STRUCT]))
        });
    let mut args = Vec::with_capacity(items.len());
    for (i, item) in items.into_iter().enumerate() {
        let property = g.ast.is(item, Kind::PropertyEQ);
        let this = g.ast.child(item, "this");
        let value = match property {
            true => required(&mut g.ast, item, "expression")?,
            false => item,
        };
        if inline {
            args.push(g.sql(value)?);
            continue;
        }
        let key = match this {
            Some(this) if g.ast.is(this, Kind::Identifier) => {
                let name = g.ast.name(item).to_owned();
                let name = g.ast.string(&name);
                g.sql(name)?
            }
            _ if property => g.sql_key(item, "this")?,
            _ => {
                let name = g.ast.string(&format!("_{i}"));
                g.sql(name)?
            }
        };
        args.push(format!("{key}: {}", g.sql(value)?));
    }
    let args = args.join(", ");
    Ok(match inline {
        true => format!("ROW({args})"),
        false => format!("{{{args}}}"),
    })
}

// py: generators/duckdb.py::_unix_to_time_sql
fn unix_to_time(g: &mut Generator, id: NodeId) -> Sql {
    // MySQL's `FROM_UNIXTIME(x, format)`, which has nothing but these two, formats the timestamp.
    // Only a `%` format can be mapped: not Doris's and StarRocks's `yyyy-MM-dd`.
    let others = ["scale", "zone", "hours", "minutes", "target_type"];
    if let Some(format) = g.ast.child(id, "format")
        && g.ast.is_string(format)
        && g.ast.name(format).contains('%')
        && g.ast.child(id, "this").is_some()
        && others.iter().all(|key| g.ast.child(id, key).is_none())
    {
        g.ast.set(id, "format", Value::None);
        let text = make!(g.ast, Kind::TimeToStr, this = id, format);
        return g.sql(text);
    }
    let scale = g.ast.child(id, "scale");
    let mut timestamp = required(&mut g.ast, id, "this")?;
    let target = g
        .ast
        .child(id, "target_type")
        .and_then(|target| g.ast.this(target).as_dtype());
    let name = scale.map(|scale| g.ast.name(scale).to_owned());
    match name.as_deref() {
        Some("3") => return g.func("EPOCH_MS", &[timestamp.into()]),
        Some("6") => return g.func("MAKE_TIMESTAMP", &[timestamp.into()]),
        None | Some("0") => {}
        Some(_) => {
            let ten = g.ast.number("10");
            let pow = make!(g.ast, Kind::Pow, this = ten, expression = scale);
            timestamp = make!(g.ast, Kind::Div, this = timestamp, expression = pow);
        }
    }
    let mut result = helpers::anonymous(&mut g.ast, "TO_TIMESTAMP", vec![timestamp].into());
    if matches!(target, Some(DType::TIMESTAMP | DType::TIMESTAMPNTZ)) {
        let zone = g.ast.string("UTC");
        result = make!(g.ast, Kind::AtTimeZone, this = result, zone);
    }
    g.sql(result)
}

// py: generators/duckdb.py::_CONNECT_BY_ARGS_TO_SKIP
const CONNECT_BY_ARGS_TO_SKIP: [&str; 5] = ["connect", "where", "from_", "with_", "expressions"];

// py: generators/duckdb.py::connect_by_to_recursive_cte
fn connect_by_to_recursive_cte(ast: &mut Ast, id: NodeId) -> Res {
    let Some(connect) = ast.child(id, "connect") else {
        return Ok(id);
    };
    let Some(predicate) = ast.child(connect, "connect") else {
        return Ok(id);
    };
    let from = ast.child(id, "from_");
    let source = from.and_then(|from| ast.child(from, "this"));
    let has_prior = ast.find(predicate, &[Kind::Prior], true).is_some();
    let (true, Some(source), true) = (has_prior, source, ast.get(id, "joins").items().is_empty())
    else {
        return Ok(id);
    };
    let where_ = ast.child(id, "where");
    let with = ast.child(id, "with_");
    let projections = |ast: &Ast| -> Vec<NodeId> {
        let items = ast.expressions(id).iter();
        items.filter_map(Value::as_node).collect()
    };

    let has_level = projections(ast).into_iter().any(|e| {
        ast.find_all(e, &[Kind::Column], true)
            .any(|column| ast.name(column).to_uppercase() == "LEVEL")
    });
    let has_star = ast.is_star(id);

    // Each CONNECT_BY_ROOT is threaded through the CTE as a column of its own.
    let roots: Vec<NodeId> = projections(ast)
        .into_iter()
        .flat_map(|e| ast.find_all(e, &[Kind::ConnectByRoot], true))
        .collect();
    let mut names = Vec::new();
    let mut anchor_roots = Vec::new();
    let mut inner_roots = Vec::new();
    for (i, root) in roots.into_iter().enumerate() {
        let name = format!("_connect_by_root_{i}");
        let this = ast
            .child(root, "this")
            .ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))?;
        anchor_roots.push(ast.alias_(this, Some(Name::Str(&name)), None, None, true)?);
        let parent = column(ast, &name, Some("_parent_row"))?;
        inner_roots.push(ast.alias_(parent, Some(Name::Str(&name)), None, None, true)?);
        let plain = column(ast, &name, None)?;
        ast.replace(root, plain);
        names.push(name);
    }

    let taken: Vec<String> = with
        .map(|with| {
            let ctes = ast.expressions(with).iter().filter_map(Value::as_node);
            ctes.map(|cte| ast.alias_or_name(cte).to_owned()).collect()
        })
        .unwrap_or_default();
    let cte_name = find_new_name(&taken, "_rootcte");

    let star = make!(ast, Kind::Star);
    let one = ast.number("1");
    let level = ast.alias_(one, Some(Name::Str("level")), None, None, true)?;
    let anchor_select = [vec![star, level], anchor_roots].concat();
    let mut anchor = ast.select(&anchor_select, true)?;
    anchor = ast.from_(anchor, source, true);
    if let Some(start) = ast.child(connect, "start") {
        anchor = ast.where_(anchor, &[start], true, true)?;
    }

    let star = make!(ast, Kind::Star);
    let child = ast.to_identifier(Name::Str("_child_row"), None, true)?;
    let child_star = make!(ast, Kind::Column, this = star, table = child);
    let parent_level = column(ast, "level", Some("_parent_row"))?;
    let next = ast.binop(parent_level, Kind::Add, &Convert::Number("1"), false);
    let next = ast.alias_(next, Some(Name::Str("level")), None, None, true)?;
    let inner_select = [vec![child_star, next], inner_roots].concat();
    let inner = ast.select(&inner_select, true)?;
    let child = ast.alias_(source, Some(Name::Str("_child_row")), None, None, true)?;
    let inner = ast.from_(inner, child, true);
    let parent = table(ast, &cte_name)?;
    let parent = ast.alias_(parent, Some(Name::Str("_parent_row")), None, None, true)?;

    // PRIOR(col) reads the parent row, every other column the child row.
    for col in find_all_in_scope(ast, predicate, Kind::Column) {
        let prior = ast[col].parent.is_some_and(|p| ast.is(p, Kind::Prior));
        let row = if prior { "_parent_row" } else { "_child_row" };
        let row = ast.to_identifier(Name::Str(row), None, true)?;
        ast.set(col, "table", row);
    }
    for prior in find_all_in_scope(ast, predicate, Kind::Prior) {
        // a `PRIOR` of nothing is removed
        let this = ast.get(prior, "this").clone();
        ast.replace(prior, this);
    }
    let on = JoinOptions {
        on: &[predicate],
        using: &[],
        join_type: None,
        join_alias: None,
    };
    let inner = ast.join(inner, parent, on, true, true)?;

    let outer_select = match has_star {
        true => {
            let mut except = Vec::new();
            if !has_level {
                except.push(column(ast, "level", None)?);
            }
            for name in &names {
                except.push(column(ast, name, None)?);
            }
            let args = (!except.is_empty()).then(|| ("except_", Value::from(except)));
            let star = ast.create(Kind::Star, args);
            let others = projections(ast).into_iter().filter(|&e| !ast.is_star(e));
            std::iter::once(star).chain(others).collect()
        }
        false => projections(ast),
    };
    let outer = ast.select(&outer_select, true)?;
    let cte = table(ast, &cte_name)?;
    let mut outer = ast.from_(outer, cte, false);
    if let Some(filter) = where_.and_then(|where_| ast.child(where_, "this")) {
        outer = ast.where_(outer, &[filter], true, true)?;
    }
    if let Some(with) = with {
        ast.set(outer, "with_", with);
    }
    let union = make!(
        ast,
        Kind::Union,
        this = anchor,
        expression = inner,
        distinct = false
    );
    let alias = ast.to_identifier(Name::Str(&cte_name), None, true)?;
    let alias = make!(ast, Kind::TableAlias, this = alias);
    let outer = ast.with_(outer, alias, union, [Some(true), None, None], true, false)?;

    let kept: Vec<_> = ast[id]
        .args
        .entries()
        .iter()
        .filter(|(key, value)| value.truthy() && !CONNECT_BY_ARGS_TO_SKIP.contains(&key.as_ref()))
        .cloned()
        .collect();
    for (key, value) in kept {
        ast.set(outer, key, value);
    }
    for node in walk_scope(ast, outer, true, &|_| false) {
        if ast.is(node, Kind::Column) {
            ast.set(node, "table", Value::None);
        }
    }
    Ok(outer)
}

fn column(ast: &mut Ast, name: &str, table: Option<&str>) -> Res {
    let table = table.map(Name::Str);
    Ok(ast.column(Name::Str(name), [table, None, None], &[], None, true)?)
}

fn table(ast: &mut Ast, name: &str) -> Res {
    let this = ast.to_identifier(Name::Str(name), None, true)?;
    Ok(make!(ast, Kind::Table, this))
}

// py: generators/duckdb.py::_seq_to_range_in_generator
fn seq_to_range(ast: &mut Ast, id: NodeId) -> Res {
    let generator = ast
        .child(id, "from_")
        .and_then(|from| ast.child(from, "this"))
        .filter(|&table| ast.is(table, Kind::TableFromRows))
        .and_then(|table| ast.child(table, "this"))
        .is_some_and(|this| ast.is(this, Kind::Generator));
    if !ast.is(id, Kind::Select) || !generator {
        return Ok(id);
    }
    const WIDTHS: [(Kind, u32); 4] = [
        (Kind::Seq1, 1),
        (Kind::Seq2, 2),
        (Kind::Seq4, 4),
        (Kind::Seq8, 8),
    ];
    let found: Vec<(NodeId, u32)> = ast
        .walk(id, true)
        .filter_map(|node| {
            let width = WIDTHS.iter().find(|(kind, _)| ast.is(node, *kind))?;
            Some((node, width.1))
        })
        .collect();
    for (node, width) in found {
        let signed = ast.name(node) == "1";
        let base = ast.column(Name::Str("range"), [None, None, None], &[], None, false)?;
        let built = super::functions::seq_expression(ast, base, width, signed)?;
        ast.replace(node, built);
    }
    Ok(id)
}

// py: generators/duckdb.py::_unqualify_pivot_columns
fn unqualify_pivot_columns(ast: &mut Ast, id: NodeId) -> Res {
    // DuckDB requires unqualified pivot expressions; the source and CTEs have their own scope
    let mut clauses = Vec::new();
    for &(key, _) in ast[id].kind.info().arg_types {
        if key != "this" && key != "with_" {
            clauses.extend(ast.child(id, key));
            clauses.extend(nodes(ast, id, key));
        }
    }
    for clause in clauses {
        transforms::unqualify_columns(ast, clause)?;
    }
    Ok(id)
}

// py: generators/duckdb.py::_implicit_datetime_cast
fn implicit_datetime_cast(ast: &mut Ast, id: NodeId) -> Res {
    implicit_cast_to(ast, id, DType::DATE)
}

pub(super) fn implicit_cast_to(ast: &mut Ast, id: NodeId, mut to: DType) -> Res {
    if !(ast.is(id, Kind::Literal) && ast.is_string(id)) {
        return Ok(id);
    }
    // `TIMEZONE_PATTERN` tells a time with an offset from a plain one
    if to == DType::DATE && ast.name(id).contains(':') {
        to = match has_offset(ast.name(id)) {
            true => DType::TIMESTAMPTZ,
            false => DType::TIMESTAMP,
        };
    }
    cast(ast, id, to)
}

fn has_offset(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |at: usize| {
        bytes
            .get(at..at + 2)
            .is_some_and(|two| two.iter().all(u8::is_ascii_digit))
    };
    let Some(start) = (0..bytes.len()).find(|&i| bytes[i] == b':' && digits(i + 1)) else {
        return false;
    };
    (start + 3..bytes.len()).any(|i| matches!(bytes[i], b'+' | b'-') && digits(i + 1))
}

// py: generators/duckdb.py::_date_diff_sql
pub(super) fn date_diff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    let mut end = required(&mut g.ast, id, "this")?;
    let mut start = required(&mut g.ast, id, "expression")?;
    if temporal::is_nanosecond(&g.ast, unit) {
        return temporal::nanosecond_diff(g, end, start);
    }
    end = implicit_datetime_cast(&mut g.ast, end)?;
    start = implicit_datetime_cast(&mut g.ast, start)?;
    let week = unit
        .and_then(|unit| helpers::week_unit_to_dow(&g.ast, unit))
        .filter(|&dow| dow != 0);
    if g.flag(id, "date_part_boundary")
        && let Some(week) = week
    {
        let name = g.ast.string("WEEK");
        g.ast.set(id, "unit", name);
        end = temporal::week_trunc(g, end, week, false, true)?;
        start = temporal::week_trunc(g, start, week, false, true)?;
    }
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_DIFF", &[unit.into(), start.into(), end.into()])
}

fn more(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Initcap => scalar::initcap,
        Kind::LastDay => temporal::last_day,
        Kind::Date => temporal::date,
        Kind::DateFromParts => temporal::date_from_parts,
        Kind::NextDay | Kind::PreviousDay => temporal::day_navigation,
        Kind::TimeDiff => temporal::time_diff,
        Kind::Lateral => lateral,
        Kind::ArrayInsert => arrays::array_insert,
        Kind::ArrayRemoveAt => arrays::array_remove_at,
        Kind::ArrayOverlaps => arrays::array_overlaps,
        Kind::ArrayConstructCompact => |g, id| {
            let items = nodes(&g.ast, id, "expressions");
            let array = make!(g.ast, Kind::Array, expressions = items);
            let node = build::node1(&mut g.ast, Kind::ArrayCompact, array);
            g.sql(node)
        },
        Kind::ArrayPosition => array_position,
        Kind::ArgMax | Kind::ArgMin => arrays::arg_max_or_min,
        Kind::BoolxorAgg => arrays::bool_xor_agg,
        Kind::RegrValx | Kind::RegrValy => arrays::regr_val,
        Kind::Boolnot => scalar::bool_not,
        Kind::Booland | Kind::Boolor => scalar::bool_and_or,
        Kind::Xor => scalar::xor,
        Kind::BitwiseAndAgg | Kind::BitwiseOrAgg | Kind::BitwiseXorAgg => scalar::bitwise_agg,
        Kind::BitwiseLeftShift | Kind::BitwiseRightShift => scalar::bitshift,
        Kind::Base64DecodeBinary => |g, id| scalar::base64_decode(g, id, false),
        Kind::Base64DecodeString => |g, id| scalar::base64_decode(g, id, true),
        Kind::SHA => |g, id| scalar::sha(g, id, "SHA1", false),
        Kind::SHA1Digest => |g, id| scalar::sha(g, id, "SHA1", true),
        Kind::SHA2 => |g, id| scalar::sha(g, id, "SHA256", false),
        Kind::SHA2Digest => |g, id| scalar::sha(g, id, "SHA256", true),
        Kind::MD5Digest => |g, id| {
            let digest = call(g, id, "MD5", &["this"])?;
            g.func("UNHEX", &[digest.into()])
        },
        Kind::Ceil | Kind::Floor => scalar::ceil_floor,
        _ => return others(kind),
    })
}

fn others(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::CurrentSchemas => |g, id| {
            let this = match g.ast.child(id, "this") {
                Some(this) => this,
                None => build::boolean(&mut g.ast, true),
            };
            g.func("current_schemas", &[this.into()])
        },
        Kind::HexDecodeString => |g, id| {
            let this = required(&mut g.ast, id, "this")?;
            let bytes = build::node1(&mut g.ast, Kind::Unhex, this);
            let node = build::node1(&mut g.ast, Kind::Decode, bytes);
            g.sql(node)
        },
        Kind::EqualNull => |g, id| {
            let this = required(&mut g.ast, id, "this")?;
            let other = required(&mut g.ast, id, "expression")?;
            let node = build::node2(&mut g.ast, Kind::NullSafeEQ, this, other);
            g.sql(node)
        },
        Kind::IsNullValue => |g, id| json_type_is(g, id, "NULL"),
        Kind::IsArray => |g, id| json_type_is(g, id, "ARRAY"),
        Kind::JSONArray => |g, id| json_constructor(g, id, "JSON_ARRAY"),
        Kind::JSONObject => |g, id| json_constructor(g, id, "JSON_OBJECT"),
        Kind::ToVariant => |g, id| cast_this(g, id, DType::VARIANT),
        Kind::TsOrDsDiff => |g, id| {
            let unit = g.str_of(id, "unit")?;
            let unit = g.ast.string(if unit.is_empty() { "DAY" } else { &unit });
            let end = required(&mut g.ast, id, "this")?;
            let start = required(&mut g.ast, id, "expression")?;
            let start = cast(&mut g.ast, start, DType::TIMESTAMP)?;
            let end = cast(&mut g.ast, end, DType::TIMESTAMP)?;
            g.func("DATE_DIFF", &[unit.into(), start.into(), end.into()])
        },
        Kind::UnixMicros => |g, id| epoch_of(g, id, "EPOCH_US"),
        Kind::UnixMillis => |g, id| epoch_of(g, id, "EPOCH_MS"),
        Kind::UnixSeconds => |g, id| {
            let seconds = epoch_of(g, id, "EPOCH")?;
            let seconds = build::var(&mut g.ast, &seconds);
            let node = cast(&mut g.ast, seconds, DType::BIGINT)?;
            g.sql(node)
        },
        _ => return super::methods::method(kind),
    })
}

fn epoch_of(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let this = implicit_datetime_cast(&mut g.ast, this)?;
    g.func(name, &[this.into()])
}

fn json_type_is(g: &mut Generator, id: NodeId, kind: &str) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let json = build::template(&mut g.ast, "JSON_TYPE(:x)", &[("x", this)])?;
    let text = g.ast.string(kind);
    let node = g.ast.binop(
        json,
        Kind::EQ,
        &crate::expressions::Convert::Node(text),
        false,
    );
    g.sql(node)
}

// py: generators/duckdb.py::_json_constructor_sql
fn json_constructor(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    helpers::unsupported_args(g, id, &["unique_keys", "return_type", "encoding", "strict"])?;
    if g.ast.text(id, "null_handling") == "ABSENT ON NULL" {
        g.unsupported("ABSENT ON NULL is not supported in DuckDB")?;
    }
    let items = g.ast.expressions(id).to_vec();
    g.func(name, &items)
}

fn array_position(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "zero_based") {
        return call(g, id, "ARRAY_POSITION", &["this", "expression"]);
    }
    // `fixed_sql` writes Snowflake's calls, so this is PostgreSQL's third argument.
    g.unsupported("ARRAY_POSITION with a start position is not supported in DuckDB")?;
    let this = arg(&g.ast, id, "this");
    let value = arg(&g.ast, id, "expression");
    let found = make!(g.ast, Kind::ArrayPosition, this, expression = value);
    let one = build::num(&mut g.ast, 1);
    let node = build::node2(&mut g.ast, Kind::Sub, found, one);
    g.sql(node)
}

// py: generators/duckdb.py::_explode_to_unnest_sql
fn lateral(g: &mut Generator, id: NodeId) -> Sql {
    let explode = required(&mut g.ast, id, "this")?;
    if g.ast.is(explode, Kind::Stack) {
        return lateral_stack(g, id, explode);
    }
    let columns = g
        .ast
        .child(id, "alias")
        .map_or(0, |alias| nodes(&g.ast, alias, "columns").len());
    let position = g.ast.is(explode, Kind::Posexplode);
    // As many columns only come from a map, which DuckDB unnests as keys and values
    let map = g.ast.is(explode, Kind::Explode) && columns == if position { 3 } else { 2 };
    if !g.ast.is(explode, Kind::Inline) && !map {
        return helpers::explode_to_unnest_sql(g, id, true);
    }
    // `EXPLODE_OUTER` keeps the row without the `OUTER` keyword too
    if map && g.ast.is(explode, Kind::ExplodeOuter) {
        g.ast.set(id, "outer", true);
    }
    let this = required(&mut g.ast, explode, "this")?;
    let projections = if map {
        let value = g.sql(this)?;
        let keys = format!("UNNEST(MAP_KEYS({value}))");
        let values = format!("UNNEST(MAP_VALUES({value}))");
        let mut found = vec![
            build::var(&mut g.ast, &keys),
            build::var(&mut g.ast, &values),
        ];
        if position {
            let at = format!("GENERATE_SUBSCRIPTS(MAP_KEYS({value}), 1) - 1");
            found.insert(0, build::var(&mut g.ast, &at));
        }
        found
    } else {
        let depth = build::var(&mut g.ast, "max_depth");
        let two = build::num(&mut g.ast, 2);
        let option = build::node2(&mut g.ast, Kind::Kwarg, depth, two);
        vec![make!(g.ast, Kind::Unnest, expressions = vec![this, option])]
    };
    let select = make!(g.ast, Kind::Select, expressions = projections);
    let subquery = build::node1(&mut g.ast, Kind::Subquery, select);
    finish_lateral_subquery(g, id, subquery)
}

fn lateral_stack(g: &mut Generator, id: NodeId, stack: NodeId) -> Sql {
    let n = g
        .ast
        .child(stack, "this")
        .filter(|&lit| g.ast.is(lit, Kind::Literal) && !g.ast.is_string(lit))
        .and_then(|lit| g.ast.name(lit).parse::<usize>().ok())
        .filter(|&n| (1..=10_000).contains(&n));
    let exprs = g.ast.expressions(stack).to_vec();
    let Some(n) = n.filter(|_| !exprs.is_empty()) else {
        g.unsupported(
            "STACK with non-constant row count or empty arguments is not supported in DuckDB",
        )?;
        return g.lateral_sql(id);
    };
    let cols = exprs.len().div_ceil(n);
    let mut rows = Vec::with_capacity(n);
    for r in 0..n {
        let mut row_vals = Vec::with_capacity(cols);
        for c in 0..cols {
            let val = match exprs.get(r * cols + c) {
                Some(v) => v.clone(),
                None => Value::Node(build::null(&mut g.ast)),
            };
            row_vals.push(val);
        }
        rows.push(Value::Node(make!(
            g.ast,
            Kind::Tuple,
            expressions = row_vals
        )));
    }
    let values = make!(g.ast, Kind::Values, expressions = rows);
    let subquery = build::node1(&mut g.ast, Kind::Subquery, values);
    let alias = match g.ast.child(id, "alias") {
        Some(alias) => alias,
        None => {
            let alias = make!(g.ast, Kind::TableAlias);
            g.ast.set(id, "alias", alias);
            alias
        }
    };
    if nodes(&g.ast, alias, "columns").is_empty() {
        let default_cols: Vec<Value> = (0..cols)
            .map(|i| Value::Node(g.ast.identifier(&format!("col{i}"), None)))
            .collect();
        g.ast.set(alias, "columns", Value::List(default_cols));
    }
    finish_lateral_subquery(g, id, subquery)
}

fn finish_lateral_subquery(g: &mut Generator, id: NodeId, subquery: NodeId) -> Sql {
    let alias = g.ast.child(id, "alias");
    if let Some(alias) = alias
        && g.ast.child(alias, "this").is_none()
    {
        let index = g.ast[id]
            .index
            .map_or_else(|| "None".to_owned(), |index| index.to_string());
        let name = g
            .ast
            .to_identifier(Name::Str(&format!("_u_{index}")), None, false)?;
        g.ast.set(alias, "this", name);
    }
    let joined = make!(g.ast, Kind::Lateral, this = subquery, alias);
    if !g.flag(id, "view") && helpers::is_source(g, id) {
        return g.sql(joined);
    }
    let join = if g.flag(id, "outer") {
        let on = build::boolean(&mut g.ast, true);
        make!(g.ast, Kind::Join, this = joined, side = "LEFT", on)
    } else {
        make!(g.ast, Kind::Join, this = joined, kind = "CROSS")
    };
    g.sql(join)
}

fn interval_unit_name(arg_unit: &str, kwarg_key: Option<&str>) -> String {
    let raw = kwarg_key.unwrap_or(arg_unit);
    match raw.to_ascii_lowercase().as_str() {
        "year" | "years" => "year".to_owned(),
        "month" | "months" => "month".to_owned(),
        "week" | "weeks" => "week".to_owned(),
        "day" | "days" => "day".to_owned(),
        "hour" | "hours" => "hour".to_owned(),
        "min" | "mins" | "minute" | "minutes" => "minute".to_owned(),
        "sec" | "secs" | "second" | "seconds" => "second".to_owned(),
        _ => arg_unit.to_owned(),
    }
}

fn make_interval(g: &mut Generator, id: NodeId) -> Sql {
    let entries = g.ast[id].args.entries().to_vec();
    let mut resolved = Vec::with_capacity(entries.len());
    let mut all_literal = true;
    for (arg_unit, value) in entries {
        let Some(mut node) = value.as_node() else {
            continue;
        };
        let mut kwarg_key = None;
        if g.ast.is(node, Kind::Kwarg) {
            kwarg_key = g.ast.child(node, "this").map(|k| g.ast.name(k).to_owned());
            let Some(inner) = g.ast.child(node, "expression") else {
                continue;
            };
            node = inner;
        }
        let is_lit = g.ast.is(node, Kind::Literal)
            || (g.ast.is(node, Kind::Neg)
                && g.ast
                    .child(node, "this")
                    .is_some_and(|inner| g.ast.is(inner, Kind::Literal)));
        if !is_lit {
            all_literal = false;
        }
        let unit = interval_unit_name(arg_unit.as_ref(), kwarg_key.as_deref());
        resolved.push((unit, node));
    }
    if all_literal {
        return helpers::no_make_interval_sql(g, id, " ");
    }
    let mut terms = Vec::new();
    for (unit, node) in resolved {
        if g.ast.is(node, Kind::Literal)
            && !g.ast.is_string(node)
            && g.ast.name(node).parse::<f64>().is_ok_and(|v| v == 0.0)
        {
            continue;
        }
        let expr_sql = g.sql(node)?;
        terms.push(format!("INTERVAL ({expr_sql}) {}", unit.to_uppercase()));
    }
    if terms.is_empty() {
        return Ok("INTERVAL '0 second'".to_owned());
    }
    Ok(terms.join(" + "))
}

fn months_between(g: &mut Generator, id: NodeId) -> Sql {
    let expr_sql = helpers::months_between_sql(g, id)?;
    match g.ast.child(id, "roundoff") {
        Some(flag) if g.ast.is(flag, Kind::Boolean) => {
            if g.ast.get(flag, "this").truthy() {
                Ok(format!("ROUND({expr_sql}, 8)"))
            } else {
                Ok(expr_sql)
            }
        }
        Some(flag) => {
            let cond = g.sql(flag)?;
            Ok(format!(
                "CASE WHEN {cond} THEN ROUND({expr_sql}, 8) ELSE {expr_sql} END"
            ))
        }
        None if g.ast[id].meta.get(crate::ast::FROM_SPARK).truthy() => {
            Ok(format!("ROUND({expr_sql}, 8)"))
        }
        None => Ok(expr_sql),
    }
}
