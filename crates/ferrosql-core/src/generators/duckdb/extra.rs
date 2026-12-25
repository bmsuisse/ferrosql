//! `DuckDBGenerator` methods built from expression templates and builders.

use super::build::*;
use super::templates::*;
use super::transform::is_binary;
use super::*;
use crate::ast::Ast;
use crate::expressions::Name;
use crate::generator::INTEGER_TYPES;
use crate::helper::decode_unicode_escapes;

const SIMILAR_TO_REGEX_CHARS: &str = r"\|*+?{}()[]";

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Pad => pad,
        Kind::Posexplode => posexplode,
        Kind::Aliases => aliases,
        Kind::UnicodeString => unicode_string,
        Kind::MapInsert => map_insert,
        Kind::SimilarTo => similar_to,
        Kind::RegexpInstr => regexp_instr,
        Kind::ArraysZip => arrays_zip,
        Kind::Strtok => strtok,
        Kind::Stuff => stuff,
        Kind::StrtokToArray => strtok_to_array,
        Kind::OnConflict => on_conflict,
        Kind::TableFromRows => table_from_rows,
        Kind::BitmapConstructAgg => |g, id| wrapped(g, id, BITMAP_CONSTRUCT_AGG_TEMPLATE),
        Kind::Minhash => minhash,
        Kind::MinhashCombine => |g, id| wrapped(g, id, MINHASH_COMBINE_TEMPLATE),
        Kind::ApproximateSimilarity => |g, id| wrapped(g, id, APPROXIMATE_SIMILARITY_TEMPLATE),
        Kind::AutoIncrementColumnConstraint => |g, _| {
            g.unsupported("The AUTOINCREMENT column constraint is not supported by DuckDB")?;
            Ok(String::new())
        },
        _ => return None,
    })
}

fn string(ast: &mut Ast, text: &str) -> NodeId {
    ast.string(text)
}

fn with_expressions(ast: &mut Ast, kind: Kind, items: &[NodeId]) -> NodeId {
    ast.create(kind, [("expressions", items.to_vec().into())])
}

fn lambda_of(ast: &mut Ast, body: NodeId, parameter: &str) -> Res {
    let parameter = ast.to_identifier(Name::Str(parameter), None, false)?;
    let args = [("this", body.into()), ("expressions", vec![parameter].into())];
    Ok(ast.create(Kind::Lambda, args))
}

/// `exp.Transform(this=list, expression=exp.Lambda(..))`.
pub(super) fn transform_of(ast: &mut Ast, list: NodeId, body: NodeId, parameter: &str) -> Res {
    let lambda = lambda_of(ast, body, parameter)?;
    Ok(node2(ast, Kind::Transform, list, lambda))
}

fn column(ast: &mut Ast, name: &str) -> Res {
    Ok(ast.column(Name::Str(name), [None, None, None], &[], None, false)?)
}

/// `value[index]`, which copies both.
fn item(ast: &mut Ast, value: NodeId, index: NodeId) -> NodeId {
    let (value, index) = (ast.copy(value), ast.copy(index));
    let args = [("this", value.into()), ("expressions", vec![index].into())];
    ast.create(Kind::Bracket, args)
}

fn first_item(ast: &mut Ast, value: NodeId, index: NodeId) -> NodeId {
    let args = [
        ("this", value.into()),
        ("expressions", vec![index].into()),
        ("offset", 1.into()),
    ];
    ast.create(Kind::Bracket, args)
}

/// `({template})` with `:arg`/`:expr` replaced by `this`.
fn wrapped(g: &mut Generator, id: NodeId, sql: &str) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let node = fill(&mut g.ast, sql, &[("arg", this), ("expr", this)])?;
    Ok(format!("({})", g.sql(node)?))
}

