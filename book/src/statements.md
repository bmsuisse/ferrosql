# Large scripts, statement by statement

A ferrosql extra; sqlglot has no such thing. `parse` holds the text, its tokens and every tree of a
script at once. `iter_statements` gives one statement at a time, so memory follows the largest
statement, not the file. A statement that does not parse carries its error, and the rest go on.

```python
{{#include ../../examples/python/statements.py}}
```

- The tokenizer of the dialect finds the ends, so a `;` in a string or a comment ends nothing.
- A piece's trees are what `parse` of the whole script gives for it. Lines and columns, in trees and
  errors too, are the script's. `start` and `end` are UTF-8 byte offsets into the script. Character
  offsets inside trees, and the context that an error quotes, are the piece's.
- In T-SQL a `BEGIN ... END` block is one piece, and a procedure, function or trigger up to its `GO`.
- Elsewhere sqlglot reads some blocks (`CREATE PROCEDURE ... BEGIN`, `WHILE`) to the end of the script. Such
  a block and all after it are one piece, which is then held in memory whole. So is the rest of a
  script whose tokenizing fails, from the statement that fails. In SQLite a `CREATE TRIGGER` stays
  with what follows it up to its `END`.
- Comments and blanks after the last `;` are not a piece.
- Athena, DAX and custom dialects (from Python) are refused.

## Rust

`ferrosql::split::statements` takes any `BufRead`; `sql.as_bytes()` reads a `&str`.

```rust
{{#include ../../crates/ferrosql/examples/statements.rs}}
```
