//! The `<key>_sql` methods of `DuckDBGenerator`.

use super::build::{int_of, node1, node2, num, op, op_n};
use super::transform::{
    REAL_TYPES, call, cast_to_bit, cast_to_varchar, gen_with_cast_to_blob, is_binary,
    prepare_binary_bitwise_args,
};
use super::*;
use super::{arrays, scalar, temporal};
use crate::ast::nodes;
use crate::errors::SqlglotError;
use crate::generator::Expressions;
use crate::generator::prefixed;
use crate::optimizer::annotate_types::{annotate_types, inferred_type};
use crate::optimizer::schema::MappingSchema;

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::DataType => datatype,
        Kind::Show => show,
        Kind::Install => install,
        Kind::Placeholder => placeholder,
        Kind::DeferBindingProperty => defer_binding,
        Kind::Lambda => lambda,
        Kind::Soundex => soundex,
        Kind::RegexpLike => regexp_like,
        Kind::RegexpExtract | Kind::RegexpExtractAll => regexp_extract,
        Kind::Format => format_sql,
        Kind::HexString => hexstring,
        Kind::JSONExtractScalar => super::functions::json_extract_scalar,
        Kind::BitwiseXor => bitwise_xor,
        Kind::BitwiseNot => bitwise_not,
        Kind::ByteLength => bytelength,
        Kind::Lower => |g, id| case_change(g, id, "LOWER"),
        Kind::Replace => replace,
        Kind::Upper => |g, id| case_change(g, id, "UPPER"),
        Kind::Interval => interval,
        Kind::Join => |g, id| join(g, id, None),
        Kind::In => in_sql,
        Kind::TableSample => tablesample,
        Kind::Bracket => bracket,
        Kind::Window => window,
        Kind::Filter => filter,
        Kind::Corr => corr,
        Kind::ApproxQuantile => approx_quantile,
        Kind::Concat => |g, id| {
            let sql = g.concat_sql(id)?;
            binary_concat(g, id, sql)
        },
        Kind::DPipe => |g, id| {
            let sql = g.dpipe_sql(id)?;
            binary_concat(g, id, sql)
        },
        Kind::Left => |g, id| scalar::left_right(g, id, "LEFT"),
        Kind::Right => |g, id| scalar::left_right(g, id, "RIGHT"),
        Kind::AtTimeZone => at_time_zone,
        Kind::Extract => extract,
        Kind::ArrayAgg => array_agg,
        Kind::Substring => substring,
        Kind::Stuff => stuff,
        Kind::Collate => collate,
        Kind::Collation => |g, id| {
            g.unsupported("COLLATION function is not supported by DuckDB")?;
            g.function_fallback_sql(id)
        },
        Kind::Chr => chr,
        Kind::Length => length,
        _ => return more(kind),
    })
}

