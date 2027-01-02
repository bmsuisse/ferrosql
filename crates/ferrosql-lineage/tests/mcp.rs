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
            "reload",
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

fn temp_test_dir(prefix: &str) -> std::path::PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "ferrosql-lineage-{prefix}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn recv_msg(stdout: &mut impl BufRead) -> Value {
    let mut line = String::new();
    let n = stdout.read_line(&mut line).unwrap();
    assert!(n > 0, "unexpected EOF waiting for message");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line {line:?}: {e}"))
}

fn send_msg(stdin: &mut impl Write, msg: &Value) {
    writeln!(stdin, "{msg}").unwrap();
    stdin.flush().unwrap();
}

fn path_to_file_uri(path: &std::path::Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap();
    let raw = canon.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn reply_roots_list(stdin: &mut impl Write, stdout: &mut impl BufRead, dir: &std::path::Path) {
    let req = recv_msg(stdout);
    assert_eq!(req["method"], "roots/list", "expected roots/list: {req}");
    send_msg(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": req["id"],
            "result": {
                "roots": [{ "uri": path_to_file_uri(dir) }]
            }
        }),
    );
}

#[test]
fn mcp_roots_list_resolves_workspace_and_handles_changes() {
    let empty_dir = temp_test_dir("empty");
    let ws_a = temp_test_dir("ws-a");
    let ws_b = temp_test_dir("ws-b");
    std::fs::write(
        ws_a.join("alpha.sql"),
        "CREATE VIEW alpha AS SELECT 1 AS id",
    )
    .unwrap();
    std::fs::write(ws_b.join("beta.sql"), "CREATE VIEW beta AS SELECT 2 AS id").unwrap();

    for extra_arg in [None, Some(".")] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"));
        cmd.arg("mcp");
        if let Some(arg) = extra_arg {
            cmd.arg(arg);
        }
        let mut child = cmd
            .current_dir(&empty_dir)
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
                    "capabilities": { "roots": { "listChanged": true } },
                    "clientInfo": { "name": "test", "version": "0.1.0" }
                }
            }),
        );
        assert!(init["result"]["capabilities"]["tools"].is_object());

        send_msg(
            &mut stdin,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        );
        reply_roots_list(&mut stdin, &mut stdout, &ws_a);

        let tables_a = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 2, "tables", json!({})));
        assert_eq!(tables_a["total"], 1, "extra_arg={extra_arg:?}: {tables_a}");
        assert_eq!(tables_a["tables"][0]["id"], "alpha");

        send_msg(
            &mut stdin,
            &json!({ "jsonrpc": "2.0", "method": "notifications/roots/list_changed" }),
        );
        reply_roots_list(&mut stdin, &mut stdout, &ws_b);

        let tables_b = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 3, "tables", json!({})));
        assert_eq!(tables_b["total"], 1, "extra_arg={extra_arg:?}: {tables_b}");
        assert_eq!(tables_b["tables"][0]["id"], "beta");

        drop(stdin);
        drop(stdout);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "server failed (extra_arg={extra_arg:?}): {:?}",
            output.status
        );
    }

    let _ = std::fs::remove_dir_all(&empty_dir);
    let _ = std::fs::remove_dir_all(&ws_a);
    let _ = std::fs::remove_dir_all(&ws_b);
}

#[test]
fn mcp_auto_folder_falls_back_to_cwd_without_roots_capability() {
    let dir = temp_test_dir("cwd-fallback");
    std::fs::write(
        dir.join("orders.sql"),
        "CREATE VIEW orders AS SELECT 1 AS order_id",
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .current_dir(&dir)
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
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    let tables = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 2, "tables", json!({})));
    assert_eq!(tables["total"], 1);
    assert_eq!(tables["tables"][0]["id"], "orders");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}

#[test]
fn mcp_transpile_works_without_waiting_for_folder_scan() {
    let empty_dir = temp_test_dir("transpile-only");

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .current_dir(&empty_dir)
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
    let transpiled = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        2,
        "transpile",
        json!({ "sql": "SELECT `x` FROM t", "write": "postgres" }),
    ));
    assert_eq!(transpiled["statements"][0], r#"SELECT "x" FROM t"#);

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&empty_dir);
    assert!(output.status.success());
}

