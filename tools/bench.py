# /// script
# requires-python = "==3.13.*"
# ///
"""Time ferrosql against compiled and pure sqlglot over sqlglot's 22 tpc-h queries.

    uv run tools/bench.py ../sqlglot                 per-statement latency, throughput, memory
    uv run tools/bench.py ../sqlglot --instructions  CPU instructions per pass (needs valgrind)
    uv run tools/bench.py ../sqlglot --threads       throughput of 1..8 threads

Each engine runs in a process and a venv of its own. Results go to stdout and, as JSON and
markdown, to target/bench/. `$VALGRIND` names the valgrind to use.
"""

import argparse
import gc
import importlib
import importlib.metadata
import json
import os
import pathlib
import platform
import re
import resource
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
    schema = {t: dict(c.split(":") for c in cols.split()) for t, cols in TABLES.items()}
    dbx = [m.transpile(s, read="duckdb", write="databricks")[0] for s in duck]

    def parse(dialect):
        return lambda s: m.parse_one(s, read=dialect)

    def transpile(read, write):
        return lambda s: m.transpile(s, read=read, write=write)

    def optimized(dialect):
        return lambda s: optimize(
            m.parse_one(s, read=dialect), schema=schema, dialect=dialect
        ).sql(dialect)

    return {
        "parse duckdb": (parse("duckdb"), duck),
        "parse databricks": (parse("databricks"), dbx),
        "duckdb->databricks": (transpile("duckdb", "databricks"), duck),
        "databricks->duckdb": (transpile("databricks", "duckdb"), dbx),
        "optimize duckdb": (optimized("duckdb"), duck),
        "optimize databricks": (optimized("databricks"), dbx),
    }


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


def throughput(run, statements, threads, seconds=1.0):
    """Statements per second of `threads` threads."""
    done = [0] * threads
    end = time.perf_counter() + seconds

    def work(i):
        while time.perf_counter() < end:
            one_pass(run, statements)
            done[i] += len(statements)

    started = time.perf_counter()
    workers = [threading.Thread(target=work, args=(i,)) for i in range(threads)]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()
    return sum(done) / (time.perf_counter() - started)


def child(args):
    """Runs in the engine's venv and prints one JSON object."""
    name = "ferrosql" if args.child == "ferrosql" else "sqlglot"
    found = cases(name, args.checkout)
    if args.passes is not None:  # under valgrind: one warm-up pass, then `passes`
        for _ in range(1 + args.passes):
            one_pass(*found[args.case])
        return
    tasks = {}
    for task, (run, statements) in found.items():
        if args.threads:
            tasks[task] = {
                f"x{n} statements/s": max(throughput(run, statements, n) for _ in range(3))
                for n in (1, 2, 4, 8)
            }
        else:
            tasks[task] = latency(run, statements, args.iterations)
    version = importlib.metadata.version(name)
    if args.child == "compiled":
        assert sys.modules["sqlglot.parser"].__file__.endswith(".so"), "sqlglot is not compiled"
    peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024
    print(json.dumps({"version": version, "peak MB": peak, "tasks": tasks}))


def engine_python(name):
    if ENGINES[name] is None:
        return build(release=True)[0]
    venv = ROOT / "target" / f"bench-{name}-{sys.version_info.major}.{sys.version_info.minor}"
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
    rows = [
        [task, engine, *found["tasks"][task].values()]
        for task in TASKS
        for engine, found in report["engines"].items()
    ]
    head = ["task", "engine", *next(iter(report["engines"].values()))["tasks"][TASKS[0]]]
    cell = lambda value: f"{value:.3g}" if value < 1000 else f"{value:.0f}"
    lines = [f"- {key}: {value}" for key, value in report["machine"].items()]
    lines += ["", "| " + " | ".join(head) + " |", "|---|---|" + "--:|" * (len(head) - 2)]
    lines += [f"| {t} | {e} | " + " | ".join(map(cell, v)) + " |" for t, e, *v in rows]
    peaks = [f"{e} {f['peak MB']:.0f}" for e, f in report["engines"].items() if "peak MB" in f]
    if peaks:
        lines += ["", "Peak memory of the whole run (MB): " + ", ".join(peaks)]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("checkout", type=pathlib.Path, help="a sqlglot checkout, for its fixtures")
    parser.add_argument("--engines", default=",".join(ENGINES))
    parser.add_argument("--iterations", type=int, default=100, help="latency samples per statement")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--instructions", action="store_true")
    mode.add_argument("--threads", action="store_true")
    parser.add_argument("--child", help=argparse.SUPPRESS)
    parser.add_argument("--case", help=argparse.SUPPRESS)
    parser.add_argument("--passes", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.checkout = args.checkout.resolve()
    if args.child:
        return child(args)

    report = {"machine": machine(args.checkout), "engines": {}}
    for name in args.engines.split(","):
        command = [engine_python(name), __file__, args.checkout, "--child", name]
        if args.instructions:
            report["engines"][name] = instructions(command)
        else:
            command += ["--iterations", str(args.iterations)] + ["--threads"] * args.threads
            run = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
            report["engines"][name] = json.loads(run.stdout)
    report["machine"]["load at end"] = round(os.getloadavg()[0], 1)

    mode = "instructions" if args.instructions else "threads" if args.threads else "latency"
    out = ROOT / "target" / "bench"
    out.mkdir(parents=True, exist_ok=True)
    (out / f"{mode}.json").write_text(json.dumps(report, indent=2) + "\n")
    (out / f"{mode}.md").write_text(markdown(report))
    print(markdown(report), end="")


if __name__ == "__main__":
    main()
