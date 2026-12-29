use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use ferrosql_lineage::analyze::{analyze, analyze_with_dialect};
use serde_json::{Value, json};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ferrosql-lineage-hardening-{name}-{}-{stamp}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn write(&self, rel: &str, content: impl AsRef<[u8]>) {
        let full = self.0.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(full, content).expect("write file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct RunningServer {
    child: Child,
    addr: SocketAddr,
    token: String,
}

impl RunningServer {
    fn start(folder: &std::path::Path, extra_args: &[&str]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"));
        cmd.arg(folder).arg("--port").arg("0");
        cmd.args(extra_args);
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ferrosql-lineage server");

        let stdout = child.stdout.take().expect("capture stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut url = None;
        for _ in 0..10 {
            line.clear();
            let n = reader.read_line(&mut line).expect("read stdout");
            if n == 0 {
                break;
            }
            if let Some(rest) = line.trim().strip_prefix("listening on ") {
                url = Some(rest.to_owned());
                break;
            }
        }
        let url =
            url.unwrap_or_else(|| panic!("server did not print listening URL; last={line:?}"));
        let (addr_part, query_part) = url
            .strip_prefix("http://")
            .and_then(|s| s.split_once("/?token="))
            .unwrap_or_else(|| panic!("unexpected listening URL: {url}"));
        let addr: SocketAddr = addr_part.parse().expect("parse server addr");
        let token = query_part.to_owned();
        Self { child, addr, token }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send_raw(addr: SocketAddr, request: &str) -> (u16, HashMap<String, String>, String) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request.as_bytes()).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read response");
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    (status, headers, body.to_owned())
}

fn http_get(
    addr: SocketAddr,
    host: &str,
    path: &str,
    token_header: Option<&str>,
) -> (u16, HashMap<String, String>, String) {
    let auth = token_header
        .map(|t| format!("x-ferrosql-token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Connection: close\r\n\r\n");
    send_raw(addr, &req)
}

fn http_post(
    addr: SocketAddr,
    host: &str,
    path: &str,
    token_header: Option<&str>,
    body: &str,
) -> (u16, HashMap<String, String>, String) {
    let auth = token_header
        .map(|t| format!("x-ferrosql-token: {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    send_raw(addr, &req)
}

fn assert_security_headers(headers: &HashMap<String, String>) {
    assert_eq!(
        headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("x-frame-options").map(String::as_str),
        Some("DENY")
    );
    assert_eq!(
        headers.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    let csp = headers
        .get("content-security-policy")
        .expect("missing content-security-policy");
    assert!(csp.contains("default-src 'self'"), "csp={csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "csp={csp}");
}

#[test]
fn http_security_limits_health_and_reload() {
    let dir = TempDir::new("http-security");
    dir.write(
        "marts/orders.sql",
        "CREATE VIEW marts.orders AS SELECT id, amount FROM raw.orders",
    );
    let huge_sql = format!(
        "CREATE VIEW marts.huge AS SELECT 1 AS id -- {}",
        "x".repeat((1 << 20) + 1024)
    );
    dir.write("marts/huge.sql", &huge_sql);

    let srv = RunningServer::start(&dir.0, &[]);
    let local_host = format!("127.0.0.1:{}", srv.addr.port());
    let tok = srv.token.as_str();

    // Host-header DNS rebinding rejection (403) + security headers.
    let (st, headers, _) = http_get(srv.addr, "evil.example.com", "/api/health", Some(tok));
    assert_eq!(st, 403);
    assert_security_headers(&headers);

    // Missing and wrong token (403) + security headers.
    let (st, headers, _) = http_get(srv.addr, &local_host, "/api/health", None);
    assert_eq!(st, 403);
    assert_security_headers(&headers);

    let (st, headers, _) = http_get(srv.addr, &local_host, "/api/health", Some("wrong-token"));
    assert_eq!(st, 403);
    assert_security_headers(&headers);

    // Valid token via header.
    let (st, headers, body) = http_get(srv.addr, &local_host, "/api/health", Some(tok));
    assert_eq!(st, 200);
    assert_security_headers(&headers);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["files"], 2);
    assert!(health["tables"].as_u64().unwrap() >= 2);
    assert!(health["columns"].as_u64().unwrap() >= 2);
    assert_eq!(health["errors"], 0);

    // Valid token via query parameter.
    let (st, headers, body) = http_get(
        srv.addr,
        &local_host,
        &format!("/api/tables?token={tok}"),
        None,
    );
    assert_eq!(st, 200);
    assert_security_headers(&headers);
    let tables: Value = serde_json::from_str(&body).unwrap();
    assert!(tables.as_array().unwrap().len() >= 2);

    // Security headers on static response too.
    let (st, headers, _) = http_get(srv.addr, &local_host, "/", None);
    assert_eq!(st, 200);
    assert_security_headers(&headers);

    // Summary & impact carry coverage metadata.
    let (st, _, body) = http_get(srv.addr, &local_host, "/api/summary", Some(tok));
    assert_eq!(st, 200);
    let summary: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(summary["coverage"]["parse_errors"], 0);
    assert_eq!(summary["coverage"]["write_gaps"], 0);
    assert_eq!(summary["coverage"]["hook_files"], 0);
    assert_eq!(summary["coverage"]["complete"], true);

    // Clamped neighborhood & impact depth.
    let (st, _, body) = http_get(
        srv.addr,
        &local_host,
        "/api/neighborhood?id=marts.orders&up=9999&down=9999",
        Some(tok),
    );
    assert_eq!(st, 200);
    let hood: Value = serde_json::from_str(&body).unwrap();
    assert!(hood["tables"].as_array().unwrap().len() >= 2);

    let (st, _, body) = http_get(
        srv.addr,
        &local_host,
        "/api/impact?table=raw.orders&depth=9999",
        Some(tok),
    );
    assert_eq!(st, 200);
    let imp: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(imp["table"], "raw.orders");
    assert_eq!(imp["coverage"]["complete"], true);

    let (st, _, _) = http_get(
        srv.addr,
        &local_host,
        "/api/impact?table=raw.orders&depth=0",
        Some(tok),
    );
    assert_eq!(st, 200);

    // 413 on oversized POST body (> 256 KiB + 16 KiB DefaultBodyLimit).
    let oversized_body = format!(r#"{{"sql":"SELECT 1 -- {}"}}"#, "a".repeat(300 * 1024));
    let (st, headers, _) = http_post(
        srv.addr,
        &local_host,
        "/api/check",
        Some(tok),
        &oversized_body,
    );
    assert_eq!(st, 413);
    assert_security_headers(&headers);

    // 413 on oversized SQL file (> 1 MiB) in /api/sql.
    let (st, headers, _) = http_get(srv.addr, &local_host, "/api/sql?id=marts.huge", Some(tok));
    assert_eq!(st, 413);
    assert_security_headers(&headers);

    // Normal SQL file still works.
    let (st, _, body) = http_get(srv.addr, &local_host, "/api/sql?id=marts.orders", Some(tok));
    assert_eq!(st, 200);
    let sql_json: Value = serde_json::from_str(&body).unwrap();
    assert!(sql_json["sql"].as_str().unwrap().contains("raw.orders"));

    // Concurrent POST /api/reload + GET /api/tables.
    let mut handles = Vec::new();
    for i in 0..8 {
        let addr = srv.addr;
        let host = local_host.clone();
        let token = srv.token.clone();
        handles.push(thread::spawn(move || {
            if i % 2 == 0 {
                let (st, _, _) = http_post(addr, &host, "/api/reload", Some(&token), "");
                assert!(st == 200 || st == 409, "unexpected reload status: {st}");
            } else {
                let (st, _, body) = http_get(addr, &host, "/api/tables", Some(&token));
                assert_eq!(st, 200, "unexpected tables status: {st}, body={body}");
            }
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }
}

#[test]
fn resilience_cycles_malformed_utf8_broken_sql_and_symlinks() {
    let dir = TempDir::new("resilience");
    // Cyclic views: a -> b -> a.
    dir.write("views/a.sql", "CREATE VIEW s.a AS SELECT id FROM s.b");
    dir.write("views/b.sql", "CREATE VIEW s.b AS SELECT id FROM s.a");
    // Malformed UTF-8.
    dir.write("broken/bad_utf8.sql", [0xff, 0xfe, 0x80, 0x00]);
    // Broken SQL syntax.
    dir.write("broken/syntax.sql", "SELECT FROM WHERE (((");

    #[cfg(unix)]
    {
        let loop_dir = dir.0.join("loop_dir");
        fs::create_dir_all(&loop_dir).expect("create loop_dir");
        let _ = std::os::unix::fs::symlink(&dir.0, loop_dir.join("self_loop"));
        let _ = std::os::unix::fs::symlink(dir.0.join("views/a.sql"), dir.0.join("linked_a.sql"));
    }

    let (graph, summary) = analyze(&dir.0).expect("analyze must not crash");
    assert_eq!(summary.files, 4, "symlinks must be skipped");
    assert_eq!(summary.errors, 2);
    let cov = graph.coverage();
    assert_eq!(cov.parse_errors, 2);
    assert!(!cov.complete);

    // Tracing cyclic columns terminates cleanly.
    let trace_a = graph.trace("s.a", "id").expect("trace cyclic view");
    assert!(!trace_a.steps.is_empty());
    // Impact on cyclic table terminates cleanly.
    let imp_a = graph.impact("s.a", Some("id"), 32).expect("impact cyclic");
    assert!(!imp_a.coverage.complete);
}

#[test]
fn multi_dialect_folder_scans_and_cli_defaults() {
    let duck_dir = TempDir::new("duckdb");
    duck_dir.write(
        "marts/duck_model.sql",
        "CREATE TABLE marts.duck_model AS SELECT id, {'a': 1, 'b': 2} AS payload FROM raw.events",
    );
    let (duck_graph, duck_sum) =
        analyze_with_dialect(&duck_dir.0, "duckdb").expect("duckdb analyze");
    assert_eq!(duck_graph.dialect(), "duckdb");
    assert_eq!(duck_sum.errors, 0);

    let pg_dir = TempDir::new("postgres");
    pg_dir.write(
        "marts/pg_model.sql",
        "CREATE TABLE marts.pg_model AS SELECT id, name::text AS name_text FROM raw.users WHERE created_at >= NOW() - INTERVAL '7 days'",
    );
    let (pg_graph, pg_sum) = analyze_with_dialect(&pg_dir.0, "postgres").expect("postgres analyze");
    assert_eq!(pg_graph.dialect(), "postgres");
    assert_eq!(pg_sum.errors, 0);

    // Invalid dialect is rejected cleanly by library and CLI.
    assert!(analyze_with_dialect(&duck_dir.0, "no_such_dialect").is_err());
    let status = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg(&duck_dir.0)
        .arg("--dialect")
        .arg("no_such_dialect")
        .output()
        .expect("run invalid dialect");
    assert!(!status.status.success());

    // HTTP server uses --dialect as default for /api/check and /api/optimize.
    let srv = RunningServer::start(&pg_dir.0, &["--dialect", "postgres"]);
    let local_host = format!("127.0.0.1:{}", srv.addr.port());
    let (st, _, body) = http_post(
        srv.addr,
        &local_host,
        "/api/optimize",
        Some(&srv.token),
        r#"{"sql":"SELECT 1 + 2","pretty":false}"#,
    );
    assert_eq!(st, 200);
    let opt: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(opt["dialect"], "postgres");
}

fn mcp_send_recv(stdin: &mut impl Write, stdout: &mut impl BufRead, req: &Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    let n = stdout.read_line(&mut line).unwrap();
    assert!(n > 0, "unexpected EOF waiting for {req}");
    serde_json::from_str(&line).unwrap()
}

fn mcp_call(
    stdin: &mut impl Write,
    stdout: &mut impl BufRead,
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    let resp = mcp_send_recv(
        stdin,
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    );
    assert!(resp.get("error").is_none(), "protocol error: {resp}");
    let result = &resp["result"];
    assert_eq!(result["isError"], false, "tool error: {result}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.len() <= 64 * 1024, "MCP response exceeded 64 KiB cap");
    serde_json::from_str(text).unwrap()
}

#[test]
fn mcp_coverage_dialect_and_size_caps() {
    let dir = TempDir::new("mcp-coverage");
    let padding = "x".repeat(60 * 1024);
    dir.write(
        "marts/big.sql",
        format!(
            "CREATE VIEW marts.big AS SELECT id, name::text AS name_txt FROM raw.src -- {padding}"
        ),
    );
    // Add a hook file so coverage reports hook_files == 1 and complete == false.
    dir.write("setup.pre_run.sql", "DELETE FROM raw.src");

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .arg(&dir.0)
        .arg("--dialect")
        .arg("postgres")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    mcp_send_recv(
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
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let summary = mcp_call(&mut stdin, &mut stdout, 2, "summary", json!({}));
    assert_eq!(summary["coverage"]["hook_files"], 1);
    assert_eq!(summary["coverage"]["parse_errors"], 0);
    assert_eq!(summary["coverage"]["complete"], false);

    let impact = mcp_call(
        &mut stdin,
        &mut stdout,
        3,
        "impact",
        json!({ "table": "raw.src", "column": "id" }),
    );
    assert_eq!(impact["coverage"]["hook_files"], 1);
    assert_eq!(impact["coverage"]["complete"], false);

    // SQL tool truncates > 48 KiB SQL cleanly.
    let sql_res = mcp_call(
        &mut stdin,
        &mut stdout,
        4,
        "sql",
        json!({ "table": "marts.big" }),
    );
    assert_eq!(sql_res["truncated"], true);
    assert!(sql_res["sql"].as_str().unwrap().len() <= 48 * 1024);

    // Optimize defaults to the configured --dialect (postgres).
    let opt = mcp_call(
        &mut stdin,
        &mut stdout,
        5,
        "optimize",
        json!({ "sql": "SELECT 1 + 2" }),
    );
    assert_eq!(opt["dialect"], "postgres");

    drop(stdin);
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "mcp failed: {:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("dialect=postgres"), "stderr={stderr}");
}

#[test]
fn mcp_impact_pages_and_lists_failed_files_once() {
    let dir = TempDir::new("mcp-pages");
    dir.write("base/hub.sql", "select id, qty from raw.big");
    dir.write("base/broken.sql", "select from where (");
    for (file, name) in [("d1", "`itemId`"), ("d2", "`ItemID`")] {
        dir.write(
            &format!("dup/{file}.sql"),
            format!(
                "with c as (select struct(id as {name}) as s from raw.other where id > 100) \
                 select s from c"
            ),
        );
    }
    for i in 0..521 {
        dir.write(&format!("base/c{i:03}.sql"), "select id from hub");
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .arg(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    mcp_send_recv(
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
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    // the file which failed is listed once, not under each column
    let lineage = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "lineage",
        json!({ "table": "raw.big" }),
    );
    assert_eq!(lineage["used_by_unknown"].as_array().unwrap().len(), 1);
    assert_eq!(lineage["used_by_unknown"][0]["table"], "broken");
    for column in lineage["columns"].as_array().unwrap() {
        assert!(column.get("used_by_unknown").is_none(), "{column}");
    }

    // following next_offset reaches every table, whatever the size cap cuts
    let (mut offset, mut seen) = (0, std::collections::BTreeSet::new());
    for call in 3..20 {
        let page = mcp_call(
            &mut stdin,
            &mut stdout,
            call,
            "impact",
            json!({ "table": "hub", "column": "id", "offset": offset }),
        );
        assert_eq!(page["total_tables"], 521);
        for table in page["affected_tables"].as_array().unwrap() {
            seen.insert(table["id"].as_str().unwrap().to_owned());
        }
        let Some(next) = page["next_offset"].as_u64() else {
            break;
        };
        assert_eq!(page["truncated"], true);
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(seen.len(), 521);

    // quoted names match whatever their case, and are shown as the first file writes them
    let found = mcp_call(&mut stdin, &mut stdout, 30, "duplicates", json!({}));
    let groups = found["duplicates"].as_array().unwrap();
    assert!(
        groups
            .iter()
            .any(|g| g["files"] == 2 && g["sql"].as_str().unwrap().contains("`itemId`")),
        "{found}"
    );

    drop(stdin);
    drop(stdout);
    let _ = child.wait_with_output();
}

/// Follows `next_offset` to the end and gives what each page holds in `list`.
fn all_pages(
    call: &mut impl FnMut(&str, Value) -> Value,
    tool: &str,
    mut args: Value,
    list: &str,
    entry: impl Fn(&Value) -> String,
) -> Vec<String> {
    let (mut offset, mut seen) = (0, Vec::new());
    loop {
        args["offset"] = json!(offset);
        let page = call(tool, args.clone());
        // an empty list may be left out
        seen.extend(page[list].as_array().into_iter().flatten().map(&entry));
        let Some(next) = page["next_offset"].as_u64() else {
            return seen;
        };
        assert!(next > offset, "{tool} {list}: stuck at {offset}");
        offset = next;
    }
}

#[test]
fn mcp_every_cut_list_can_be_paged() {
    let dir = TempDir::new("mcp-all-pages");
    dir.write("base/hub.sql", "select id, qty from raw.big");
    for i in 0..600 {
        dir.write(
            &format!("base/c{i:03}.sql"),
            "select id from hub where qty > 0",
        );
    }
    for i in 0..60 {
        dir.write(&format!("bad/b{i:02}.sql"), "select from where (");
    }
    // 105 repeated subqueries, and one which 25 files hold
    for file in ["a", "b"] {
        let ctes: Vec<String> = (0..105)
            .map(|i| format!("c{i:03} as (select id from raw.dup{i:03} where id > 100)"))
            .collect();
        dir.write(
            &format!("dup/{file}.sql"),
            format!("with {} select 1 as one", ctes.join(", ")),
        );
    }
    for i in 0..25 {
        dir.write(
            &format!("many/m{i:02}.sql"),
            "with c as (select id, qty from raw.everywhere where id > 100) select id from c",
        );
    }
    let wide: Vec<String> = (0..1500)
        .map(|i| format!("1 as column_number_{i:04}"))
        .collect();
    dir.write("base/wide.sql", format!("select {}", wide.join(", ")));
    // longer than one `sql` answer, and cut inside a character
    let long = format!("select 1 as one -- {}", "é".repeat(60_000));
    dir.write("base/long.sql", &long);

    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosql-lineage"))
        .arg("mcp")
        .arg(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    mcp_send_recv(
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
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    let mut id = 1;
    let mut call = |tool: &str, args: Value| {
        id += 1;
        mcp_call(&mut stdin, &mut stdout, id, tool, args)
    };
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let once = |found: Vec<String>, count: usize| {
        assert_eq!(found.len(), count);
        let distinct: std::collections::BTreeSet<_> = found.into_iter().collect();
        assert_eq!(distinct.len(), count);
    };

    // tables, with and without filter
    let total = call("tables", json!({}))["total"].as_u64().unwrap() as usize;
    assert!(total > 600);
    for limit in [500, 7] {
        let found = all_pages(
            &mut call,
            "tables",
            json!({ "limit": limit }),
            "tables",
            |t| text(&t["id"]),
        );
        once(found, total);
    }
    let found = all_pages(
        &mut call,
        "tables",
        json!({ "filter": "bad" }),
        "tables",
        |t| text(&t["id"]),
    );
    once(found, 60);
    for offset in [total, total + 1000] {
        let end = call("tables", json!({ "offset": offset }));
        assert_eq!(end["total"], total);
        assert_eq!(end["returned"], 0);
        assert!(end.get("next_offset").is_none(), "{end}");
        assert_eq!(end["truncated"], true);
    }
    // a limit of nothing would never move on
    let first = call("tables", json!({ "limit": 0 }));
    assert_eq!(
        (&first["returned"], &first["next_offset"]),
        (&json!(1), &json!(1))
    );

    // search: every bucket
    let hit = |h: &Value| format!("{}:{}{}{}", h["id"], h["table"], h["column"], h["line"]);
    for (query, list, total) in [
        ("column_number_", "columns", 1500),
        ("base", "tables", 603),
        ("qty > 0", "sql", 600),
    ] {
        let args = json!({ "query": query, "limit": 100 });
        once(all_pages(&mut call, "search", args, list, hit), total);
    }
    // lists of one answer, long enough for the size cap to cut them all
    let args = json!({ "query": "c", "limit": 100 });
    for list in ["tables", "columns", "sql"] {
        let total = call("search", args.clone())[format!("total_{list}")]
            .as_u64()
            .unwrap() as usize;
        assert!(total > 100);
        once(
            all_pages(&mut call, "search", args.clone(), list, hit),
            total,
        );
    }

    // duplicates: every group, and every file of a group
    let total = call("duplicates", json!({}))["total"].as_u64().unwrap() as usize;
    assert_eq!(total, 106);
    let found = all_pages(&mut call, "duplicates", json!({}), "duplicates", |g| {
        text(&g["sql"])
    });
    once(found, total);
    let (mut skip, mut files) = (0, Vec::new());
    loop {
        let args = json!({ "limit": 1, "occurrence_offset": skip });
        let top = call("duplicates", args);
        let group = &top["duplicates"][0];
        assert_eq!(group["total_occurrences"], 25);
        assert_eq!(top["truncated"], true);
        let occurrences = group["occurrences"].as_array().unwrap();
        files.extend(occurrences.iter().map(|o| text(&o["file"])));
        let Some(next) = group["next_occurrence_offset"].as_u64() else {
            break;
        };
        skip = next;
    }
    once(files, 25);

    // summary: the files which failed
    let found = all_pages(&mut call, "summary", json!({}), "error_tables", |t| {
        text(&t["id"])
    });
    once(found, 60);

    // impact: what reads the column outside an output, and what may
    let args = json!({ "table": "hub", "column": "qty" });
    let first = call("impact", args.clone());
    assert_eq!(first["total_used_by"], 600);
    assert_eq!(first["total_used_by_unknown"], 60);
    for (list, key, total) in [
        ("used_by", "table", 600),
        ("used_by_unknown", "table", 60),
        ("affected_tables", "id", 600),
    ] {
        let found = all_pages(&mut call, "impact", args.clone(), list, |e| text(&e[key]));
        once(found, total);
    }

    // lineage: every column of a wide table
    let args = json!({ "table": "wide" });
    let found = all_pages(&mut call, "lineage", args, "columns", |c| text(&c["name"]));
    once(found, 1500);

    // sql: the whole file
    let (mut offset, mut text_read) = (0, String::new());
    loop {
        let page = call("sql", json!({ "table": "long", "offset": offset }));
        text_read.push_str(page["sql"].as_str().unwrap());
        let Some(next) = page["next_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        offset = next;
    }
    assert!(offset > 0);
    assert_eq!(text_read, long);
    let end = call("sql", json!({ "table": "long", "offset": long.len() + 9 }));
    assert_eq!((&end["sql"], end.get("next_offset")), (&json!(""), None));

    drop(stdin);
    drop(stdout);
    let _ = child.wait_with_output();
}
