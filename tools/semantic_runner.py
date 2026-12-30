"""Replay ledger cases on DuckDB in memory and one local Spark session.

    uv run --group semantics python tools/semantic_runner.py [FILE ...] [--update]

Each query runs in its source engine, and what ferrosql makes of it in the target engine. A case
fails when the outcome is not its status. `--update` writes what was seen back instead, so that a
diff can be reviewed. Spark stands in for Databricks: its evidence is called `spark-verified`.
"""

import os
import sys
import threading
import time
import warnings

import duckdb
import ferrosql
import semantics
from semantic_compare import Struct, difference


def spark_session():
    # Spark hands timestamps to Python in the process's zone.
    os.environ["TZ"] = "UTC"
    time.tzset()
    os.environ["SPARK_LOCAL_IP"] = "127.0.0.1"
    warnings.filterwarnings("ignore", module="pyspark")
    from pyspark.sql import SparkSession

    # The machine is shared: two cores and a small heap are enough for literal queries.
    builder = SparkSession.builder.master("local[2]").appName("ferrosql-semantics")
    for key, value in {
        "spark.driver.memory": "1g",
        "spark.driver.extraJavaOptions": "-Dlog4j2.level=off",
        "spark.driver.host": "127.0.0.1",
        "spark.driver.bindAddress": "127.0.0.1",
        "spark.ui.enabled": "false",
        "spark.sql.ansi.enabled": "true",
        # TIME, in preview in Spark as in Databricks
        "spark.sql.timeType.enabled": "true",
        "spark.sql.session.timeZone": "UTC",
        "spark.sql.shuffle.partitions": "1",
    }.items():
        builder = builder.config(key, value)
    spark = builder.getOrCreate()
    spark.sparkContext.setLogLevel("OFF")
    return spark


def duckdb_connection():
    """A sandbox: no files, no network, no extension downloads, and the SQL cannot change that."""
    connection = duckdb.connect(config={"memory_limit": "1GB", "threads": 1, "autoinstall_known_extensions": False})
    connection.execute("SET TimeZone = 'UTC'")
    connection.execute("SET enable_external_access = false")
    connection.execute("SET lock_configuration = true")
    return connection


TIMEOUT = 30
ENGINE = {"duckdb": "duckdb", "databricks": "spark-verified"}


def timed(run, cancel):
    """`("ok", rows)` or `("error", first line)`, cancelled after TIMEOUT seconds."""
    timer = threading.Timer(TIMEOUT, cancel)
    timer.start()
    try:
        return ("ok", run())
    except Exception as error:
        return ("error", str(error).strip().split("\n")[0][:200])
    finally:
        timer.cancel()


def from_duckdb(value, kind):
    """DuckDB gives a struct as a dict or tuple and a map as a dict: only its type tells them apart."""
    if value is None:
        return None
    name = kind.id
    if name in ("struct", "tuple"):
        fields = value.values() if isinstance(value, dict) else value
        return Struct(from_duckdb(item, child) for item, (_, child) in zip(fields, kind.children))
    if name in ("list", "array"):
        return [from_duckdb(item, kind.children[0][1]) for item in value]
    if name == "map":
        (_, key), (_, item) = kind.children
        return {from_duckdb(k, key): from_duckdb(v, item) for k, v in value.items()}
    return value


def from_spark(value):
    from pyspark.sql import Row

    if isinstance(value, Row):
        return Struct(map(from_spark, value))
    if isinstance(value, list):
        return [from_spark(item) for item in value]
    if isinstance(value, dict):
        return {from_spark(k): from_spark(v) for k, v in value.items()}
    return value


class Engines:
    """`run(dialect, sql)`; the Spark session starts on first use."""

    def __init__(self):
        self.duck, self._spark = duckdb_connection(), None
        self.duck_version = duckdb.__version__

    @property
    def spark(self):
        if self._spark is None:
            self._spark = spark_session()
        return self._spark

    def run(self, dialect, sql):
        if dialect == "duckdb":

            def query():
                relation = self.duck.sql(sql)
                if relation is None:
                    return []
                kinds = relation.types
                return [tuple(map(from_duckdb, row, kinds)) for row in relation.fetchall()]

            return timed(query, self.duck.interrupt)
        spark = self.spark
        return timed(
            lambda: [tuple(map(from_spark, row)) for row in spark.sql(sql).collect()],
            spark.sparkContext.cancelAllJobs,
        )

    def versions(self):
        return {"duckdb": duckdb.__version__, "databricks": self.spark.version}

    def evidence(self, direction):
        versions = self.versions()
        return [{"engine": ENGINE[d], "version": versions[d]} for d in sorted(set(direction.split("->")))]


def outcome(engines, case):
    """(status, reason) as the engines show it."""
    read, write = case["direction"].split("->")
    sql = case.get("fixture", "") + case["sql"]
    try:
        there = ferrosql.transpile(sql, read=read, write=write, unsupported_level=ferrosql.ErrorLevel.IGNORE)
    except Exception as error:
        return "refused", str(error).split("\n")[0][:200]
    source = engines.run(read, sql)
    if source[0] == "error":
        return "not-testable", f"source error: {source[1]}"
    target = engines.run(write, ";".join(there))
    why = difference(source, target, **case.get("compare", {}))
    return ("target-error" if target[0] == "error" else "known-different", why) if why else ("same", "")


def replay(engines, cases):
    """The cases that do not do what their status says, as (case, status seen, reason seen)."""
    failed = []
    for case in cases:
        if case["status"] == "not-testable":
            continue
        status, reason = outcome(engines, case)
        if status != case["status"]:
            failed.append((case, status, reason))
    return failed


def main():
    paths = [a for a in sys.argv[1:] if a != "--update"] or [semantics.LEDGER]
    engines, bad = Engines(), 0
    for path in paths:
        cases = semantics.load(path)
        if "--update" in sys.argv:
            for case in cases:
                status, reason = outcome(engines, case)
                # A reviewed reason stays while the outcome does.
                if status != case["status"] or status != "same" and not case.get("reason"):
                    case["status"], case["reason"] = status, reason
                if status == "same":
                    case.pop("reason", None)
                if status != "not-testable":
                    case["evidence"] = engines.evidence(case["direction"])
            semantics.dump(cases, path)
            continue
        failed = replay(engines, cases)
        for case, status, reason in failed:
            print(
                f"FAIL {case['id']} {case['direction']} {case['sql'][:120]}\n  {case['status']} -> {status}: {reason}"
            )
        print(f"{path}: {len(cases) - len(failed)}/{len(cases)} as recorded")
        bad += len(failed)
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