#[test]
fn mcp_reload_rescans_edits_and_refreshes_duplicates() {
    let dir = temp_test_dir("reload");
    let shared_cte = "\
WITH paid AS (
  SELECT customer_id, SUM(amount) AS total_amount
  FROM raw.orders
  WHERE status = 'paid'
  GROUP BY customer_id
)";
    std::fs::write(
        dir.join("first.sql"),
        format!(
            "CREATE VIEW marts.first AS\n{shared_cte}\nSELECT customer_id, total_amount FROM paid"
        ),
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
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    let initial_dups = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        2,
        "duplicates",
        json!({}),
    ));
    assert_eq!(initial_dups["total"], 0);

    std::fs::write(
        dir.join("first.sql"),
        format!(
            "CREATE VIEW marts.first AS\n{shared_cte}\nSELECT customer_id, total_amount, 1 AS extra_col FROM paid"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("second.sql"),
        format!("CREATE VIEW marts.second AS\n{shared_cte}\nSELECT customer_id FROM paid"),
    )
    .unwrap();

    let reloaded = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 3, "reload", json!({})));
    let expected_folder = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(reloaded["folder"], expected_folder.display().to_string());
    assert_eq!(reloaded["dialect"], "databricks");
    assert_eq!(reloaded["files"], 2);
    assert_eq!(reloaded["errors"], 0);
    assert_eq!(reloaded["tables"], 3);

    let tables = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 4, "tables", json!({})));
    assert_eq!(tables["total"], 3);

    let lineage = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        5,
        "lineage",
        json!({ "table": "marts.first", "column": "extra_col" }),
    ));
    assert_eq!(lineage["column"], "extra_col");

    let dups = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        6,
        "duplicates",
        json!({}),
    ));
    assert_eq!(dups["total"], 1, "expected refreshed duplicate: {dups}");

    let check = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        7,
        "check",
        json!({ "sql": "SELECT extra_col FROM marts.first" }),
    ));
    assert_eq!(check["ok"], true);

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}

#[test]
fn mcp_summary_write_gaps_hooks_sql_truncated_and_unknown_priority() {
    let dir = temp_test_dir("issues-31-36");
    std::fs::write(
        dir.join("a.sql"),
        "CREATE VIEW marts.target AS SELECT id FROM raw.src",
    )
    .unwrap();
    std::fs::write(
        dir.join("b.sql"),
        "INSERT INTO marts.target SELECT id FROM raw.src;\nCREATE VIEW marts.other AS SELECT id FROM raw.src",
    )
    .unwrap();
    std::fs::write(dir.join("setup.pre_run.sql"), "SELECT id FROM marts.target").unwrap();
    std::fs::write(dir.join("cleanup.post_run.sql"), "SELECT 1").unwrap();
    std::fs::write(
        dir.join("reader.ipynb"),
        serde_json::json!({
            "cells": [{"cell_type": "code", "source": "spark.table('marts.target')"}],
            "metadata": {},
            "nbformat": 4
        })
        .to_string(),
    )
    .unwrap();

    // Create > 64 global notebook gaps so table-specific entries would be buried without prioritization.
    for n in 0..3 {
        let cells: Vec<Value> = (0..30)
            .map(|i| {
                json!({
                    "cell_type": "code",
                    "source": format!("spark.sql(f'SELECT {n}_{i} FROM {{tbl_{n}_{i}}}')")
                })
            })
            .collect();
        std::fs::write(
            dir.join(format!("noisy_{n}.ipynb")),
            json!({ "cells": cells, "metadata": {}, "nbformat": 4 }).to_string(),
        )
        .unwrap();
    }

    // Create a duplicate CTE longer than 2048 bytes to verify sql_truncated: true.
    let long_cols: String = (0..120)
        .map(|i| format!("COALESCE(col_{i:03}, 'default_val_{i:03}') AS out_col_{i:03}"))
        .collect::<Vec<_>>()
        .join(", ");
    let long_cte =
        format!("WITH big_cte AS (SELECT {long_cols} FROM raw.wide WHERE status = 'active')");
    std::fs::write(
        dir.join("dup1.sql"),
        format!("CREATE VIEW marts.dup1 AS {long_cte} SELECT * FROM big_cte"),
    )
    .unwrap();
    std::fs::write(
        dir.join("dup2.sql"),
        format!("CREATE VIEW marts.dup2 AS {long_cte} SELECT * FROM big_cte"),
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
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    let summary = parse_tool_json(&call_tool(&mut stdin, &mut stdout, 2, "summary", json!({})));
    assert_eq!(summary["coverage"]["write_gaps"], 1, "{summary}");
    assert_eq!(summary["coverage"]["hook_files"], 2, "{summary}");
    assert_eq!(summary["write_gaps"].as_array().unwrap().len(), 1);
    assert_eq!(summary["write_gaps"][0]["table"], "marts.target");
    assert_eq!(summary["write_gaps"][0]["file"], "a.sql");
    assert_eq!(
        summary["hook_files"],
        json!(["cleanup.post_run.sql", "setup.pre_run.sql"])
    );

    let lineage = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        3,
        "lineage",
        json!({ "table": "marts.target", "column": "id" }),
    ));
    let unknown = lineage["used_by_unknown"].as_array().unwrap();
    assert!(
        unknown
            .iter()
            .take(5)
            .any(|u| u["file"] == "setup.pre_run.sql"),
        "table-specific hook should appear before global notebook gaps: {unknown:?}"
    );
    assert!(
        unknown.iter().take(5).any(|u| u["file"] == "reader.ipynb"),
        "table-specific notebook reader should appear before global notebook gaps: {unknown:?}"
    );

    let dups = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        4,
        "duplicates",
        json!({}),
    ));
    let groups = dups["duplicates"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{dups}");
    assert_eq!(groups[0]["sql_truncated"], true, "{dups}");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}

