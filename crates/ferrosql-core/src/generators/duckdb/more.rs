//! JSON, casts, unsupported functions and the remaining `DuckDBGenerator` methods.

use super::build::*;
use super::transform::{arrow_json_extract, call, is_binary};
use super::*;
use crate::ast::Ast;
use crate::expressions::Convert;

const TEXT_TO_DATE_SLASH: &str = "%m/%d/%Y";
const TEXT_TO_DATE_MONTH: &str = "%d-%b-%Y";

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::TryCast => try_cast,
        Kind::ApproxQuantiles => approx_quantiles,
        Kind::Timestamp => timestamp,
        Kind::StrPosition => str_position,
        Kind::CheckJson => check_json,
        Kind::ParseJSON => parse_json,
        Kind::BitLength => bit_length,
        Kind::Compress => |g, id| no_function(g, id, "DuckDB does not support the COMPRESS() function"),
        Kind::Encrypt => |g, id| no_function(g, id, "ENCRYPT is not supported in DuckDB"),
        Kind::EncryptRaw => |g, id| no_function(g, id, "ENCRYPT_RAW is not supported in DuckDB"),
        Kind::ParseUrl => |g, id| no_function(g, id, "PARSE_URL is not supported in DuckDB"),
        Kind::ParseIp => |g, id| no_function(g, id, "PARSE_IP is not supported in DuckDB"),
        Kind::DecompressString => {
            |g, id| no_function(g, id, "DECOMPRESS_STRING is not supported in DuckDB")
        }
        Kind::DecompressBinary => {
            |g, id| no_function(g, id, "DECOMPRESS_BINARY is not supported in DuckDB")
        }
        Kind::Decrypt => |g, id| no_decrypt(g, id, "DECRYPT"),
        Kind::DecryptRaw => |g, id| no_decrypt(g, id, "DECRYPT_RAW"),
        Kind::GetIgnoreCase => |g, id| g.function_fallback_sql(id),
        Kind::GenerateDateArray | Kind::GenerateTimestampArray => datetime_array,
        Kind::JSONValueArray => |g, id| json_value_array(g, id, "ARRAY<STRING>"),
        Kind::JSONExtractArray => |g, id| json_value_array(g, id, "ARRAY<JSON>"),
        Kind::MapDelete => map_delete,
        Kind::MapPick => map_pick,
        Kind::Reduce => |g, id| {
            helpers::unsupported_args(g, id, &["finish"])?;
            call(g, id, "list_reduce", &["this", "merge", "initial"])
        },
        Kind::RtrimmedLength => |g, id| {
            let this = arg(&g.ast, id, "this");
            let args = [("this", this), ("position", "TRAILING".into())];
            let trim = g.ast.create(Kind::Trim, args);
            g.func("LENGTH", &[trim.into()])
        },
        Kind::Seq1 => |g, id| sequence(g, id, 1),
        Kind::Seq2 => |g, id| sequence(g, id, 2),
        Kind::Seq4 => |g, id| sequence(g, id, 4),
        Kind::Seq8 => |g, id| sequence(g, id, 8),
        Kind::Generator => generator,
        Kind::Hex => hex,
        Kind::StripNullValue => strip_null_value,
        Kind::ToBoolean => to_boolean,
        Kind::Uniform => uniform,
        Kind::Normal => normal,
        Kind::Randstr => rand_str,
        Kind::Zipf => zipf,
        Kind::MapCat => map_cat,
        _ => return None,
    })
}

fn no_function(g: &mut Generator, id: NodeId, message: &str) -> Sql {
    g.unsupported(message)?;
    g.function_fallback_sql(id)
}

fn no_decrypt(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let prefix = if g.flag(id, "safe") { "TRY_" } else { "" };
    no_function(g, id, &format!("{prefix}{name} is not supported in DuckDB"))
}

