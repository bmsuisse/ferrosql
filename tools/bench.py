# /// script
# requires-python = "==3.13.*"
# ///
"""Time ferrosql against compiled and pure sqlglot over sqlglot's 22 tpc-h queries.

    uv run tools/bench.py ../sqlglot --speedup       times faster, by operation, with the 99 tpc-ds
                                                     queries too: the table of the README
    uv run tools/bench.py ../sqlglot                 per-statement latency, throughput, memory
    uv run tools/bench.py ../sqlglot --instructions  CPU instructions per pass (needs valgrind)
    uv run tools/bench.py ../sqlglot --throughput    multi-core: threads, batches, awaitables,
                                                     and the result cache cold and warm

`--pgo` measures ferrosql as a profile-guided wheel (`maturin build --release --pgo`),
`--published 0.6.2` the wheel of that version from PyPI.

Each engine runs in a process and a venv of its own. Results go to stdout and, as JSON and
markdown, to target/bench/. `$VALGRIND` names the valgrind to use.
"""

import argparse
import asyncio
import gc
import importlib
import importlib.metadata
import json
import os
import pathlib
import platform
import re
import resource
import runpy
import shutil
import statistics
import subprocess
import sys
import threading
import time

from build import ROOT, build

# The yardstick. `[c]` brings the compiled modules; the two cannot share a venv.
ENGINES = {
    "ferrosql": None,
    "compiled": "sqlglot[c]==30.41.0",
    "pure": "sqlglot==30.41.0",
}

TASKS = (
    "parse duckdb",
    "parse databricks",
    "parse+walk duckdb",
    "duckdb->databricks",
    "databricks->duckdb",
    "optimize duckdb",
    "optimize databricks",
)

TABLES = {
    "lineitem": "l_orderkey:double l_partkey:double l_suppkey:double l_linenumber:double"
    " l_quantity:double l_extendedprice:double l_discount:double l_tax:double"
    " l_returnflag:string l_linestatus:string l_shipinstruct:string l_shipmode:string"
    " l_comment:string l_shipdate:date l_commitdate:date l_receiptdate:date",
    "orders": "o_orderkey:bigint o_custkey:bigint o_orderstatus:string o_totalprice:double"
    " o_orderdate:date o_orderpriority:string o_clerk:string o_shippriority:int o_comment:string",
    "customer": "c_custkey:bigint c_name:string c_address:string c_nationkey:bigint c_phone:string"
    " c_acctbal:double c_mktsegment:string c_comment:string",
    "part": "p_partkey:bigint p_name:string p_mfgr:string p_brand:string p_type:string p_size:int"
    " p_container:string p_retailprice:double p_comment:string",
    "partsupp": "ps_partkey:bigint ps_suppkey:bigint ps_availqty:int ps_supplycost:double"
    " ps_comment:string",
    "supplier": "s_suppkey:bigint s_name:string s_address:string s_nationkey:bigint s_phone:string"
    " s_acctbal:double s_comment:string",
    "nation": "n_nationkey:bigint n_name:string n_regionkey:bigint n_comment:string",
    "region": "r_regionkey:bigint r_name:string r_comment:string",
}


def table_schema():
    return {t: dict(c.split(":") for c in cols.split()) for t, cols in TABLES.items()}


def cases(name, checkout):
    """`{task: (function of one statement, the statements)}`."""
    m = importlib.import_module(name)
    optimize = importlib.import_module(name + ".optimizer").optimize
    text = (checkout / "tests/fixtures/optimizer/tpc-h/tpc-h.sql").read_text()
    duck = [
        "\n".join(line for line in s.strip().splitlines() if not line.startswith("--"))
        for s in text.split(";")
        if "SELECT" in s.upper()
    ]
    schema = table_schema()
    dbx = [m.transpile(s, read="duckdb", write="databricks")[0] for s in duck]

    def parse(dialect):
        return lambda s: m.parse_one(s, read=dialect)

    def walked(s):
        return sum(1 for _ in m.parse_one(s, read="duckdb").walk())

    def transpile(read, write):
        return lambda s: m.transpile(s, read=read, write=write)

    def optimized(dialect):
        return lambda s: optimize(
            m.parse_one(s, read=dialect), schema=schema, dialect=dialect
        ).sql(dialect)

    return {
        "parse duckdb": (parse("duckdb"), duck),
        "parse databricks": (parse("databricks"), dbx),
        "parse+walk duckdb": (walked, duck),
        "duckdb->databricks": (transpile("duckdb", "databricks"), duck),
        "databricks->duckdb": (transpile("databricks", "duckdb"), dbx),
        "optimize duckdb": (optimized("duckdb"), duck),
        "optimize databricks": (optimized("databricks"), dbx),
    }