// py: generators/duckdb.py::DuckDBGenerator.stuff_sql
fn stuff(g: &mut Generator, id: NodeId) -> Sql {
    let keys = ["this", "start", "length", "expression"].map(|key| g.ast.child(id, key));
    let [
        Some(mut base),
        Some(start),
        Some(length),
        Some(mut insertion),
    ] = keys
    else {
        return Err(SqlglotError::Value(
            "STUFF requires start and length".to_owned(),
        ));
    };
    let is_binary = is_binary(&g.ast, base);
    let ast = &mut g.ast;
    let (previous, after) = if is_binary {
        // DuckDB's SUBSTRING takes no BLOB: cut the HEX string (two characters a byte) instead.
        base = node1(ast, Kind::Hex, base);
        insertion = node1(ast, Kind::Hex, insertion);
        let previous = op_n(ast, start, Kind::Sub, 1);
        let previous = op_n(ast, previous, Kind::Mul, 2);
        let after = op(ast, start, Kind::Add, length);
        let after = op_n(ast, after, Kind::Sub, 1);
        let after = op_n(ast, after, Kind::Mul, 2);
        (previous, op_n(ast, after, Kind::Add, 1))
    } else {
        (
            op_n(ast, start, Kind::Sub, 1),
            op(ast, start, Kind::Add, length),
        )
    };
    let [head, tail] = [(num(ast, 1), Some(previous)), (after, None)].map(|(from, length)| {
        let this = ast.copy(base);
        let node = make!(ast, Kind::Substring, this, start = from);
        if let Some(length) = length {
            ast.set(node, "length", length);
        }
        node
    });
    let left = node2(ast, Kind::DPipe, head, insertion);
    let mut result = node2(ast, Kind::DPipe, left, tail);
    if is_binary {
        result = node1(ast, Kind::Unhex, result);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.datatype_sql
pub(crate) fn is_datatype_sql(fun: SqlFn) -> bool {
    std::ptr::fn_addr_eq(fun, datatype as SqlFn)
}

fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is_type(id, &[DType::ARRAY]) {
        let inner = g.expressions(id, Expressions::flat("expressions"))?;
        let values = g.expressions(id, Expressions::flat("values"))?;
        return Ok(format!("{inner}[{values}]"));
    }
    let timed = [
        DType::TIME,
        DType::TIMETZ,
        DType::TIMESTAMPTZ,
        DType::TIMESTAMPLTZ,
    ];
    let sized = matches!(
        g.ast.this(id).as_dtype(),
        Some(DType::VARCHAR | DType::NVARCHAR | DType::VARBINARY)
    );
    let max = sized
        && g.ast
            .expressions(id)
            .first()
            .and_then(Value::as_node)
            .is_some_and(|first| g.ast.name(first) == "MAX");
    // DuckDB rejects precision on these temporal types and T-SQL's MAX length modifier
    if g.ast.is_type(id, &timed) || max {
        g.ast.set(id, "expressions", Value::None);
    }
    g.datatype_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.show_sql
fn show(g: &mut Generator, id: NodeId) -> Sql {
    let from = g.sql_key(id, "from_")?;
    let from = prefixed(" FROM ", from);
    Ok(format!("SHOW {}{from}", g.ast.name(id)))
}

// py: generators/duckdb.py::DuckDBGenerator.install_sql
fn install(g: &mut Generator, id: NodeId) -> Sql {
    let force = if g.flag(id, "force") { "FORCE " } else { "" };
    let this = g.sql_key(id, "this")?;
    let from = match g.str_of(id, "from_")? {
        text if text.is_empty() => text,
        text => format!(" FROM {text}"),
    };
    Ok(format!("{force}INSTALL {this}{from}"))
}

// py: generators/duckdb.py::DuckDBGenerator.placeholder_sql
fn placeholder(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::Identifier)
    {
        return Ok(format!("${}", g.sql(this)?));
    }
    g.placeholder_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.deferbindingproperty_sql
fn defer_binding(g: &mut Generator, id: NodeId) -> Sql {
    let value = g.sql_key(id, "this")?;
    Ok(match value.is_empty() {
        true => "DEFER_BINDING".to_owned(),
        false => format!("DEFER_BINDING = {value}"),
    })
}

// py: generators/duckdb.py::DuckDBGenerator.lambda_sql
fn lambda(g: &mut Generator, id: NodeId) -> Sql {
    if g.dialect.version < (1, 3, 0) {
        return g.lambda_sql(id);
    }
    let args = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("LAMBDA {args} : {}", g.sql_key(id, "this")?))
}

// py: generators/duckdb.py::DuckDBGenerator.soundex_sql
fn soundex(g: &mut Generator, id: NodeId) -> Sql {
    g.unsupported("SOUNDEX is not supported in DuckDB")?;
    call(g, id, "SOUNDEX", &["this"])
}

// py: generators/duckdb.py::DuckDBGenerator._validate_regexp_flags
pub(super) fn regexp_flags(
    g: &mut Generator,
    flags: Option<NodeId>,
    supported: &str,
) -> Res<Option<String>> {
    let Some(flags) = flags else {
        return Ok(None);
    };
    if !g.ast.is_string(flags) {
        g.unsupported("Non-literal regexp flags are not fully supported in DuckDB")?;
        return Ok(None);
    }
    let text = g.ast.name(flags).to_owned();
    let mut unsupported: Vec<char> = text.chars().filter(|&c| !supported.contains(c)).collect();
    unsupported.sort_unstable();
    unsupported.dedup();
    if !unsupported.is_empty() {
        let list: Vec<String> = unsupported.iter().map(|c| format!("'{c}'")).collect();
        g.unsupported(&format!(
            "Regexp flags [{}] are not supported in this context",
            list.join(", ")
        ))?;
    }
    let kept: String = text.chars().filter(|&c| supported.contains(c)).collect();
    Ok((!kept.is_empty()).then_some(kept))
}

type Res<T> = Result<T, crate::errors::SqlglotError>;

// py: generators/duckdb.py::DuckDBGenerator.regexplike_sql
fn regexp_like(g: &mut Generator, id: NodeId) -> Sql {
    let mut flag = arg(&g.ast, id, "flag");
    let mut name = "REGEXP_MATCHES";
    if g.flag(id, "full_match") {
        let flags = g.ast.child(id, "flag");
        let kept = regexp_flags(g, flags, "cims")?;
        flag = kept.map_or(Value::None, |kept| g.ast.string(&kept).into());
        name = "REGEXP_FULL_MATCH";
    }
    let args = [arg(&g.ast, id, "this"), arg(&g.ast, id, "expression"), flag];
    g.func(name, &args)
}

// py: generators/duckdb.py::DuckDBGenerator._regexp_extract_sql
fn regexp_extract(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let mut group = g.ast.child(id, "group");
    let mut params = g.ast.child(id, "parameters");
    let position = g.ast.child(id, "position");
    let occurrence = g.ast.child(id, "occurrence");

    // Snowflake's 'e' flag is the group parameter in DuckDB
    if let Some(node) = params
        && g.ast.is_string(node)
        && g.ast.name(node).contains('e')
    {
        let text = g.ast.name(node).replace('e', "");
        params = Some(g.ast.string(&text));
    }
    let flags = regexp_flags(g, params, "cims")?;
    let default = g.dialect.regexp_extract_default_group.to_string();
    if flags.is_none() && group.is_some_and(|group| g.ast.name(group) == default) {
        group = None;
    }
    let flags = flags.map(|flags| g.ast.string(&flags));

    if let Some(position) = position
        && int_of(&g.ast, position).is_none_or(|n| n > 1)
    {
        this = make!(g.ast, Kind::Substring, this, start = position);
        if g.flag(id, "null_if_pos_overflow") {
            let empty = g.ast.string("");
            this = make!(g.ast, Kind::Nullif, this, expression = empty);
        }
    }

    let all = g.ast.is(id, Kind::RegexpExtractAll);
    let repeated = occurrence.filter(|&o| int_of(&g.ast, o).is_none_or(|n| n > 1));
    let no_match = g.flag(id, "null_if_no_match");
    let name = match all || repeated.is_some() || no_match {
        true => "REGEXP_EXTRACT_ALL",
        false => "REGEXP_EXTRACT",
    };
    let args: Vec<NodeId> = [Some(this), g.ast.child(id, "expression"), group, flags]
        .into_iter()
        .flatten()
        .collect();
    let mut result = helpers::anonymous(&mut g.ast, name, args.into());

    if all && let Some(occurrence) = repeated {
        let slice = make!(g.ast, Kind::Slice, this = occurrence);
        result = make!(
            g.ast,
            Kind::Bracket,
            this = result,
            expressions = vec![slice]
        );
    } else if !all && (repeated.is_some() || no_match) {
        let missing = group.is_some_and(|group| int_of(&g.ast, group) != Some(0));
        if g.flag(id, "empty_if_group_missing") && missing {
            let x = g.ast.column(
                crate::expressions::Name::Str("x"),
                [None, None, None],
                &[],
                None,
                false,
            )?;
            let empty = g.ast.string("");
            let body = make!(g.ast, Kind::Coalesce, this = x, expressions = vec![empty]);
            result = super::templated::transform_of(&mut g.ast, result, body, "x")?;
        }
        let index = match repeated {
            Some(occurrence) => occurrence,
            None => g.ast.number("1"),
        };
        return g.func("ARRAY_EXTRACT", &[result.into(), index.into()]);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.format_sql
fn format_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = vec![arg(&g.ast, id, "this")];
    args.extend(g.ast.expressions(id).iter().cloned());
    if g.flag(id, "is_fmt") {
        return g.func("FORMAT", &args);
    }
    let Some(this) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is_string(this))
    else {
        return g.func("PRINTF", &args);
    };
    let mut fmt = g.ast.name(this).to_owned();
    if fmt == "%S" && args.len() == 2 {
        let braces = g.ast.string("{}");
        let inner = g.func("FORMAT", &[braces.into(), args[1].clone()])?;
        return g.func("UPPER", &[inner.into()]);
    }
    let rest = fmt.replace("%%", "\0").replace("%s", "\0");
    if fmt.contains("%s") && !strip_placeholders(&fmt).contains('%') && !rest.is_empty() {
        fmt = fmt.replace('{', "{{").replace('}', "}}");
        let mut out = String::with_capacity(fmt.len());
        let mut chars = fmt.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, chars.peek()) {
                ('%', Some('%')) => out.push('%'),
                ('%', Some('s')) => out.push_str("{}"),
                _ => {
                    out.push(c);
                    continue;
                }
            }
            chars.next();
        }
        args[0] = g.ast.string(&out).into();
        return g.func("FORMAT", &args);
    }
    g.func("PRINTF", &args)
}