/// `exp.func("TRY_STRPTIME", src, format)` cast to a date.
fn strptime_date(g: &mut Generator, source: NodeId, format: &str) -> Res {
    let format = g.ast.string(format);
    let args = [("a", source), ("b", format)];
    let parsed = template(&mut g.ast, "TRY_STRPTIME(:a, :b)", &args)?;
    cast(&mut g.ast, parsed, DType::DATE)
}

// py: generators/duckdb.py::DuckDBGenerator.trycast_sql
fn try_cast(g: &mut Generator, id: NodeId) -> Sql {
    let to = required(&mut g.ast, id, "to")?;
    let source = required(&mut g.ast, id, "this")?;
    let to_type = g.ast.this(to).as_dtype();
    let first = g.ast.expressions(to).first().and_then(Value::as_node);
    if g.flag(id, "null_on_text_overflow")
        && to_type.is_some_and(|t| helpers::TEXT_TYPES.contains(&t))
        && let Some(size) = first
    {
        let size = required(&mut g.ast, size, "this")?;
        let length = template(&mut g.ast, "LENGTH(:x)", &[("x", source)])?;
        let fits = node2(&mut g.ast, Kind::LTE, length, size);
        let text = cast(&mut g.ast, source, DType::TEXT)?;
        let otherwise = null(&mut g.ast);
        let node = case(&mut g.ast, None, &[(fits, text)], Some(otherwise))?;
        return g.sql(node);
    }
    if to_type == Some(DType::DATE) && g.flag(id, "probe_date_format") {
        let slash_date = strptime_date(g, source, TEXT_TO_DATE_SLASH)?;
        let month_date = strptime_date(g, source, TEXT_TO_DATE_MONTH)?;
        let slash = g.ast.string("/");
        let args = [("a", source), ("b", slash)];
        let has_slash = template(&mut g.ast, "CONTAINS(:a, :b)", &args)?;
        let letters = g.ast.string("[A-Za-z]");
        let has_letters = node2(&mut g.ast, Kind::RegexpLike, source, letters);
        let args = [("this", source.into()), ("to", to.into())];
        let fallback = g.ast.create(Kind::TryCast, args);
        let branches = [(has_slash, slash_date), (has_letters, month_date)];
        let node = case(&mut g.ast, None, &branches, Some(fallback))?;
        return g.sql(node);
    }
    if let Some(interval) = g.ast.child(to, "this")
        && g.ast.is(interval, Kind::Interval)
        && let Some(unit) = g.ast.child(interval, "unit")
        && g.flag(id, "requires_string")
    {
        let target = g.ast.data_type(DType::INTERVAL);
        let value = if g.ast.is(unit, Kind::IntervalSpan) {
            g.unsupported(
                "TRY_CAST to INTERVAL with span (e.g. HOUR TO MINUTE) is not supported in DuckDB",
            )?;
            source
        } else {
            let suffix = format!(" {}", g.ast.name(unit));
            let suffix = g.ast.string(&suffix);
            node2(&mut g.ast, Kind::DPipe, source, suffix)
        };
        let args = [("this", value.into()), ("to", target.into())];
        let node = g.ast.create(Kind::TryCast, args);
        return g.sql(node);
    }
    g.trycast_sql(id)
}

/// `Literal.number(Decimal(i) / Decimal(n))` with Python's 28 digit context.
fn quotient(i: u128, n: u128) -> String {
    let mut digits = (i / n).to_string();
    let mut rest = i % n;
    if rest == 0 {
        return digits;
    }
    let mut significant = if i / n == 0 { 0 } else { digits.len() };
    let mut places = Vec::new();
    while rest != 0 && significant < 28 {
        rest *= 10;
        let digit = u8::try_from(rest / n).unwrap_or(0);
        rest %= n;
        if significant > 0 || digit != 0 {
            significant += 1;
        }
        places.push(digit);
    }
    // half even rounding of what is left
    let up = rest * 2 > n || (rest * 2 == n && places.last().is_some_and(|d| d % 2 == 1));
    if up {
        for place in places.iter_mut().rev() {
            *place = (*place + 1) % 10;
            if *place != 0 {
                break;
            }
        }
    }
    digits.push('.');
    digits.extend(places.iter().map(|d| char::from(b'0' + d)));
    digits
}