def operations(name, checkout):
    """`{operation: calls}`, one query of tpc-h or tpc-ds and one dialect each."""
    m = importlib.import_module(name)
    optimize = importlib.import_module(name + ".optimizer").optimize
    lineage = importlib.import_module(name + ".lineage").lineage
    schemas = runpy.run_path(checkout / "tests/helpers.py")
    calls = {op: [] for op in ("tokenize", "parse", "generate", "transpile", "optimize", "lineage")}
    for suite, schema in (("tpc-h", "TPCH_SCHEMA"), ("tpc-ds", "TPCDS_SCHEMA")):
        text = (checkout / f"tests/fixtures/optimizer/{suite}/{suite}.sql").read_text()
        text = re.sub(r"(?m)^(--|#).*\n?", "", text)
        # each query is followed by its optimized form
        for duck in [s.strip() for s in text.split(";") if s.strip()][::2]:
            tree = m.parse_one(duck, read="duckdb")
            dbx = tree.sql("databricks")
            columns = [name for name in tree.named_selects if name != "*"][:1]
            args = {"schema": schemas[schema], "dialect": "duckdb"}
            calls["tokenize"].append(lambda s=duck: m.tokenize(s, read="duckdb"))
            calls["optimize"].append(lambda t=tree, a=args: optimize(t, **a))
            calls["lineage"] += [lambda c=c, s=duck, a=args: lineage(c, s, **a) for c in columns]
            for sql, read, write in ((duck, "duckdb", "databricks"), (dbx, "databricks", "duckdb")):
                calls["parse"].append(lambda s=sql, r=read: m.parse_one(s, read=r))
                calls["generate"].append(lambda t=tree, w=write: t.sql(w))
                calls["transpile"].append(
                    lambda s=sql, r=read, w=write: m.transpile(s, read=r, write=w)
                )
    return calls


def best(calls, passes):
    """Nanoseconds of the fastest of `passes` runs of each call."""
    found = [float("inf")] * len(calls)
    for _ in range(passes):
        for i, call in enumerate(calls):
            start = time.perf_counter_ns()
            call()
            found[i] = min(found[i], time.perf_counter_ns() - start)
    return found


def speedup(engines):
    """The geometric mean over all calls of how many times faster ferrosql is."""
    lines = ["| Operation | vs `sqlglot[c]` | vs `sqlglot` |", "|---|--:|--:|"]
    for op in engines["ferrosql"][0]:
        ns = {
            name: [min(call) for call in zip(*(r[op] for r in runs))]
            for name, runs in engines.items()
        }
        times = [
            statistics.geometric_mean(a / b for a, b in zip(ns[name], ns["ferrosql"], strict=True))
            for name in ("compiled", "pure")
        ]
        lines.append(f"| {op.capitalize()} | {times[0]:.0f}x | {times[1]:.0f}x |")
    return "\n".join(lines)


def one_pass(run, statements):
    for s in statements:
        run(s)


def latency(run, statements, iterations):
    """Percentiles over every call of every statement; the garbage collector stays on."""
    for _ in range(3):
        one_pass(run, statements)
    gc.collect()
    calls, passes = [], []
    for _ in range(iterations):
        total = 0
        for s in statements:
            start = time.perf_counter_ns()
            run(s)
            took = time.perf_counter_ns() - start
            calls.append(took / 1e6)
            total += took
        passes.append(total / 1e6)
    cuts = statistics.quantiles(calls, n=100)
    median = statistics.median(passes)
    return {
        "p50 ms": cuts[49],
        "p90 ms": cuts[89],
        "p99 ms": cuts[98],
        "pass ms": median,
        "statements/s": len(statements) / median * 1000,
    }


