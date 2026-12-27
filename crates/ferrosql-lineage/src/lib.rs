pub mod analyze;
mod api;
pub mod index;
pub mod mcp;
pub mod meta;
pub mod meta_sync;
mod terminal;
pub mod trace;
pub mod usage;
mod writes;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

const USAGE: &str = "\
usage: ferrosql-lineage <folder> [--port N] [--dialect NAME] [--web DIR] [--terminal] [--agent PROGRAM]
       ferrosql-lineage mcp <folder> [--dialect NAME]
       ferrosql-lineage meta <folder> --database <databricks | path.duckdb> [--warehouse ID]";

enum Command {
    Serve(Config),
    Mcp(McpConfig),
    Meta(MetaConfig),
}

struct Config {
    folder: PathBuf,
    port: u16,
    dialect: String,
    web: Option<PathBuf>,
    terminal: bool,
    agent: String,
}

struct McpConfig {
    folder: PathBuf,
    dialect: String,
}

struct MetaConfig {
    folder: PathBuf,
    database: String,
    warehouse: Option<String>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let first = args.next().ok_or_else(|| USAGE.to_owned())?;
    if first == "mcp" {
        return parse_mcp_args(args).map(Command::Mcp);
    }
    if first == "meta" {
        return parse_meta_args(args).map(Command::Meta);
    }
    parse_serve_args(std::iter::once(first).chain(args)).map(Command::Serve)
}

fn flag_value(
    arg: &str,
    flag: &str,
    args: &mut impl Iterator<Item = String>,
    empty_err: Option<&str>,
) -> Result<Option<String>, String> {
    let val = if arg == flag {
        args.next()
            .ok_or_else(|| format!("missing value for {flag}"))?
    } else if let Some(rest) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('=')) {
        rest.to_owned()
    } else {
        return Ok(None);
    };
    if val.is_empty()
        && let Some(msg) = empty_err
    {
        return Err(msg.to_owned());
    }
    Ok(Some(val))
}

fn parse_meta_args(mut args: impl Iterator<Item = String>) -> Result<MetaConfig, String> {
    let mut folder = None;
    let mut database = None;
    let mut warehouse = None;

    while let Some(arg) = args.next() {
        if let Some(val) = flag_value(
            &arg,
            "--database",
            &mut args,
            Some("invalid --database: empty"),
        )? {
            database = Some(val);
        } else if let Some(val) = flag_value(
            &arg,
            "--warehouse",
            &mut args,
            Some("invalid --warehouse: empty"),
        )? {
            warehouse = Some(val);
        } else if arg == "-h" || arg == "--help" {
            return Err(USAGE.to_owned());
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{USAGE}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument: {arg}\n{USAGE}"));
        }
    }

    let folder = folder.ok_or_else(|| USAGE.to_owned())?;
    let database = database.ok_or_else(|| format!("missing --database\n{USAGE}"))?;
    Ok(MetaConfig {
        folder,
        database,
        warehouse,
    })
}

fn parse_mcp_args(mut args: impl Iterator<Item = String>) -> Result<McpConfig, String> {
    let mut folder = None;
    let mut dialect = analyze::DEFAULT_DIALECT.to_owned();
    while let Some(arg) = args.next() {
        if let Some(val) = flag_value(
            &arg,
            "--dialect",
            &mut args,
            Some("invalid --dialect: empty"),
        )? {
            validate_dialect(&val)?;
            dialect = val;
        } else if arg == "-h" || arg == "--help" {
            return Err(USAGE.to_owned());
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{USAGE}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument: {arg}\n{USAGE}"));
        }
    }
    let folder = folder.ok_or_else(|| USAGE.to_owned())?;
    Ok(McpConfig { folder, dialect })
}

fn validate_dialect(name: &str) -> Result<(), String> {
    ferrosql::dialects::Dialect::get_or_raise(name)
        .map(|_| ())
        .map_err(|e| format!("invalid --dialect '{name}': {e}"))
}