// py: generators/duckdb.py::DuckDBGenerator.approxquantiles_sql
fn approx_quantiles(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let count = if g.ast.is(this, Kind::Distinct) {
        let items = helpers::nodes(&g.ast, this, "expressions");
        let Some(&count) = items.get(1) else {
            g.unsupported("APPROX_QUANTILES requires a bucket count argument")?;
            return g.function_fallback_sql(id);
        };
        g.ast.pop(count);
        Some(count)
    } else {
        g.ast.child(id, "expression")
    };
    let count = count
        .filter(|&c| g.ast.is(c, Kind::Literal))
        .and_then(|c| int_of(&g.ast, c))
        .and_then(|c| u128::try_from(c).ok())
        .filter(|&c| c > 0);
    let Some(count) = count else {
        g.unsupported("APPROX_QUANTILES bucket count must be a positive integer")?;
        return g.function_fallback_sql(id);
    };
    let quantiles: Vec<NodeId> = (0..=count)
        .map(|i| g.ast.number(&quotient(i, count)))
        .collect();
    let array = g
        .ast
        .create(Kind::Array, [("expressions", quantiles.into())]);
    let args = [("this", this.into()), ("quantile", array.into())];
    let node = g.ast.create(Kind::ApproxQuantile, args);
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.timestamp_sql
fn timestamp(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "with_tz")
        && let Some(zone) = g.ast.child(id, "zone")
    {
        let this = required(&mut g.ast, id, "this")?;
        let this = cast(&mut g.ast, this, DType::TIMESTAMP)?;
        let zone = super::temporal::normalize_timezone_offset(&mut g.ast, zone);
        let args = [("this", this.into()), ("zone", zone.into())];
        let node = g.ast.create(Kind::AtTimeZone, args);
        return g.sql(node);
    }
    helpers::no_timestamp_sql(g, id)
}

// py: generators/duckdb.py::DuckDBGenerator.strposition_sql
fn str_position(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let mut position = g.ast.child(id, "position");
    let clamp = g.flag(id, "clamp_position");
    if clamp && let Some(value) = position {
        let zero = num(&mut g.ast, 0);
        let condition = node2(&mut g.ast, Kind::LTE, value, zero);
        let one = num(&mut g.ast, 1);
        let copy = g.ast.copy(value);
        position = Some(if_(&mut g.ast, condition, one, copy));
    }
    if is_binary(&g.ast, this) {
        return binary_position(g, id, this, position);
    }
    let mut node = id;
    if clamp && let Some(position) = position {
        node = g.ast.copy(id);
        g.ast.set(node, "position", position);
    }
    helpers::strposition_sql(g, node, Default::default())
}

// py: generators/duckdb.py::DuckDBGenerator.checkjson_sql
fn check_json(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&mut g.ast, id, "this")?;
    let missing = is_null(&mut g.ast, value);
    let empty = g.ast.string("");
    let blank = g.ast.binop(value, Kind::EQ, &Convert::Node(empty), false);
    let valid = template(&mut g.ast, "json_valid(:x)", &[("x", value)])?;
    let condition = g.ast.or_(&[missing, blank, valid], true, true)?;
    let then = null(&mut g.ast);
    let message = g.ast.string("Invalid JSON");
    let node = case(&mut g.ast, None, &[(condition, then)], Some(message))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.parsejson_sql
fn parse_json(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "safe") {
        return call(g, id, "JSON", &["this"]);
    }
    let value = required(&mut g.ast, id, "this")?;
    let valid = template(&mut g.ast, "json_valid(:x)", &[("x", value)])?;
    let copy = g.ast.copy(value);
    let json = cast(&mut g.ast, copy, DType::JSON)?;
    let otherwise = null(&mut g.ast);
    let node = case(&mut g.ast, None, &[(valid, json)], Some(otherwise))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.bitlength_sql
