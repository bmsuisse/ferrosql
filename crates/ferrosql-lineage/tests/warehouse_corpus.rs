//! End-to-end synthetic multi-file warehouse fixture exercising `ferrosql-lineage` and MCP.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use ferrosql::dialects::Dialect;
use ferrosql_lineage::analyze;
use serde_json::{Value, json};

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrosql-warehouse-{label}-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(root: &Path, rel: &str, contents: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
}

fn notebook(cells: &[&str]) -> String {
    let json_cells: Vec<Value> = cells
        .iter()
        .map(|src| json!({ "cell_type": "code", "source": [src] }))
        .collect();
    serde_json::to_string(&json!({ "cells": json_cells, "nbformat": 4 })).unwrap()
}

fn build_synthetic_warehouse(dir: &Path) {
    write_file(
        dir,
        "lineage.meta.toml",
        r#"
[_columns]
"staging.scd2_*" = ["__is_current", "__valid_from", "__valid_to"]

["raw.orders"]
rows = "2.5M"
size = "320MB"
owner = "data-platform"

["raw.customers"]
rows = "150K"
owner = "data-platform"

["raw.catalog_items"]
rows = "40K"
owner = "data-platform"
"#,
    );
    write_file(
        dir,
        "udfs/pricing.sql",
        "CREATE FUNCTION analytics.net_price(gross DOUBLE, discount DOUBLE) RETURNS DOUBLE \
         RETURN gross - COALESCE(discount, 0.0);\n\
         CREATE FUNCTION analytics.latest_tax_rate(region STRING) RETURNS DOUBLE \
         RETURN (SELECT MAX(rate) FROM raw.tax_rates r WHERE r.region = region);",
    );
    write_file(
        dir,
        "staging/scd2_customers.sql",
        "CREATE VIEW staging.scd2_customers AS SELECT id, region, tier FROM raw.customers",
    );
    write_file(
        dir,
        "staging/orders_enriched.sql",
        "CREATE VIEW staging.orders_enriched AS \
         SELECT \
           o.order_id, \
           o.customer_id, \
           o.item_id, \
           analytics.net_price(o.gross_amt, o.discount_amt) AS net_amt, \
           analytics.latest_tax_rate(c.region) AS tax_rate \
         FROM raw.orders o \
         JOIN staging.scd2_customers c ON o.customer_id = c.id \
         WHERE c.__is_current",
    );
    write_file(
        dir,
        "staging/temp_daily_rollup.sql",
        "CREATE TEMPORARY VIEW tmp_daily AS \
         SELECT order_id, net_amt FROM staging.orders_enriched;\n\
         CREATE VIEW staging.daily_sales AS \
         SELECT order_id, SUM(net_amt) AS total_net FROM tmp_daily GROUP BY order_id;",
    );
    write_file(
        dir,
        "marts/fact_revenue.sql",
        "CREATE VIEW marts.fact_revenue AS \
         WITH ranked AS ( \
           SELECT \
             e.order_id, \
             e.customer_id, \
             e.net_amt, \
             e.tax_rate, \
             ROW_NUMBER() OVER (PARTITION BY e.customer_id ORDER BY e.order_id DESC) AS rn \
           FROM staging.orders_enriched e \
         ) \
         SELECT \
           r.order_id, \
           r.customer_id, \
           r.net_amt, \
           r.tax_rate, \
           s.kind, \
           COUNT_IF(r.net_amt > 0) OVER (PARTITION BY r.customer_id) AS positive_orders \
         FROM ranked r \
         LATERAL VIEW STACK(2, 'net', r.net_amt, 'tax', r.tax_rate) s AS kind, metric_val \
         WHERE r.rn = 1",
    );
    write_file(
        dir,
        "meta/catalog_audit.sql",
        "CREATE VIEW tables AS SELECT 1 AS id;\n\
         CREATE VIEW meta.catalog_audit AS SELECT table_name FROM information_schema.tables;",
    );
    write_file(
        dir,
        "hooks/post_refresh.sql",
        "-- @hook: true\nSELECT COUNT(*) AS row_cnt FROM marts.fact_revenue",
    );
    let nb = notebook(&[
        "df = spark.sql(\"\"\"\n\
         SELECT fields.sql AS sql, r.order_id\n\
         FROM marts.fact_revenue r\n\
         JOIN raw.mail_templates fields ON r.customer_id = fields.id\n\
         \"\"\")",
        "spark.sql(\"CREATE TABLE IF NOT EXISTS IDENTIFIER({out_tbl}) (id STRING)\", out_tbl=out_tbl)",
        "if DeltaTable.isDeltaTable(spark, target_path):\n    pass",
    ]);
    write_file(dir, "notebooks/export_metrics.ipynb", &nb);
}

