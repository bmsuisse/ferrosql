use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ferrosql::dialects::Dialect;
use ferrosql::generator::GeneratorOptions;
use ferrosql::optimizer::schema::MappingSchema;
use ferrosql::optimizer::{Options as OptimizerOptions, optimize as run_optimize};
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::TableSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analyze::LineageGraph;
use crate::terminal;

const MAX_SQL_BODY_BYTES: usize = 256 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = MAX_SQL_BODY_BYTES + 16 * 1024;
const MAX_NEIGHBORHOOD_DEPTH: usize = 16;
const MAX_IMPACT_DEPTH: usize = 32;
const MAX_SEARCH_LIMIT: usize = 100;
const MAX_DIAG_SNIPPET_BYTES: usize = 200;
const CSP_HEADER: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' ws: wss:; base-uri 'self'; frame-ancestors 'none'";

struct GraphCache {
    graph: Arc<LineageGraph>,
    tables_json: OnceLock<Bytes>,
    graph_json: OnceLock<Bytes>,
    summary_json: OnceLock<Bytes>,
    schemas: OnceLock<Vec<(String, TableSchema)>>,
    opt_schemas: Mutex<BTreeMap<String, MappingSchema>>,
}

impl GraphCache {
    fn new(graph: Arc<LineageGraph>) -> Self {
        Self {
            graph,
            tables_json: OnceLock::new(),
            graph_json: OnceLock::new(),
            summary_json: OnceLock::new(),
            schemas: OnceLock::new(),
            opt_schemas: Mutex::new(BTreeMap::new()),
        }
    }
}

struct RouterState {
    app: Arc<AppState>,
    cache: RwLock<Arc<GraphCache>>,
    reload_lock: tokio::sync::Mutex<()>,
}

impl RouterState {
    fn current_cache(&self) -> Arc<GraphCache> {
        self.cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub struct AppState {
    pub graph: Arc<LineageGraph>,
    pub web_dir: Option<PathBuf>,
    pub folder: PathBuf,
    /// Whether `/api/ws` may start the agent.
    pub terminal: bool,
    pub agent: String,
    pub mcp_command: Vec<String>,
    pub token: String,
    pub port: u16,
}

#[derive(Deserialize)]
struct NeighborhoodQuery {
    id: String,
    #[serde(default = "default_up")]
    up: usize,
    #[serde(default = "default_down")]
    down: usize,
}

fn default_up() -> usize {
    2
}

fn default_down() -> usize {
    1
}

#[derive(Deserialize)]
struct SqlQuery {
    id: String,
}

#[derive(Deserialize)]
struct TraceQuery {
    table: String,
    column: String,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

fn default_search_limit() -> usize {
    25
}

#[derive(Deserialize)]
struct ImpactQuery {
    table: String,
    #[serde(default)]
    column: Option<String>,
    #[serde(default = "default_impact_depth")]
    depth: usize,
}

fn default_impact_depth() -> usize {
    16
}

#[derive(Deserialize)]
struct TranspileBody {
    sql: String,
    #[serde(default)]
    read: Option<String>,
    write: String,
    #[serde(default)]
    pretty: bool,
}

#[derive(Deserialize)]
struct CheckBody {
    sql: String,
    #[serde(default)]
    read: Option<String>,
}

#[derive(Deserialize)]
struct OptimizeBody {
    sql: String,
    #[serde(default)]
    dialect: Option<String>,
    #[serde(default = "default_pretty")]
    pretty: bool,
}

fn default_pretty() -> bool {
    true
}

#[derive(Serialize)]
struct CheckDiagJson {
    kind: &'static str,
    is_error: bool,
    start: usize,
    end: usize,
    snippet: String,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<String>,
}

#[derive(Serialize)]
struct SqlResponse {
    file: String,
    sql: String,
}

/// Carries the token of a request whose URL should not.
pub const TOKEN_HEADER: &str = "x-ferrosql-token";

pub fn router(state: Arc<AppState>) -> Router {
    let initial = Arc::new(GraphCache::new(state.graph.clone()));
    let rstate = Arc::new(RouterState {
        app: state,
        cache: RwLock::new(initial),
        reload_lock: tokio::sync::Mutex::new(()),
    });
    Router::new()
        .route("/api/health", get(health))
        .route("/api/tables", get(tables))
        .route("/api/graph", get(graph))
        .route("/api/neighborhood", get(neighborhood))
        .route("/api/sql", get(sql))
        .route("/api/trace", get(trace))
        .route("/api/search", get(search))
        .route("/api/impact", get(impact))
        .route("/api/summary", get(summary))
        .route("/api/transpile", post(transpile))
        .route("/api/check", post(check))
        .route("/api/optimize", post(optimize))
        .route("/api/reload", post(reload))
        .route("/api/ws", get(ws_route))
        .fallback(static_fallback)
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .layer(middleware::from_fn_with_state(rstate.clone(), host_guard))
        .with_state(rstate)
}

async fn ws_route(
    State(state): State<Arc<RouterState>>,
    headers: axum::http::HeaderMap,
    uri: Uri,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> Response {
    terminal::ws_handler(State(state.app.clone()), headers, uri, ws).await
}

fn with_security_headers(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP_HEADER),
    );
    resp
}

async fn host_guard(State(state): State<Arc<RouterState>>, req: Request, next: Next) -> Response {
    let app = &state.app;
    if !terminal::is_allowed_host(req.headers(), app.port) {
        return with_security_headers((StatusCode::FORBIDDEN, "forbidden").into_response());
    }
    let path = req.uri().path();
    if path == "/api" || path.starts_with("/api/") {
        let header = req.headers().get(TOKEN_HEADER);
        let provided = header
            .and_then(|v| v.to_str().ok())
            .or_else(|| terminal::extract_single_token(req.uri().query()));
        if !terminal::valid_token(provided, &app.token) {
            let error = "missing or wrong session token; open the URL printed at startup";
            return with_security_headers(
                (StatusCode::FORBIDDEN, Json(json!({ "error": error }))).into_response(),
            );
        }
    }
    with_security_headers(next.run(req).await)
}

async fn health(State(state): State<Arc<RouterState>>) -> Response {
    let cache = state.current_cache();
    let summary = cache.graph.codebase_summary();
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "files": cache.graph.file_count(),
        "tables": summary.tables,
        "columns": summary.columns,
        "unresolved": summary.unresolved,
        "errors": summary.errors,
    }))
    .into_response()
}