def rate(run, items, repeats=5):
    """Items per second of the fastest of `repeats` calls of `run`, which handles `items`."""
    best = float("inf")
    for _ in range(repeats):
        start = time.perf_counter()
        run()
        best = min(best, time.perf_counter() - start)
    return items / best


def threaded(run, items, threads):
    """`run` of every item, shared out to `threads` threads."""

    def work(start):
        for item in items[start::threads]:
            run(item)

    workers = [threading.Thread(target=work, args=(i,)) for i in range(threads)]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()


def gathered(make, items):
    async def run():
        await asyncio.gather(*map(make, items))

    asyncio.run(run())


def throughput(name, found):
    """Statements per second, by how the calls are made. Nothing here is cached."""
    cores = os.cpu_count()
    rows = {}
    for task in ("parse duckdb", "duckdb->databricks", "databricks->duckdb", "optimize duckdb"):
        run, statements = found[task]
        items = statements * 20
        ways = {"loop, one thread": lambda: one_pass(run, items)}
        for n in (4, cores):
            ways[f"{n} Python threads"] = lambda n=n: threaded(run, items, n)
        if name == "ferrosql":
            batch, awaitable = batched(task)
            ways[f"batch, {cores} cores"] = lambda: batch(items)
            ways["gather(asyncio.to_thread)"] = lambda: gathered(
                lambda s: asyncio.to_thread(run, s), items
            )
            ways["gather(native awaitable)"] = lambda: gathered(awaitable, items)
        for way, call in ways.items():
            rows[f"{task}, {way}"] = {"statements/s": rate(call, len(items))}
    return rows


def batched(task):
    """ferrosql's batch and native awaitable of a task of `cases`."""
    import ferrosql
    from ferrosql.optimizer import optimize

    schema = table_schema()
    if task.startswith("parse"):
        return (
            lambda items: ferrosql.parse_many(items, "duckdb"),
            lambda s: ferrosql.aparse_one(s, read="duckdb"),
        )
    if task.startswith("optimize"):

        async def awaitable(s):
            return (await ferrosql.aoptimize(s, schema, "duckdb")).sql("duckdb")

        def batch(items):
            trees = ferrosql.optimize_many(items, schema, "duckdb")
            return [tree.sql("duckdb") for tree in trees]

        return batch, awaitable
    read, write = task.split("->")
    return (
        lambda items: ferrosql.transpile_many(items, read, write),
        lambda s: ferrosql.atranspile(s, read, write),
    )


def cache(found):
    """Microseconds per statement: the plain function, a cache miss and a cache hit."""
    import ferrosql

    builders = {
        "duckdb->databricks": lambda n: ferrosql.Transpiler("duckdb", "databricks", cache=n),
        "databricks->duckdb": lambda n: ferrosql.Transpiler("databricks", "duckdb", cache=n),
        "optimize duckdb": lambda n: ferrosql.Optimizer(table_schema(), "duckdb", cache=n),
    }
    rows = {}
    for task, build_cache in builders.items():
        run, statements = found[task]
        method = "optimize" if task.startswith("optimize") else "transpile"
        warm = getattr(build_cache(1000), method)
        one_pass(warm, statements)

        def cold():
            one_pass(getattr(build_cache(1000), method), statements)

        for way, call in {
            "uncached": lambda: one_pass(run, statements),
            "cache cold (miss)": cold,
            "cache warm (hit)": lambda: one_pass(warm, statements),
        }.items():
            per_second = rate(call, len(statements), repeats=50)
            rows[f"{task}, {way}"] = {"us/statement": 1e6 / per_second}
    return rows