// py: generators/duckdb.py::DuckDBGenerator.pad_sql
fn pad(g: &mut Generator, id: NodeId) -> Sql {
    let mut value = required(&mut g.ast, id, "this")?;
    let pattern = g.ast.child(id, "fill_pattern");
    let value_is_binary = is_binary(&g.ast, value);
    let pattern_is_binary = pattern.is_some_and(|pattern| is_binary(&g.ast, pattern));
    if !value_is_binary && !pattern_is_binary {
        return g.pad_sql(id);
    }
    if !value_is_binary {
        value = cast(&mut g.ast, value, DType::BINARY)?;
    }
    let mut pattern = match pattern {
        Some(pattern) if pattern_is_binary => pattern,
        other => {
            let pattern = other.unwrap_or_else(|| g.ast.string(" "));
            cast(&mut g.ast, pattern, DType::BINARY)?
        }
    };
    let mut length = required(&mut g.ast, id, "expression")?;
    if !g.ast.is_type(length, &INTEGER_TYPES) {
        length = cast(&mut g.ast, length, DType::BIGINT)?;
    }
    // Volatile arguments and positional parameters are bound once before they are reused
    let volatile = [
        Kind::Rand,
        Kind::Randn,
        Kind::Uuid,
        Kind::Anonymous,
        Kind::Placeholder,
    ];
    let mut bound = None;
    if g.ast.find(id, &volatile, true).is_some() {
        let mut fields = Vec::new();
        for (name, field) in [("v", value), ("n", length), ("p", pattern)] {
            let name = g.ast.to_identifier(Name::Str(name), None, false)?;
            fields.push(node2(&mut g.ast, Kind::PropertyEQ, name, field));
        }
        bound = Some(with_expressions(&mut g.ast, Kind::Struct, &fields));
        let mut columns = [value, length, pattern];
        for (slot, name) in columns.iter_mut().zip(["v", "n", "p"]) {
            let source = column(&mut g.ast, "__pad")?;
            let key = g.ast.string(name);
            *slot = item(&mut g.ast, source, key);
        }
        [value, length, pattern] = columns;
    }
    let size = node1(&mut g.ast, Kind::ByteLength, value);
    let width = node1(&mut g.ast, Kind::ByteLength, pattern);
    let missing = op(&mut g.ast, length, Kind::Sub, size);

    // ARRAY_SLICE on a BLOB uses one-based, inclusive byte offsets
    let zero = num(&mut g.ast, 0);
    let args = [
        ("this", length.into()),
        ("expressions", vec![zero].into()),
        ("ignore_nulls", true.into()),
    ];
    let end = g.ast.create(Kind::Greatest, args);
    let start = num(&mut g.ast, 1);
    let args = [("this", value.into()), ("start", start.into()), ("end", end.into())];
    let truncated = g.ast.create(Kind::ArraySlice, args);
    let times = op(&mut g.ast, missing, Kind::IntDiv, width);
    let args = [("this", pattern.into()), ("times", times.into())];
    let repeated = g.ast.create(Kind::Repeat, args);
    let start = num(&mut g.ast, 1);
    let rest = op(&mut g.ast, missing, Kind::Mod, width);
    let args = [("this", pattern.into()), ("start", start.into()), ("end", rest.into())];
    let tail = g.ast.create(Kind::ArraySlice, args);
    let padding = node2(&mut g.ast, Kind::DPipe, repeated, tail);
    let (left, right) = match g.flag(id, "is_left") {
        true => (padding, value),
        false => (value, padding),
    };
    let no_length = is_null(&mut g.ast, length);
    let no_pattern = is_null(&mut g.ast, pattern);
    let unknown = g.ast.or_(&[no_length, no_pattern], false, true)?;
    let short = op(&mut g.ast, length, Kind::LTE, size);
    let empty = op_n(&mut g.ast, width, Kind::EQ, 0);
    let fits = g.ast.or_(&[short, empty], false, true)?;
    let null = null(&mut g.ast);
    let joined = node2(&mut g.ast, Kind::DPipe, left, right);
    let branches = [(unknown, null), (fits, truncated)];
    let result = case(&mut g.ast, None, &branches, Some(joined))?;
    let Some(fields) = bound else {
        return g.sql(result);
    };
    let list = g.ast.array(Kind::Array, &[fields], false);
    let mapped = transform_of(&mut g.ast, list, result, "__pad")?;
    let one = num(&mut g.ast, 1);
    g.func("ARRAY_EXTRACT", &[mapped.into(), one.into()])
}

