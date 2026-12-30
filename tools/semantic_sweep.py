"""One DuckDB call per function signature, run on DuckDB and, translated, on Spark.

    uv run --group semantics python tools/semantic_sweep.py            rewrite tests/semantics/sweep.jsonl
    uv run --group semantics python tools/semantic_sweep.py --check    fail if a status changed
    python tools/semantic_sweep.py report                              the differences, silent ones first

Each call runs with literal arguments and again with columns over a row of values and a row of
NULLs. Signatures that generate the same call share a case. The documented examples of Spark are
run by tools/semantic_harvest.py, which keeps their text out of the repository.
"""

import collections
import itertools
import json
import logging
import sys

import ferrosql
import semantics
from semantic_runner import Engines, duckdb_connection, outcome

SWEEP = semantics.DATA / "sweep.jsonl"
DIRECTION = "duckdb->databricks"
TRIES = 200

NUMBERS = ["7", "2", "0", "-3", "1"]
TEXTS = ["'abc'", "'b'", "'a,b'", "'1'", "'2024-01-31'", "'month'", "'%Y'", "'$.a'", "'{\"a\":1}'", "' '", "'UTC'"]
POOL = {
    **dict.fromkeys(
        "TINYINT SMALLINT INTEGER BIGINT HUGEINT UTINYINT USMALLINT UINTEGER UBIGINT UHUGEINT".split(), NUMBERS
    ),
    "BIGNUM": ["7::BIGNUM"],
    "VARCHAR": TEXTS,
    "DOUBLE": ["2.5::DOUBLE", "0.5::DOUBLE", "-1.0::DOUBLE"],
    "FLOAT": ["2.5::FLOAT", "0.5::FLOAT"],
    "DECIMAL": ["2.55", "0.5"],
    "BOOLEAN": ["true", "false"],
    "DATE": ["DATE '2024-01-31'", "DATE '2023-12-31'"],
    "TIME": ["TIME '13:45:10'"],
    "TIME_NS": ["TIME_NS '13:45:10.123456789'"],
    "TIMESTAMP": ["TIMESTAMP '2024-01-31 13:45:10'", "TIMESTAMP '2023-12-31 01:02:03'"],
    "TIMESTAMP WITH TIME ZONE": ["TIMESTAMPTZ '2024-01-31 13:45:10+00'"],
    "TIME WITH TIME ZONE": ["TIMETZ '13:45:10+00'"],
    "TIMESTAMP_S": ["TIMESTAMP_S '2024-01-31 13:45:10'"],
    "TIMESTAMP_MS": ["TIMESTAMP_MS '2024-01-31 13:45:10.123'"],
    "TIMESTAMP_NS": ["TIMESTAMP_NS '2024-01-31 13:45:10.123456789'"],
    "TIMESTAMPTZ_NS": ["'2024-01-31 13:45:10+00'::TIMESTAMPTZ_NS"],
    "INTERVAL": ["INTERVAL 1 MONTH", "INTERVAL 3 DAY"],
    "BLOB": ["'ab'::BLOB"],
    "BIT": ["'10101'::BIT", "'00111'::BIT"],
    "UUID": ["'0190163d-8694-739b-aea5-966c26f8ad91'::UUID"],
    "JSON": ["'{\"a\":1}'::JSON", "'[1,2]'::JSON"],
    "VARIANT": ["{'a': 1}::VARIANT"],
    "GEOMETRY": ["'POINT(1 2)'::GEOMETRY"],
    "ANY": ["7", "'abc'", "[3,1,2]", "DATE '2024-01-31'", "{'a': 1}", "MAP {'a': 1}", "0.5", "[true,false]"],
    "ANY[]": ["[3,1,2]", "['b','a']"],
    "VARCHAR[]": ["['b','a']"],
    "BIGINT[]": ["[1,2]"],
    "DOUBLE[]": ["[1.0,2.0]", "[0.25,0.5]"],
    "FLOAT[]": ["[1.0,2.0]::FLOAT[]", "[0.25,0.5]::FLOAT[]"],
    "BOOLEAN[]": ["[true,false]"],
    "DOUBLE[ANY]": ["[1.0,2.0,3.0]::DOUBLE[3]"],
    "FLOAT[ANY]": ["[1.0,2.0,3.0]::FLOAT[3]"],
    "DOUBLE[3]": ["[1.0,2.0,3.0]::DOUBLE[3]"],
    "FLOAT[3]": ["[1.0,2.0,3.0]::FLOAT[3]"],
    "STRUCT": ["{'a': 1}", "row(1, 'b')"],
    "TUPLE": ["row(1, 'b')"],
    "UNION": ["union_value(k := 1)"],
    "LAMBDA": ["lambda x : x + 1", "lambda x : x > 1", "lambda x, y : x + y"],
    "MAP(K, V)": ["MAP {'a': 1}"],
    "K": ["'a'"],
    "V": ["1"],
    "T": ["7", "'abc'"],
    "T[]": ["[3,1,2]", "['b','a']"],
}
# Calls for names the pool cannot serve.
BY_HAND = {
    "array_reduce": "list_reduce([1,2,3], lambda x, y : x + y)",
    "bitstring_agg": "bitstring_agg(c0, 1, 9) FROM (VALUES (1), (3), (NULL)) AS t(c0)",
    "create_sort_key": "create_sort_key(1, 'asc nulls last')",
    "from_json": 'from_json(\'{"a": 1}\', \'{"a": "INTEGER"}\')',
    "from_json_strict": 'from_json_strict(\'{"a": 1}\', \'{"a": "INTEGER"}\')',
    "generate_subscripts": "generate_subscripts([3, 1], 1)",
    "json_object": "json_object('a', 1)",
    "json_transform": 'json_transform(\'{"a": 1}\', \'{"a": "INTEGER"}\')',
    "json_transform_strict": 'json_transform_strict(\'{"a": 1}\', \'{"a": "INTEGER"}\')',
    "map_concat": "map_concat(MAP {'a': 1}, MAP {'b': 2})",
    "map_from_entries": "map_from_entries([('a', 1)])",
    "make_timestamptz": "make_timestamptz(2024, 1, 31, 13, 45, 10.5, 'UTC')",
    "switch": "switch(2, MAP {1: 'a', 2: 'b'})",
    "vertex_extract": "vertex_extract('POINT(1 2)'::GEOMETRY, 'x')",
    "enum_code": "enum_code('a'::ENUM('a','b'))",
    "enum_first": "enum_first(NULL::ENUM('a','b'))",
    "enum_last": "enum_last(NULL::ENUM('a','b'))",
    "enum_range": "enum_range(NULL::ENUM('a','b'))",
    "enum_range_boundary": "enum_range_boundary('a'::ENUM('a','b'), NULL)",
    "list_reduce": "list_reduce([1,2,3], lambda x, y : x + y)",
    "reduce": "reduce([1,2,3], lambda x, y : x + y)",
    "make_timestamp": "make_timestamp(2024, 1, 31, 13, 45, 10.5)",
    "make_date": "make_date(2024, 1, 31)",
    "make_time": "make_time(13, 45, 10.5)",
    "struct_extract": "struct_extract({'a': 1}, 'a')",
    "struct_insert": "struct_insert({'a': 1}, b := 2)",
    "struct_update": "struct_update({'a': 1}, a := 2)",
    "struct_pack": "struct_pack(a := 1)",
    "union_extract": "union_extract(union_value(k := 1), 'k')",
    "union_tag": "union_tag(union_value(k := 1))",
    "remap_struct": "remap_struct({'a': 1}, NULL::STRUCT(b INTEGER), {'b': 'a'}, NULL)",
}
# Not comparable between two engines: the reason is the status.
NOISE = dict.fromkeys(
    "typeof pg_typeof alias current_setting current_database current_schema current_schemas current_catalog"
    " current_user session_user user current_role current_query version stats icu_sort_key getvariable"
    " vector_type column_type_of make_type can_cast_implicitly".split(),
    "describes the engine or the session, not the data",
)
# Collations are one macro-like function per locale.
SKIP_PREFIX = "collate_"