#[test]
fn mcp_optimize_mixed_depths_dotted_uri_and_star() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "ferrosql-lineage-mcp-opt-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("one_part.sql"),
        "CREATE VIEW raw_events AS SELECT 1 AS event_id, CURRENT_TIMESTAMP() AS ts;",
    )
    .unwrap();
    std::fs::write(
        dir.join("two_part.sql"),
        "CREATE VIEW transf.dim_article_image_url AS SELECT 1 AS article_id, 'u' AS url;",
    )
    .unwrap();
    std::fs::write(
        dir.join("three_part.sql"),
        "CREATE VIEW system.access.audit AS SELECT 1 AS audit_id, 'a' AS actor;",
    )
    .unwrap();
    std::fs::write(
        dir.join("uri.sql"),
        "CREATE VIEW marts.from_uri AS SELECT col_a FROM delta.`abfss://container@acct.dfs.core.windows.net/path`;",
    )
    .unwrap();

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
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    // #39: 1-part, 2-part, 3-part, and dotted URI tables all stay usable together.
    let two_part = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        2,
        "optimize",
        json!({ "sql": "select article_id from transf.dim_article_image_url", "dialect": "databricks" }),
    ));
    assert!(two_part["sql"].as_str().unwrap().contains("article_id"));

    let one_part = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        3,
        "optimize",
        json!({ "sql": "select event_id from raw_events", "dialect": "databricks" }),
    ));
    assert!(one_part["sql"].as_str().unwrap().contains("event_id"));

    let three_part = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        4,
        "optimize",
        json!({ "sql": "select audit_id from system.access.audit", "dialect": "databricks" }),
    ));
    assert!(three_part["sql"].as_str().unwrap().contains("audit_id"));

    let uri_part = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        8,
        "optimize",
        json!({ "sql": "select col_a from delta.`abfss://container@acct.dfs.core.windows.net/path`", "dialect": "databricks" }),
    ));
    assert!(uri_part["sql"].as_str().unwrap().contains("col_a"));

    // #41: SELECT * over an external table without a complete schema skips star-free-only passes.
    for (id, sql) in [
        (5, "select * from external_source_table"),
        (
            6,
            "select * from external_source_table where 1 = 1 and 2 = 2",
        ),
        (
            7,
            "with c as (select * from external_source_table) select * from c",
        ),
    ] {
        let star = parse_tool_json(&call_tool(
            &mut stdin,
            &mut stdout,
            id,
            "optimize",
            json!({ "sql": sql, "dialect": "databricks" }),
        ));
        assert!(
            star["sql"]
                .as_str()
                .unwrap()
                .contains("external_source_table"),
            "{sql} -> {star}"
        );
    }

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}

