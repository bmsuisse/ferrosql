//! String, number, bit and hash functions of `DuckDBGenerator`.

use crate::ast::nodes;
use super::build::*;
use super::transform::{call, cast_to_varchar, gen_with_cast_to_blob, is_binary};
use super::*;
use crate::optimizer::annotate_types::inferred_type;
use crate::ast::Ast;
use crate::generator::INTEGER_TYPES;

pub(crate) const WS_CONTROL_CHARS: &[(char, u8)] = &[
    ('\u{000B}', 11),
    ('\u{001C}', 28),
    ('\u{001D}', 29),
    ('\u{001E}', 30),
    ('\u{001F}', 31),
];

const REGEX_ESCAPES: &[(char, &str)] = &[
    ('\\', r"\\"),
    ('-', r"\-"),
    ('^', r"\^"),
    ('[', r"\["),
    (']', r"\]"),
];

const FLOAT_TYPES: &[DType] = &[DType::FLOAT, DType::DOUBLE];

fn string_sql(g: &mut Generator, text: &str) -> Sql {
    let node = g.ast.string(text);
    g.sql(node)
}

// py: generators/duckdb.py::_literal_sql_with_ws_chr
fn literal_sql_with_ws_chr(g: &mut Generator, literal: &str) -> Sql {
    let code = |c: char| WS_CONTROL_CHARS.iter().find(|(w, _)| *w == c).map(|x| x.1);
    if !literal.chars().any(|c| code(c).is_some()) {
        return string_sql(g, literal);
    }
    let mut segments = Vec::new();
    let mut run = String::new();
    for c in literal.chars() {
        let Some(code) = code(c) else {
            run.push(c);
            continue;
        };
        if !run.is_empty() {
            segments.push(string_sql(g, &std::mem::take(&mut run))?);
        }
        let code = num(&mut g.ast, code.into());
        segments.push(g.func("CHR", &[code.into()])?);
    }
    if !run.is_empty() {
        segments.push(string_sql(g, &run)?);
    }
    let sql = segments.join(" || ");
    Ok(match segments.len() {
        1 => sql,
        _ => format!("({sql})"),
    })
}

// py: generators/duckdb.py::_escape_regex_metachars
fn escape_regex_metachars(g: &mut Generator, delimiters: NodeId, sql: String) -> Sql {
    if g.ast.is_string(delimiters) {
        let mut escaped = String::new();
        for c in g.ast.name(delimiters).chars() {
            match REGEX_ESCAPES.iter().find(|(raw, _)| *raw == c) {
                Some((_, to)) => escaped.push_str(to),
                None => escaped.push(c),
            }
        }
        return literal_sql_with_ws_chr(g, &escaped);
    }
    let mut sql = sql;
    for &(raw, to) in REGEX_ESCAPES {
        let raw = string_sql(g, &raw.to_string())?;
        let to = string_sql(g, to)?;
        sql = g.func("REPLACE", &[sql.into(), raw.into(), to.into()])?;
    }
    Ok(sql)
}

// py: generators/duckdb.py::_build_capitalization_sql
fn capitalization(g: &mut Generator, value: &str, delimiters: &str) -> Sql {
    if delimiters == "''" {
        return Ok(format!(
            "UPPER(LEFT({value}, 1)) || LOWER(SUBSTRING({value}, 2))"
        ));
    }
    let delimiter = format!("'[' || {delimiters} || ']'");
    let split = format!("'([' || {delimiters} || ']+|[^' || {delimiters} || ']+)'");
    let branch = |g: &mut Generator, parity: u8| -> Sql {
        let parts = g.func(
            "REGEXP_EXTRACT_ALL",
            &[value.to_owned().into(), split.clone().into()],
        )?;
        let lambda = format!(
            "LAMBDA seg, idx : CASE WHEN idx % 2 = {parity} THEN UPPER(LEFT(seg, 1)) || \
             LOWER(SUBSTRING(seg, 2)) ELSE seg END"
        );
        g.func("LIST_TRANSFORM", &[parts.into(), lambda.into()])
    };
    // `.when(str, str)` parses its arguments with the dialect and prints them again
    let even = branch(g, 0)?;
    let odd = branch(g, 1)?;
    let condition = format!("REGEXP_MATCHES(LEFT({value}, 1), {delimiter})");
    let parse = |g: &mut Generator, text: String| -> Res {
        let options = crate::parser::ParserOptions::default();
        let (other, root) = g.dialect.parse_one(&text, options)?;
        Ok(g.ast.copy_from(&other, root))
    };
    let condition = parse(g, condition)?;
    let even = parse(g, even)?;
    let odd = parse(g, odd)?;
    let node = case(&mut g.ast, None, &[(condition, even)], Some(odd))?;
    g.func("ARRAY_TO_STRING", &[node.into(), "''".to_owned().into()])
}