fn parse_serve_args(mut args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut folder = None;
    let mut port = 7878_u16;
    let mut dialect = analyze::DEFAULT_DIALECT.to_owned();
    let mut web = None;
    let mut terminal = false;
    let mut agent = "claude".to_owned();

    while let Some(arg) = args.next() {
        if let Some(val) = flag_value(&arg, "--port", &mut args, None)? {
            port = val.parse().map_err(|_| format!("invalid port: {val}"))?;
        } else if let Some(val) = flag_value(
            &arg,
            "--dialect",
            &mut args,
            Some("invalid --dialect: empty"),
        )? {
            validate_dialect(&val)?;
            dialect = val;
        } else if let Some(val) = flag_value(&arg, "--web", &mut args, None)? {
            web = Some(PathBuf::from(val));
        } else if let Some(val) =
            flag_value(&arg, "--agent", &mut args, Some("invalid agent: empty"))?
        {
            agent = val;
        } else if arg == "--terminal" {
            terminal = true;
        } else if arg == "-h" || arg == "--help" {
            return Err(USAGE.to_owned());
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{USAGE}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument: {arg}\n{USAGE}"));
        }
    }

    let folder = folder.ok_or_else(|| USAGE.to_owned())?;
    Ok(Config {
        folder,
        port,
        dialect,
        web,
        terminal,
        agent,
    })
}

/// `mcp_command` is how to start this program again, up to its `mcp` subcommand.
pub fn run(args: impl Iterator<Item = String>, mcp_command: Vec<String>) -> Result<(), String> {
    // errors name files and tables, which must not drive the terminal they are printed to
    run_command(args, mcp_command).map_err(|e| meta::printable(&e))
}

fn run_command(args: impl Iterator<Item = String>, mcp_command: Vec<String>) -> Result<(), String> {
    match parse_args(args)? {
        Command::Meta(cfg) => meta_sync::run(&cfg.folder, &cfg.database, cfg.warehouse.as_deref()),
        Command::Serve(config) => build_runtime()?.block_on(serve(config, mcp_command)),
        Command::Mcp(cfg) => {
            build_runtime()?.block_on(mcp::serve_stdio_with_dialect(&cfg.folder, &cfg.dialect))
        }
    }
}

fn build_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start runtime: {e}"))
}

async fn serve(config: Config, mcp_command: Vec<String>) -> Result<(), String> {
    let folder = std::fs::canonicalize(&config.folder)
        .map_err(|e| format!("invalid folder {}: {e}", config.folder.display()))?;
    if !folder.is_dir() {
        return Err(format!(
            "folder is not a directory: {}",
            config.folder.display()
        ));
    }
    let web_dir = match config.web {
        Some(dir) => {
            let canon = std::fs::canonicalize(&dir)
                .map_err(|e| format!("invalid --web directory {}: {e}", dir.display()))?;
            if !canon.is_dir() {
                return Err(format!("--web path is not a directory: {}", dir.display()));
            }
            Some(canon)
        }
        None => None,
    };

    let (graph, summary) = analyze::analyze_with_dialect(&folder, &config.dialect)?;
    println!(
        "dialect={} files={} tables={} columns={} unresolved={} errors={} seconds={:.2}",
        graph.dialect(),
        summary.files,
        summary.tables,
        summary.columns,
        summary.unresolved,
        summary.errors,
        summary.seconds
    );

    let token = terminal::generate_token()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], config.port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind {addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read bound address: {e}"))?;
    let state = Arc::new(api::AppState {
        graph: Arc::new(graph),
        web_dir,
        folder,
        terminal: config.terminal,
        agent: config.agent,
        mcp_command,
        token: token.clone(),
        port: local_addr.port(),
    });
    let app = api::router(state);
    println!("listening on http://{local_addr}/?token={token}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("server error: {e}"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
