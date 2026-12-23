# Vendored code

`polyglot-sql` 0.14.11, from https://github.com/tobilg/polyglot commit
`7398943370e83832bf2c3d0d0ec5c8d423d07da9` (`crates/polyglot-sql`), taken from the crates.io package
without its examples and benchmarks. MIT, see `polyglot-sql/LICENSE`.

We change it in place. It is excluded from the workspace, so ferrosql's lint rules do not apply to it.
Keep the first commit of this directory untouched in history: it is the base for upstream updates.