fn bit_length(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&mut g.ast, id, "this")?;
    if !is_binary(&g.ast, value) {
        return g.func("BIT_LENGTH", &[value.into()]);
    }
    let blob = cast(&mut g.ast, value, DType::VARBINARY)?;
    let bytes = node1(&mut g.ast, Kind::ByteLength, blob);
    let bits = op_n(&mut g.ast, bytes, Kind::Mul, 8);
    g.sql(bits)
}

// py: generators/duckdb.py::_generate_datetime_array_sql
fn datetime_array(g: &mut Generator, id: NodeId) -> Sql {
    let dates = g.ast.is(id, Kind::GenerateDateArray);
    let to = if dates { DType::DATE } else { DType::TIMESTAMP };
    let mut bounds = Vec::new();
    for key in ["start", "end"] {
        let value = required(&mut g.ast, id, key)?;
        bounds.push(super::transform::implicit_cast_to(&mut g.ast, value, to)?);
    }
    let args = [
        ("start", bounds[0].into()),
        ("end", bounds[1].into()),
        ("step", arg(&g.ast, id, "step")),
    ];
    let mut series = g.ast.create(Kind::GenerateSeries, args);
    if dates {
        series = template(&mut g.ast, "CAST(:x AS ARRAY<DATE>)", &[("x", series)])?;
    }
    g.sql(series)
}

// py: generators/duckdb.py::_json_extract_value_array_sql
fn json_value_array(g: &mut Generator, id: NodeId, to: &str) -> Sql {
    let args = [
        ("this", arg(&g.ast, id, "this")),
        ("expression", arg(&g.ast, id, "expression")),
    ];
    let extract = g.ast.create(Kind::JSONExtract, args);
    sql_of(g, &format!("CAST(:x AS {to})"), &[("x", extract)])
}

/// `x.key` and the list of the lambda's single parameter, `x`.
fn entry_key(g: &mut Generator) -> (NodeId, NodeId) {
    let x = g.ast.identifier("x", None);
    let key = g.ast.identifier("key", None);
    let dot = node2(&mut g.ast, Kind::Dot, x, key);
    (dot, g.ast.identifier("x", None))
}

fn lambda_of_x(g: &mut Generator, body: NodeId, x: NodeId) -> NodeId {
    let args = [("this", body.into()), ("expressions", vec![x].into())];
    g.ast.create(Kind::Lambda, args)
}

// py: generators/duckdb.py::DuckDBGenerator.mapdelete_sql
fn map_delete(g: &mut Generator, id: NodeId) -> Sql {
    let map = required(&mut g.ast, id, "this")?;
    let keys = helpers::nodes(&g.ast, id, "expressions");
    let (dot, x) = entry_key(g);
    let args = [("this", dot.into()), ("expressions", keys.into())];
    let within = g.ast.create(Kind::In, args);
    let without = g.ast.not_(within, true);
    let lambda = lambda_of_x(g, without, x);
    let entries = template(&mut g.ast, "MAP_ENTRIES(:m)", &[("m", map)])?;
    let filtered = node2(&mut g.ast, Kind::ArrayFilter, entries, lambda);
    sql_of(g, "MAP_FROM_ENTRIES(:x)", &[("x", filtered)])
}

// py: generators/duckdb.py::DuckDBGenerator.mappick_sql
fn map_pick(g: &mut Generator, id: NodeId) -> Sql {
    let map = required(&mut g.ast, id, "this")?;
    let keys = helpers::nodes(&g.ast, id, "expressions");
    let (dot, x) = entry_key(g);
    let body = match keys[..] {
        [list] if g.ast.is_type(list, &[DType::ARRAY]) => {
            let args = [("a", list), ("b", dot)];
            template(&mut g.ast, "ARRAY_CONTAINS(:a, :b)", &args)?
        }
        _ => {
            let args = [("this", dot.into()), ("expressions", keys.into())];
            g.ast.create(Kind::In, args)
        }
    };
    let lambda = lambda_of_x(g, body, x);
    let args = [("m", map), ("f", lambda)];
    let node = template(
        &mut g.ast,
        "MAP_FROM_ENTRIES(LIST_FILTER(MAP_ENTRIES(:m), :f))",
        &args,
    )?;
    g.sql(node)
}