fn send_recv(stdin: &mut impl Write, stdout: &mut impl BufRead, msg: &Value) -> Value {
    let line = serde_json::to_string(msg).unwrap();
    writeln!(stdin, "{line}").unwrap();
    stdin.flush().unwrap();
    let mut reply = String::new();
    stdout.read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn call_tool(
    stdin: &mut impl Write,
    stdout: &mut impl BufRead,
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    let resp = send_recv(
        stdin,
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    );
    resp["result"].clone()
}

fn parse_tool_json(result: &Value) -> Value {
    let text = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[test]
fn synthetic_warehouse_corpus_end_to_end() {
    let dir = temp_dir("corpus");
    build_synthetic_warehouse(&dir);

    let (graph, _) = analyze::analyze_with_dialect(&dir, "databricks").unwrap();
    let coverage = graph.coverage();
    let summary = graph.codebase_summary();
    assert_eq!(
        coverage.parse_errors,
        0,
        "unexpected parse_errors: {}",
        serde_json::to_string(&summary).unwrap()
    );
    // Cell 1 (`fields.sql AS sql`, #63) and cell 3 (`isDeltaTable`, #37) produce no gaps;
    // cell 2 (`IDENTIFIER({out_tbl})`, #60) parses cleanly and only reports dynamic table naming.
    let gaps = graph.notebook_gaps();
    assert!(
        gaps.len() == 1 && gaps[0].cell == Some(2) && gaps[0].reason.contains("a string names"),
        "unexpected notebook_gaps: {gaps:?}"
    );
    assert!(
        summary.write_gaps.is_empty(),
        "unexpected write_gaps: {}",
        serde_json::to_string(&summary.write_gaps).unwrap()
    );

    // UDF taint stays scoped to tax_rate (#33), leaving order_id cleanly resolved.
    let clean_trace = graph.trace("marts.fact_revenue", "order_id").unwrap();
    assert!(
        clean_trace.steps[0].unresolved.is_empty(),
        "order_id should stay resolved: {:?}",
        clean_trace.steps[0].unresolved
    );
    let tainted_trace = graph.trace("staging.orders_enriched", "tax_rate").unwrap();
    assert!(
        !tainted_trace.steps[0].unresolved.is_empty(),
        "table-reading UDF column tax_rate should carry taint"
    );

    // Impact from raw.orders reaches enriched staging, revenue mart, and notebook consumer.
    let impact = graph.impact("raw.orders", None, 5).unwrap();
    let downstream: Vec<String> = impact
        .affected_tables
        .iter()
        .map(|t| t.id.clone())
        .collect();
    let consumer_files: Vec<String> = impact.used_by.iter().map(|u| u.file.clone()).collect();
    assert!(
        downstream
            .iter()
            .any(|t| t.eq_ignore_ascii_case("staging.orders_enriched")),
        "missing staging.orders_enriched in {downstream:?}"
    );
    assert!(
        downstream
            .iter()
            .any(|t| t.eq_ignore_ascii_case("marts.fact_revenue")),
        "missing marts.fact_revenue in {downstream:?}"
    );
    assert!(
        consumer_files
            .iter()
            .any(|f| f.contains("export_metrics.ipynb")),
        "missing notebook consumer in {consumer_files:?}"
    );

    // System table `information_schema.tables` does not collide with unqualified `tables` (#56).
    // Only the notebook cell with `IDENTIFIER({out_tbl})` may appear in `used_by_unknown`.
    let info_impact = graph.impact("information_schema.tables", None, 3).unwrap();
    assert!(
        info_impact
            .used_by_unknown
            .iter()
            .all(|u| u.file.contains("export_metrics.ipynb")),
        "unexpected used_by_unknown on information_schema.tables: {:?}",
        info_impact.used_by_unknown
    );

    // Check accepts framework columns from lineage.meta.toml and reports line/col on typos.
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let ok_diags = graph.check_sql(
        "SELECT c.id FROM staging.scd2_customers c WHERE c.__is_current AND c.__valid_from IS NOT NULL",
        &dialect,
    );
    assert!(ok_diags.is_empty(), "unexpected diagnostics: {ok_diags:?}");

    // Exercise MCP stdio end-to-end against the corpus.
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .arg(&dir)
        .args(["--dialect", "databricks"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    send_recv(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0.1.0" }
            }
        }),
    );

    let mcp_summary = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 2, "summary", json!({})));
    assert_eq!(mcp_summary["coverage"]["write_gaps"], 0, "{mcp_summary}");
    assert_eq!(mcp_summary["coverage"]["parse_errors"], 0, "{mcp_summary}");
    assert!(
        mcp_summary["by_layer"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["layer"] == "hooks"),
        "expected hooks layer in summary: {mcp_summary}"
    );

    let ok_opt = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        3,
        "optimize",
        json!({
            "sql": "SELECT c.id FROM staging.scd2_customers c WHERE c.__valid_to IS NULL",
            "dialect": "databricks"
        }),
    ));
    assert!(
        ok_opt["sql"].as_str().unwrap().contains("__valid_to"),
        "{ok_opt}"
    );

    let bad_opt = call_tool(
        &mut stdin,
        &mut stdout,
        4,
        "optimize",
        json!({
            "sql": "SELECT c.no_such_col FROM staging.scd2_customers c WHERE c.__valid_to IS NULL",
            "dialect": "databricks"
        }),
    );
    assert_eq!(bad_opt["isError"], true, "{bad_opt}");

    let bad_check = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        5,
        "check",
        json!({
            "sql": "SELECT\n  c.id,\n  c.bad_col\nFROM staging.scd2_customers c",
            "read": "databricks"
        }),
    ));
    assert_eq!(bad_check["ok"], false, "{bad_check}");
    assert_eq!(bad_check["diagnostics"][0]["line"], 3, "{bad_check}");
    assert_eq!(bad_check["diagnostics"][0]["col"], 5, "{bad_check}");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}
