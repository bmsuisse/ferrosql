"""The two engines of the semantic harness: DuckDB in memory and one local Spark session."""

import os
import time
import warnings

import duckdb

# Spark hands timestamps to Python in the process's zone.
os.environ["TZ"] = "UTC"
time.tzset()
os.environ["SPARK_LOCAL_IP"] = "127.0.0.1"


def spark_session():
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
        "spark.sql.session.timeZone": "UTC",
        "spark.sql.shuffle.partitions": "1",
    }.items():
        builder = builder.config(key, value)
    spark = builder.getOrCreate()
    spark.sparkContext.setLogLevel("OFF")
    return spark


def duckdb_connection():
    """A sandbox: no files, no network, no extension downloads, and the SQL cannot change that."""
    connection = duckdb.connect(
        config={"memory_limit": "1GB", "threads": 2, "autoinstall_known_extensions": False}
    )
    connection.execute("SET TimeZone = 'UTC'")
    connection.execute("SET enable_external_access = false")
    connection.execute("SET lock_configuration = true")
    return connection