// py: generators/duckdb.py::_seq_sql
fn sequence(g: &mut Generator, id: NodeId, byte_width: u32) -> Sql {
    let restricted = [Kind::Where, Kind::Having, Kind::Order, Kind::Select];
    let ancestor = g.ast.ancestors(id).find(|&node| {
        g.ast.is_any(node, &restricted) || g.ast[node].kind.is_subclass(Kind::AggFunc)
    });
    if let Some(ancestor) = ancestor {
        let windowed = g.ast.is(ancestor, Kind::Order)
            && g.ast[ancestor]
                .parent
                .is_some_and(|parent| g.ast.is(parent, Kind::Window));
        if !g.ast.is_any(ancestor, &[Kind::Order, Kind::Select]) || windowed {
            g.unsupported("SEQ in restricted context is not supported - use CTE or subquery")?;
        }
    }
    let base = template(&mut g.ast, "(ROW_NUMBER() OVER (ORDER BY 1) - 1)", &[])?;
    let signed = g.ast.name(id) == "1";
    let node = seq_expression(&mut g.ast, base, byte_width, signed)?;
    g.sql(node)
}

// py: generators/duckdb.py::_build_seq_expression
pub(super) fn seq_expression(ast: &mut Ast, base: NodeId, byte_width: u32, signed: bool) -> Res {
    let bits = byte_width * 8;
    let max = ast.number(&(1_u128 << bits).to_string());
    let half = ast.number(&(1_u128 << (bits - 1)).to_string());
    let text = match signed {
        true => {
            "(CASE WHEN :base % :max_val >= :half THEN :base % :max_val - :max_val \
             ELSE :base % :max_val END)"
        }
        false => ":base % :max_val",
    };
    template(ast, text, &[("base", base), ("max_val", max), ("half", half)])
}