fn json_bytes_response(body: Bytes) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

async fn tables(State(state): State<Arc<RouterState>>) -> Response {
    let cache = state.current_cache();
    let body = cache.tables_json.get_or_init(|| {
        Bytes::from(serde_json::to_string(&cache.graph.summaries()).unwrap_or_default())
    });
    json_bytes_response(body.clone())
}

async fn graph(State(state): State<Arc<RouterState>>) -> Response {
    let cache = state.current_cache();
    let body = cache.graph_json.get_or_init(|| {
        Bytes::from(
            serde_json::to_string(&json!({
                "tables": cache.graph.summaries(),
                "edges": cache.graph.edges(),
                "terminal": state.app.terminal,
            }))
            .unwrap_or_default(),
        )
    });
    json_bytes_response(body.clone())
}

async fn neighborhood(
    State(state): State<Arc<RouterState>>,
    Query(q): Query<NeighborhoodQuery>,
) -> Response {
    let cache = state.current_cache();
    let up = q.up.min(MAX_NEIGHBORHOOD_DEPTH);
    let down = q.down.min(MAX_NEIGHBORHOOD_DEPTH);
    match cache.graph.neighborhood(&q.id, up, down) {
        Some(n) => Json(n).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "table not found" })),
        )
            .into_response(),
    }
}