// py: generators/duckdb.py::DuckDBGenerator.posexplode_sql
fn posexplode(g: &mut Generator, id: NodeId) -> Sql {
    let this = required(&mut g.ast, id, "this")?;
    let parent = g.ast[id].parent;
    let mut pos = g.ast.to_identifier(Name::Str("pos"), None, false)?;
    let mut col = g.ast.to_identifier(Name::Str("col"), None, false)?;
    if let Some(parent) = parent {
        if g.ast.is(parent, Kind::Aliases) {
            if let [first, second] = helpers::nodes(&g.ast, parent, "expressions")[..] {
                (pos, col) = (first, second);
            }
        } else if g.ast.is(parent, Kind::Table)
            && let Some(alias) = g.ast.child(parent, "alias")
        {
            if let [first, second] = helpers::nodes(&g.ast, alias, "columns")[..] {
                (pos, col) = (first, second);
            }
            g.ast.pop(alias);
        }
    }
    // Spark's position is 0-indexed, `GENERATE_SUBSCRIPTS` is 1-indexed
    let args = [("expressions", vec![this].into()), ("alias", col.into())];
    let unnest = g.ast.create(Kind::Unnest, args);
    let unnest = g.sql(unnest)?;
    let one = num(&mut g.ast, 1);
    let subscripts = helpers::anonymous(&mut g.ast, "GENERATE_SUBSCRIPTS", vec![this, one].into());
    let shifted = op_n(&mut g.ast, subscripts, Kind::Sub, 1);
    let args = [("this", shifted.into()), ("alias", pos.into())];
    let aliased = g.ast.create(Kind::Alias, args);
    let subscripts = g.sql(aliased)?;
    let sql = g.format_args(&[subscripts.into(), unnest.into()], ", ")?;
    let in_from = parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::From)
            || g.ast[parent]
                .parent
                .is_some_and(|outer| g.ast.is(outer, Kind::From))
    });
    if in_from {
        let args = [("expressions", vec![Value::from(sql)].into())];
        let select = g.ast.create(Kind::Select, args);
        let subquery = node1(&mut g.ast, Kind::Subquery, select);
        return g.sql(subquery);
    }
    Ok(sql)
}

// py: generators/duckdb.py::DuckDBGenerator.aliases_sql
fn aliases(g: &mut Generator, id: NodeId) -> Sql {
    match g.ast.child(id, "this") {
        Some(this) if g.ast.is(this, Kind::Posexplode) => posexplode(g, this),
        _ => g.aliases_sql(id),
    }
}

// py: generators/duckdb.py::DuckDBGenerator.unicodestring_sql
fn unicode_string(g: &mut Generator, id: NodeId) -> Sql {
    let escape = g
        .ast
        .child(id, "escape")
        .map_or_else(|| "\\".to_owned(), |escape| g.ast.name(escape).to_owned());
    let text = decode_unicode_escapes(g.ast.name(id), &escape, false)
        .map_err(|error| crate::errors::SqlglotError::Value(error.to_string()))?;
    let text = string(&mut g.ast, &text);
    g.sql(text)
}

