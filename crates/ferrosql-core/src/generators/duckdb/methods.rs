//! The `<key>_sql` methods of `DuckDBGenerator`.

use super::transform::{
    arrow_json_extract, call, cast_to_bit, cast_to_varchar, gen_with_cast_to_blob, is_binary,
    prepare_binary_bitwise_args,
};
use super::*;
use crate::generator::Expressions;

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
        Kind::JSONExtractScalar => json_extract_scalar,
        Kind::BitwiseXor => bitwise_xor,
        Kind::BitwiseNot => bitwise_not,
        Kind::Lower => |g, id| case_change(g, id, "LOWER"),
        Kind::Upper => |g, id| case_change(g, id, "UPPER"),
        Kind::Interval => interval,
        Kind::Join => |g, id| join(g, id, None),
        Kind::In => in_sql,
        Kind::TableSample => tablesample,
        _ => return None,
    })
}

// py: generators/duckdb.py::DuckDBGenerator.datatype_sql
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
    let from = match from.is_empty() {
        true => from,
        false => format!(" FROM {from}"),
    };
    Ok(format!("SHOW {}{from}", g.ast.name(id)))
}

// py: generators/duckdb.py::DuckDBGenerator.install_sql
fn install(g: &mut Generator, id: NodeId) -> Sql {
    let force = if g.flag(id, "force") { "FORCE " } else { "" };
    let this = g.sql_key(id, "this")?;
    // Python formats the `from_` node itself
    let from = match g.ast.child(id, "from_") {
        Some(from) => format!(" FROM {}", g.sql(from)?),
        None => String::new(),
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
fn regexp_flags(g: &mut Generator, flags: Option<NodeId>, supported: &str) -> Res<Option<String>> {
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

/// `expression.is_int and expression.to_py()`.
fn int_of(g: &Generator, id: NodeId) -> Option<i64> {
    let text = g.ast.name(id);
    match g.ast.is(id, Kind::Neg) {
        true => text.parse::<i64>().ok().map(|n| -n),
        false => g.ast.is_number(id).then(|| text.parse().ok()).flatten(),
    }
}

// py: generators/duckdb.py::DuckDBGenerator._regexp_extract_sql
fn regexp_extract(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&g.ast, id, "this")?;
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
        && int_of(g, position).is_none_or(|n| n > 1)
    {
        let parts = [("this", this.into()), ("start", position.into())];
        this = g.ast.create(Kind::Substring, parts);
        if g.flag(id, "null_if_pos_overflow") {
            let empty = g.ast.string("");
            let parts = [("this", this.into()), ("expression", empty.into())];
            this = g.ast.create(Kind::Nullif, parts);
        }
    }

    let all = g.ast.is(id, Kind::RegexpExtractAll);
    let repeated = occurrence.filter(|&o| int_of(g, o).is_none_or(|n| n > 1));
    let no_match = g.flag(id, "null_if_no_match");
    let name = match all || repeated.is_some() || no_match {
        true => "REGEXP_EXTRACT_ALL",
        false => "REGEXP_EXTRACT",
    };
    let args: Vec<NodeId> = [
        Some(this),
        g.ast.child(id, "expression"),
        group,
        flags,
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut result = helpers::anonymous(&mut g.ast, name, args.into());

    if all && let Some(occurrence) = repeated {
        let slice = g.ast.create(Kind::Slice, [("this", occurrence.into())]);
        let parts = [("this", result.into()), ("expressions", vec![slice].into())];
        result = g.ast.create(Kind::Bracket, parts);
    } else if !all && (repeated.is_some() || no_match) {
        let missing = group.is_some_and(|group| int_of(g, group) != Some(0));
        if g.flag(id, "empty_if_group_missing") && missing {
            return Err(not_ported(
                "generators/duckdb.py::_regexp_extract_sql empty_if_group_missing",
            ));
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
    let Some(this) = g.ast.child(id, "this").filter(|&this| g.ast.is_string(this)) else {
        return g.func("PRINTF", &args);
    };
    let mut fmt = g.ast.name(this).to_owned();
    if fmt == "%S" && args.len() == 2 {
        let braces = g.ast.string("{}");
        let inner = g.func("FORMAT", &[braces.into(), args[1].clone()])?;
        return g.func("UPPER", &[inner.into()]);
    }
    let rest = fmt.replace("%%", "\0").replace("%s", "\0");
    // `re.sub(r"%%|%s", "", fmt)` scans left to right, as the replacements below do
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

/// `re.sub(r"%%|%s", "", fmt)`.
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

// py: generators/duckdb.py::DuckDBGenerator.jsonextractscalar_sql
fn json_extract_scalar(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "scalar_only") {
        return Err(not_ported(
            "generators/duckdb.py::jsonextractscalar_sql scalar_only",
        ));
    }
    arrow_json_extract(g, id)
}

// py: generators/duckdb.py::DuckDBGenerator.bitwisexor_sql
fn bitwise_xor(g: &mut Generator, id: NodeId) -> Sql {
    prepare_binary_bitwise_args(g, id)?;
    let sql = call(g, id, "XOR", &["this", "expression"])?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.bitwisenot_sql
fn bitwise_not(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&g.ast, id, "this")?;
    if is_binary(&g.ast, this) {
        return Err(not_ported("generators/duckdb.py::bitwisenot_sql of a blob"));
    }
    let mut bits = cast_to_bit(&mut g.ast, this)?;
    if g.ast.is(this, Kind::Neg) {
        bits = g.ast.paren(bits, false);
    }
    g.ast.set(id, "this", bits);
    let sql = format!("~{}", g.sql_key(id, "this")?);
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.lower_sql
// py: generators/duckdb.py::DuckDBGenerator.upper_sql
fn case_change(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let text = cast_to_varchar(&mut g.ast, this)?;
    let sql = g.func(name, &[text.into()])?;
    gen_with_cast_to_blob(g, id, sql)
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
            let on = g.ast.create(Kind::Boolean, [("this", true.into())]);
            g.ast.set(copy, "on", on);
            return g.join_sql_base(copy, None);
        }
        g.ast.set(id, "side", Value::None);
        g.ast.set(id, "kind", Value::None);
    }
    g.join_sql_base(id, join_op)
}

// py: generators/duckdb.py::DuckDBGenerator.in_sql
fn in_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.child(id, "unnest").is_some() {
        return Err(not_ported("generators/duckdb.py::IN_UNNEST_TEMPLATE"));
    }
    g.in_sql(id)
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