// py: generators/duckdb.py::DuckDBGenerator.generator_sql
fn generator(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.child(id, "time_limit").is_some() {
        g.unsupported("GENERATOR TIMELIMIT parameter is not supported in DuckDB")?;
    }
    let rows = match g.ast.child(id, "rowcount") {
        Some(rows) => rows,
        None => {
            g.unsupported("GENERATOR without ROWCOUNT is not supported in DuckDB")?;
            num(&mut g.ast, 0)
        }
    };
    g.func("range", &[rows.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.jsonextractscalar_sql
pub(super) fn json_extract_scalar(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "scalar_only") {
        return arrow_json_extract(g, id);
    }
    let value = helpers::rename_func(g, id, "JSON_VALUE")?;
    let value = var(&mut g.ast, &value);
    let path = g.ast.string("$");
    let args = [("this", value.into()), ("expression", path.into())];
    let node = g.ast.create(Kind::JSONExtractScalar, args);
    // `->>` binds looser than most operators, so the wrap logic needs the parent
    g.ast[node].parent = g.ast[id].parent;
    arrow_json_extract(g, node)
}

// py: generators/duckdb.py::DuckDBGenerator.hex_sql
fn hex(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let Some(case_arg) = g.ast.child(id, "case") else {
        return g.func("HEX", &[this.into()]);
    };
    let hex = node1(&mut g.ast, Kind::Hex, this);
    let missing = is_null(&mut g.ast, case_arg);
    let nothing = null(&mut g.ast);
    let zero = num(&mut g.ast, 0);
    let copy = g.ast.copy(case_arg);
    let upper = g.ast.binop(copy, Kind::EQ, &Convert::Node(zero), false);
    let copy = g.ast.copy(hex);
    let lower = node1(&mut g.ast, Kind::Lower, copy);
    let branches = [(missing, nothing), (upper, lower)];
    let node = case(&mut g.ast, None, &branches, Some(hex))?;
    g.sql(node)
}

// py: generators/duckdb.py::DuckDBGenerator.stripnullvalue_sql
fn strip_null_value(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let kind = template(&mut g.ast, "json_type(:x)", &[("x", this)])?;
    let text = g.ast.string("NULL");
    let is_null_value = g.ast.binop(kind, Kind::EQ, &Convert::Node(text), false);
    let nothing = null(&mut g.ast);
    let node = case(&mut g.ast, None, &[(is_null_value, nothing)], Some(this))?;
    g.sql(node)
}

// py: generators/duckdb.py::_to_boolean_sql
fn to_boolean(g: &mut Generator, id: NodeId) -> Sql {
    let value = required(&mut g.ast, id, "this")?;
    let mut branches = Vec::new();
    for (word, result) in [("ON", true), ("OFF", false)] {
        let text = cast(&mut g.ast, value, DType::VARCHAR)?;
        let upper = node1(&mut g.ast, Kind::Upper, text);
        let word = g.ast.string(word);
        let condition = g.ast.binop(upper, Kind::EQ, &Convert::Node(word), false);
        branches.push((condition, boolean(&mut g.ast, result)));
    }
    let default = if g.flag(id, "safe") {
        template(&mut g.ast, "TRY_CAST(:x AS BOOLEAN)", &[("x", value)])?
    } else {
        let real = template(&mut g.ast, "TRY_CAST(:x AS FLOAT)", &[("x", value)])?;
        let nan = template(&mut g.ast, "ISNAN(:x)", &[("x", real)])?;
        let infinite = template(&mut g.ast, "ISINF(:x)", &[("x", real)])?;
        let check = node2(&mut g.ast, Kind::Or, nan, infinite);
        let error = template(
            &mut g.ast,
            "ERROR('TO_BOOLEAN: Non-numeric values NaN and INF are not supported')",
            &[],
        )?;
        branches.push((check, error));
        cast(&mut g.ast, value, DType::BOOLEAN)?
    };
    let node = case(&mut g.ast, None, &branches, Some(default))?;
    g.sql(node)
}

/// `(ABS(HASH(seed)) % 1000000) / 1000000.0`, built from nodes.
fn hashed_random(g: &mut Generator, seed: NodeId) -> NodeId {
    let hash = g
        .ast
        .create(Kind::Hash, [("expressions", vec![seed].into())]);
    let absolute = node1(&mut g.ast, Kind::Abs, hash);
    let million = num(&mut g.ast, 1_000_000);
    let rest = node2(&mut g.ast, Kind::Mod, absolute, million);
    let rest = g.ast.paren(rest, false);
    let divisor = g.ast.number("1000000.0");
    node2(&mut g.ast, Kind::Div, rest, divisor)
}

// py: generators/duckdb.py::DuckDBGenerator.uniform_sql
fn uniform(g: &mut Generator, id: NodeId) -> Sql {
    let low = required(&mut g.ast, id, "this")?;
    let high = required(&mut g.ast, id, "expression")?;
    let seed = g.ast.child(id, "gen").or_else(|| g.ast.child(id, "seed"));
    let whole = int_of(&g.ast, low).is_some() && int_of(&g.ast, high).is_some();
    let random = match seed.filter(|&s| !g.ast.is(s, Kind::Rand)) {
        Some(seed) => hashed_random(g, seed),
        None => g.ast.create(Kind::Rand, []),
    };
    let mut range = node2(&mut g.ast, Kind::Sub, high, low);
    if whole {
        let one = num(&mut g.ast, 1);
        range = node2(&mut g.ast, Kind::Add, range, one);
    }
    let range = g.ast.paren(range, false);
    let scaled = node2(&mut g.ast, Kind::Mul, random, range);
    let mut result = node2(&mut g.ast, Kind::Add, low, scaled);
    if whole {
        let floor = node1(&mut g.ast, Kind::Floor, result);
        let to = g.ast.data_type(DType::BIGINT);
        result = g
            .ast
            .create(Kind::Cast, [("this", floor.into()), ("to", to.into())]);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.normal_sql
fn normal(g: &mut Generator, id: NodeId) -> Sql {
    let mean = required(&mut g.ast, id, "this")?;
    let deviation = required(&mut g.ast, id, "stddev")?;
    let gen_node = required(&mut g.ast, id, "gen")?;
    let random = g.ast.is(gen_node, Kind::Rand);
    let [u1, u2] = if random && g.ast.child(gen_node, "this").is_none() {
        [(); 2].map(|()| g.ast.create(Kind::Rand, []))
    } else {
        let seed = match random {
            true => required(&mut g.ast, gen_node, "this")?,
            false => gen_node,
        };
        const SEEDED: &str = "(ABS(HASH(:seed)) % 1000000) / 1000000.0";
        let first = template(&mut g.ast, SEEDED, &[("seed", seed)])?;
        let copy = g.ast.copy(seed);
        let one = num(&mut g.ast, 1);
        let next = node2(&mut g.ast, Kind::Add, copy, one);
        [first, template(&mut g.ast, SEEDED, &[("seed", next)])?]
    };
    let args = [("mean", mean), ("stddev", deviation), ("u1", u1), ("u2", u2)];
    sql_of(
        g,
        ":mean + (:stddev * SQRT(-2 * LN(GREATEST(:u1, 1e-10))) * COS(2 * PI() * :u2))",
        &args,
    )
}

// py: generators/duckdb.py::DuckDBGenerator.randstr_sql
fn rand_str(g: &mut Generator, id: NodeId) -> Sql {
    let length = required(&mut g.ast, id, "this")?;
    let seed = match g.ast.child(id, "generator") {
        Some(node) if g.ast.is(node, Kind::Rand) => g.ast.child(node, "this").unwrap_or(node),
        Some(node) => node,
        None => num(&mut g.ast, 123_456),
    };
    let sql = sql_of(
        g,
        "SELECT LISTAGG(SUBSTRING(\
         '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz', \
         1 + CAST(FLOOR(random_value * 62) AS INT), 1), '') \
         FROM (SELECT (ABS(HASH(i + :seed)) % 1000) / 1000.0 AS random_value \
         FROM RANGE(:length) AS t(i))",
        &[("seed", seed), ("length", length)],
    )?;
    Ok(format!("({sql})"))
}

// py: generators/duckdb.py::DuckDBGenerator.zipf_sql
fn zipf(g: &mut Generator, id: NodeId) -> Sql {
    let s = required(&mut g.ast, id, "this")?;
    let n = required(&mut g.ast, id, "elementcount")?;
    let gen_node = required(&mut g.ast, id, "gen")?;
    let random = match g.ast.is(gen_node, Kind::Rand) {
        true => g.ast.create(Kind::Rand, []),
        false => {
            let copy = g.ast.copy(gen_node);
            hashed_random(g, copy)
        }
    };
    let sql = sql_of(
        g,
        "WITH rand AS (SELECT :random_expr AS r), \
         weights AS (SELECT i, 1.0 / POWER(i, :s) AS w FROM RANGE(1, :n + 1) AS t(i)), \
         cdf AS (SELECT i, SUM(w) OVER (ORDER BY i) / SUM(w) OVER () AS p FROM weights) \
         SELECT MIN(i) FROM cdf WHERE p >= (SELECT r FROM rand)",
        &[("s", s), ("n", n), ("random_expr", random)],
    )?;
    Ok(format!("({sql})"))
}

// py: generators/duckdb.py::DuckDBGenerator.mapcat_sql
fn map_cat(g: &mut Generator, id: NodeId) -> Sql {
    let first = required(&mut g.ast, id, "this")?;
    let second = required(&mut g.ast, id, "expression")?;
    sql_of(
        g,
        "CASE WHEN :map1 IS NULL OR :map2 IS NULL THEN NULL ELSE MAP_FROM_ENTRIES(LIST_FILTER(\
         LIST_TRANSFORM(LIST_DISTINCT(LIST_CONCAT(MAP_KEYS(:map1), MAP_KEYS(:map2))), \
         __k -> STRUCT_PACK(key := __k, value := COALESCE(:map2[__k], :map1[__k]))), \
         __x -> __x.value IS NOT NULL)) END",
        &[("map1", first), ("map2", second)],
    )
}

/// The BLOB branch of `strposition_sql`: DuckDB's `STRPOS` takes no BLOB.
fn binary_position(g: &mut Generator, id: NodeId, this: NodeId, position: Option<NodeId>) -> Sql {
    let substr = required(&mut g.ast, id, "substr")?;
    let mut haystack = node1(&mut g.ast, Kind::Hex, this);
    let mut offset = num(&mut g.ast, 0);
    if let Some(position) = position {
        // The arithmetic is bounded too: DuckDB may fold unreachable CASE branches
        let length = node1(&mut g.ast, Kind::ByteLength, this);
        let zero = num(&mut g.ast, 0);
        let args = [("this", length.into()), ("expressions", vec![zero].into())];
        let length = g.ast.create(Kind::Coalesce, args);
        let limit = op_n(&mut g.ast, length, Kind::Add, 1);
        let args = [
            ("this", position.into()),
            ("expressions", vec![limit].into()),
            ("ignore_nulls", true.into()),
        ];
        let least = g.ast.create(Kind::Least, args);
        offset = op_n(&mut g.ast, least, Kind::Sub, 1);
        let start = op_n(&mut g.ast, offset, Kind::Mul, 2);
        let start = op_n(&mut g.ast, start, Kind::Add, 1);
        let args = [("this", haystack.into()), ("start", start.into())];
        haystack = g.ast.create(Kind::Substring, args);
    }
    // Whole bytes are matched, a two-character sentinel counting as the first byte
    let sentinel = g.ast.string("xx");
    let padded = node2(&mut g.ast, Kind::DPipe, sentinel, haystack);
    let start = g.ast.string("^(xx(?:..)*?)");
    let hex = node1(&mut g.ast, Kind::Hex, substr);
    let pattern = node2(&mut g.ast, Kind::DPipe, start, hex);
    let group = num(&mut g.ast, 1);
    let args = [
        ("this", padded.into()),
        ("expression", pattern.into()),
        ("group", group.into()),
    ];
    let prefix = g.ast.create(Kind::RegexpExtract, args);
    let length = node1(&mut g.ast, Kind::Length, prefix);
    let half = op_n(&mut g.ast, length, Kind::IntDiv, 2);
    let mut result = g.ast.paren(half, false);
    if let Some(position) = position {
        let no_this = is_null(&mut g.ast, this);
        let no_substr = is_null(&mut g.ast, substr);
        let no_position = is_null(&mut g.ast, position);
        let unknown = g.ast.or_(&[no_this, no_substr, no_position], true, true)?;
        let null_result = null(&mut g.ast);
        let length = node1(&mut g.ast, Kind::ByteLength, this);
        let past = template(&mut g.ast, "GREATEST(:length, 1)", &[("length", length)])?;
        let past = op(&mut g.ast, position, Kind::GT, past);
        let zero = num(&mut g.ast, 0);
        let found = template(&mut g.ast, "NULLIF(:x, 0)", &[("x", result)])?;
        let shifted = op(&mut g.ast, found, Kind::Add, offset);
        let fallback = template(&mut g.ast, "COALESCE(:x, 0)", &[("x", shifted)])?;
        let branches = [(unknown, null_result), (past, zero)];
        result = case(&mut g.ast, None, &branches, Some(fallback))?;
    }
    g.sql(result)
}