def tiny():
    """Microseconds per call of `transpile("SELECT 1")`, awaited one at a time."""
    import ferrosql

    async def await_each(make):
        for _ in range(1000):
            await make()

    ways = {
        "sync": lambda: [ferrosql.transpile("SELECT 1") for _ in range(1000)],
        "native awaitable": lambda: asyncio.run(
            await_each(lambda: ferrosql.atranspile("SELECT 1"))
        ),
        "asyncio.to_thread": lambda: asyncio.run(
            await_each(lambda: asyncio.to_thread(ferrosql.transpile, "SELECT 1"))
        ),
    }
    return {
        f"SELECT 1, {way}": {"us/statement": 1e6 / rate(call, 1000)} for way, call in ways.items()
    }


def child(args):
    """Runs in the engine's venv and prints one JSON object."""
    name = "ferrosql" if args.child == "ferrosql" else "sqlglot"
    if args.child == "compiled":
        importlib.import_module("sqlglot.parser")
        assert sys.modules["sqlglot.parser"].__file__.endswith(".so"), "sqlglot is not compiled"
    if args.speedup:
        found = {
            # the short ones need more runs to meet a quiet moment
            op: best(calls, 5 if op in ("optimize", "lineage") else 25)
            for op, calls in operations(name, args.checkout).items()
        }
        return print(json.dumps(found))
    found = cases(name, args.checkout)
    if args.passes is not None:  # under valgrind: one warm-up pass, then `passes`
        for _ in range(1 + args.passes):
            one_pass(*found[args.case])
        return
    if args.throughput:
        tasks = throughput(name, found)
        if name == "ferrosql":
            tasks |= cache(found) | tiny()
    else:
        tasks = {
            task: latency(run, statements, args.iterations)
            for task, (run, statements) in found.items()
        }
    version = importlib.metadata.version(name)
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024
    print(json.dumps({"version": version, "peak MB": peak, "tasks": tasks}))


def engine_python(name, pgo=False):
    if ENGINES[name] is None:
        python, env = build(release=True)
        if pgo:
            bin, wheels = pathlib.Path(python).parent, ROOT / "target" / "pgo-wheel"
            shutil.rmtree(wheels, ignore_errors=True)
            command = [bin / "maturin", "build", "-q", "--release", "--pgo", "-i", python]
            subprocess.run([*command, "-o", wheels], cwd=ROOT, env=env, check=True)
            install = [python, "-m", "pip", "install", "-q", "--force-reinstall", "--no-deps"]
            subprocess.run([*install, *wheels.glob("*.whl")], env=env, check=True)
        return python
    package = re.sub(r"[^\w.]+", "-", ENGINES[name])
    venv = ROOT / "target" / f"bench-{package}-{sys.version_info.major}.{sys.version_info.minor}"
    python = venv / "bin" / "python"
    if not python.exists():
        subprocess.run([sys.executable, "-m", "venv", venv], check=True)
        pip = [python, "-m", "pip", "install", "-q", ENGINES[name]]
        subprocess.run(pip, check=True)
    return python


def instructions(command):
    """M instructions of one warmed pass of each task: the difference between 3 passes and 1."""
    valgrind = os.environ.get("VALGRIND", "valgrind")
    tasks = {}
    for task in TASKS:
        counts = []
        for passes in (1, 3):
            run = subprocess.run(
                [valgrind, "--tool=cachegrind", "--cachegrind-out-file=/dev/null", *command]
                + ["--case", task, "--passes", str(passes)],
                env=os.environ | {"PYTHONHASHSEED": "0"},
                check=True,
                capture_output=True,
                text=True,
            )
            found = re.search(r"I\s+refs:\s+([\d,]+)", run.stderr)
            counts.append(int(found[1].replace(",", "")))
        tasks[task] = {"M instructions/pass": (counts[1] - counts[0]) / 2e6}
    return {"tasks": tasks}


def output(*command, cwd=ROOT):
    found = shutil.which(command[0]) or str(pathlib.Path.home() / ".cargo/bin" / command[0])
    try:
        run = subprocess.run(
            [found, *command[1:]], cwd=cwd, capture_output=True, text=True, check=True
        )
    except (OSError, subprocess.CalledProcessError):
        return "unknown"
    return run.stdout.strip()


