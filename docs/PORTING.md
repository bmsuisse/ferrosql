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

`dialects/data.rs` is generated: `python3 tools/upstream.py generate REF` (see `docs/upstream.md`). Never edit
it. Tokenizer settings come from `tools/gen_tokenizers.py` the same way.

`Entry` is what a table value is: `Null`, `FromArgList(kind)`, `Rename(name)`, `BinaryRange`,
`Kind(kind)` or `Ported(class)`. The first five need no code. `Ported(class)` means the function
is written by hand in the file of that class; while it is missing, using it raises
`SqlglotError::NotPorted`.

The generator dispatches a node in this order: user `TRANSFORMS`, `TRANSFORMS`, user method, the
method of the most derived class that has one, the `Func` or `Property` fallback, `ValueError`.

## Layout (`crates/ferrosql-*/src`)

`ferrosql-core` re-exports the crates below it (graph: ARCHITECTURE.md, "Crates").

| Python | Rust |
|---|---|
| `parser.py` | `parser/mod.rs` (navigation, errors, `_parse`), `statement.rs`, `query.rs`, `expr.rs`, `primary.rs`, `functions.rs`, `types.rs`, `ddl.rs` with `ddl/`; `port.rs` holds the root tables |
| `generator.py` | `generator/mod.rs` (`sql` dispatch, layout helpers), `query.rs`, `expr.rs`, `types.rs`; `port.rs` holds the root tables |
| `parsers/x.py` | `parsers/x.rs` |
| `generators/x.py` | `generators/x.rs` |
| `dialects/dialect.py` | `dialects/mod.rs` |

`crates/ferrosql-python` is the PyO3 package `ferrosql`. All behaviour stays in Rust; its Python files
only declare classes and convert. `crates/ferrosql` re-exports `ferrosql-core` under the product's name.

## Recipes

### A parser method