async fn sql(State(state): State<Arc<RouterState>>, Query(q): Query<SqlQuery>) -> Response {
    let cache = state.current_cache();
    let Some((rel, abs)) = cache.graph.sql_file(&q.id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "sql file not found" })),
        )
            .into_response();
    };
    let rel = rel.to_owned();
    let abs = abs.to_path_buf();
    match tokio::fs::metadata(&abs).await {
        Ok(meta) if meta.len() > crate::trace::MAX_FILE_BYTES => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "SQL file exceeds 1 MiB limit" })),
            )
                .into_response();
        }
        Ok(_) => {}
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    }
    match tokio::fs::read_to_string(abs).await {
        Ok(text) => Json(SqlResponse {
            file: rel,
            sql: text,
        })
        .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn trace(State(state): State<Arc<RouterState>>, Query(q): Query<TraceQuery>) -> Response {
    let cache = state.current_cache();
    let res = tokio::task::spawn_blocking(move || cache.graph.trace(&q.table, &q.column)).await;
    match res {
        Ok(Ok(t)) => Json(t).into_response(),
        Ok(Err(err)) => {
            let status = match err {
                crate::trace::TraceError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::NOT_FOUND,
            };
            (status, Json(json!({ "error": err.to_string() }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn search(State(state): State<Arc<RouterState>>, Query(q): Query<SearchQuery>) -> Response {
    let cache = state.current_cache();
    let limit = q.limit.clamp(1, MAX_SEARCH_LIMIT);
    let res = tokio::task::spawn_blocking(move || cache.graph.search(&q.q, limit)).await;
    match res {
        Ok(found) => Json(found).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn impact(State(state): State<Arc<RouterState>>, Query(q): Query<ImpactQuery>) -> Response {
    let cache = state.current_cache();
    let depth = q.depth.clamp(1, MAX_IMPACT_DEPTH);
    let res = tokio::task::spawn_blocking(move || {
        cache.graph.impact(&q.table, q.column.as_deref(), depth)
    })
    .await;
    match res {
        Ok(Some(found)) => Json(found).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "table or column not found" })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn summary(State(state): State<Arc<RouterState>>) -> Response {
    let cache = state.current_cache();
    let body = cache.summary_json.get_or_init(|| {
        Bytes::from(serde_json::to_string(&cache.graph.codebase_summary()).unwrap_or_default())
    });
    json_bytes_response(body.clone())
}

async fn transpile(
    State(state): State<Arc<RouterState>>,
    Json(body): Json<TranspileBody>,
) -> Response {
    if body.sql.len() > MAX_SQL_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "SQL body exceeds 256 KB limit" })),
        )
            .into_response();
    }
    let cache = state.current_cache();
    let read = body
        .read
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cache.graph.dialect())
        .to_owned();
    let write = body.write.trim().to_owned();
    let pretty = body.pretty;
    let sql = body.sql;
    let read_out = read.clone();
    let write_out = write.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut gen_opts = GeneratorOptions::default();
        gen_opts.pretty = pretty;
        catch_unwind(AssertUnwindSafe(|| {
            ferrosql::transpile(&sql, &read, &write, ParserOptions::default(), gen_opts)
        }))
    })
    .await;
    match res {
        Ok(Ok(Ok(statements))) => Json(json!({
            "read": read_out,
            "write": write_out,
            "statements": statements,
        }))
        .into_response(),
        Ok(Ok(Err(err))) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal error while transpiling SQL" })),
        )
            .into_response(),
    }
}