def machine(checkout):
    cpu = platform.processor()
    cpuinfo = pathlib.Path("/proc/cpuinfo")
    if cpuinfo.exists():
        cpu = re.search(r"model name\s*:\s*(.*)", cpuinfo.read_text())[1]
    commit = output("git", "rev-parse", "--short", "HEAD")
    if output("git", "status", "--porcelain", "--untracked-files=no"):
        commit += " (dirty)"
    return {
        "date": time.strftime("%Y-%m-%d %H:%M"),
        "commit": commit,
        "sqlglot fixtures": output("git", "rev-parse", "--short", "HEAD", cwd=checkout),
        "cpu": cpu,
        "cores": os.cpu_count(),
        "load at start": round(os.getloadavg()[0], 1),
        "python": platform.python_version(),
        "rustc": output("rustc", "--version"),
    }


def markdown(report):
    engines = report["engines"]
    # the rows of each kind of column make one table
    tables = {}
    for engine, found in engines.items():
        for row, values in found["tasks"].items():
            table = tables.setdefault(tuple(values), {})
            table.setdefault(row, []).append((engine, values.values()))
    cell = lambda value: f"{value:.3g}" if value < 1000 else f"{value:.0f}"
    lines = [f"- {key}: {value}" for key, value in report["machine"].items()]
    for head, rows in tables.items():
        lines += ["", "| task | engine | " + " | ".join(head) + " |"]
        lines += ["|---|---|" + "--:|" * len(head)]
        for row, found in rows.items():
            lines += [f"| {row} | {e} | " + " | ".join(map(cell, v)) + " |" for e, v in found]
    peaks = [f"{e} {f['peak MB']:.0f}" for e, f in engines.items() if "peak MB" in f]
    if peaks:
        lines += ["", "Peak memory of the whole run (MB): " + ", ".join(peaks)]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("checkout", type=pathlib.Path, help="a sqlglot checkout, for its fixtures")
    parser.add_argument("--engines", default=",".join(ENGINES))
    parser.add_argument("--pgo", action="store_true", help="build ferrosql with PGO")
    parser.add_argument("--published", metavar="VERSION", help="measure this ferrosql from PyPI")
    parser.add_argument("--iterations", type=int, default=100, help="latency samples per statement")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--instructions", action="store_true")
    mode.add_argument("--throughput", action="store_true")
    mode.add_argument("--speedup", action="store_true")
    parser.add_argument("--child", help=argparse.SUPPRESS)
    parser.add_argument("--case", help=argparse.SUPPRESS)
    parser.add_argument("--passes", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.checkout = args.checkout.resolve()
    if args.child:
        return child(args)

    if args.published:
        ENGINES["ferrosql"] = f"ferrosql=={args.published}"
    if args.speedup:
        engines = {name: [] for name in ENGINES}
        pythons = {name: engine_python(name, args.pgo) for name in ENGINES}
        for _ in range(3):
            for name, python in pythons.items():
                command = [python, __file__, args.checkout, "--child", name, "--speedup"]
                run = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
                engines[name].append(json.loads(run.stdout))
        return print(speedup(engines))

    report = {"machine": machine(args.checkout), "engines": {}}
    built = "release, PGO" if args.pgo else "release"
    report["machine"]["ferrosql build"] = "PyPI" if args.published else built
    for name in args.engines.split(","):
        command = [engine_python(name, args.pgo), __file__, args.checkout, "--child", name]
        if args.instructions:
            report["engines"][name] = instructions(command)
        else:
            command += ["--iterations", str(args.iterations)] + ["--throughput"] * args.throughput
            run = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
            report["engines"][name] = json.loads(run.stdout)
    report["machine"]["load at end"] = round(os.getloadavg()[0], 1)

    mode = "instructions" if args.instructions else "throughput" if args.throughput else "latency"
    out = ROOT / "target" / "bench"
    out.mkdir(parents=True, exist_ok=True)
    (out / f"{mode}.json").write_text(json.dumps(report, indent=2) + "\n")
    (out / f"{mode}.md").write_text(markdown(report))
    print(markdown(report), end="")


if __name__ == "__main__":
    main()