def signatures():
    """name -> (kind, stability, [(parameter types, varargs)], example calls)."""
    rows = (
        duckdb_connection()
        .execute(
            "SELECT function_name, function_type, parameter_types, varargs, stability, examples FROM duckdb_functions()"
            " WHERE function_type IN ('scalar', 'aggregate', 'macro') AND regexp_matches(function_name, '^[a-z]')"
            " AND NOT starts_with(function_name, '__') ORDER BY ALL"
        )
        .fetchall()
    )
    functions = {}
    for name, kind, types, varargs, stability, examples in rows:
        entry = functions.setdefault(name, (kind, stability, [], []))
        entry[2].append((tuple(types), varargs))
        entry[3].extend(e for e in examples or () if e not in entry[3])
    return functions


def queries(name, kind, args, columns):
    """The query for one call; `columns` argument positions come from a table with a NULL row."""
    if kind == "aggregate" and args:
        columns = columns or {0}
    if not columns:
        return f"SELECT {name}({', '.join(args)}) AS r"
    used = sorted(i for i in columns if i < len(args))
    call = ", ".join(f"c{i}" if i in used else arg for i, arg in enumerate(args))
    rows = [", ".join(args[i] for i in used), ", ".join("NULL" for _ in used)]
    if kind == "aggregate":
        rows.insert(1, rows[0])
    table = ", ".join(f"({row})" for row in rows)
    return f"SELECT {name}({call}) AS r FROM (VALUES {table}) AS t({', '.join(f'c{i}' for i in used)})"