fn strip_placeholders(fmt: &str) -> String {
    let mut out = String::with_capacity(fmt.len());
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' && matches!(chars.peek(), Some('%' | 's')) {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

// py: generators/duckdb.py::DuckDBGenerator.hexstring_sql
fn hexstring(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "is_character") || g.flag(id, "is_integer") {
        return g.hexstring_sql(id);
    }
    let this = g.sql_key(id, "this")?;
    let this = g.ast.string(&this);
    g.func("UNHEX", &[this.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.bitwisexor_sql
fn bitwise_xor(g: &mut Generator, id: NodeId) -> Sql {
    prepare_binary_bitwise_args(g, id)?;
    let sql = call(g, id, "XOR", &["this", "expression"])?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.bytelength_sql
fn bytelength(g: &mut Generator, id: NodeId) -> Sql {
    let Some(mut arg) = g.ast.child(id, "this") else {
        return g.func("OCTET_LENGTH", &[Value::None]);
    };
    if g.ast.is_type(arg, crate::dialects::helpers::TEXT_TYPES) {
        arg = super::build::node1(&mut g.ast, Kind::Encode, arg);
    }
    g.func("OCTET_LENGTH", &[arg.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.bitwisenot_sql
fn bitwise_not(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    if is_binary(&g.ast, this) {
        let binary = g.ast.data_type(crate::ast::DType::BINARY);
        g.ast[id].dtype = Some(binary);
    }
    let mut bits = cast_to_bit(&mut g.ast, this)?;
    if g.ast.is(this, Kind::Neg) {
        bits = g.ast.paren(bits, false);
    }
    g.ast.set(id, "this", bits);
    let bits = g.sql_key(id, "this")?;
    let sep = if bits.starts_with(['~', '-']) {
        " "
    } else {
        ""
    };
    let sql = format!("~{sep}{bits}");
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.lower_sql
// py: generators/duckdb.py::DuckDBGenerator.upper_sql
fn case_change(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let text = cast_to_varchar(&mut g.ast, this)?;
    let sql = g.func(name, &[text.into()])?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.interval_sql
fn is_unsigned_num(s: &str, allow_dot: bool) -> bool {
    !s.is_empty()
        && (!allow_dot || s.bytes().filter(|&b| b == b'.').count() <= 1)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (allow_dot && b == b'.'))
        && s.bytes().any(|b| b.is_ascii_digit())
}

fn parse_interval_span(raw: &str, from: &str, to: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (sign, rest) = if let Some(s) = trimmed.strip_prefix('-') {
        ("-", s.trim())
    } else if let Some(s) = trimmed.strip_prefix('+') {
        ("", s.trim())
    } else {
        ("", trimmed)
    };
    let push_part = |out: &mut Vec<String>, val: &str, unit: &str, allow_dot: bool| {
        if !is_unsigned_num(val, allow_dot) {
            return false;
        }
        out.push(format!("{sign}{val} {unit}"));
        true
    };
    let mut parts = Vec::new();
    match (from, to) {
        ("YEAR", "MONTH") => {
            let (y, m) = rest.split_once('-')?;
            if !push_part(&mut parts, y, "year", false) || !push_part(&mut parts, m, "month", false)
            {
                return None;
            }
        }
        ("DAY", "HOUR") => {
            let (d, h) = rest.split_once(' ')?;
            if !push_part(&mut parts, d.trim(), "day", false)
                || !push_part(&mut parts, h.trim(), "hour", false)
            {
                return None;
            }
        }
        ("DAY", "MINUTE") => {
            let (d, hm) = rest.split_once(' ')?;
            let (h, m) = hm.trim().split_once(':')?;
            if !push_part(&mut parts, d.trim(), "day", false)
                || !push_part(&mut parts, h, "hour", false)
                || !push_part(&mut parts, m, "minute", false)
            {
                return None;
            }
        }
        ("DAY", "SECOND") => {
            let (d, hms) = rest.split_once(' ')?;
            let mut segs = hms.trim().split(':');
            let (h, m, s) = (segs.next()?, segs.next()?, segs.next()?);
            if segs.next().is_some()
                || !push_part(&mut parts, d.trim(), "day", false)
                || !push_part(&mut parts, h, "hour", false)
                || !push_part(&mut parts, m, "minute", false)
                || !push_part(&mut parts, s, "second", true)
            {
                return None;
            }
        }
        ("HOUR", "MINUTE") => {
            let (h, m) = rest.split_once(':')?;
            if !push_part(&mut parts, h, "hour", false)
                || !push_part(&mut parts, m, "minute", false)
            {
                return None;
            }
        }
        ("HOUR", "SECOND") => {
            let mut segs = rest.split(':');
            let (h, m, s) = (segs.next()?, segs.next()?, segs.next()?);
            if segs.next().is_some()
                || !push_part(&mut parts, h, "hour", false)
                || !push_part(&mut parts, m, "minute", false)
                || !push_part(&mut parts, s, "second", true)
            {
                return None;
            }
        }
        ("MINUTE", "SECOND") => {
            let (m, s) = rest.split_once(':')?;
            if !push_part(&mut parts, m, "minute", false)
                || !push_part(&mut parts, s, "second", true)
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(format!("INTERVAL '{}'", parts.join(" ")))
}

// py: generators/duckdb.py::DuckDBGenerator.interval_sql
fn interval(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "fraction_in_string")
        && let Some(this) = g.ast.child(id, "this")
        && let Some(unit) = g.ast.child(id, "unit")
        && g.ast.is(unit, Kind::Var)
    {
        let value = g.ast.name(this).to_owned();
        return Ok(format!("INTERVAL '{value} {}'", g.sql(unit)?));
    }
    if let Some(unit) = g.ast.child(id, "unit")
        && g.ast.is(unit, Kind::IntervalSpan)
    {
        let from = g
            .ast
            .child(unit, "this")
            .map(|n| g.ast.name(n).to_ascii_uppercase())
            .unwrap_or_default();
        let to = g
            .ast
            .child(unit, "expression")
            .map(|n| g.ast.name(n).to_ascii_uppercase())
            .unwrap_or_default();
        if let Some(this) = g.ast.child(id, "this")
            && g.ast.is_string(this)
            && let Some(sql) = parse_interval_span(g.ast.name(this), &from, &to)
        {
            return Ok(sql);
        }
        g.unsupported("INTERVAL span is not supported in DuckDB")?;
    }
    g.interval_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.join_sql
pub(super) fn join(g: &mut Generator, id: NodeId, join_op: Option<&str>) -> Sql {
    let kind = g.ast.text(id, "kind").to_uppercase();
    let side = g.ast.text(id, "side").to_uppercase();
    let semi_or_anti = matches!(kind.as_str(), "SEMI" | "ANTI");
    if matches!(kind.as_str(), "MARK" | "SINGLE") || (side == "RIGHT" && semi_or_anti) {
        let parts: Vec<&str> = [side.as_str(), kind.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        let op = format!("JOIN BY (TYPE {})", parts.join("_"));
        return g.join_sql_base(id, Some(&op));
    }
    let bare = ["using", "on", "nearest", "method"]
        .into_iter()
        .all(|key| !g.flag(id, key));
    if bare && matches!(kind.as_str(), "" | "INNER" | "OUTER") {
        // DuckDB needs a dummy `ON` clause to join an `UNNEST` without one
        let unnest = g
            .ast
            .child(id, "this")
            .is_some_and(|this| g.ast.is(this, Kind::Unnest));
        if unnest {
            let copy = g.ast.copy(id);
            let on = make!(g.ast, Kind::Boolean, this = true);
            g.ast.set(copy, "on", on);
            return g.join_sql_base(copy, None);
        }
        g.ast.set(id, "side", Value::None);
        g.ast.set(id, "kind", Value::None);
    }
    g.join_sql_base(id, join_op)
}

// py: generators/duckdb.py::DuckDBGenerator.in_sql
pub(super) fn in_sql(g: &mut Generator, id: NodeId) -> Sql {
    let Some(unnest) = g.ast.child(id, "unnest") else {
        return g.in_sql(id);
    };
    let value = required(&mut g.ast, id, "this")?;
    let items = nodes(&g.ast, unnest, "expressions");
    let Some(&array) = items.first() else {
        return Err(crate::errors::SqlglotError::Value(
            "list index out of range".into(),
        ));
    };
    super::build::sql_of(
        g,
        "CASE WHEN :arr IS NULL OR ARRAY_LENGTH(:arr) = 0 THEN FALSE \
         WHEN ARRAY_CONTAINS(:arr, :value) THEN TRUE \
         WHEN :value IS NULL OR ARRAY_LENGTH(:arr) <> LIST_COUNT(:arr) THEN NULL \
         ELSE FALSE END",
        &[("arr", array), ("value", value)],
    )
}

// py: generators/duckdb.py::DuckDBGenerator.tablesample_sql
fn tablesample(g: &mut Generator, id: NodeId) -> Sql {
    let in_select = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Select));
    if g.ast.child(id, "size").is_some()
        && let Some(method) = g.ast.child(id, "method")
        && !g.ast.name(method).eq_ignore_ascii_case("RESERVOIR")
    {
        let name = g.sql(method)?;
        g.unsupported(&format!(
            "Sampling method {name} is not supported with a discrete sample count, \
             defaulting to reservoir sampling"
        ))?;
        let reservoir = g.ast.var(crate::expressions::Name::Str("RESERVOIR"))?;
        g.ast.set(id, "method", reservoir);
    }
    let sql = g.tablesample_sql(id)?;
    Ok(match in_select {
        true => sql,
        false => sql.replacen(g.flags.tablesample_keywords, "TABLESAMPLE", 1),
    })
}

// py: generators/duckdb.py::DuckDBGenerator.after_limit_modifiers
pub(super) fn after_limit_modifiers(g: &mut Generator, id: NodeId) -> Res<Vec<String>> {
    let locks = g.expressions(
        id,
        Expressions {
            sep: " ",
            ..Expressions::key("locks")
        },
    )?;
    Ok(vec![match locks.is_empty() {
        true => locks,
        false => format!(" {locks}"),
    }])
}

// py: generators/duckdb.py::DuckDBGenerator.bracket_sql
fn bracket(g: &mut Generator, id: NodeId) -> Sql {
    if g.dialect.version >= (1, 2, 0) {
        return g.bracket_sql(id);
    }
    // https://duckdb.org/2025/02/05/announcing-duckdb-120.html#breaking-changes
    let this = g.ast.child(id, "this");
    if let Some(array) = this.filter(|&this| g.ast.is(this, Kind::Array)) {
        let paren = g.ast.paren(array, true);
        g.ast.replace(array, paren);
    }
    let mut bracket = g.bracket_sql(id)?;
    if !g.flag(id, "returns_list_for_maps")
        && let Some(this) = this
    {
        if g.ast.type_of(this).is_none() {
            let mut schema = MappingSchema::empty(g.dialect.clone())?;
            annotate_types(&mut g.ast, this, &mut schema, true)?;
        }
        if g.ast.is_type(this, &[DType::MAP]) {
            bracket = format!("({bracket})[1]");
        }
    }
    Ok(bracket)
}

// py: generators/duckdb.py::_unwrap_aggregate_modifiers
fn unwrap_aggregate(g: &Generator, mut id: NodeId) -> Option<NodeId> {
    while g.ast.is_any(id, &[Kind::Window, Kind::Filter]) {
        id = g.ast.child(id, "this")?;
    }
    Some(id)
}

// py: generators/duckdb.py::DuckDBGenerator._wrapped_aggregate_sql
pub(super) fn wrapped_aggregate(g: &mut Generator, id: NodeId) -> Res<Option<String>> {
    let Some(agg) = unwrap_aggregate(g, id) else {
        return Ok(None);
    };
    if g.ast.is(agg, Kind::ApproxQuantile) && g.ast.is_type(agg, &[DType::DOUBLE, DType::FLOAT]) {
        // A DOUBLE result: cast around FILTER and OVER, with the copied aggregate's type
        // cleared so that the cast is not applied again
        let cast = helpers::cast(&mut g.ast, id, DType::DOUBLE)?;
        let inner = required(&mut g.ast, cast, "this")?;
        g.ast.pop_comments(inner);
        if let Some(agg) = unwrap_aggregate(g, inner) {
            g.ast[agg].dtype = None;
        }
        return g.sql(cast).map(Some);
    }
    if !(g.ast.is_any(agg, &[Kind::ArgMax, Kind::ArgMin])
        && g.flag(agg, "count")
        && g.flag(agg, "include_nulls"))
    {
        return Ok(None);
    }
    // DuckDB's three argument aggregate skips NULL values: rank singleton lists
    let copy = g.ast.copy(id);
    g.ast.pop_comments(copy);
    let Some(agg) = unwrap_aggregate(g, copy) else {
        return Ok(None);
    };
    let value = required(&mut g.ast, agg, "this")?;
    let (holder, key, item) = match g.ast.is(value, Kind::Distinct) {
        true => {
            let items = nodes(&g.ast, value, "expressions");
            (value, "expressions", items.first().copied())
        }
        false => (agg, "this", Some(value)),
    };
    let Some(item) = item else {
        return Ok(None);
    };
    let array = g.ast.array(Kind::Array, &[item], false);
    match key {
        "this" => g.ast.set(holder, key, array),
        _ => g.ast.set(holder, key, vec![array]),
    }
    g.ast.set(agg, "include_nulls", Value::None);
    g.func("FLATTEN", &[copy.into()]).map(Some)
}

// py: generators/duckdb.py::DuckDBGenerator.window_sql
fn window(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.child(id, "this");
    let is_corr = this.is_some_and(|this| {
        g.ast.is(this, Kind::Corr)
            || (g.ast.is(this, Kind::Filter)
                && g.ast
                    .child(this, "this")
                    .is_some_and(|inner| g.ast.is(inner, Kind::Corr)))
    });
    if is_corr {
        return corr(g, id);
    }
    match wrapped_aggregate(g, id)? {
        Some(sql) => Ok(sql),
        None => g.window_sql(id),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.filter_sql
fn filter(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast
        .child(id, "this")
        .is_some_and(|this| g.ast.is(this, Kind::Corr))
    {
        return corr(g, id);
    }
    if let Some(count_if) = g.ast.child(id, "this")
        && g.ast.is(count_if, Kind::CountIf)
        && g.ast[count_if].meta.get(crate::ast::FROM_SPARK).truthy()
        && let Some(inner_cond) = g.ast.child(count_if, "this")
        && !g.ast.is(inner_cond, Kind::Distinct)
    {
        let star = make!(g.ast, Kind::Star);
        let count = make!(g.ast, Kind::Count, this = star);
        let combined = match g
            .ast
            .child(id, "expression")
            .and_then(|w| g.ast.child(w, "this"))
        {
            Some(outer_cond) => g.ast.and_(&[inner_cond, outer_cond], true, true)?,
            None => inner_cond,
        };
        let where_ = make!(g.ast, Kind::Where, this = combined);
        let merged = make!(g.ast, Kind::Filter, this = count, expression = where_);
        return g.filter_sql(merged);
    }
    match wrapped_aggregate(g, id)? {
        Some(sql) => Ok(sql),
        None => g.filter_sql(id),
    }
}

// py: generators/duckdb.py::DuckDBGenerator._corr_sql
// py: generators/duckdb.py::_maybe_corr_null_to_false
fn corr(g: &mut Generator, id: NodeId) -> Sql {
    let null_on_zero = unwrap_aggregate(g, id)
        .filter(|&agg| g.ast.is(agg, Kind::Corr) && g.flag(agg, "null_on_zero_variance"));
    let Some(agg) = null_on_zero else {
        return match g.ast[id].kind {
            Kind::Window => g.window_sql(id),
            Kind::Filter => g.filter_sql(id),
            _ => call(g, id, "CORR", &["this", "expression"]),
        };
    };
    g.ast.set(agg, "null_on_zero_variance", false);
    let check = super::build::node1(&mut g.ast, Kind::IsNan, id);
    // `when` copies its arguments before `id` can be attached elsewhere
    let default = g.ast.copy(id);
    let nothing = super::build::null(&mut g.ast);
    let node = super::build::case(&mut g.ast, None, &[(check, nothing)], Some(default))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.approxquantile_sql
fn approx_quantile(g: &mut Generator, id: NodeId) -> Sql {
    match wrapped_aggregate(g, id)? {
        Some(sql) => Ok(sql),
        None => call(g, id, "APPROX_QUANTILE", &["this", "quantile"]),
    }
}

// py: generators/duckdb.py::DuckDBGenerator._binary_concat_sql
fn binary_concat(g: &mut Generator, id: NodeId, sql: String) -> Sql {
    // DuckDB binds BLOB || NULL as untyped NULL, which a flattened chain can hide
    let mixed = is_binary(&g.ast, id)
        && ["this", "expression"]
            .into_iter()
            .filter_map(|key| g.ast.child(id, key))
            .chain(nodes(&g.ast, id, "expressions"))
            .any(|arg| g.ast.is(arg, Kind::DPipe) || !is_binary(&g.ast, arg));
    match mixed {
        true => gen_with_cast_to_blob(g, id, sql),
        false => Ok(sql),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.attimezone_sql
fn at_time_zone(g: &mut Generator, id: NodeId) -> Sql {
    match helpers::session_at_time_zone_sql(g, id)? {
        Some(sql) => Ok(sql),
        None => g.attimezone_sql(id),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.extract_sql
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let value = required(&mut g.ast, id, "expression")?;
    if g.ast
        .is_type(value, &[DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ])
    {
        g.unsupported(
            "EXTRACT from TIMESTAMPTZ / TIMESTAMPLTZ may produce different results due to \
             timezone handling differences",
        )?;
    }
    let part = g.ast.name(this).to_uppercase();
    let strftime = match part.as_str() {
        "WEEKISO" => Some(("%V", DType::INT)),
        "YEAROFWEEK" | "YEAROFWEEKISO" => Some(("%G", DType::INT)),
        "NANOSECOND" => Some(("%n", DType::BIGINT)),
        _ => None,
    };
    if let Some((format, to)) = strftime {
        let mut input = value;
        if part == "NANOSECOND" {
            if g.ast.is_type(value, &[DType::TIME, DType::TIMETZ]) {
                g.unsupported("Parameter NANOSECOND is not supported with TIME type in DuckDB")?;
                let unit = g.ast.var(crate::expressions::Name::Str("MICROSECOND"))?;
                let value = g.ast.copy(value);
                let extract = make!(g.ast, Kind::Extract, this = unit, expression = value);
                let thousand = g.ast.number("1000");
                let product = make!(g.ast, Kind::Mul, this = extract, expression = thousand);
                let node = cast(&mut g.ast, product, to)?;
                return g.sql(node);
            }
            input = cast(&mut g.ast, value, DType::TIMESTAMPNS)?;
        }
        let format = g.ast.string(format);
        let node = helpers::anonymous(&mut g.ast, "STRFTIME", vec![input, format].into());
        let node = cast(&mut g.ast, node, to)?;
        return g.sql(node);
    }
    let epoch = match part.as_str() {
        "EPOCH_SECOND" => "EPOCH",
        "EPOCH_MILLISECOND" => "EPOCH_MS",
        "EPOCH_MICROSECOND" => "EPOCH_US",
        "EPOCH_NANOSECOND" => "EPOCH_NS",
        _ => return g.extract_sql(id),
    };
    let mut node = helpers::anonymous(&mut g.ast, epoch, vec![value].into());
    if part == "EPOCH_SECOND" {
        node = cast(&mut g.ast, node, DType::BIGINT)?;
    }
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayagg_sql
fn array_agg(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast
        .child(id, "this")
        .is_some_and(|this| g.ast.is(this, Kind::Limit))
    {
        g.unsupported("LIMIT inside ARRAY_AGG is not supported in DuckDB")?;
    }
    g.arrayagg_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.substring_sql
fn substring(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "zero_start") {
        return g.function_fallback_sql(id);
    }
    let this = required(&mut g.ast, id, "this")?;
    let mut start = g.ast.child(id, "start");
    let mut length = g.ast.child(id, "length");
    if let Some(value) = start {
        let zero = super::build::num(&mut g.ast, 0);
        let condition = g.ast.binop(
            value,
            Kind::EQ,
            &crate::expressions::Convert::Node(zero),
            false,
        );
        let one = super::build::num(&mut g.ast, 1);
        start = Some(super::build::if_(&mut g.ast, condition, one, value));
    }
    if let Some(value) = length {
        let negative = super::build::op_n(&mut g.ast, value, Kind::LT, 0);
        let zero = super::build::num(&mut g.ast, 0);
        length = Some(super::build::if_(&mut g.ast, negative, zero, value));
    }
    g.func("SUBSTRING", &[this.into(), start.into(), length.into()])
}

// py: generators/duckdb.py::_SNOWFLAKE_COLLATION_UNSUPPORTED
const COLLATION_UNSUPPORTED: [&str; 12] = [
    "ci", "ai", "upper", "lower", "utf8", "bin", "pi", "fl", "fu", "trim", "ltrim", "rtrim",
];

// py: generators/duckdb.py::DuckDBGenerator.collate_sql
fn collate(g: &mut Generator, id: NodeId) -> Sql {
    let expression = required(&mut g.ast, id, "expression")?;
    if !g.ast.is_string(expression) {
        return g.collate_sql(id);
    }
    let raw = g.ast.name(expression).to_owned();
    if raw.is_empty() {
        return g.sql_key(id, "this");
    }
    let mut parts = Vec::new();
    for part in raw.split('-') {
        let lower = part.to_lowercase();
        // The Snowflake defaults have no DuckDB spelling
        if ["cs", "as", "ps"].contains(&lower.as_str()) {
            continue;
        }
        if COLLATION_UNSUPPORTED.contains(&lower.as_str()) {
            g.unsupported(&format!(
                "Snowflake collation specifier '{part}' has no DuckDB equivalent"
            ))?;
        }
        parts.push(lower);
    }
    if parts.is_empty() {
        return g.sql_key(id, "this");
    }
    let name = parts.join(".");
    let var = g.ast.var(crate::expressions::Name::Str(&name))?;
    let this = required(&mut g.ast, id, "this")?;
    let node = make!(g.ast, Kind::Collate, this, expression = var);
    g.collate_sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.chr_sql
fn chr(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.expressions(id).len() > 1 {
        return g.chr_sql(id);
    }
    let mut value = g
        .ast
        .expressions(id)
        .first()
        .and_then(Value::as_node)
        .ok_or_else(|| crate::errors::SqlglotError::Value("list index out of range".into()))?;
    if g.ast.is_type(value, REAL_TYPES) {
        value = cast(&mut g.ast, value, DType::INT)?;
    }
    g.func("CHR", &[value.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.length_sql
fn length(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&mut g.ast, id, "this")?;
    let terminated = g.flag(id, "null_terminated");
    let text_arg = |g: &mut Generator, value: NodeId| {
        if !terminated {
            return value;
        }
        let copy = g.ast.copy(value);
        let zero = super::build::num(&mut g.ast, 0);
        let nul = make!(g.ast, Kind::Chr, expressions = vec![zero]);
        let one = super::build::num(&mut g.ast, 1);
        make!(
            g.ast,
            Kind::SplitPart,
            this = copy,
            delimiter = nul,
            part_index = one
        )
    };
    let checked = g.flag(id, "binary") || terminated;
    if !checked
        || g.ast.is_string(value)
        || helpers::TEXT_TYPES.contains(&inferred_type(&mut g.ast, value, &g.dialect)?)
    {
        let value = text_arg(g, value);
        return g.func("LENGTH", &[value.into()]);
    }
    // casts for DuckDB's static type checker
    let blob = cast(&mut g.ast, value, DType::VARBINARY)?;
    let varchar = cast(&mut g.ast, value, DType::VARCHAR)?;
    let copy = g.ast.copy(value);
    let kind = super::build::node1(&mut g.ast, Kind::Typeof, copy);
    let name = g.ast.string("BLOB");
    let bytes = super::build::node1(&mut g.ast, Kind::ByteLength, blob);
    let text = text_arg(g, varchar);
    let characters = super::build::node1(&mut g.ast, Kind::Length, text);
    let node = super::build::case(&mut g.ast, Some(kind), &[(name, bytes)], Some(characters))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.replace_sql
fn replace(g: &mut Generator, id: NodeId) -> Sql {
    let has_both = g.ast.child(id, "this").is_some() && g.ast.child(id, "expression").is_some();
    let mut args = Vec::with_capacity(3);
    for key in ["this", "expression", "replacement"] {
        args.push(match g.ast.child(id, key) {
            Some(side) => cast_to_varchar(&mut g.ast, side)?.into(),
            None if key == "replacement" && has_both => g.ast.string("").into(),
            None => Value::None,
        });
    }
    let sql = g.func("REPLACE", &args)?;
    gen_with_cast_to_blob(g, id, sql)
}

fn more(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArraySlice => arrays::array_slice,
        Kind::ArrayDistinct => arrays::array_distinct,
        Kind::ArrayIntersect => arrays::array_intersect,
        Kind::ArrayExcept => arrays::array_except,
        Kind::ArrayUniqueAgg => arrays::array_unique_agg,
        Kind::ArrayConcatAgg => arrays::array_concat_agg,
        Kind::ArrayAll => arrays::array_all,
        Kind::ArrayToString => arrays::array_to_string,
        Kind::ArrayUnionAgg => |g, id| {
            g.unsupported("ARRAY_UNION_AGG is not supported in DuckDB")?;
            g.function_fallback_sql(id)
        },
        Kind::ApproxTopK => |g, id| {
            g.unsupported(
                "APPROX_TOP_K cannot be transpiled to DuckDB due to incompatible return types. ",
            )?;
            g.function_fallback_sql(id)
        },
        Kind::GroupConcat => arrays::group_concat,
        Kind::WithinGroup => arrays::within_group,
        Kind::IgnoreNulls => arrays::ignore_nulls,
        Kind::RespectNulls => arrays::respect_nulls,
        Kind::CountIf => arrays::count_if,
        Kind::MapContainsKey => arrays::map_contains_key,
        Kind::MapSize => |g, id| call(g, id, "CARDINALITY", &["this"]),
        Kind::ObjectInsert => arrays::object_insert,
        Kind::Split => arrays::split,
        Kind::SplitPart => arrays::split_part,
        Kind::Unnest => arrays::unnest,
        Kind::StrToTime => temporal::str_to_time,
        Kind::StrToDate => temporal::str_to_date,
        Kind::ParseDatetime => temporal::parse_datetime,
        Kind::ParseTime => temporal::parse_time,
        Kind::TsOrDsToTime => temporal::ts_or_ds_to_time,
        Kind::CurrentDate => temporal::current_date,
        Kind::CurrentDatetime => temporal::current_datetime,
        Kind::TimestampFromParts => temporal::timestamp_from_parts,
        Kind::TimestampLtzFromParts => temporal::timestamp_ltz_from_parts,
        Kind::TimestampTzFromParts => temporal::timestamp_tz_from_parts,
        Kind::TimeFromParts => temporal::time_from_parts,
        Kind::TimeSlice => temporal::time_slice,
        Kind::DateTrunc => temporal::date_trunc,
        Kind::DatetimeTrunc => temporal::datetime_trunc,
        Kind::TimestampTrunc => temporal::timestamp_trunc,
        Kind::TimestampDiff => temporal::timestamp_diff,
        Kind::AddMonths => temporal::add_months,
        Kind::Round => scalar::round,
        Kind::Trunc => scalar::trunc,
        Kind::RegexpReplace => scalar::regexp_replace,
        Kind::RegexpCount => scalar::regexp_count,
        Kind::Levenshtein => scalar::levenshtein,
        Kind::JarowinklerSimilarity => scalar::jarowinkler,
        Kind::ConcatWs => scalar::concat_ws,
        Kind::Trim => scalar::trim,
        Kind::Reverse => scalar::reverse,
        Kind::StartsWith => scalar::starts_with,
        Kind::Space => scalar::space,
        Kind::Unicode => scalar::unicode,
        Kind::ByteString => scalar::byte_string,
        Kind::ToBinary => scalar::to_binary,
        Kind::ToNumber => scalar::to_number,
        Kind::NumberToStr => scalar::number_to_str,
        Kind::Rand => scalar::rand,
        Kind::Uuid => scalar::uuid,
        Kind::Base64Encode => scalar::base64_encode,
        Kind::BitmapBucketNumber => scalar::bitmap_bucket_number,
        Kind::BitmapBitPosition => scalar::bitmap_bit_position,
        _ => return super::templated::method(kind).or_else(|| super::functions::method(kind)),
    })
}