async fn check(State(state): State<Arc<RouterState>>, Json(body): Json<CheckBody>) -> Response {
    if body.sql.len() > MAX_SQL_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "SQL body exceeds 256 KB limit" })),
        )
            .into_response();
    }
    let cache = state.current_cache();
    let read = body
        .read
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cache.graph.dialect())
        .to_owned();
    let sql = body.sql;
    let res = tokio::task::spawn_blocking(move || {
        let dialect = Dialect::get_or_raise(&read).map_err(|e| e.to_string())?;
        let found = catch_unwind(AssertUnwindSafe(|| {
            cache.graph.check_sql(&sql, &dialect, &read)
        }))
        .map_err(|_| "internal error while checking SQL".to_owned())?;
        let diagnostics: Vec<CheckDiagJson> = found
            .into_iter()
            .map(|d| {
                let raw = sql.get(d.span.clone()).unwrap_or("");
                let (snippet, _) = crate::mcp::truncate_utf8(raw, MAX_DIAG_SNIPPET_BYTES);
                CheckDiagJson {
                    kind: d.kind.as_str(),
                    is_error: d.is_error(),
                    start: d.span.start,
                    end: d.span.end,
                    snippet: snippet.to_owned(),
                    message: d.message,
                    suggestions: d.suggestions,
                }
            })
            .collect();
        let ok = diagnostics.iter().all(|d| !d.is_error);
        Ok::<_, String>((ok, diagnostics))
    })
    .await;
    match res {
        Ok(Ok((ok, diagnostics))) => Json(json!({
            "ok": ok,
            "diagnostics": diagnostics,
        }))
        .into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn optimize(
    State(state): State<Arc<RouterState>>,
    Json(body): Json<OptimizeBody>,
) -> Response {
    if body.sql.len() > MAX_SQL_BODY_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "SQL body exceeds 256 KB limit" })),
        )
            .into_response();
    }
    let cache = state.current_cache();
    let dialect_name = body
        .dialect
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cache.graph.dialect())
        .to_owned();
    let pretty = body.pretty;
    let sql = body.sql;
    let dialect_out = dialect_name.clone();
    let res = tokio::task::spawn_blocking(move || {
        let found = catch_unwind(AssertUnwindSafe(|| {
            let dialect = Dialect::get_or_raise(&dialect_name)?;
            let mut schema = {
                let guard = cache
                    .opt_schemas
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.get(&dialect_name).cloned()
            };
            let mut schema = match schema.take() {
                Some(existing) => existing,
                None => {
                    let schemas = cache.schemas.get_or_init(|| cache.graph.schemas());
                    let built = crate::mcp::build_mapping_schema(schemas, dialect.clone())?;
                    let mut guard = cache
                        .opt_schemas
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard
                        .entry(dialect_name.clone())
                        .or_insert_with(|| built)
                        .clone()
                }
            };
            let (mut ast, root) = dialect.parse_one(&sql, ParserOptions::default())?;
            let root = run_optimize(
                &mut ast,
                root,
                &dialect,
                &mut schema,
                OptimizerOptions::default(),
            )?;
            let mut gen_opts = GeneratorOptions::default();
            gen_opts.pretty = pretty;
            dialect.generate_in_place(&mut ast, root, gen_opts)
        }));
        match found {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(err)) => Err(err.to_string()),
            Err(_) => Err("internal error while optimizing SQL".to_owned()),
        }
    })
    .await;
    match res {
        Ok(Ok(sql)) => Json(json!({
            "dialect": dialect_out,
            "sql": sql,
        }))
        .into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn reload(State(state): State<Arc<RouterState>>) -> Response {
    let Ok(_guard) = state.reload_lock.try_lock() else {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "reload already in progress" })),
        )
            .into_response();
    };
    let folder = state.app.folder.clone();
    let dialect = state.current_cache().graph.dialect().to_owned();
    let res = tokio::task::spawn_blocking(move || {
        crate::analyze::analyze_with_dialect(&folder, &dialect)
    })
    .await;
    match res {
        Ok(Ok((new_graph, summary))) => {
            let next = Arc::new(GraphCache::new(Arc::new(new_graph)));
            *state.cache.write().unwrap_or_else(PoisonError::into_inner) = next;
            Json(json!({
                "files": summary.files,
                "tables": summary.tables,
                "columns": summary.columns,
                "unresolved": summary.unresolved,
                "errors": summary.errors,
                "seconds": summary.seconds,
            }))
            .into_response()
        }
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

const INDEX_HTML: &str = include_str!("../web/dist/index.html");
const APP_JS: &str = include_str!("../web/dist/app.js");
const APP_CSS: &str = include_str!("../web/dist/app.css");

async fn static_fallback(State(state): State<Arc<RouterState>>, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response();
    }
    let Some(web_dir) = state.app.web_dir.as_deref() else {
        return serve_embedded(path);
    };
    let rel = path.trim_start_matches('/');
    let rel_path = Path::new(rel);
    if !rel_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let candidate = if rel.is_empty() {
        web_dir.join("index.html")
    } else {
        web_dir.join(rel_path)
    };
    if let Some(resp) = serve_file(web_dir, &candidate).await {
        return resp;
    }
    if rel_path.extension().is_none()
        && let Some(resp) = serve_file(web_dir, &web_dir.join("index.html")).await
    {
        return resp;
    }
    StatusCode::NOT_FOUND.into_response()
}

fn serve_embedded(path: &str) -> Response {
    match path {
        "/" | "/index.html" => html_response(INDEX_HTML),
        "/app.js" => (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    "application/javascript; charset=utf-8",
                ),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            APP_JS,
        )
            .into_response(),
        "/app.css" => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/css; charset=utf-8"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            APP_CSS,
        )
            .into_response(),
        _ => {
            let rel_path = Path::new(path.trim_start_matches('/'));
            if rel_path
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
                && rel_path.extension().is_none()
            {
                html_response(INDEX_HTML)
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
    }
}

