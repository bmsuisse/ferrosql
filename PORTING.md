# Porting sqlglot into ferrosql-core

`AGENTS.md` wins over everything here. This file says how the port is built and how to add to it.

## Style

Follow [Beautiful Rust](https://www.beautifulrust.dev/) and
[nanolize](https://github.com/NVlabs/nanolize) (the `nano-coding` skill). Where they differ from
`AGENTS.md` or from parity with sqlglot, those win. The usual cases:

- Python's signatures stay, bool parameters included (Beautiful Rust prefers enums).
- One Rust function per Python method, even where two could be merged. Merge only bodies that
  differ in data alone, and keep the `// py:` comment of each.
- Its opt in lints (`pedantic`, `as_conversions`, ...) are not enabled for this crate.

## How Python's inheritance maps to Rust

| Python | Rust |
|---|---|
| Data attributes of `Parser`, `Generator`, `Dialect` subclasses | `ParserFlags`, `GeneratorFlags`, `DialectFlags`, one constant per class, in `dialects/data.rs` |
| Dicts of callables (`FUNCTIONS`, `*_PARSERS`, `TRANSFORMS`) | per class diff tables of `Entry`; `class.entry(\|flags\| flags.x, key)` walks the lineage leaf first |
| `<key>_sql` methods | `GeneratorClass::methods()` says which class defines it; that class's file returns the function |
| Methods called by name, or with extra arguments | a slot in a `hooks!` list; a dialect's `hooks` function replaces it, applied root first |
| `super().method()` | call the `*_base` function (or the base class's function) |
| Python subclasses made by users | `overrides::Overrides`, held by `Dialect::user` |

`dialects/data.rs` is generated: `PYTHONHASHSEED=0 python3 tools/gen_dialects.py SQLGLOT_CHECKOUT`. Never edit
it. Tokenizer settings come from `tools/gen_tokenizers.py` the same way.

`Entry` is what a table value is: `Null`, `FromArgList(kind)`, `Rename(name)`, `BinaryRange`,
`Kind(kind)` or `Ported(class)`. The first five need no code. `Ported(class)` means the function
is written by hand in the file of that class; while it is missing, using it raises
`SqlglotError::NotPorted`.

The generator dispatches a node in this order: user `TRANSFORMS`, `TRANSFORMS`, user method, the
method of the most derived class that has one, the `Func` or `Property` fallback, `ValueError`.

## Layout (`crates/ferrosql-core/src`)

| Python | Rust |
|---|---|
| `parser.py` | `parser/mod.rs` (navigation, errors, `_parse`), `statement.rs`, `query.rs`, `expr.rs`, `primary.rs`, `functions.rs`, `types.rs`; `port.rs` holds the root tables |
| `generator.py` | `generator/mod.rs` (`sql` dispatch, layout helpers), `query.rs`, `expr.rs`, `types.rs`; `port.rs` holds the root tables |
| `parsers/x.py` | `parsers/x.rs` |
| `generators/x.py` | `generators/x.rs` |
| `dialects/dialect.py` | `dialects/mod.rs` |

`crates/ferrosql-core-python` is the PyO3 package `ferrosql_core`. All behaviour stays in Rust;
`python/ferrosql_core/__init__.py` only declares classes and gathers override dicts.

## Recipes

### A parser method

1. Find the stub or add the function to the topic file, with `// py: parser.py::Parser._parse_x`.
   Return `Res` (`Ok(None)` is Python's `None`).
2. If any dialect overrides it, name it `parse_x_base` and add to the file's `hooks!` list:
   `parse_x => parse_x_base() -> Res;`. Callers keep calling `parse_x`.
3. If it is a table value (`FUNCTIONS`, `STATEMENT_PARSERS`, ...), add the arm to `parser/port.rs`.
   Nothing else: the generated table already names it.

A stub mirrors Python's early "returns None" guard and only then calls `crate::not_ported`, so
that SQL which never reaches the method keeps working.

### A generator method

1. Add `pub fn x_sql(&mut self, id: NodeId) -> Sql` to the topic file.
2. Add `Kind::X => Generator::x_sql,` to `method` in `generator/port.rs`.
3. If other methods call it with extra arguments, or a dialect overrides it and base code calls
   it directly, put it in the file's `hooks!` list as above.

### A dialect

`parsers/x.rs` exports a `ParserPort` (functions for its `Ported` entries, and `hooks`);
`generators/x.rs` a `GeneratorPort` (`method`, `transform`, `hooks`). Flags and every `Null`,
`FromArgList`, `Rename`, `BinaryRange` and `Kind` entry already work. `parsers/tableau.rs`,
`generators/tableau.rs` and `parsers/materialize.rs` are the worked examples.

```rust
fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;          // overrides a slot
}
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Count => count,            // def count_sql
        _ => return None,
    })
}
```

**A method the class overrides and its port lacks fails the call.** `dialects/data.rs` lists each
class's overrides; reaching the base method of one gives `not ported: PostgresParser._parse_x`, not
the base class's answer. A port says what it has: `<key>_sql` methods through `method`, every other
override by name in `ported` (with its function in `hooks`). Port a class completely before adding it
to `DIALECTS` in `crates/ferrosql-core-python/tests/test_core.py`.

The guard is `self.reach("name")`, the first line of the base function. A new base function, or base
behaviour written inline in its caller, needs one if any dialect overrides it.

The scorer ranks what is missing by the cases that stopped there first (`--blocked N` for more).

## Python overrides

A `ferrosql_core.Dialect` subclass may override `Parser.FUNCTIONS` entries, `Generator.<key>_sql`
methods and `Generator.TRANSFORMS` (keyed by node class name). The dicts become an
`Rc<dyn Overrides>` on the Rust `Dialect`; `Parser` and `Generator` ask it before their tables.
To run a method, the Rust generator is moved into an instance of the user's `Generator` class, so
`self.sql`, `self.func`, `self.expressions` and the user's own helpers work, then moved back. A
Python exception reaches the caller unchanged.

Cost without overrides: an `Option` test per generated node and per function call. With them, each
overridden node or builder argument is **copied** into its own arena, so an override cannot see
parents, and nested overridden nodes cost quadratic time.

Still missing for drop in parity (piece 7): node classes per kind with `isinstance`, mutation and
builders on the parser's own arena (no copies), overriding parser methods, class flags and the
tokenizer, `super()`, and `TRANSFORMS` removals. Named parser and generator methods become
overridable at one place, the `hooks!` macro, which can consult `Overrides` in the dispatching
method it already generates.

## Edit and check

Debug builds, and `--no-default-features` so that the engine is never built:

```sh
cargo check -p ferrosql-core                                   # does it compile: under 1s
cargo run -q -p ferrosql-conformance --no-default-features -- --dialect tsql --failures 10   # 2-6s
cargo run -q -p ferrosql-conformance --no-default-features     # before handing back: ratchet, ~35s
```

Times are after a one line parser edit on a loaded 12 core machine, waiting for a build slot not
counted.

## Tests and coverage

The proof is at the Python level, with all code in Rust: sqlglot's tests and Python comparisons
against the real sqlglot, run on the extension. Do not write a Rust copy of a Python test; add
Rust unit tests only where Python cannot reach. This replaces the "one Rust test per Python test"
line of `AGENTS.md`.

```sh
tools/test_core_python.sh SQLGLOT_CHECKOUT              # build and test
tools/test_core_python.sh SQLGLOT_CHECKOUT --coverage   # plus Rust line coverage (cargo-llvm-cov)
cargo run -p ferrosql-conformance --no-default-features                # port only, ratchet checked
cargo run -p ferrosql-conformance --no-default-features -- --update     # add newly passing ids
cargo run -p ferrosql-conformance --no-default-features -- --dialect base --failures 20
```

`--dialect` takes a dialect name, `base` or `all`. The port has its own ratchet,
`conformance/passing_port.txt`: every id listed there must still pass. It scores `tokenize`, `serde`,
`jsonpath`, `parse_one`, `validate_identity`, `validate_all` and `transpile`; the other ops count as
failures. With default features the same scorer scores the engine, and `--core` switches to the port.
Cases that expect logs or warnings, patch process state, or record a very deep tree as a hash do not
pass yet.

Every ported line is to be tested: take sqlglot's tests for the feature first, then add inputs for
each line they miss, with expected values from the real sqlglot at run time (never typed by hand).
Read the report's uncovered lines before handing back. The whole slice is not yet fully covered:
the number below says how far it is.

Measured for this slice:

- 74% of lines (6851 of 9231) in the parser, generator, dialect, override and binding files of
  this slice, with only the Python tests running.
- 67% (8826 of 13113) over both crates, which includes modules ported earlier that the slice does
  not call yet (`athena`, `jsonpath`, `time`, most of `helper`).
- The generated files (`dialects/data`, `dialect_tokenizers`, `ast/kinds`) are left out of both.

The tests run sqlglot with `PYTHONHASHSEED=0`, because sqlglot iterates sets in places that show
in trees.

sqlglot's own test files do not run against the package yet: they need the node classes of piece 7.

## The remaining work

Piece 1 goes first; the others can then run in parallel. Nothing has been copied from
`crates/ferrosql-engine` (polyglot) or `sqlglot-rust` so far, so `NOTICE` is unchanged. Their trees
are typed Rust enums, so their parsing and printing routines cannot be moved over; what is worth
reading is listed per piece. Tables are generated from the live Python and need neither library.

| # | Piece | Owns | From Python | From polyglot / sqlglot-rust |
|---|---|---|---|---|
| 1 | Shared helpers: `dialects/dialect.py` functions, `transforms.py`, optimizer pieces the generator calls (`simplify`, `annotate_types` entry points, scope) | new `dialects/helpers.rs`, `transforms.rs` | all | compare `ferrosql-engine/src/transforms.rs` and `time.rs` for edge cases; `ferrosql-core` already has `time.rs` |
| 2 | Statements: DDL, DML, commands, properties, constraints | new `parser/{ddl,dml}.rs`, `generator/{ddl,dml,properties}.rs` | all | nothing to move; their statement tests are extra inputs |
| 3 | Rest of the base query and expression surface: stubs in `query.rs` and `types.rs` (pivot, match recognize, connect by, hints, pipe syntax, user types), `FUNCTIONS`, `FUNCTION_PARSERS`, JSON, remaining `Generator` methods | `parser/{port,query,functions,types,expr,primary}.rs`, `generator/{port,query,expr,types}.rs` | all | `ferrosql-engine/src/function_catalog.rs` as a list of inputs only |
| 4 | Hive, Spark2, Spark, Databricks, Presto, Trino, Athena, Dune | their `parsers/` and `generators/` files, `dialects` tokenizing of Athena | all | their dialect tests as inputs |
| 5 | Postgres, Redshift, Materialize, RisingWave, MySQL, Doris, StarRocks, SingleStore, DuckDB, SQLite | their files | all | same |
| 6 | Snowflake, BigQuery, ClickHouse, TSQL, Fabric, Oracle, Teradata, Exasol, Dremio, Drill, Druid, Solr, DAX, PRQL, Tableau | their files (split between two workers if wanted) | all | same |
| 7 | Python package parity: node classes, builders, `serde`, `Dialect`/`Parser`/`Generator`/`Tokenizer` subclassing, running sqlglot's tests | `crates/ferrosql-core-python/`, `src/overrides.rs`, `src/ast/` | thin Python declarations only | none |

The optimizer passes and the executor come after these. Both libraries have them; check each pass
against Python before taking anything.

Shared files: piece 2 adds one delegating arm to each `port.rs`; a dialect piece that needs a new
hook slot edits only that `hooks!` line and renames the base function. Keep such edits to single
lines so that they merge.

## Known differences from sqlglot

- Unported code raises `NotPorted` (`NotImplementedError` in Python), overridden dialect methods
  included (see above).
- Warnings are kept in `ferrosql_core::log` until taken. The `info` record of an applied array
  index offset is not written.
- A property a dialect does not list raises `SqlglotError::Value` where Python raises `KeyError`.
- Recursion limits: parsing stops at 200 nested levels, generating at 2000, both with an error;
  Python's limit is its recursion limit.
- With several missing required arguments, the messages follow declaration order. sqlglot follows
  set order, which changes between processes.
- `SET_OP_MODIFIERS` is applied in the order Python uses with `PYTHONHASHSEED=0`.
- An identifier starting with a non ASCII numeric character may be quoted differently
  (`char::is_numeric` against `str.isdigit`).
- Hex and bit literals beyond 128 bits, data type parameter bounds raise `NotPorted`.
- `annotator.expression_metadata[cls]["annotator"]` also annotates children whose type is unknown;
  Python's rule leaves them.
- A replaced `Tokenizer.tokenize` is called only for Athena's inner tokenizers. Parsing any other
  dialect tokenizes in the core without it, and `Athena().tokenize` skips Athena's routing.
- The Python package is a slice: `transpile`, `parse_one`, a small `Expression`, and the overrides
  above. `transpile` takes only `pretty`, `identify` and `error_level`.