// py: generators/duckdb.py::DuckDBGenerator.mapinsert_sql
fn map_insert(g: &mut Generator, id: NodeId) -> Sql {
    let map = required(&mut g.ast, id, "this")?;
    let key = arg(&g.ast, id, "key");
    let mut value = g.ast.child(id, "value");
    if let Some(node) = value
        && let Some(map_type) = g.ast.type_of(map)
        && let Some(&value_type) = helpers::nodes(&g.ast, map_type, "expressions").get(1)
    {
        value = Some(g.ast.cast(node, &value_type.into(), &[], true)?);
    }
    let args = [("this", key), ("expression", value.into())];
    let entry = g.ast.create(Kind::PropertyEQ, args);
    let fields = with_expressions(&mut g.ast, Kind::Struct, &[entry]);
    let entry = node1(&mut g.ast, Kind::ToMap, fields);
    sql_of(g, "MAP_CONCAT(:map, :entry)", &[("map", map), ("entry", entry)])
}

// py: generators/duckdb.py::DuckDBGenerator.similarto_sql
fn similar_to(g: &mut Generator, id: NodeId) -> Sql {
    let pattern = required(&mut g.ast, id, "expression")?;
    let pattern = g.ast.unnest(pattern);
    let escaped = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is(parent, Kind::Escape));
    if g.ast.is_string(pattern)
        && !escaped
        && !g
            .ast
            .name(pattern)
            .contains(|c| SIMILAR_TO_REGEX_CHARS.contains(c))
    {
        let this = required(&mut g.ast, id, "this")?;
        let like = op(&mut g.ast, this, Kind::Like, pattern);
        return g.sql(like);
    }
    g.unsupported("Cannot translate this SIMILAR TO pattern to DuckDB LIKE")?;
    g.binary(id, "SIMILAR TO")
}