def arguments(engines, name, kind, types, varargs):
    """(args DuckDB accepts, or None; the last error)."""
    types = list(types) or ([varargs] if varargs else [])
    # macros leave their parameters untyped
    types = [t or "ANY" for t in types]
    pools = [POOL.get(t.split("(")[0] if t.startswith(("DECIMAL", "ENUM")) else t) for t in types]
    if None in pools:
        return None, f"no argument for {types}"
    seen, error = collections.Counter(), ""
    for i, t in enumerate(types):
        # equal types start at different values
        pools[i] = pools[i][seen[t] % len(pools[i]) :] + pools[i][: seen[t] % len(pools[i])]
        seen[t] += 1
    # fewest changes from the first choice first
    order = sorted(itertools.islice(itertools.product(*map(lambda p: range(len(p)), pools)), 4000), key=sum)
    for picks in order[:TRIES]:
        args = [pool[i] for pool, i in zip(pools, picks)]
        status, value = engines.run("duckdb", queries(name, kind, args, set()))
        if status == "ok":
            return args, ""
        error = value
    return None, error


def cases(engines):
    found = {}

    def add(sql, name, signature, args, status=None, reason=""):
        case = {"direction": DIRECTION, "sql": sql, "function": name, "signature": signature, "args": args}
        key = semantics.case_id(case)
        if key in found:
            if signature not in found[key]["signature"].split(" | "):
                found[key]["signature"] += f" | {signature}"
            return
        if status is None:
            status, reason = outcome(engines, case)
            if status == "known-different":
                loose = case | {"compare": {"tolerance": 1e-9}}
                if outcome(engines, loose)[0] == "same":
                    case, status, reason = loose, "same", ""
        case["status"] = status
        if reason:
            case["reason"] = reason
        if status != "not-testable":
            case["evidence"] = engines.evidence(DIRECTION)
        found[key] = case

    for name, (kind, stability, overloads, examples) in signatures().items():
        if name.startswith(SKIP_PREFIX):
            continue
        noise = NOISE.get(name)
        if stability not in (None, "CONSISTENT") or name == "ago":
            noise = "clock, random or session state"
        for types, varargs in overloads:
            names = [t or "ANY" for t in types] + ([f"{varargs}..."] if varargs else [])
            signature = f"({', '.join(names)})"
            if noise:
                add(f"SELECT {name}{signature}", name, signature, "literal", "not-testable", noise)
                continue
            args, error = arguments(engines, name, kind, types, varargs)
            if args is None:
                for call in [BY_HAND[name]] if name in BY_HAND else examples:
                    sql = "SELECT " + (call.replace(" FROM ", " AS r FROM ", 1) if " FROM " in call else f"{call} AS r")
                    if engines.run("duckdb", sql)[0] == "ok":
                        add(sql, name, signature, "literal")
                        break
                else:
                    reason = f"DuckDB takes no generated argument: {error}"
                    add(f"SELECT {name}{signature}", name, signature, "literal", "not-testable", reason)
                continue
            add(queries(name, kind, args, set()), name, signature, "literal")
            if args:
                sql = queries(name, kind, args, set(range(len(args))))
                # some arguments must be constants
                if engines.run("duckdb", sql)[0] != "ok":
                    sql = queries(name, kind, args, {0})
                add(sql, name, signature, "column")
    return list(found.values())


def silent(case):
    read, write = case["direction"].split("->")
    try:
        ferrosql.transpile(case["sql"], read=read, write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)
    except ferrosql.errors.SqlglotError:
        return False
    return True


def report():
    logging.disable(logging.CRITICAL)
    cases = semantics.load(SWEEP)
    print(dict(collections.Counter(case["status"] for case in cases)))
    groups = {}
    for case in cases:
        if case["status"] not in ("known-different", "target-error"):
            continue
        reason = case["reason"]
        if not silent(case):
            rank = 3, "ferrosql warns"
        elif reason.startswith(("rows differ", "1 rows")) or " rows, " in reason:
            rank = 0, "silently different rows"
        elif "UNRESOLVED_ROUTINE" in reason:
            rank = 2, "function missing on Spark, no warning"
        else:
            rank = 1, "fails on Spark, no warning"
        groups.setdefault(rank, {}).setdefault(case["function"], case)
    for (_, title), found in sorted(groups.items()):
        print(f"\n## {title}: {len(found)} functions")
        for name, case in found.items():
            print(f"{name}: {case['sql'][:100]} | {case['reason'][:120]}")


def main():
    if sys.argv[1:] == ["report"]:
        return report()
    logging.disable(logging.CRITICAL)
    fresh = cases(Engines())
    print(dict(collections.Counter(case["status"] for case in fresh)))
    if "--check" not in sys.argv:
        semantics.dump(fresh, SWEEP)
        return None
    old = {case["id"]: case["status"] for case in semantics.load(SWEEP)}
    new = {semantics.case_id(case): case["status"] for case in fresh}
    changed = [key for key in old.keys() | new.keys() if old.get(key) != new.get(key)]
    texts = {semantics.case_id(c): c["sql"] for c in [*semantics.load(SWEEP), *fresh]}
    for key in sorted(changed)[:100]:
        print(f"{key}: {old.get(key)} -> {new.get(key)}: {texts[key][:120]}")
    sys.exit(bool(changed))


if __name__ == "__main__":
    main()