1. Find the stub or add the function to the topic file, with `// py: parser.py::Parser._parse_x`.
   Return `Res` (`Ok(None)` is Python's `None`).
2. If any dialect overrides it, name it `parse_x_base` and add to the file's `hooks!` list:
   `parse_x => parse_x_base() -> Res;`. Callers keep calling `parse_x`. For a file in `parser/ddl/`, the list is in `parser/ddl.rs`.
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
override by name in `ported` (with its function in `hooks`).

The guard is `self.reach("name")`, the first line of the base function. A new base function, or base
behaviour written inline in its caller, needs one if any dialect overrides it.

The scorer ranks what is missing by the cases that stopped there first (`--blocked N` for more).

## Python overrides

A subclass of `ferrosql.Dialect` may override entries of `Parser.FUNCTIONS`, `Generator.<key>_sql`
methods and `Generator.TRANSFORMS`. The Rust `Dialect` holds them as `Rc<dyn overrides::Overrides>`;
`Parser` and `Generator` ask it before their own tables. A Python exception reaches the caller
unchanged.

What a user's `Parser` or `Generator` class overrides and the core would not see raises `NotImplementedError` when the
class is made (`sqlglot_names.py`, from `tools/gen_overrides.py`, lists sqlglot's names). Of the `Generator`'s class
attributes, the flags, strings, `STRUCT_DELIMITER` and `TYPE_MAPPING` are honoured (`Dialect::set_generator_flags`;
`UNREAD_FLAGS` in `tools/gen_dialects.py` lists those the Rust generator does not read). Their distinct strings and
mappings stay for the life of the process, up to 65536 of each, past which a new one is refused.

`install_as_sqlglot()` (`modules.py`) puts every `ferrosql.*` module into `sys.modules` under `sqlglot.*`.
`_SQLGLOT_VERSION` there is what it answers as `sqlglot.__version__`; a test compares it with `upstream.json`.

## Edit and check

```sh
cargo check -p ferrosql-core                                              # does it compile
cargo run -q -p ferrosql-conformance -- --dialect tsql --failures 10      # one dialect
cargo run -q -p ferrosql-conformance                                      # before handing back: ratchet
```

## Tests and coverage

The proof is at the Python level, with all code in Rust: sqlglot's tests and Python comparisons
against the real sqlglot, run on the extension. Do not write a Rust copy of a Python test; add
Rust unit tests only where Python cannot reach.

```sh
python3 tools/run_sqlglot_tests.py SQLGLOT_CHECKOUT --strict     # sqlglot's tests; builds the package
SQLGLOT_CHECKOUT=SQLGLOT_CHECKOUT PYTHONHASHSEED=0 \
    target/venv-3.13/bin/python tests/python/test_port.py
python3 tools/run_sqlglot_tests.py SQLGLOT_CHECKOUT --coverage   # Rust line coverage (cargo-llvm-cov)
cargo run -p ferrosql-conformance -- --update                    # add newly passing ids
```

`--dialect` takes a dialect name, `base` or `all`. `tests/conformance/passing.txt` is the ratchet: every id
listed there must still pass. Cases that expect logs or warnings, patch process state, or record a very
deep tree as a hash do not pass yet.

Every ported line is to be tested: take sqlglot's tests for the feature first, then add inputs for
each line they miss, with expected values from the real sqlglot at run time (never typed by hand).
The tests run sqlglot with `PYTHONHASHSEED=0`, because sqlglot iterates sets in places that show
in trees.

## Known differences from sqlglot

- Text given where sqlglot takes a node is written for the operands of binary operators, `AND`/`OR`, set
  operations, `LIMIT` and `OFFSET`, for units and for the part of `Extract`. In some other places (the model functions,
  `ROLLBACK TO`, lists such as `joins`) sqlglot writes the text and ferrosql leaves it out; build a node. With
  `.sql(copy=False)` a `PseudoType` node takes the place of such text in the tree.
- A cycle through a tuple raises `RecursionError` at once, where sqlglot raises it when the tree is used.
- A node keeps no Python object for text or a number: a subclass of `str` or `int` (`str` enums too) reads back as
  `str` or `int`, a subclass of `list` as a list, and a tuple subclass, set or `dict.values()` as a tuple. A tuple
  is dumped and pickled as a list.
- An iterator as an arg raises `TypeError`, where sqlglot keeps it until it is read: it may not end.
- A change of the base `Generator`'s flags or mappings reaches a built in dialect only where sqlglot's class of the
  dialect has no attribute of its own, as with sqlglot once it has loaded the dialect. sqlglot also copies the change
  into the mappings of a dialect which it loads later.
- A user's `Generator.__init__` runs without arguments, once more per `.sql()` call to read the flags it sets.
- A builder keeps a node passed to it only while that node is in no tree yet; one which is in a tree is copied, where
  sqlglot moves it. Trees which share a node stay alive together, so a node used for every query would keep them all.
- Unported code raises `NotPorted` (`NotImplementedError` in Python), overridden dialect methods
  included (see above).
- Warnings are kept in `ferrosql_core::log` until taken. The `info` record of an applied array
  index offset is not written.
- A property a dialect does not list raises `SqlglotError::Value` where Python raises `KeyError`.
- A parse whose backtracking grows exponentially (over 500k cursor moves and 100 per token, or 2M nodes more) raises a
  `ParseError`, where sqlglot runs on.
- Recursion limits: parsing stops at 1000 nested levels, generating at 2000, Python data passed in
  (lists, dicts) at 500, all with an error, as does a rewrite whose copies of a deep tree add more than four million
  nodes, plus 200 per node of it (20 if it is deeper than 1000); Python's limit is its recursion limit. The native stack
  grows on demand (`#[recursive]`), so a new recursive function needs that attribute.
- `set`, `append` and `replace` raise `RecursionError` for a node that would contain itself.
- With several missing required arguments, the messages follow declaration order. sqlglot follows
  set order, which changes between processes.
- `SET_OP_MODIFIERS` is applied in the order Python uses with `PYTHONHASHSEED=0`.
- An identifier starting with a non ASCII numeric character may be quoted differently
  (`char::is_numeric` against `str.isdigit`).
- Hex and bit literals beyond 128 bits, data type parameter bounds raise `NotPorted`.
- `annotator.expression_metadata[cls]["annotator"]` also annotates children whose type is unknown;
  Python's rule leaves them.
- A dialect subclass's nested `Tokenizer` may replace the lexing tables, but not so that the
  generator would quote or escape differently (the first of `QUOTES`, `IDENTIFIERS` and the
  prefixed strings, the escapes, `(+)`): that raises `NotImplementedError`, as does any other
  attribute, and any override of `JSONPathTokenizer`. It must derive from the dialect's own.
- `POSEXPLODE` with other than two column aliases raises for DuckDB, where sqlglot fails to unpack
  them. Garbage input under `error_level` IGNORE still prints a few things differently, and some
  generator methods raise on a missing argument where sqlglot writes SQL.
- `TRANSFORMS` and `<key>_sql` callbacks see a copy of the whole tree, so that ancestors are
  there; editing an ancestor does not reach the generator. `binary_coercions` functions and `Schema`
  methods get copies of their arguments without ancestors, as a tree per call would be quadratic.
- A replaced `Tokenizer.tokenize` is called only for Athena's inner tokenizers. Parsing any other
  dialect tokenizes in the core without it, and `Athena().tokenize` skips Athena's routing.
- The Python objects of one tree are freed together, by the garbage collector, and never split
  again: a popped or replaced node, and a tree one of whose nodes was moved into another, lives as
  long as the other tree. sqlglot frees it once nothing refers to it.
- sqlglot's BigQuery dialect mutates the shared `COERCES_TO` sets, so whether `VARCHAR` coerces to
  `DATE` under DuckDB (and others without their own table) depends on what was imported before.
  ferrosql always behaves as with every dialect loaded.
- After `import ferrosql`, `expressions.<name>` is the one flat `expressions` module for every
  submodule of sqlglot's, `diff` is a callable module rather than the function, `TokenType` is a
  namespace rather than an enum, `tokenize()` returns a lazy `TokenList` (`collections.abc.MutableSequence`
  of `Token` that wraps items on first access), and names sqlglot's modules hold only for their own
  use (helpers, constants, type variables, `build_*`/`*_sql` functions) are absent.
