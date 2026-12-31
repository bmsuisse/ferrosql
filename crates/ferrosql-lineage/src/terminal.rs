use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::api::AppState;

const INITIAL_COLS: u16 = 80;
const INITIAL_ROWS: u16 = 24;
const MAX_COLS: u16 = 500;
const MAX_ROWS: u16 = 200;

#[derive(Deserialize)]
#[serde(untagged)]
enum TextMsg {
    Resize {
        cols: u16,
        rows: u16,
    },
    /// Text to put at the prompt; it holds names from the scanned files.
    Ask {
        ask: String,
    },
}

enum PtyInput {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

struct SpawnedPty {
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

pub fn generate_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("failed to read OS random source: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn single_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut iter = headers.get_all(name).iter();
    let val = iter.next()?;
    iter.next().is_none().then_some(val)?.to_str().ok()
}

pub fn is_allowed_host(headers: &HeaderMap, port: u16) -> bool {
    single_header(headers, header::HOST).is_some_and(|host| is_allowed_host_value(host, port))
}

fn is_allowed_host_value(host: &str, port: u16) -> bool {
    let Some((name, port_str)) = host.rsplit_once(':') else {
        return false;
    };
    port_str == port.to_string() && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
}

fn is_allowed_origin(headers: &HeaderMap, port: u16) -> bool {
    let Some(origin) = single_header(headers, header::ORIGIN) else {
        return false;
    };
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    scheme.eq_ignore_ascii_case("http") && is_allowed_host_value(rest, port)
}

pub fn extract_single_token(query: Option<&str>) -> Option<&str> {
    let mut found = None;
    for pair in query?.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "token"
        {
            if found.is_some() {
                return None;
            }
            found = Some(v);
        }
    }
    found
}

pub fn valid_token(provided: Option<&str>, expected: &str) -> bool {
    let Some(provided) = provided else {
        return false;
    };
    if expected.is_empty() || provided.len() != expected.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in provided.bytes().zip(expected.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn text_input(text: &str) -> Option<PtyInput> {
    match serde_json::from_str(text).ok()? {
        TextMsg::Resize { cols, rows } => (cols > 0 && rows > 0).then(|| PtyInput::Resize {
            cols: cols.min(MAX_COLS),
            rows: rows.min(MAX_ROWS),
        }),
        // a control character could press Enter or end a bracketed paste
        TextMsg::Ask { ask } => Some(PtyInput::Data(
            ask.chars()
                .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
                .collect::<String>()
                .into_bytes(),
        )),
    }
}

pub async fn ws_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    if !state.terminal
        || !is_allowed_host(&headers, state.port)
        || !is_allowed_origin(&headers, state.port)
        || !valid_token(extract_single_token(uri.query()), &state.token)
    {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn close_with_msg(socket: &mut WebSocket, msg: impl Into<axum::body::Bytes>) {
    let _ = socket.send(Message::Binary(msg.into())).await;
    let _ = socket.send(Message::Close(None)).await;
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    static PTY_SLOTS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    let slots = Arc::clone(PTY_SLOTS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4))));
    let Ok(_permit) = slots.try_acquire_owned() else {
        let msg = b"\r\n\x1b[31mToo many active terminal sessions\x1b[0m\r\n";
        close_with_msg(&mut socket, msg.as_slice()).await;
        return;
    };
    let spawn_state = Arc::clone(&state);
    let spawned = tokio::task::spawn_blocking(move || {
        spawn_pty(
            &spawn_state.agent,
            &spawn_state.folder,
            &spawn_state.mcp_command,
        )
    })
    .await;

    let SpawnedPty {
        mut child,
        master,
        mut reader,
        mut writer,
    } = match spawned {
        Ok(Ok(pty)) => pty,
        Ok(Err(msg)) => {
            close_with_msg(&mut socket, msg.into_bytes()).await;
            return;
        }
        Err(err) => {
            let msg = format!("\r\n\x1b[31mFailed to spawn terminal task: {err}\x1b[0m\r\n");
            close_with_msg(&mut socket, msg.into_bytes()).await;
            return;
        }
    };

    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (in_tx, mut in_rx) = mpsc::channel::<PtyInput>(256);

    std::thread::spawn(move || {
        let mut buf = [0_u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    std::thread::spawn(move || {
        while let Some(msg) = in_rx.blocking_recv() {
            match msg {
                PtyInput::Data(data) => {
                    if writer.write_all(&data).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                PtyInput::Resize { cols, rows } => {
                    let _ = master.resize(PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    });
                }
            }
        }
    });

    let mut eof = false;
    loop {
        tokio::select! {
            data = out_rx.recv() => {
                match data {
                    Some(bytes) => {
                        if socket.send(Message::Binary(bytes.into())).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        eof = true;
                        break;
                    }
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        if in_tx.try_send(PtyInput::Data(bytes.to_vec())).is_err()
                            && in_tx.is_closed()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Some(input) = text_input(&text) {
                            let _ = in_tx.try_send(input);
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                }
            }
        }
    }

    drop(in_tx);
    drop(out_rx);

    let status = tokio::task::spawn_blocking(move || {
        let _ = child.kill();
        child.wait()
    })
    .await;

    if eof {
        if let Ok(Ok(exit)) = status {
            let msg = format!("\r\n\x1b[2m[{} exited: {exit}]\x1b[0m\r\n", state.agent);
            let _ = socket.send(Message::Binary(msg.into_bytes().into())).await;
        }
        let _ = socket.send(Message::Close(None)).await;
    }
}

fn spawn_pty(agent: &str, folder: &Path, mcp_command: &[String]) -> Result<SpawnedPty, String> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: INITIAL_ROWS,
            cols: INITIAL_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("\r\n\x1b[31mFailed to open PTY: {e}\x1b[0m\r\n"))?;

    let mut cmd = CommandBuilder::new(agent);
    if is_claude_agent(agent)
        && let Some(mcp_config) = claude_mcp_config(mcp_command, folder)
    {
        cmd.arg("--mcp-config");
        cmd.arg(mcp_config);
    }
    cmd.cwd(folder);
    cmd.env("TERM", "xterm-256color");

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format_spawn_error(agent, &e.to_string()))?;
    // Drop the slave handle so the reader observes EOF as soon as the child exits.
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("\r\n\x1b[31mFailed to clone PTY reader: {e}\x1b[0m\r\n"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("\r\n\x1b[31mFailed to take PTY writer: {e}\x1b[0m\r\n"))?;

    Ok(SpawnedPty {
        child,
        master: pair.master,
        reader,
        writer,
    })
}

fn is_claude_agent(agent: &str) -> bool {
    Path::new(agent)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("claude"))
}

/// `mcp_command` is how this process was started, up to the `mcp` subcommand.
fn claude_mcp_config(mcp_command: &[String], folder: &Path) -> Option<String> {
    let (command, args) = mcp_command.split_first()?;
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.extend(["mcp", folder.to_str()?]);
    let config = serde_json::json!({
        "mcpServers": {
            "ferrosql-lineage": {
                "command": command,
                "args": args,
                // the server starts in the scanned folder, which must not be on `sys.path`
                "env": { "PYTHONPATH": "" },
            }
        }
    });
    Some(config.to_string())
}

fn format_spawn_error(agent: &str, err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("no such file") || lower.contains("not found") {
        format!(
            "\r\n\x1b[31mAgent command not found: {agent}\x1b[0m\r\n\x1b[2mInstall it or restart with --agent <program>.\x1b[0m\r\n"
        )
    } else {
        format!("\r\n\x1b[31mFailed to start {agent}: {err}\x1b[0m\r\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{SocketAddr, TcpStream};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use axum::http::HeaderValue;
    use tokio::net::TcpListener;

    use crate::api::TOKEN_HEADER;
    use crate::{analyze, api};

    #[test]
    fn asked_text_cannot_press_keys() {
        let ask = r#"{"ask":"a.b\nrm x\r\u001b[201~\u009b\u2028\u0003 é"}"#;
        let Some(PtyInput::Data(data)) = text_input(ask) else {
            panic!("no input");
        };
        assert_eq!(String::from_utf8(data).unwrap(), "a.brm x[201~ é");
        let resize = text_input(r#"{"cols":9000,"rows":2}"#);
        assert!(matches!(
            resize,
            Some(PtyInput::Resize {
                cols: MAX_COLS,
                rows: 2
            })
        ));
    }

    #[test]
    fn mcp_server_is_the_command_that_started_the_app() {
        let command = ["/venv/bin/python", "-I", "-m", "ferrosql", "lineage"].map(str::to_owned);
        let config = claude_mcp_config(&command, Path::new("/sql")).unwrap();
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        let server = &config["mcpServers"]["ferrosql-lineage"];
        assert_eq!(server["command"], "/venv/bin/python");
        assert_eq!(
            server["args"],
            serde_json::json!(["-I", "-m", "ferrosql", "lineage", "mcp", "/sql"])
        );
    }

    fn make_headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn token_generation_and_validation() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(valid_token(Some(&a), &a));
        assert!(!valid_token(Some(&b), &a));
        assert!(!valid_token(None, &a));
        assert!(!valid_token(Some(""), ""));
        assert_eq!(extract_single_token(Some("token=abc")), Some("abc"));
        assert_eq!(extract_single_token(Some("foo=1&token=abc")), Some("abc"));
        assert_eq!(extract_single_token(Some("token=a&token=b")), None);
        assert_eq!(extract_single_token(Some("foo=1")), None);
    }

    #[test]
    fn host_and_origin_checks() {
        assert!(is_allowed_host(
            &make_headers(&[("host", "127.0.0.1:7878")]),
            7878,
        ));
        assert!(is_allowed_host(
            &make_headers(&[("host", "localhost:7878")]),
            7878,
        ));
        assert!(is_allowed_host(
            &make_headers(&[("host", "LOCALHOST:7878")]),
            7878,
        ));
        assert!(!is_allowed_host(&make_headers(&[]), 7878));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "127.0.0.1:7878"), ("host", "127.0.0.1:7878")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "evil.com:7878")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "127.0.0.1.evil.com:7878")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "localhost:7879")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "localhost")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "127.0.0.1:07878")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "0.0.0.0:7878")]),
            7878,
        ));
        assert!(!is_allowed_host(
            &make_headers(&[("host", "[::1]:7878")]),
            7878,
        ));

        assert!(is_allowed_origin(
            &make_headers(&[("origin", "http://127.0.0.1:7878")]),
            7878,
        ));
        assert!(is_allowed_origin(
            &make_headers(&[("origin", "http://localhost:7878")]),
            7878,
        ));
        assert!(is_allowed_origin(
            &make_headers(&[("origin", "HTTP://LOCALHOST:7878")]),
            7878,
        ));
        assert!(!is_allowed_origin(&make_headers(&[]), 7878));
        assert!(!is_allowed_origin(
            &make_headers(&[
                ("origin", "http://127.0.0.1:7878"),
                ("origin", "http://evil.com:7878"),
            ]),
            7878,
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "null")]),
            7878
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "https://127.0.0.1:7878")]),
            7878,
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "http://127.0.0.1:7878/")]),
            7878,
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "http://127.0.0.1:9999")]),
            7878,
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "http://evil.com:7878")]),
            7878,
        ));
        assert!(!is_allowed_origin(
            &make_headers(&[("origin", "http://user@localhost:7878")]),
            7878,
        ));
    }

    async fn send_raw(addr: SocketAddr, req: String) -> u16 {
        tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(req.as_bytes()).unwrap();
            let mut buf = [0_u8; 1024];
            let n = stream.read(&mut buf).unwrap();
            let resp = String::from_utf8_lossy(&buf[..n]);
            let status_line = resp.lines().next().unwrap();
            status_line
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap()
        })
        .await
        .unwrap()
    }

    fn ws_req(path: &str, host: &str, origin: Option<&str>) -> String {
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
        );
        if let Some(o) = origin {
            req.push_str(&format!("Origin: {o}\r\n"));
        }
        req.push_str("\r\n");
        req
    }

    fn get_req(path: &str, host: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
    }

    #[tokio::test]
    async fn api_and_ws_rejections() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ferrosql-lineage-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (graph, _) = analyze::analyze(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let token = generate_token().unwrap();
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let state = Arc::new(api::AppState {
            graph: Arc::new(graph),
            web_dir: None,
            folder: std::env::temp_dir(),
            terminal: true,
            agent: "__ferrosql_lineage_missing_agent__".to_owned(),
            mcp_command: Vec::new(),
            token: token.clone(),
            port,
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, api::router(state)).await;
        });

        let ok_host = format!("127.0.0.1:{port}");
        let local_host = format!("localhost:{port}");
        let ok_origin = format!("http://127.0.0.1:{port}");
        let local_origin = format!("http://localhost:{port}");
        let wrong_port = if port == 65535 { port - 1 } else { port + 1 };
        let evil_host = format!("evil.com:{port}");
        let evil_sub = format!("127.0.0.1.evil.com:{port}");
        let bad_port_host = format!("127.0.0.1:{wrong_port}");
        let evil_origin = format!("http://evil.com:{port}");
        let bad_port_origin = format!("http://127.0.0.1:{wrong_port}");
        let https_origin = format!("https://127.0.0.1:{port}");

        // Every API route wants the token.
        for path in [
            "/api/tables",
            "/api/graph",
            "/api/neighborhood?id=x",
            "/api/sql?id=x",
            "/api/trace?table=x&column=y",
        ] {
            let sep = if path.contains('?') { '&' } else { '?' };
            let with = format!("{path}{sep}token={token}");
            assert_eq!(send_raw(addr, get_req(path, &ok_host)).await, 403);
            let wrong = format!("{path}{sep}token=wrong");
            assert_eq!(send_raw(addr, get_req(&wrong, &ok_host)).await, 403);
            assert_ne!(send_raw(addr, get_req(&with, &ok_host)).await, 403);
            assert_eq!(send_raw(addr, get_req(&with, &evil_host)).await, 403);
            let header = get_req(path, &ok_host)
                .replace("\r\n\r\n", &format!("\r\n{TOKEN_HEADER}: {token}\r\n\r\n"));
            assert_ne!(send_raw(addr, header).await, 403);
        }
        let tables = format!("/api/tables?token={token}");
        assert_eq!(send_raw(addr, get_req(&tables, &local_host)).await, 200);
        assert_eq!(send_raw(addr, get_req(&tables, &evil_sub)).await, 403);
        assert_eq!(send_raw(addr, get_req(&tables, &bad_port_host)).await, 403);

        // WebSocket token, Origin, and Host guards.
        let valid_ws = format!("/api/ws?token={token}");
        let dup_ws = format!("/api/ws?token={token}&token=wrong");
        assert_eq!(
            send_raw(addr, ws_req("/api/ws", &ok_host, Some(&ok_origin))).await,
            403
        );
        assert_eq!(
            send_raw(
                addr,
                ws_req("/api/ws?token=wrong", &ok_host, Some(&ok_origin))
            )
            .await,
            403
        );
        assert_eq!(
            send_raw(addr, ws_req(&dup_ws, &ok_host, Some(&ok_origin))).await,
            403
        );
        assert_eq!(send_raw(addr, ws_req(&valid_ws, &ok_host, None)).await, 403);
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &ok_host, Some(&evil_origin))).await,
            403
        );
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &ok_host, Some(&bad_port_origin))).await,
            403
        );
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &ok_host, Some(&https_origin))).await,
            403
        );
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &ok_host, Some("null"))).await,
            403
        );
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &evil_host, Some(&ok_origin))).await,
            403
        );

        // Valid upgrade succeeds.
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &ok_host, Some(&ok_origin))).await,
            101
        );
        assert_eq!(
            send_raw(addr, ws_req(&valid_ws, &local_host, Some(&local_origin))).await,
            101
        );

        server.abort();

        // Without `--terminal` not even the right token starts one.
        let (off_graph, _) = analyze::analyze(Path::new("src")).unwrap();
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(api::AppState {
            graph: Arc::new(off_graph),
            web_dir: None,
            folder: std::env::temp_dir(),
            terminal: false,
            agent: "__ferrosql_lineage_missing_agent__".to_owned(),
            mcp_command: Vec::new(),
            token: token.clone(),
            port,
        });
        let off = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, api::router(state)).await;
        });
        let host = format!("127.0.0.1:{port}");
        let origin = format!("http://{host}");
        assert_eq!(
            send_raw(off, ws_req(&valid_ws, &host, Some(&origin))).await,
            403
        );
        server.abort();
    }
}
