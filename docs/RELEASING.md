# Releasing

`.github/workflows/workflow.yml` runs on every push to `main`. If the version has no `vX.Y.Z` tag, it
publishes the wheels and sdist to PyPI, the crates to crates.io and `@bmsuisse/ferrosql` to npm (all
by trusted publishing, no stored token), then creates the tag and the GitHub release.

To release: set the version in `pyproject.toml`, `Cargo.toml` (`[workspace.package]` and the
`ferrosql-*` entries of `[workspace.dependencies]`), `crates/ferrosql-lineage/Cargo.toml`,
`crates/ferrosql-python/Cargo.toml`, `crates/ferrosql-node/package.json`,
`dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj`, `.claude-plugin/plugin.json`,
`.codex-plugin/plugin.json`, `.codex-plugin/mcp.json`, `mcp_config.json`, `plugin.json`, and the `uvx` lines in
`README.md`; run `cargo update --workspace` and `uv lock`; run `bun install && bun run build` in
`crates/ferrosql-node` and commit `native.js` (it names the version); add a `## X.Y.Z` section to
`CHANGELOG.md`; and merge.

A manual run with `dry_run` builds and checks everything and publishes nothing. A manual run without
it on `main` releases, like a push.

If a job fails, re-run the failed jobs: what is already on PyPI, crates.io or npm is skipped.

## Once, before the first release

- PyPI: the pending trusted publisher is project `ferrosql`, repository `bmsuisse/ferrosql`,
  workflow `workflow.yml`, environment `pypi`.
- GitHub: create the environments `pypi` and `crates-io`.
- crates.io cannot do a crate's first publish by trusted publishing. Publish 0.1.0 by hand from the
  commit that will be released, **before** it is pushed to `main`, with a token that may publish new
  crates:

  ```sh
  cargo login
  cargo publish --workspace --locked
  cargo logout
  ```

  crates.io limits how many new crates one account may create in a row (5, then one every 10
  minutes), and there are 9. After a "too many requests" error, wait and publish the rest with
  `-p`, in this order:
  `ferrosql-base`, `ferrosql-tokenizer`, `ferrosql-sql`, `ferrosql-optimizer`, `ferrosql-executor`,
  `ferrosql-analysis`, `ferrosql-core`, `ferrosql-macros`, `ferrosql`. Then revoke the token.
- Then, in each of the 9 crates' settings on crates.io, add a trusted publisher: repository
  `bmsuisse/ferrosql`, workflow `workflow.yml`, environment `crates-io`.

### npm, also before the first release

npm has no pending publishers: a package must exist before it can trust a workflow. There are six,
`@bmsuisse/ferrosql` and one per platform (`-linux-x64-gnu`, `-linux-arm64-gnu`, `-darwin-arm64`,
`-darwin-x64`, `-win32-x64-msvc`).

1. GitHub: create the environment `npm`, with the same required reviewers as `pypi`.
2. Publish the six as empty `0.0.0` placeholders:

   ```sh
   npm login
   tools/npm_first_publish.sh
   npm logout
   ```

3. On npmjs.com, in the settings of each of the six, add a trusted publisher: GitHub Actions,
   organization `bmsuisse`, repository `ferrosql`, workflow `workflow.yml`, environment `npm`.

Do all this **before** the binding is merged to `main`, or `publish-npm` and with it the GitHub
release fail (re-run the failed jobs afterwards).