// py: generators/duckdb.py::DuckDBGenerator.regexpinstr_sql
fn regexp_instr(g: &mut Generator, id: NodeId) -> Sql {
    let original = required(&mut g.ast, id, "this")?;
    let expression = required(&mut g.ast, id, "expression")?;
    let mut this = original;
    let mut pattern = expression;
    let position = g.ast.child(id, "position");
    let explicit = g.ast.child(id, "occurrence");
    let occurrence = explicit.unwrap_or_else(|| g.ast.number("1"));
    let option = g.ast.child(id, "option");
    let parameters = g.ast.child(id, "parameters");

    let flags = methods::regexp_flags(g, parameters, "ims")?;
    // Checked before the flags are embedded, which would make the pattern non-empty
    let copy = g.ast.copy(pattern);
    let empty = g.ast.string("");
    let is_empty = op(&mut g.ast, copy, Kind::EQ, empty);
    if let Some(flags) = flags {
        let prefix = g.ast.string(&format!("(?{flags})"));
        pattern = with_expressions(&mut g.ast, Kind::Concat, &[prefix, pattern]);
    }
    let mut offset = num(&mut g.ast, 0);
    if let Some(position) = position
        && int_of(&g.ast, position).is_none_or(|n| n > 1)
    {
        let args = [("this", this.into()), ("start", position.into())];
        this = g.ast.create(Kind::Substring, args);
        offset = op_n(&mut g.ast, position, Kind::Sub, 1);
    }

    // LIST_SUM(LIST_TRANSFORM(list[1:end], x -> LENGTH(x)))
    let sum_lengths = |g: &mut Generator, name: &str, end: NodeId| -> Res {
        let list = helpers::anonymous(&mut g.ast, name, vec![this, pattern].into());
        let start = num(&mut g.ast, 1);
        let slice = node2(&mut g.ast, Kind::Slice, start, end);
        let list = first_item(&mut g.ast, list, slice);
        let x = g.ast.to_identifier(Name::Str("x"), None, false)?;
        let length = node1(&mut g.ast, Kind::Length, x);
        let lambda = lambda_of(&mut g.ast, length, "x")?;
        let mapped =
            helpers::anonymous(&mut g.ast, "LIST_TRANSFORM", vec![list, lambda].into());
        let sum = helpers::anonymous(&mut g.ast, "LIST_SUM", vec![mapped].into());
        let zero = num(&mut g.ast, 0);
        let args = [("this", sum.into()), ("expressions", vec![zero].into())];
        Ok(g.ast.create(Kind::Coalesce, args))
    };
    let one = num(&mut g.ast, 1);
    let splits = sum_lengths(g, "STRING_SPLIT_REGEX", occurrence)?;
    let mut base = op(&mut g.ast, one, Kind::Add, splits);
    let previous = op_n(&mut g.ast, occurrence, Kind::Sub, 1);
    let matches = sum_lengths(g, "REGEXP_EXTRACT_ALL", previous)?;
    base = op(&mut g.ast, base, Kind::Add, matches);
    base = op(&mut g.ast, base, Kind::Add, offset);

    // option=1 asks for the end of the match
    if option.and_then(|option| int_of(&g.ast, option)) == Some(1) {
        let list =
            helpers::anonymous(&mut g.ast, "REGEXP_EXTRACT_ALL", vec![this, pattern].into());
        let found = first_item(&mut g.ast, list, occurrence);
        let length = node1(&mut g.ast, Kind::Length, found);
        let zero = num(&mut g.ast, 0);
        let args = [("this", length.into()), ("expressions", vec![zero].into())];
        let length = g.ast.create(Kind::Coalesce, args);
        base = op(&mut g.ast, base, Kind::Add, length);
    }

    let arguments = [
        Some(original),
        Some(expression),
        position,
        explicit,
        option,
        parameters,
    ];
    let mut checks = Vec::new();
    // `if arg` drops the `None`s
    for argument in arguments.into_iter().flatten() {
        if is_missing(&g.ast, argument) {
            continue;
        }
        let copy = g.ast.copy(argument);
        checks.push(is_null(&mut g.ast, copy));
    }
    let any_null = g.ast.or_(&checks, true, true)?;
    let found = helpers::anonymous(&mut g.ast, "REGEXP_EXTRACT_ALL", vec![this, pattern].into());
    let count = node1(&mut g.ast, Kind::Length, found);
    let missing = op(&mut g.ast, count, Kind::LT, occurrence);
    let branches = [
        (any_null, null(&mut g.ast)),
        (is_empty, num(&mut g.ast, 0)),
        (missing, num(&mut g.ast, 0)),
    ];
    let result = case(&mut g.ast, None, &branches, Some(base))?;
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.arrayszip_sql
fn arrays_zip(g: &mut Generator, id: NodeId) -> Sql {
    let args = helpers::nodes(&g.ast, id, "expressions");
    if args.is_empty() {
        let keys = g.ast.array(Kind::Array, &[], false);
        let values = g.ast.array(Kind::Array, &[], false);
        let parts = [("keys", keys.into()), ("values", values.into())];
        let map = g.ast.create(Kind::Map, parts);
        let list = g.ast.array(Kind::Array, &[map], false);
        return g.sql(list);
    }
    let lengths: Vec<NodeId> = args
        .iter()
        .map(|&argument| node1(&mut g.ast, Kind::Length, argument))
        .collect();
    let longest = match lengths[..] {
        [only] => only,
        _ => {
            let parts = [
                ("this", lengths[0].into()),
                ("expressions", lengths[1..].to_vec().into()),
                ("ignore_nulls", false.into()),
            ];
            g.ast.create(Kind::Greatest, parts)
        }
    };
    let index = column(&mut g.ast, "__i")?;
    let index = op_n(&mut g.ast, index, Kind::Add, 1);
    let (mut empty, mut filled) = (Vec::new(), Vec::new());
    for (i, &argument) in args.iter().enumerate() {
        let name = format!("${}", i + 1);
        let key = g.ast.string(&name);
        let value = null(&mut g.ast);
        empty.push(node2(&mut g.ast, Kind::PropertyEQ, key, value));
        let list = g.ast.array(Kind::Array, &[], false);
        let parts = [("this", argument.into()), ("expressions", vec![list].into())];
        let list = g.ast.create(Kind::Coalesce, parts);
        let element = item(&mut g.ast, list, index);
        let key = g.ast.string(&name);
        filled.push(node2(&mut g.ast, Kind::PropertyEQ, key, element));
    }
    let empty = with_expressions(&mut g.ast, Kind::Struct, &empty);
    let filled = with_expressions(&mut g.ast, Kind::Struct, &filled);
    let nulls: Vec<NodeId> = args
        .iter()
        .map(|&argument| is_null(&mut g.ast, argument))
        .collect();
    let any_null = g.ast.or_(&nulls, true, true)?;
    let zeros: Vec<NodeId> = args
        .iter()
        .map(|&argument| {
            let length = node1(&mut g.ast, Kind::Length, argument);
            let zero = num(&mut g.ast, 0);
            node2(&mut g.ast, Kind::EQ, length, zero)
        })
        .collect();
    let all_empty = g.ast.and_(&zeros, true, true)?;
    let holes = [
        ("null_check", any_null),
        ("all_empty_check", all_empty),
        ("empty_struct", empty),
        ("max_len", longest),
        ("transform_struct", filled),
    ];
    sql_of(g, ARRAYS_ZIP_TEMPLATE, &holes)
}

// py: generators/duckdb.py::DuckDBGenerator.stuff_sql
fn stuff(g: &mut Generator, id: NodeId) -> Sql {
    let mut base = required(&mut g.ast, id, "this")?;
    let start = required(&mut g.ast, id, "start")?;
    let length = required(&mut g.ast, id, "length")?;
    let mut insertion = required(&mut g.ast, id, "expression")?;
    let binary = is_binary(&g.ast, base);
    // DuckDB's SUBSTRING takes no BLOB, so it cuts the hex string, two characters a byte
    if binary {
        base = node1(&mut g.ast, Kind::Hex, base);
        insertion = node1(&mut g.ast, Kind::Hex, insertion);
    }
    let substring = |g: &mut Generator, from: NodeId, length: Option<NodeId>| {
        let this = g.ast.copy(base);
        let args = [
            ("this", this.into()),
            ("start", from.into()),
            ("length", length.into()),
        ];
        g.ast.create(Kind::Substring, args)
    };
    let one = num(&mut g.ast, 1);
    let copy = g.ast.copy(start);
    let mut before = op_n(&mut g.ast, copy, Kind::Sub, 1);
    if binary {
        before = op_n(&mut g.ast, before, Kind::Mul, 2);
    }
    let left = substring(g, one, Some(before));
    let mut after = op(&mut g.ast, start, Kind::Add, length);
    if binary {
        after = op_n(&mut g.ast, after, Kind::Sub, 1);
        after = op_n(&mut g.ast, after, Kind::Mul, 2);
        after = op_n(&mut g.ast, after, Kind::Add, 1);
    }
    let right = substring(g, after, None);
    let joined = node2(&mut g.ast, Kind::DPipe, left, insertion);
    let mut result = node2(&mut g.ast, Kind::DPipe, joined, right);
    if binary {
        result = node1(&mut g.ast, Kind::Unhex, result);
    }
    g.sql(result)
}

// py: generators/duckdb.py::DuckDBGenerator.strtoktoarray_sql
fn strtok_to_array(g: &mut Generator, id: NodeId) -> Sql {
    let text = required(&mut g.ast, id, "this")?;
    let delimiter = match g.ast.child(id, "expression") {
        Some(delimiter) => delimiter,
        None => g.ast.string(" "),
    };
    let pattern = g.ast.copy(delimiter);
    let special = g.ast.string(r"([\[\]^.\-*+?(){}|$\\])");
    let replacement = g.ast.string(r"\\\1");
    let global = g.ast.string("g");
    let args = [
        ("this", pattern.into()),
        ("expression", special.into()),
        ("replacement", replacement.into()),
        ("modifiers", global.into()),
    ];
    let escaped = g.ast.create(Kind::RegexpReplace, args);
    let holes = [
        ("string", text),
        ("delimiter", delimiter),
        ("escaped", escaped),
    ];
    sql_of(g, STRTOK_TO_ARRAY_TEMPLATE, &holes)
}

// py: generators/duckdb.py::DuckDBGenerator.strtok_sql
fn strtok(g: &mut Generator, id: NodeId) -> Sql {
    let text = required(&mut g.ast, id, "this")?;
    let (Some(delimiter), Some(part)) = (
        g.ast.child(id, "delimiter"),
        g.ast.child(id, "part_index"),
    ) else {
        return g.function_fallback_sql(id);
    };
    // Regex characters are escaped and put in a character class at run time
    let special = g.ast.string(r"([\[\]^.\-*+?(){}|$\\])");
    let replacement = g.ast.string(r"\\\1");
    let global = g.ast.string("g");
    let args = vec![delimiter, special, replacement, global];
    let escaped = helpers::anonymous(&mut g.ast, "REGEXP_REPLACE", args.into());
    let empty = g.ast.string("");
    let no_delimiter = op(&mut g.ast, delimiter, Kind::EQ, empty);
    let open = g.ast.string("[");
    let close = g.ast.string("]");
    let class = template(
        &mut g.ast,
        "CONCAT(:open, :escaped, :close)",
        &[("open", open), ("escaped", escaped), ("close", close)],
    )?;
    let empty = g.ast.string("");
    let pattern = case(&mut g.ast, None, &[(no_delimiter, empty)], Some(class))?;

    // STRTOK skips empty strings, so they are filtered out
    let split = template(
        &mut g.ast,
        "REGEXP_SPLIT_TO_ARRAY(:string, :pattern)",
        &[("string", text), ("pattern", pattern)],
    )?;
    let x = g.ast.to_identifier(Name::Str("x"), None, false)?;
    let empty = g.ast.string("");
    let is_empty = op(&mut g.ast, x, Kind::EQ, empty);
    let kept = g.ast.not_(is_empty, true);
    let kept = lambda_of(&mut g.ast, kept, "x")?;
    let filtered = template(
        &mut g.ast,
        "LIST_FILTER(:list, :lambda)",
        &[("list", split), ("lambda", kept)],
    )?;
    let base = first_item(&mut g.ast, filtered, part);
    let holes = [
        ("string", text),
        ("delimiter", delimiter),
        ("part_index", part),
        ("base_func", base),
    ];
    sql_of(g, STRTOK_TEMPLATE, &holes)
}

// py: generators/duckdb.py::DuckDBGenerator.onconflict_sql
fn on_conflict(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast[id].arg_key == Some("on_conflict") {
        g.unsupported("DuckDB does not support ON CONFLICT on table or column constraints")?;
        return Ok(String::new());
    }
    g.onconflict_sql(id)
}

// py: generators/duckdb.py::DuckDBGenerator.tablefromrows_sql
fn table_from_rows(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Generator))
    else {
        return g.tablefromrows_sql(id);
    };
    let args = [
        ("this", this.into()),
        ("alias", arg(&g.ast, id, "alias")),
        ("joins", arg(&g.ast, id, "joins")),
    ];
    let table = g.ast.create(Kind::Table, args);
    g.sql(table)
}

// py: generators/duckdb.py::DuckDBGenerator.minhash_sql
fn minhash(g: &mut Generator, id: NodeId) -> Sql {
    let k = required(&mut g.ast, id, "this")?;
    let exprs = helpers::nodes(&g.ast, id, "expressions");
    match exprs[..] {
        [expression] if !g.ast.is(expression, Kind::Star) => {
            let holes = [("expr", expression), ("k", k)];
            let node = fill(&mut g.ast, MINHASH_TEMPLATE, &holes)?;
            Ok(format!("({})", g.sql(node)?))
        }
        _ => {
            g.unsupported(
                "MINHASH with multiple expressions or * requires manual query restructuring",
            )?;
            let mut args = vec![Value::from(k)];
            args.extend(exprs.into_iter().map(Value::from));
            g.func("MINHASH", &args)
        }
    }
}