#[test]
fn mcp_optimize_open_source_schemas_and_framework_check() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrosql-mcp-53-55-{stamp}"));
    std::fs::create_dir_all(dir.join("core")).unwrap();
    std::fs::create_dir_all(dir.join("transf")).unwrap();
    std::fs::write(
        dir.join("core/dim_article.sql"),
        "CREATE VIEW core.dim_article AS SELECT o.id FROM raw.onetrade_stordr o",
    )
    .unwrap();
    std::fs::write(
        dir.join("transf/scd2_article.sql"),
        "CREATE VIEW transf.scd2_article AS SELECT 1 AS id",
    )
    .unwrap();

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

    // #53: External source table `raw.onetrade_stordr` only has observed column `id`;
    // optimize must treat it as an open schema so new/unobserved columns and SELECT * work.
    for (id, sql) in [
        (2, "SELECT some_new_col FROM raw.onetrade_stordr"),
        (
            3,
            "SELECT a.id FROM core.dim_article a JOIN raw.onetrade_stordr b ON a.id = b.some_new_col",
        ),
        (4, "SELECT * FROM raw.onetrade_stordr"),
    ] {
        let resp = call_tool(
            &mut stdin,
            &mut stdout,
            id,
            "optimize",
            json!({ "sql": sql, "dialect": "databricks" }),
        );
        let parsed = parse_tool_json(&resp);
        let out = parsed["sql"].as_str().unwrap();
        assert!(
            out.to_lowercase().contains("onetrade_stordr"),
            "{sql} -> {parsed}"
        );
        if id == 4 {
            assert!(out.contains('*'), "expected SELECT * preserved: {out}");
        } else {
            assert!(out.contains("some_new_col"), "{sql} -> {out}");
        }
    }

    // #55: MCP check ignores `__*` framework columns by default like CLI `check --names`,
    // while still reporting normal unknown columns.
    let ok_check = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        5,
        "check",
        json!({
            "sql": "SELECT art.id FROM transf.scd2_article art WHERE art.__is_current",
            "read": "databricks"
        }),
    ));
    assert_eq!(ok_check["ok"], true, "{ok_check}");
    assert_eq!(ok_check["diagnostics"], json!([]), "{ok_check}");

    let bad_check = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        6,
        "check",
        json!({
            "sql": "SELECT art.nope FROM transf.scd2_article art",
            "read": "databricks"
        }),
    ));
    assert_eq!(bad_check["ok"], false, "{bad_check}");
    assert_eq!(bad_check["diagnostics"][0]["kind"], "unknown_column");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}

#[test]
fn mcp_optimize_tolerates_framework_columns_and_check_reports_line_col() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrosql-mcp-59-{stamp}"));
    std::fs::create_dir_all(dir.join("staging")).unwrap();
    std::fs::write(
        dir.join("staging/dim_orders.sql"),
        "CREATE VIEW staging.dim_orders AS SELECT id, amount FROM raw.orders",
    )
    .unwrap();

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

    // #59: Unresolved `__*` framework columns on an internal SQL-defined table succeed in optimize.
    let ok_opt = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        2,
        "optimize",
        json!({
            "sql": "SELECT o.id FROM staging.dim_orders o WHERE o.__is_current AND o.__valid_to IS NULL",
            "dialect": "databricks"
        }),
    ));
    let out_sql = ok_opt["sql"].as_str().unwrap_or_default();
    assert!(out_sql.contains("__is_current"), "{ok_opt}");
    assert!(out_sql.contains("__valid_to"), "{ok_opt}");

    // Genuine typos must still fail even when paired with a framework column.
    let bad_opt = call_tool(
        &mut stdin,
        &mut stdout,
        3,
        "optimize",
        json!({
            "sql": "SELECT o.nonexistent_col FROM staging.dim_orders o WHERE o.__is_current",
            "dialect": "databricks"
        }),
    );
    assert_eq!(bad_opt["isError"], true, "{bad_opt}");

    // Companion UX note: check diagnostics include 1-indexed line and col alongside start/end.
    let check = parse_tool_json(&call_tool(
        &mut stdin,
        &mut stdout,
        4,
        "check",
        json!({
            "sql": "SELECT\n  o.id,\n  o.missing_col\nFROM staging.dim_orders o",
            "read": "databricks"
        }),
    ));
    assert_eq!(check["ok"], false, "{check}");
    let diag = &check["diagnostics"][0];
    assert_eq!(diag["kind"], "unknown_column", "{diag}");
    assert_eq!(diag["line"], 3, "{diag}");
    assert_eq!(diag["col"], 5, "{diag}");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(output.status.success());
}