fn html_response(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn serve_file(web_dir: &Path, candidate: &Path) -> Option<Response> {
    let canon = tokio::fs::canonicalize(candidate).await.ok()?;
    if !canon.starts_with(web_dir) {
        return None;
    }
    let meta = tokio::fs::metadata(&canon).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let bytes = tokio::fs::read(&canon).await.ok()?;
    let mime = content_type(&canon);
    Some((StatusCode::OK, [(header::CONTENT_TYPE, mime)], bytes).into_response())
}

fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::path::Path;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::{AppState, TOKEN_HEADER, router};
    use crate::analyze;

    async fn send_http(addr: SocketAddr, request: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, head.to_lowercase(), body.to_owned())
    }

    #[tokio::test]
    async fn http_api_endpoints_and_caching() {
        let folder =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/lineage/jaffle_shop");
        let (graph, _) = analyze::analyze(&folder).unwrap();
        let token = "test-token-123".to_owned();
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let state = Arc::new(AppState {
            graph: Arc::new(graph),
            web_dir: None,
            folder,
            terminal: false,
            agent: "claude".to_owned(),
            mcp_command: Vec::new(),
            token: token.clone(),
            port,
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router(state)).await;
        });

        let get = |path: &str, with_tok: bool| {
            let tok = if with_tok {
                format!("{TOKEN_HEADER}: {token}\r\n")
            } else {
                String::new()
            };
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{tok}Connection: close\r\n\r\n"
            )
        };
        let post = |path: &str, body: &str| {
            format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{TOKEN_HEADER}: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };

        let (st, _, _) = send_http(addr, &get("/api/graph", false)).await;
        assert_eq!(st, 403);

        let (st, _, body) = send_http(addr, &get("/api/graph", true)).await;
        assert_eq!(st, 200);
        let graph_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(graph_json["tables"].as_array().unwrap().len() >= 3);
        assert!(!graph_json["edges"].as_array().unwrap().is_empty());

        let (st, _, body) = send_http(addr, &get("/api/tables", true)).await;
        assert_eq!(st, 200);
        let tables_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        let first_id = tables_json[0]["id"].as_str().unwrap().to_owned();

        let (st, _, body) = send_http(addr, &get("/api/summary", true)).await;
        assert_eq!(st, 200);
        let sum_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(sum_json["tables"], tables_json.as_array().unwrap().len());

        let (st, _, body) = send_http(addr, &get("/api/search?q=orders", true)).await;
        assert_eq!(st, 200);
        let search_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(!search_json["tables"].as_array().unwrap().is_empty());

        let (st, _, body) =
            send_http(addr, &get(&format!("/api/impact?table={first_id}"), true)).await;
        assert_eq!(st, 200);
        let impact_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(impact_json["table"], first_id);

        let tx_body = r#"{"sql":"SELECT TOP 5 a FROM t","read":"tsql","write":"postgres"}"#;
        let (st, _, body) = send_http(addr, &post("/api/transpile", tx_body)).await;
        assert_eq!(st, 200);
        let tx_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(tx_json["statements"][0], "SELECT a FROM t LIMIT 5");

        let chk_body = r#"{"sql":"SELECT 1"}"#;
        let (st, _, body) = send_http(addr, &post("/api/check", chk_body)).await;
        assert_eq!(st, 200);
        let chk_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(chk_json["ok"].is_boolean());
        assert!(chk_json["diagnostics"].is_array());

        let opt_body = r#"{"sql":"SELECT 1 + 2","pretty":false}"#;
        let no_tok_opt = format!(
            "POST /api/optimize HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{opt_body}",
            opt_body.len()
        );
        let (st, _, _) = send_http(addr, &no_tok_opt).await;
        assert_eq!(st, 403);
        let (st, _, body) = send_http(addr, &post("/api/optimize", opt_body)).await;
        assert_eq!(st, 200);
        let opt_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(opt_json["dialect"], "databricks");
        assert!(opt_json["sql"].as_str().unwrap().contains('3'));

        let no_tok_reload = format!(
            "POST /api/reload HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (st, _, _) = send_http(addr, &no_tok_reload).await;
        assert_eq!(st, 403);
        let (st, _, body) = send_http(addr, &post("/api/reload", "")).await;
        assert_eq!(st, 200);
        let reload_json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reload_json["tables"], tables_json.as_array().unwrap().len());

        let (st, head, _) = send_http(addr, &get("/app.js", false)).await;
        assert_eq!(st, 200);
        assert!(head.contains("cache-control: public, max-age=3600"));

        server.abort();
    }
}
