use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

fn send_recv(stdin: &mut impl Write, stdout: &mut impl BufRead, req: &Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    let n = stdout.read_line(&mut line).unwrap();
    assert!(n > 0, "unexpected EOF waiting for response to {req}");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line {line:?}: {e}"))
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
            "params": {
                "name": name,
                "arguments": arguments,
            }
        }),
    );
    assert!(resp.get("error").is_none(), "protocol error: {resp}");
    resp["result"].clone()
}

fn parse_tool_json(result: &Value) -> Value {
    assert_eq!(result["isError"], false, "unexpected tool error: {result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

fn has_endpoint(paths: &Value, table: &str) -> bool {
    paths
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p.as_array().unwrap().last().unwrap()["table"] == table)
}

#[test]
fn mcp_stdio_tools_end_to_end() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "ferrosql-lineage-mcp-test-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("staging")).unwrap();
    std::fs::create_dir_all(dir.join("marts")).unwrap();

    std::fs::write(
        dir.join("staging/stg_orders.sql"),
        "\
CREATE OR REPLACE VIEW staging.stg_orders AS
WITH raw_src AS (
  SELECT id, customer_id, amount, status FROM raw.orders
),
paid_orders AS (
  SELECT customer_id, SUM(amount) AS total_amount
  FROM raw_src
  WHERE status = 'paid'
  GROUP BY customer_id
)
SELECT customer_id, total_amount FROM paid_orders;
",
    )
    .unwrap();

    std::fs::write(
        dir.join("marts/customer_revenue.sql"),
        "\
CREATE OR REPLACE VIEW marts.customer_revenue AS
WITH raw_src AS (
  SELECT id, customer_id, amount, status FROM raw.orders
),
paid_copy AS (
  SELECT customer_id, SUM(amount) AS total_amount
  FROM raw_src
  WHERE status = 'paid'
  GROUP BY customer_id
)
SELECT
  s.customer_id,
  s.total_amount + p.total_amount AS combined_amount
FROM staging.stg_orders s
JOIN paid_copy p ON s.customer_id = p.customer_id;
",
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let init = send_recv(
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
    assert!(init["result"]["capabilities"]["tools"].is_object());

    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let listed = send_recv(
        &mut stdin,
        &mut stdout,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    );
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "check",
            "duplicates",
            "impact",
            "lineage",
            "optimize",
            "search",
            "sql",
            "summary",
            "tables",
            "trace",
            "transpile"
        ]
    );
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }

    let tables = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        3,
        "tables",
        json!({ "filter": "staging", "limit": 5 }),
    ));
    assert_eq!(tables["returned"], 1);
    assert_eq!(tables["tables"][0]["id"], "staging.stg_orders");

    let col_lineage = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        4,
        "lineage",
        json!({ "table": "staging.stg_orders", "column": "customer_id" }),
    ));
    assert!(has_endpoint(&col_lineage["upstream_paths"], "raw.orders"));
    assert!(has_endpoint(
        &col_lineage["downstream_paths"],
        "marts.customer_revenue"
    ));

    let unknown_table = call_tool(
        &mut stdin,
        &mut stdout,
        5,
        "lineage",
        json!({ "table": "does.not.exist" }),
    );
    assert_eq!(unknown_table["isError"], true);

    let unknown_col = call_tool(
        &mut stdin,
        &mut stdout,
        6,
        "lineage",
        json!({ "table": "staging.stg_orders", "column": "nope" }),
    );
    assert_eq!(unknown_col["isError"], true);

    let sql_res = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        7,
        "sql",
        json!({ "table": "staging.stg_orders" }),
    ));
    assert!(sql_res["sql"].as_str().unwrap().contains("paid_orders"));

    let sql_missing = call_tool(
        &mut stdin,
        &mut stdout,
        8,
        "sql",
        json!({ "table": "does.not.exist" }),
    );
    assert_eq!(sql_missing["isError"], true);

    let dups = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        9,
        "duplicates",
        json!({ "limit": 10 }),
    ));
    let groups = dups["duplicates"].as_array().unwrap();
    assert_eq!(
        groups.len(),
        1,
        "expected only non-trivial duplicate: {dups}"
    );
    assert_eq!(groups[0]["files"], 2);
    assert!(groups[0]["sql"].as_str().unwrap().contains("GROUP BY"));

    let check_bad = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        10,
        "check",
        json!({ "sql": "SELECT missing_col FROM staging.stg_orders" }),
    ));
    assert_eq!(check_bad["ok"], false);
    assert_eq!(check_bad["diagnostics"][0]["kind"], "unknown_column");

    let transpiled = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        11,
        "transpile",
        json!({ "sql": "SELECT `a` FROM t", "write": "postgres" }),
    ));
    assert_eq!(transpiled["statements"][0], r#"SELECT "a" FROM t"#);

    let bad_dialect = call_tool(
        &mut stdin,
        &mut stdout,
        12,
        "transpile",
        json!({ "sql": "SELECT 1", "write": "no_such_dialect" }),
    );
    assert_eq!(bad_dialect["isError"], true);

    let summary = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        13,
        "summary",
        json!({}),
    ));
    assert_eq!(summary["tables"], 3);
    assert_eq!(summary["errors"], 0);
    assert!(summary["edges"].as_u64().unwrap() >= 2);

    let impact = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        14,
        "impact",
        json!({ "table": "raw.orders", "column": "amount" }),
    ));
    assert!(
        impact["affected_tables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "marts.customer_revenue")
    );
    assert!(
        impact["affected_columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["table"] == "staging.stg_orders" && c["column"] == "total_amount")
    );

    let search = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        15,
        "search",
        json!({ "query": "paid_orders", "limit": 10 }),
    ));
    assert!(
        search["sql"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["table"] == "staging.stg_orders")
    );

    let optimized = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        16,
        "optimize",
        json!({ "sql": "SELECT customer_id FROM staging.stg_orders WHERE 1 = 1 AND 2 = 2" }),
    ));
    let opt_sql = optimized["sql"].as_str().unwrap();
    assert!(opt_sql.contains("stg_orders"), "opt_sql: {opt_sql}");
    assert!(!opt_sql.contains("1 = 1"), "opt_sql: {opt_sql}");

    let transpiled_read = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        17,
        "transpile",
        json!({ "sql": "SELECT TOP 5 a FROM t", "read": "tsql", "write": "postgres", "pretty": true }),
    ));
    assert!(
        transpiled_read["statements"][0]
            .as_str()
            .unwrap()
            .contains("LIMIT 5")
    );

    let check_duck = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        18,
        "check",
        json!({ "sql": "SELECT customer_id FROM staging.stg_orders", "read": "duckdb" }),
    ));
    assert_eq!(check_duck["ok"], true);

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        output.status.success(),
        "server failed: {:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ferrosql-lineage mcp:"), "stderr: {stderr}");
}
