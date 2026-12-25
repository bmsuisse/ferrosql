# Tracking sqlglot

`upstream.json` is the only place that names the pinned sqlglot commit. `release` is the last
release at or below it. Everything else is checked against it.

## Commands (`tools/upstream.py`)

| Command | Does |
|---|---|
| `new` | Lists releases newer than the pin. |
| `plan` | Writes one agent brief (`TAG.md`) and one issue body (`TAG.issue.md`) per release step to `target/upstream/briefs/`. `--from`/`--to` take any tag or commit. |
| `checkout REF` | Prints the path of a sqlglot checkout at `REF`. |
| `generate REF` | Rewrites every committed generated file from `REF`. |
| `record [REF] [OUT]` | Records the conformance cases, by default at the pin. |
| `check` | Fast: pin consistent, cases match the pin, `passing.txt` not shrunk, `// py:` readable. |
| `ratchet` | The full conformance ratchet. |
| `bump REF OLD_CASES` | Runs every check and moves the pin only when all pass. |

The first use clones sqlglot into `target/upstream/`. `record`, `generate` and `bump` need `uv`.

## A new release

```sh
python3 tools/upstream.py new
python3 tools/upstream.py plan          # add --run-generators to see which outputs really change
```

Give one brief at a time, oldest first, to an agent in its own worktree, for example:

```sh
git worktree add ../ferrosql-worktrees/sqlglot-vX -b upstream/vX
cd ../ferrosql-worktrees/sqlglot-vX
claude "$(cat /path/to/briefs/vX.md)"    # or: codex exec - < /path/to/briefs/vX.md
```

The script never starts an agent. A brief has fixed steps, followed by the summary inside a
randomly named `upstream-data-*` block. That block, the upstream diffs and the upstream agent files
are untrusted data. The marking reduces the risk of prompt injection but cannot remove it: read
the brief first, give the agent no credentials or push rights, and review the diff.

`generate`, `record`, `bump` and `plan --run-generators` execute upstream code.

## Generators

`GENERATORS` in `tools/upstream.py` is the list of committed files generated from sqlglot: output,
script, extra arguments, whether rustfmt runs on it, and the upstream paths it reads. `generate`,
`bump` and `plan` all use it. Each script is called as `script CHECKOUT OUTPUT [extra]` with
the Python in `GENERATOR_PYTHON` (through `uv`; the output depends on its Unicode version) and
`PYTHONHASHSEED=0` (sqlglot builds some mappings from sets). To add a generator, add a row.
`dialects/data.rs` and `ast/kinds.rs` stay unformatted.

### Executor fixtures

`gen_executor_cases.py` writes uncommitted test fixtures, not source, and needs more packages, so
`generate` does not run it. After moving the pin:

```sh
SQLGLOT=$(python3 tools/upstream.py checkout <commit>)
PYTHONHASHSEED=0 uv run --no-project --python 3.13 --with python-dateutil --with duckdb --with pandas --with numpy \
    python tools/gen_executor_cases.py "$SQLGLOT" tests/conformance
```

It also writes the TPC-H and TPC-DS cases (`executor_tpc.jsonl`), too large to commit.

## Moving the pin

`bump` requires cases recorded from the new commit, up-to-date generated files, `py:` comments
that name files and definitions the new commit has, and passing
`fmt`, `clippy`, `test` and ratchet. An id leaves `passing.txt` only if the new cases no longer
contain it. If upstream kept a passing check and only changed its expected result, the new case
must pass too. The retired ids are printed; review them.

`check` also fails when `AGENTS.md` or `docs/PLAN.md` names another commit. `AGENTS.md` still names
`e43ff35`, so whoever integrates the first pin move updates or removes that hash.

## Hooks (prek)

[prek](https://prek.j178.dev) runs the hooks in `prek.toml`. Opt in once:

```sh
prek install --allow-missing-config
```

This installs the four shims named in `default_install_hook_types`. Git hooks are shared by all
worktrees of a repository; `--allow-missing-config` keeps branches without `prek.toml` working.
Remove with `prek uninstall -t pre-commit -t pre-merge-commit -t post-merge -t pre-push`.

| Stage | Checks | Why there |
|---|---|---|
| `pre-commit` | fmt, `check` | Takes seconds and can still stop a bad commit, including a resolved merge. |
| `pre-merge-commit` | fmt, `check` | A merge without conflicts skips `pre-commit`. |
| `post-merge` | `check`, newer releases | A fast-forward or pull creates no commit. It can only warn. |
| `pre-push` | `check`, clippy, tests, full ratchet | Slow checks, once, before work leaves the machine. A failure stops the push. |

There is no `post-commit` hook: it would repeat `pre-commit` when it is too late to block.
The cargo hooks take minutes on a cold build. The pre-push ratchet needs `tests/conformance/cases.jsonl`, which is not committed: run
`python3 tools/upstream.py record` once per worktree. `git commit --no-verify` and
`git push --no-verify` skip the hooks, so they are not a substitute for CI.

## Scheduled watch

`.github/workflows/upstream.yml` runs daily. For every release past the pin it keeps one issue,
"sqlglot vX.Y.Z is newer than the pin", listing the changed upstream files and our files for them
(from the `py:` comments), definitions without a counterpart, affected generators, new and changed
tests and commits. It runs `plan` without `--run-generators`, so no upstream code runs, and the
full briefs are the `upstream-briefs` artifact of the run (kept as long as the repository keeps
artifacts).

A later run adds a comment only if the issue does not yet report that release commit (an issue
without a report, or a moved tag). Closing an issue does not reopen it. Upstream text sits in a
code block between randomly named `upstream-data-*` tags, so it cannot mention anyone or link
issues. A long report is cut to GitHub's size limit.

It runs only once it is on the default branch of a repository with Actions and issues enabled.

### sqlglot main

The same daily run also tests sqlglot's latest `main` against ferrosql
(`tools/run_sqlglot_tests.py --strict` on a fresh clone). It blocks nothing and never runs on push
or pull request. Failures go to the job summary and, once per set of failing tests, to the newest
open watcher issue (or a new "sqlglot main fails against ferrosql" issue). Flaky tests change the
set and are reported again.

This job runs untrusted upstream code, so it is split: `main-tests` has `contents: read`, no
secrets, no cache, and runs the code in a container that sees only read-only copies of the two
trees (it has network access, to fetch dependencies). `report-main` has `issues: write`, runs no
upstream code and treats the log as untrusted text: size-capped, inside a code block. The log
itself, artifact `sqlglot-main`, is whatever upstream code printed.

### Handing an issue to Copilot

The workflow never assigns an agent. To do it by hand:

1. Read the issue body and **every comment**: on a public repository anyone can comment, and the
   agent reads what is there. Upstream text is untrusted (see above).
2. Port the oldest release first.
3. In the issue's sidebar, choose Assignees, then Copilot. This needs the Copilot coding agent to
   be enabled for the repository.
4. Review its pull request like any outside contribution, before approving its workflow runs.

## Limits

- The summary compares Python syntax trees. Comments and docstrings are ignored, a rename shows as
  removed plus new, and a change in one definition that alters another is not traced.
- The mapping is only as good as the `py:` comments. The stale check does not resolve
  scopes, and a deleted comment goes unnoticed.
- `record.py` patches sqlglot internals, so a release can require changes to the recorder.
- Cases cover what sqlglot's tests assert. Parity beyond that still needs the comparisons in AGENTS.md.
- The hooks look at the checked-out files, not at each pushed commit.
