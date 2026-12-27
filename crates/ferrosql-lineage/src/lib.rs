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
usage: ferrosql-lineage <folder> [--port N] [--web DIR] [--terminal] [--agent PROGRAM]
       ferrosql-lineage mcp <folder>
       ferrosql-lineage meta <folder> --database <databricks | path.duckdb> [--warehouse ID]";

enum Command {
    Serve(Config),
    Mcp(PathBuf),
    Meta(MetaConfig),
}

struct Config {
    folder: PathBuf,
    port: u16,
    web: Option<PathBuf>,
    terminal: bool,
    agent: String,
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

fn parse_meta_args(mut args: impl Iterator<Item = String>) -> Result<MetaConfig, String> {
    let mut folder = None;
    let mut database = None;
    let mut warehouse = None;

    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--database=") {
            if val.is_empty() {
                return Err("invalid --database: empty".to_owned());
            }
            database = Some(val.to_owned());
        } else if arg == "--database" {
            let val = args.next().ok_or("missing value for --database")?;
            if val.is_empty() {
                return Err("invalid --database: empty".to_owned());
            }
            database = Some(val);
        } else if let Some(val) = arg.strip_prefix("--warehouse=") {
            if val.is_empty() {
                return Err("invalid --warehouse: empty".to_owned());
            }
            warehouse = Some(val.to_owned());
        } else if arg == "--warehouse" {
            let val = args.next().ok_or("missing value for --warehouse")?;
            if val.is_empty() {
                return Err("invalid --warehouse: empty".to_owned());
            }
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

fn parse_mcp_args(args: impl Iterator<Item = String>) -> Result<PathBuf, String> {
    let mut folder = None;
    for arg in args {
        if arg == "-h" || arg == "--help" {
            return Err(USAGE.to_owned());
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{USAGE}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument: {arg}\n{USAGE}"));
        }
    }
    folder.ok_or_else(|| USAGE.to_owned())
}

fn parse_serve_args(mut args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut folder = None;
    let mut port = 7878_u16;
    let mut web = None;
    let mut terminal = false;
    let mut agent = "claude".to_owned();

    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--port=") {
            port = val.parse().map_err(|_| format!("invalid port: {val}"))?;
        } else if arg == "--port" {
            let val = args.next().ok_or("missing value for --port")?;
            port = val.parse().map_err(|_| format!("invalid port: {val}"))?;
        } else if let Some(val) = arg.strip_prefix("--web=") {
            web = Some(PathBuf::from(val));
        } else if arg == "--web" {
            let val = args.next().ok_or("missing value for --web")?;
            web = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--agent=") {
            if val.is_empty() {
                return Err("invalid agent: empty".to_owned());
            }
            agent = val.to_owned();
        } else if arg == "--agent" {
            let val = args.next().ok_or("missing value for --agent")?;
            if val.is_empty() {
                return Err("invalid agent: empty".to_owned());
            }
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
        Command::Mcp(folder) => build_runtime()?.block_on(mcp::serve_stdio(&folder)),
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

    let (graph, summary) = analyze::analyze(&folder)?;
    println!(
        "files={} tables={} columns={} unresolved={} errors={} seconds={:.2}",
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
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| format!("server error: {e}"))
}
