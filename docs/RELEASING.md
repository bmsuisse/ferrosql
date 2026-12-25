# Releasing

`.github/workflows/workflow.yml` runs on every push to `main`. If the version has no `vX.Y.Z` tag, it
publishes the wheels and sdist to PyPI and the crates to crates.io (both by trusted publishing,
no stored token), then creates the tag and the GitHub release.

To release: set the version in `pyproject.toml` and `Cargo.toml` (`[workspace.package]` and the
`ferrosql-*` entries of `[workspace.dependencies]`), run `cargo update --workspace` and `uv lock`,
add a `## X.Y.Z` section to `CHANGELOG.md`, and merge.

A manual run with `dry_run` builds and checks everything and publishes nothing. A manual run without
it on `main` releases, like a push.

If a job fails, re-run the failed jobs: what is already on PyPI or crates.io is skipped.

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
  minutes), and there are 8. After a "too many requests" error, wait and publish the rest with
  `-p`, in this order:
  `ferrosql-base`, `ferrosql-tokenizer`, `ferrosql-sql`, `ferrosql-optimizer`, `ferrosql-executor`,
  `ferrosql-analysis`, `ferrosql-core`, `ferrosql`. Then revoke the token.
- Then, in each of the 8 crates' settings on crates.io, add a trusted publisher: repository
  `bmsuisse/ferrosql`, workflow `workflow.yml`, environment `crates-io`.