// py: generators/duckdb.py::_initcap_sql
pub(super) fn initcap(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let delimiters = match g.ast.child(id, "expression") {
        Some(node) => node,
        None => {
            let chars = g.dialect.initcap_default_delimiter_chars;
            g.ast.string(chars)
        }
    };
    let sql = g.sql(delimiters)?;
    let escaped = escape_regex_metachars(g, delimiters, sql)?;
    capitalization(g, &this, &escaped)
}

// py: generators/duckdb.py::DuckDBGenerator.round_sql
pub(super) fn round(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let mut decimals = g.ast.child(id, "decimals");
    let mut truncate = g.ast.child(id, "truncate");
    if let Some(value) = decimals
        && g.flag(id, "negative_decimals_are_zero")
    {
        decimals = Some(match int_of(&g.ast, value) {
            Some(n) => num(&mut g.ast, n.max(0)),
            // an integer too big for `int_of` is its own maximum, unless negated
            None if g.ast.is_int(value) && !g.ast.is(value, Kind::Neg) => value,
            None if g.ast.is_int(value) => num(&mut g.ast, 0),
            None => {
                this = cast(&mut g.ast, this, DType::DOUBLE)?;
                let negative = op_n(&mut g.ast, value, Kind::LT, 0);
                let zero = num(&mut g.ast, 0);
                let copy = g.ast.copy(value);
                if_(&mut g.ast, negative, zero, copy)
            }
        });
    }
    if let Some(value) = decimals
        && g.flag(id, "casts_non_integer_decimals")
        && !(g.ast.is_int(value) || is_round_scale_integer(&g.ast, value))
    {
        decimals = Some(cast(&mut g.ast, value, DType::INT)?);
    }
    let mut name = "ROUND";
    if let Some(mode) = truncate {
        match g.ast.name(mode) {
            "ROUND_HALF_EVEN" | "HALF_TO_EVEN" => {
                name = "ROUND_EVEN";
                truncate = None;
            }
            "ROUND_HALF_AWAY_FROM_ZERO" | "HALF_AWAY_FROM_ZERO" => truncate = None,
            _ => {}
        }
    }
    g.func(name, &[this.into(), decimals.into(), truncate.into()])
}

/// `is_type(*_ROUND_SCALE_INTEGER_TYPES)`.
fn is_round_scale_integer(ast: &Ast, id: NodeId) -> bool {
    !ast.is_type(id, &[DType::BIGNUM]) && ast.is_type(id, &INTEGER_TYPES)
}

// py: generators/duckdb.py::_scale_rounding_sql
// py: generators/duckdb.py::_ceil_floor
pub(super) fn ceil_floor(g: &mut Generator, id: NodeId) -> Sql {
    let Some(decimals) = g
        .ast
        .child(id, "decimals")
        .filter(|_| g.ast.child(id, "to").is_none())
    else {
        return g.ceil_floor(id);
    };
    let mut this = required(&mut g.ast, id, "this")?;
    if g.ast.is_any(this, &[Kind::Binary]) {
        this = g.ast.paren(this, false);
    }
    let mut n = decimals;
    if !(g.ast.is_int(decimals) || is_round_scale_integer(&g.ast, decimals)) {
        n = cast(&mut g.ast, decimals, DType::INT)?;
    }
    let ten = num(&mut g.ast, 10);
    let pow = node2(&mut g.ast, Kind::Pow, ten, n);
    let product = node2(&mut g.ast, Kind::Mul, this, pow);
    let kind = g.ast[id].kind;
    let rounded = node1(&mut g.ast, kind, product);
    let copy = g.ast.copy(pow);
    let result = node2(&mut g.ast, Kind::Div, rounded, copy);
    let args = [
        ("this", result.into()),
        ("decimals", decimals.into()),
        ("casts_non_integer_decimals", true.into()),
    ];
    let node = g.ast.create(Kind::Round, args);
    round(g, node)
}

// py: generators/duckdb.py::DuckDBGenerator.trunc_sql
pub(super) fn trunc(g: &mut Generator, id: NodeId) -> Sql {
    let this = arg(&g.ast, id, "this");
    let mut decimals = g.ast.child(id, "decimals");
    if let Some(value) = decimals
        && g.flag(id, "fractions_supported")
        && !g.ast.is_type(value, &[DType::INT])
    {
        decimals = Some(cast(&mut g.ast, value, DType::INT)?);
    }
    g.func("TRUNC", &[this, decimals.into()])
}

/// `exp.replace_placeholders` of the regexp flags prefix.
fn flagged_pattern(g: &mut Generator, pattern: NodeId, flags: &str) -> NodeId {
    let prefix = g.ast.string(&format!("(?{flags})"));
    let items = vec![prefix, pattern];
    g.ast.create(Kind::Concat, [("expressions", items.into())])
}

// py: generators/duckdb.py::DuckDBGenerator.regexpreplace_sql
pub(super) fn regexp_replace(g: &mut Generator, id: NodeId) -> Sql {
    let mut subject = required(&mut g.ast, id, "this")?;
    let pattern = required(&mut g.ast, id, "expression")?;
    let replacement = match g.ast.child(id, "replacement") {
        Some(node) => node,
        None => g.ast.string(""),
    };
    let position = g.ast.child(id, "position");
    let occurrence = g.ast.child(id, "occurrence");
    let modifiers = g.ast.child(id, "modifiers");
    let mut flags = super::methods::regexp_flags(g, modifiers, "cimsg")?.unwrap_or_default();

    let times = occurrence.map(|o| int_of(&g.ast, o));
    if times == Some(None) {
        g.unsupported("REGEXP_REPLACE with non-literal occurrence")?;
    } else {
        let times = times.flatten().unwrap_or(0);
        if times > 1 {
            g.unsupported(&format!(
                "REGEXP_REPLACE occurrence={times} not supported"
            ))?;
        } else if times == 0 && !flags.contains('g') && !g.flag(id, "single_replace") {
            flags.push('g');
        }
    }

    let mut prefix = None;
    if let Some(position) = position {
        match int_of(&g.ast, position) {
            None => g.unsupported("REGEXP_REPLACE with non-literal position")?,
            Some(pos) if pos > 1 => {
                let one = num(&mut g.ast, 1);
                let length = num(&mut g.ast, pos - 1);
                let args = [
                    ("this", subject.into()),
                    ("start", one.into()),
                    ("length", length.into()),
                ];
                prefix = Some(g.ast.create(Kind::Substring, args));
                let start = num(&mut g.ast, pos);
                let args = [("this", subject.into()), ("start", start.into())];
                subject = g.ast.create(Kind::Substring, args);
            }
            Some(_) => {}
        }
    }
    let mut args = vec![subject, pattern, replacement];
    if !flags.is_empty() {
        args.push(g.ast.string(&flags));
    }
    let mut result = helpers::anonymous(&mut g.ast, "REGEXP_REPLACE", args.into());
    if let Some(prefix) = prefix {
        let items = vec![prefix, result];
        result = g.ast.create(Kind::Concat, [("expressions", items.into())]);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.regexpcount_sql
pub(super) fn regexp_count(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let mut pattern = required(&mut g.ast, id, "expression")?;
    let position = g.ast.child(id, "position");
    let parameters = g.ast.child(id, "parameters");
    let flags = super::methods::regexp_flags(g, parameters, "ims")?;
    if let Some(position) = position {
        let args = [("this", this.into()), ("start", position.into())];
        this = g.ast.create(Kind::Substring, args);
    }
    let empty = g.ast.string("");
    let copy = g.ast.copy(pattern);
    let is_empty = node2(&mut g.ast, Kind::EQ, copy, empty);
    if let Some(flags) = flags {
        pattern = flagged_pattern(g, pattern, &flags);
    }
    let matches = helpers::anonymous(&mut g.ast, "REGEXP_EXTRACT_ALL", vec![this, pattern].into());
    let length = node1(&mut g.ast, Kind::Length, matches);
    let zero = num(&mut g.ast, 0);
    let node = case(&mut g.ast, None, &[(is_empty, zero)], Some(length))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.levenshtein_sql
pub(super) fn levenshtein(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["ins_cost", "del_cost", "sub_cost"])?;
    let Some(max) = g.ast.child(id, "max_dist") else {
        return call(g, id, "LEVENSHTEIN", &["this", "expression"]);
    };
    let this = required(&mut g.ast, id, "this")?;
    let other = required(&mut g.ast, id, "expression")?;
    let distance = node2(&mut g.ast, Kind::Levenshtein, this, other);
    let args = [
        ("this", distance.into()),
        ("expressions", vec![max].into()),
        ("ignore_nulls", false.into()),
    ];
    let node = g.ast.create(Kind::Least, args);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.jarowinklersimilarity_sql
pub(super) fn jarowinkler(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let mut other = required(&mut g.ast, id, "expression")?;
    if g.flag(id, "case_insensitive") {
        this = node1(&mut g.ast, Kind::Upper, this);
        other = node1(&mut g.ast, Kind::Upper, other);
    }
    given(&g.ast, [this, other])?;
    let args = vec![this, other];
    let mut result = helpers::anonymous(&mut g.ast, "JARO_WINKLER_SIMILARITY", args.into());
    if g.flag(id, "integer_scale") {
        let scaled = op_n(&mut g.ast, result, Kind::Mul, 100);
        result = cast(&mut g.ast, scaled, DType::INT)?;
    }
    g.sql(result)
}

/// `exp.cast(arg, "TEXT[]")`, which leaves a cast to that type alone.
fn text_array(g: &mut Generator, item: NodeId) -> Res {
    let parsed = helpers::maybe_parse(&mut g.ast, "CAST(x AS TEXT[])")?;
    let to = required(&mut g.ast, parsed, "to")?;
    Ok(g.ast.cast(item, &Value::from(to), &[], true)?)
}

// py: generators/duckdb.py::DuckDBGenerator.concatws_sql
pub(super) fn concat_ws(g: &mut Generator, id: NodeId) -> Sql {
    let all = nodes(&g.ast, id, "expressions");
    let Some((&separator, args)) = all.split_first() else {
        return g.concatws_sql(id);
    };
    if all.iter().any(|&a| is_binary(&g.ast, a)) {
        let Some((&first, rest)) = args.split_first() else {
            return Err(crate::errors::SqlglotError::Value(
                "list index out of range".into(),
            ));
        };
        let mut result = first;
        for &next in rest {
            let joined = node2(&mut g.ast, Kind::DPipe, result, separator);
            result = node2(&mut g.ast, Kind::DPipe, joined, next);
        }
        return g.sql(result);
    }
    let is_array =
        |ast: &Ast, a| ast.is(a, Kind::Array) || ast.is_type(a, &[DType::ARRAY]);
    if g.flag(id, "flatten") && args.iter().any(|&a| is_array(&g.ast, a)) {
        let mut arrays = Vec::new();
        for &item in args {
            arrays.push(if is_array(&g.ast, item) {
                text_array(g, item)?
            } else {
                let constant = g
                    .ast
                    .is_any(item, &[Kind::Literal, Kind::Boolean, Kind::Null]);
                if (g.ast.type_of(item).is_none() || g.ast.is_type(item, &[DType::UNKNOWN]))
                    && !constant
                {
                    g.unsupported(
                        "Cannot transpile CONCAT_WS with unknown argument types to DuckDB.",
                    )?;
                }
                let text = cast(&mut g.ast, item, DType::TEXT)?;
                g.ast
                    .create(Kind::Array, [("expressions", vec![text].into())])
            });
        }
        let array = match arrays.split_first() {
            Some((&first, rest)) if !rest.is_empty() => {
                let args = [("this", first.into()), ("expressions", rest.to_vec().into())];
                g.ast.create(Kind::ArrayConcat, args)
            }
            _ => arrays[0],
        };
        let joined = g.func("ARRAY_TO_STRING", &[array.into(), separator.into()])?;
        return g.func("CONCAT_WS", &[separator.into(), joined.into()]);
    }
    g.concatws_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.trim_sql
pub(super) fn trim(g: &mut Generator, id: NodeId) -> Sql {
    for key in ["this", "expression"] {
        if let Some(side) = g.ast.child(id, key) {
            let text = cast_to_varchar(&mut g.ast, side)?;
            g.ast.set(id, key, text);
        }
    }
    let sql = g.trim_sql(id)?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator.reverse_sql
pub(super) fn reverse(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is_type(id, &[DType::ARRAY]) {
        return call(g, id, "LIST_REVERSE", &["this"]);
    }
    let this = required(&mut g.ast, id, "this")?;
    let text = cast_to_varchar(&mut g.ast, this)?;
    let sql = g.func("REVERSE", &[text.into()])?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::DuckDBGenerator._left_right_sql
pub(super) fn left_right(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let mut this = required(&mut g.ast, id, "this")?;
    let mut length = required(&mut g.ast, id, "expression")?;
    let binary = is_binary(&g.ast, this);
    if g.flag(id, "negative_length_returns_empty") {
        let negative = op_n(&mut g.ast, length, Kind::LT, 0);
        let zero = num(&mut g.ast, 0);
        length = if_(&mut g.ast, negative, zero, length);
    }
    if binary {
        this = node1(&mut g.ast, Kind::Hex, this);
        let two = num(&mut g.ast, 2);
        length = node2(&mut g.ast, Kind::Mul, length, two);
    }
    let mut result = helpers::anonymous(&mut g.ast, name, vec![this, length].into());
    if binary {
        result = node1(&mut g.ast, Kind::Unhex, result);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.startswith_sql
pub(super) fn starts_with(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = Vec::new();
    for key in ["this", "expression"] {
        let side = required(&mut g.ast, id, key)?;
        args.push(cast_to_varchar(&mut g.ast, side)?.into());
    }
    g.func("STARTS_WITH", &args)
}

// py: generators/duckdb.py::DuckDBGenerator.space_sql
pub(super) fn space(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let times = cast(&mut g.ast, this, DType::BIGINT)?;
    let blank = g.ast.string(" ");
    let args = [("this", blank.into()), ("times", times.into())];
    let node = g.ast.create(Kind::Repeat, args);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.unicode_sql
pub(super) fn unicode(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    if g.flag(id, "empty_is_null") {
        let inner = g.func("UNICODE", &[this.into()])?;
        return g.func("NULLIF", &[inner.into(), "-1".to_owned().into()]);
    }
    if g.flag(id, "empty_is_zero") {
        let empty = g.ast.string("");
        let condition = g.ast.binop(
            this,
            Kind::EQ,
            &crate::expressions::Convert::Node(empty),
            false,
        );
        let zero = num(&mut g.ast, 0);
        let code = helpers::anonymous(&mut g.ast, "UNICODE", vec![this].into());
        let node = case(&mut g.ast, None, &[(condition, zero)], Some(code))?;
        return g.sql(node);
    }
    g.func("UNICODE", &[this.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.bytestring_sql
pub(super) fn byte_string(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "is_bytes") {
        return g.bytestring_sql(id);
    }
    let mut text = String::new();
    for c in g.ast.this(id).as_str().unwrap_or("").chars() {
        match (c == ' ' || c.is_ascii_graphic()) && c != '\\' {
            true => text.push(c),
            false => text.push_str(&format!("\\x{:02x}", u32::from(c))),
        }
    }
    let text = g.ast.string(&text);
    let node = cast(&mut g.ast, text, DType::BINARY)?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.tobinary_sql
pub(super) fn to_binary(g: &mut Generator, id: NodeId) -> Sql {
    let value = arg(&g.ast, id, "this");
    let format = g.ast.child(id, "format");
    let safe = g.flag(id, "safe");
    if format.is_none() && !is_binary(&g.ast, id) {
        let name = if safe { "TRY_TO_BINARY" } else { "TO_BINARY" };
        return g.func(name, &[value]);
    }
    let format = format.map_or_else(
        || "HEX".to_owned(),
        |format| g.ast.name(format).to_uppercase(),
    );
    let name = match format.as_str() {
        "UTF-8" | "UTF8" => "ENCODE",
        "BASE64" => "FROM_BASE64",
        "HEX" => "UNHEX",
        _ if safe => {
            let node = null(&mut g.ast);
            return g.sql(node);
        }
        _ => {
            g.unsupported(&format!("format {format} is not supported"))?;
            "TO_BINARY"
        }
    };
    let result = g.func(name, &[value])?;
    Ok(match safe {
        true => format!("TRY({result})"),
        false => result,
    })
}

// py: generators/duckdb.py::DuckDBGenerator.tonumber_sql
pub(super) fn to_number(g: &mut Generator, id: NodeId) -> Sql {
    let precision = g.ast.child(id, "precision");
    let scale = g.ast.child(id, "scale");
    if g.ast.child(id, "format").is_none()
        && let (Some(precision), Some(scale)) = (precision, scale)
    {
        let this = required(&mut g.ast, id, "this")?;
        let text = format!(
            "CAST(:x AS DECIMAL({}, {}))",
            g.ast.name(precision),
            g.ast.name(scale)
        );
        let node = template(&mut g.ast, &text, &[("x", this)])?;
        if g.flag(id, "safe") {
            let to = required(&mut g.ast, node, "to")?;
            let args = [("this", this.into()), ("to", to.into())];
            let node = g.ast.create(Kind::TryCast, args);
            return g.sql(node);
        }
        return g.sql(node);
    }
    g.tonumber_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.numbertostr_sql
pub(super) fn number_to_str(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["culture"])?;
    if let Some(format) = g.ast.child(id, "format")
        && int_of(&g.ast, format).is_some()
    {
        let format = format!("'{{:,.{}f}}'", g.ast.name(format));
        let this = arg(&g.ast, id, "this");
        return g.func("FORMAT", &[format.into(), this]);
    }
    g.unsupported("Only integer formats are supported by NumberToStr")?;
    g.function_fallback_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.rand_sql
pub(super) fn rand(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.child(id, "this").is_some() {
        g.unsupported("RANDOM with seed is not supported in DuckDB")?;
    }
    let (Some(lower), Some(upper)) = (g.ast.child(id, "lower"), g.ast.child(id, "upper")) else {
        return Ok("RANDOM()".to_owned());
    };
    let range = 1_i64 << 32;
    let random = g.ast.create(Kind::Rand, []);
    let scaled = op_n(&mut g.ast, random, Kind::Mul, range);
    let floor = node1(&mut g.ast, Kind::Floor, scaled);
    let bits = cast(&mut g.ast, floor, DType::INT128)?;
    let high = op_n(&mut g.ast, bits, Kind::Mul, range);
    let low = g.ast.copy(bits);
    let random = op(&mut g.ast, high, Kind::Add, low);
    let lower = cast(&mut g.ast, lower, DType::INT128)?;
    let upper = cast(&mut g.ast, upper, DType::INT128)?;
    let width = op(&mut g.ast, upper, Kind::Sub, lower);
    let width = op_n(&mut g.ast, width, Kind::Add, 1);
    let rest = op(&mut g.ast, random, Kind::Mod, width);
    let shifted = op(&mut g.ast, rest, Kind::Add, lower);
    let node = cast(&mut g.ast, shifted, DType::BIGINT)?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.uuid_sql
pub(super) fn uuid(g: &mut Generator, id: NodeId) -> Sql {
    if let (Some(namespace), Some(name)) = (g.ast.child(id, "this"), g.ast.child(id, "name")) {
        let holes = [("namespace", namespace), ("name", name)];
        return sql_of(g, super::templates::UUID_V5_TEMPLATE, &holes);
    }
    g.uuid_sql(id)
}

// py: generators/duckdb.py::_sha_sql
pub(super) fn sha(g: &mut Generator, id: NodeId, name: &str, binary: bool) -> Sql {
    let mut value = required(&mut g.ast, id, "this")?;
    if name == "SHA256" {
        let length = g.ast.text(id, "length");
        if !length.is_empty() && length != "256" {
            g.unsupported("DuckDB only supports SHA256 hashing algorithm.")?;
        }
    }
    if g.ast.type_of(value).is_some()
        && !g.ast.is_type(value, &[DType::UNKNOWN])
        && !g.ast.is_type(value, helpers::TEXT_TYPES)
        && !is_binary(&g.ast, value)
    {
        value = cast(&mut g.ast, value, DType::VARCHAR)?;
    }
    let result = g.func(name, &[value.into()])?;
    match binary {
        true => g.func("UNHEX", &[result.into()]),
        false => Ok(result),
    }
}

// py: generators/duckdb.py::_bitwise_agg_sql
pub(super) fn bitwise_agg(g: &mut Generator, id: NodeId) -> Sql {
    let name = match g.ast[id].kind {
        Kind::BitwiseOrAgg => "BIT_OR",
        Kind::BitwiseAndAgg => "BIT_AND",
        _ => "BIT_XOR",
    };
    let mut value = required(&mut g.ast, id, "this")?;
    let dtype = inferred_type(&mut g.ast, value, &g.dialect)?;
    if super::transform::REAL_TYPES.contains(&dtype) || helpers::TEXT_TYPES.contains(&dtype) {
        if FLOAT_TYPES.contains(&dtype) {
            value = template(&mut g.ast, "ROUND(:x)", &[("x", value)])?;
        }
        value = cast(&mut g.ast, value, DType::INT)?;
    }
    g.func(name, &[value.into()])
}

// py: generators/duckdb.py::_bitshift_sql
pub(super) fn bitshift(g: &mut Generator, id: NodeId) -> Sql {
    let operator = match g.ast[id].kind {
        Kind::BitwiseLeftShift => "<<",
        _ => ">>",
    };
    let this = required(&mut g.ast, id, "this")?;
    let blob = is_binary(&g.ast, this);
    if blob {
        let bits = cast(&mut g.ast, this, DType::BIT)?;
        g.ast.set(id, "this", bits);
    } else if g.flag(id, "requires_int128") {
        let wide = cast(&mut g.ast, this, DType::INT128)?;
        g.ast.set(id, "this", wide);
    }
    let mut sql = g.binary(id, operator)?;
    if g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is_any(parent, &[Kind::Binary]))
    {
        // `Paren` of the SQL so far, which indents it in pretty output
        sql = g.wrap_sql(&sql);
    }
    if blob {
        sql = format!("CAST({sql} AS BLOB)");
    }
    Ok(sql)
}

// py: generators/duckdb.py::_round_arg
fn round_arg(g: &mut Generator, id: NodeId, key: &str) -> Res {
    let value = required(&mut g.ast, id, key)?;
    if !g.flag(id, "round_input") {
        return Ok(value);
    }
    template(&mut g.ast, "ROUND(:x, 0)", &[("x", value)])
}

// py: generators/duckdb.py::_boolnot_sql
pub(super) fn bool_not(g: &mut Generator, id: NodeId) -> Sql {
    let value = round_arg(g, id, "this")?;
    given(&g.ast, [value])?;
    let paren = g.ast.paren(value, true);
    let node = g.ast.not_(paren, true);
    g.sql(node)
}

// py: generators/duckdb.py::_booland_sql
// py: generators/duckdb.py::_boolor_sql
pub(super) fn bool_and_or(g: &mut Generator, id: NodeId) -> Sql {
    let kind = match g.ast[id].kind {
        Kind::Booland => Kind::And,
        _ => Kind::Or,
    };
    let left = round_arg(g, id, "this")?;
    let right = round_arg(g, id, "expression")?;
    given(&g.ast, [left, right])?;
    let left = g.ast.paren(left, true);
    let right = g.ast.paren(right, true);
    let joined = node2(&mut g.ast, kind, left, right);
    let node = g.ast.paren(joined, true);
    g.sql(node)
}

// py: generators/duckdb.py::_xor_sql
pub(super) fn xor(g: &mut Generator, id: NodeId) -> Sql {
    let left = round_arg(g, id, "this")?;
    let right = round_arg(g, id, "expression")?;
    given(&g.ast, [left, right])?;
    let not_right = g.ast.not_(right, true);
    let not_right = g.ast.paren(not_right, true);
    let first = g.ast.copy(left);
    let first = node2(&mut g.ast, Kind::And, first, not_right);
    let first = g.ast.paren(first, true);
    let not_left = g.ast.not_(left, true);
    let not_left = g.ast.paren(not_left, true);
    let copy = g.ast.copy(right);
    let second = node2(&mut g.ast, Kind::And, not_left, copy);
    let second = g.ast.paren(second, true);
    let node = node2(&mut g.ast, Kind::Or, first, second);
    g.sql(node)
}

// py: generators/duckdb.py::_apply_base64_alphabet_replacements
fn base64_alphabet(
    g: &mut Generator,
    result: NodeId,
    alphabet: Option<NodeId>,
    reverse: bool,
) -> NodeId {
    let Some(alphabet) = alphabet.filter(|&a| g.ast.is_string(a)) else {
        return result;
    };
    let (mut source, mut target) = (String::new(), String::new());
    for (default, new) in "+/=".chars().zip(g.ast.name(alphabet).chars()) {
        if new != default {
            source.push(default);
            target.push(new);
        }
    }
    if source.is_empty() {
        return result;
    }
    if reverse {
        std::mem::swap(&mut source, &mut target);
    }
    let source = g.ast.string(&source);
    let target = g.ast.string(&target);
    let args = [
        ("this", result.into()),
        ("from_", source.into()),
        ("to", target.into()),
    ];
    g.ast.create(Kind::Translate, args)
}

// py: generators/duckdb.py::_base64_decode_sql
pub(super) fn base64_decode(g: &mut Generator, id: NodeId, to_string: bool) -> Sql {
    let input = required(&mut g.ast, id, "this")?;
    let alphabet = g.ast.child(id, "alphabet");
    let input = base64_alphabet(g, input, alphabet, true);
    let mut node = node1(&mut g.ast, Kind::FromBase64, input);
    if to_string {
        node = node1(&mut g.ast, Kind::Decode, node);
    }
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.base64encode_sql
pub(super) fn base64_encode(g: &mut Generator, id: NodeId) -> Sql {
    let mut result = required(&mut g.ast, id, "this")?;
    if g.ast.is_type(result, helpers::TEXT_TYPES) {
        result = node1(&mut g.ast, Kind::Encode, result);
    }
    result = node1(&mut g.ast, Kind::ToBase64, result);
    let length = g
        .ast
        .child(id, "max_line_length")
        .filter(|&l| g.ast.is(l, Kind::Literal) && g.ast.is_number(l))
        .and_then(|l| int_of(&g.ast, l))
        .unwrap_or(0);
    let alphabet = g.ast.child(id, "alphabet");
    result = base64_alphabet(g, result, alphabet, false);
    if length > 0 {
        let newline = num(&mut g.ast, 10);
        let newline = g
            .ast
            .create(Kind::Chr, [("expressions", vec![newline].into())]);
        let pattern = g.ast.string(&format!("(.{{{length}}})"));
        let group = g.ast.string("\\1");
        let copy = g.ast.copy(newline);
        let replacement = g
            .ast
            .create(Kind::Concat, [("expressions", vec![group, copy].into())]);
        let args = [
            ("this", result.into()),
            ("expression", pattern.into()),
            ("replacement", replacement.into()),
        ];
        let replaced = g.ast.create(Kind::RegexpReplace, args);
        let args = [
            ("this", replaced.into()),
            ("expression", newline.into()),
            ("position", "TRAILING".into()),
        ];
        result = g.ast.create(Kind::Trim, args);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.bitmapbucketnumber_sql
pub(super) fn bitmap_bucket_number(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&mut g.ast, id, "this")?;
    let less = op_n(&mut g.ast, value, Kind::Sub, 1);
    let bucket = op_n(&mut g.ast, less, Kind::IntDiv, 32768);
    let positive = op_n(&mut g.ast, bucket, Kind::Add, 1);
    let other = op_n(&mut g.ast, value, Kind::IntDiv, 32768);
    let zero = num(&mut g.ast, 0);
    let condition = node2(&mut g.ast, Kind::GT, value, zero);
    let node = case(&mut g.ast, None, &[(condition, positive)], Some(other))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.bitmapbitposition_sql
pub(super) fn bitmap_bit_position(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let zero = num(&mut g.ast, 0);
    let condition = node2(&mut g.ast, Kind::GT, this, zero);
    // `None - 1` is `NULL - 1`
    let minuend = match is_missing(&g.ast, this) {
        true => null(&mut g.ast),
        false => this,
    };
    let less = op_n(&mut g.ast, minuend, Kind::Sub, 1);
    let absolute = node1(&mut g.ast, Kind::Abs, this);
    let chosen = if_(&mut g.ast, condition, less, absolute);
    let paren = g.ast.paren(chosen, false);
    let max = num(&mut g.ast, 32768);
    let node = node2(&mut g.ast, Kind::Mod, paren, max);
    g.sql(node)
}
