//! The `cineo` command. The Rust shell keeps the Python CLI's surface while the
//! backend is ported area by area.

use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::process::Command as ProcessCommand;
use std::sync::Arc;

use cineo_api::{build_app, write_runtime, AppState};
use cineo_contracts::{CORE_ROUTE_COUNT, HOST_ROUTE_COUNT, MCP_TOOL_COUNT};
use cineo_domain::{UPSTREAM_COMMIT, UPSTREAM_VERSION};
use cineo_store::{Config, Layout, LockError, StateLock};
use clap::{Parser, Subcommand};
use serde_json::json;
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(name = "cineo", version, about = "Cineo local film studio")]
pub struct Cli {
    /// State root (default: CINEO_HOME or ~/.cineo)
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the local service
    Serve {
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        open: bool,
        #[arg(long, default_value = "info")]
        log_level: String,
    },
    /// Print and open a fresh sign-in link
    Open,
    /// Print the service token
    Token {
        #[arg(long)]
        rotate: bool,
    },
    /// Check the local install
    Doctor,
    /// Manage approved folders
    Folders {
        #[command(subcommand)]
        command: FoldersCommand,
    },
    /// Print the OpenCode MCP config block
    McpConfig,
    /// Print versions
    Version,
}

#[derive(Debug, Subcommand)]
pub enum FoldersCommand {
    List,
    Add { path: PathBuf },
    Remove { folder_id: String },
}

pub async fn run(cli: Cli) -> i32 {
    let config = Config::load(cli.home.clone());
    match cli.command {
        Command::Serve {
            host,
            port,
            open,
            log_level,
        } => serve(config, host, port, open, &log_level).await,
        Command::Open => open(config).await,
        Command::Token { rotate } => token(config, rotate),
        Command::Doctor => doctor(config).await,
        Command::Folders { command } => folders(config, command),
        Command::McpConfig => mcp_config(config),
        Command::Version => {
            println!("Cineo {}", cineo_domain::version());
            println!("Upstream Continuo {UPSTREAM_VERSION} ({UPSTREAM_COMMIT})");
            0
        }
    }
}

async fn serve(
    mut config: Config,
    host: Option<String>,
    port: Option<u16>,
    open: bool,
    log_level: &str,
) -> i32 {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(log_level)),
        )
        .try_init();
    if let Some(host) = host.as_deref() {
        if !is_loopback(host) {
            eprintln!("Cineo binds to loopback only (127.0.0.1, localhost, ::1).");
            return 2;
        }
    }
    if host.is_some() || port.is_some() {
        config.set_server(host.as_deref(), port);
        if let Err(error) = config.save() {
            eprintln!("Cineo could not save config: {error}");
            return 1;
        }
    }
    if !is_loopback(&config.host()) {
        eprintln!(
            "Cineo binds to loopback only; config host is {:?}.",
            config.host()
        );
        return 2;
    }
    let layout = Layout::new(config.home.clone());
    if let Err(error) = layout.create() {
        eprintln!("Cineo could not create state: {error}");
        return 1;
    }
    let _lock = match StateLock::acquire(&layout) {
        Ok(lock) => lock,
        Err(LockError::AlreadyRunning) => {
            eprintln!("Cineo is already running for this state root");
            return 2;
        }
        Err(error) => {
            eprintln!("Cineo could not lock state: {error}");
            return 1;
        }
    };
    if let Err(error) = config.ensure_file() {
        eprintln!("Cineo could not write config: {error}");
        return 1;
    }
    let state = Arc::new(AppState::new(config.clone(), layout.clone()));
    if let Err(error) = state.auth.token(&layout) {
        eprintln!("Cineo could not create token: {error}");
        return 1;
    }
    if let Err(error) = write_runtime(&state) {
        eprintln!("Cineo could not write runtime state: {error}");
        return 1;
    }
    let addr: SocketAddr = match format!("{}:{}", config.host(), config.port()).parse() {
        Ok(addr) => addr,
        Err(error) => {
            eprintln!("invalid address: {error}");
            return 1;
        }
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Cineo could not bind {addr}: {error}");
            layout.clear_runtime();
            return 1;
        }
    };
    let bootstrap = state.auth.new_bootstrap();
    let url = format!(
        "http://{}:{}/auth/bootstrap?token={bootstrap}",
        browser_host(&config.host()),
        config.port()
    );
    println!(
        "Cineo {} (upstream {UPSTREAM_VERSION})",
        cineo_domain::version()
    );
    println!("State: {}", layout.home.display());
    println!("Open:  {url}");
    if open || config.open_browser() {
        open_url(&url);
    }
    let app = build_app(state);
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    layout.clear_runtime();
    if let Err(error) = result {
        eprintln!("Cineo stopped: {error}");
        return 1;
    }
    0
}

async fn open(config: Config) -> i32 {
    let layout = Layout::new(config.home.clone());
    let Some(runtime) = layout.read_runtime() else {
        eprintln!("Cineo is not serving (no runtime.json). Start it with: cineo serve");
        return 2;
    };
    let host = runtime
        .get("host")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&config.host())
        .to_string();
    let port = runtime
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(config.port() as u64);
    let token = match cineo_store::ensure_token(&layout) {
        Ok(token) => token,
        Err(error) => {
            eprintln!("Cineo could not read the token: {error}");
            return 1;
        }
    };
    let client = reqwest::Client::new();
    let response = client
        .post(format!(
            "http://{}:{port}/auth/bootstrap/new",
            browser_host(&host)
        ))
        .bearer_auth(token)
        .send()
        .await;
    let Ok(response) = response else {
        eprintln!("Cineo is not answering; start it with: cineo serve");
        return 2;
    };
    if !response.status().is_success() {
        eprintln!("Cineo did not return a sign-in link");
        return 2;
    }
    let body: serde_json::Value = match response.json().await {
        Ok(body) => body,
        Err(_) => {
            eprintln!("Cineo did not return a sign-in link");
            return 2;
        }
    };
    let Some(url) = body.get("url").and_then(serde_json::Value::as_str) else {
        eprintln!("Cineo did not return a sign-in link");
        return 2;
    };
    println!("{url}");
    open_url(url);
    0
}

fn token(config: Config, rotate: bool) -> i32 {
    let layout = Layout::new(config.home.clone());
    let result = if rotate {
        cineo_store::rotate_token(&layout)
    } else {
        cineo_store::ensure_token(&layout)
    };
    match result {
        Ok(token) => {
            println!("{token}");
            if rotate {
                eprintln!("Restart cineo serve for the new token to take effect.");
            }
            0
        }
        Err(error) => {
            eprintln!("Cineo could not read the token: {error}");
            1
        }
    }
}

async fn doctor(config: Config) -> i32 {
    println!(
        "Cineo {} — upstream {UPSTREAM_VERSION} ({UPSTREAM_COMMIT})",
        cineo_domain::version()
    );
    println!("Python is not used by the Rust server.");
    let layout = Layout::new(config.home.clone());
    let mut ok = true;
    let state = match layout.create() {
        Ok(()) => {
            println!("[PASS] state root — {}", layout.home.display());
            true
        }
        Err(error) => {
            println!("[FAIL] state root — {error}");
            false
        }
    };
    ok &= state;
    let writable = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(layout.home.join("doctor.tmp"))
        .and_then(|mut file| file.write_all(b"ok"))
        .is_ok();
    if writable {
        let _ = std::fs::remove_file(layout.home.join("doctor.tmp"));
    }
    ok &= report(writable, "state root writable", String::new());
    let token_path = layout.token_file();
    ok &= report(
        token_path.is_file() || !token_path.exists(),
        "token file",
        if token_path.exists() {
            format!("{:?}", token_path)
        } else {
            "created on first serve".to_string()
        },
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = token_path.metadata() {
            let mode = metadata.permissions().mode() & 0o777;
            ok &= report(mode == 0o600, "token mode", format!("{mode:o}"));
        }
    }
    for binary in ["ffmpeg", "ffprobe"] {
        let found = which(binary);
        ok &= report(
            found.is_some(),
            binary,
            found.unwrap_or_else(|| "not found".into()),
        );
    }
    let comfy = config.comfy_url();
    if let Some(url) = comfy {
        let client = reqwest::Client::new();
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            client
                .get(format!("{}/system_stats", url.trim_end_matches('/')))
                .send(),
        )
        .await;
        let reachable = match result {
            Ok(Ok(response)) => response
                .json::<serde_json::Value>()
                .await
                .map(|value| value.get("system").is_some())
                .unwrap_or(false),
            _ => false,
        };
        if reachable {
            println!("[PASS] ComfyUI — {url}");
        } else {
            println!("[WARN] ComfyUI — no answer at {url}");
        }
    } else {
        println!("[WARN] ComfyUI — no address set");
    }
    let contracts = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../rust/contracts/routes.json");
    ok &= report(
        contracts.is_file(),
        "Rust contracts",
        contracts.display().to_string(),
    );
    let port_free = StdTcpListener::bind((config.host().as_str(), config.port())).is_ok();
    ok &= report(
        port_free,
        "port",
        format!("{}:{}", config.host(), config.port()),
    );
    println!(
        "[INFO] routes: {} core + {} host; MCP tools: {}",
        CORE_ROUTE_COUNT, HOST_ROUTE_COUNT, MCP_TOOL_COUNT
    );
    println!("{}", json!({"ok": ok}));
    if ok {
        0
    } else {
        1
    }
}

fn folders(mut config: Config, command: FoldersCommand) -> i32 {
    match command {
        FoldersCommand::List => {
            for row in config.folder_rows() {
                println!(
                    "{}\t{}\t{}\t{}",
                    row.id,
                    row.name,
                    if row.available { "ok" } else { "missing" },
                    row.path
                );
            }
            0
        }
        FoldersCommand::Add { path } => match config.add_folder(&path) {
            Ok(row) => {
                println!("{}\t{}", row.id, row.name);
                0
            }
            Err(error) => {
                eprintln!("folder refused: {error}");
                1
            }
        },
        FoldersCommand::Remove { folder_id } => match config.remove_folder(&folder_id) {
            Ok(true) => 0,
            Ok(false) => {
                eprintln!("folder not found");
                1
            }
            Err(error) => {
                eprintln!("folder refused: {error}");
                1
            }
        },
    }
}

fn mcp_config(config: Config) -> i32 {
    let layout = Layout::new(config.home.clone());
    let runtime = layout.read_runtime().unwrap_or(serde_json::Value::Null);
    let fallback_host = config.host();
    let host = runtime
        .get("host")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&fallback_host);
    let port = runtime
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(config.port() as u64);
    let value = json!({
        "$schema": "https://opencode.ai/config.json",
        "mcp": {
            "servers": {
                "cineo": {
                    "type": "remote",
                    "url": format!("http://{}:{port}/mcp", browser_host(host)),
                    "oauth": false,
                    "headers": {"Authorization": "Bearer {env:CINEO_TOKEN}"}
                }
            }
        }
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&value).unwrap_or_default()
    );
    eprintln!("Set CINEO_TOKEN to `cineo token`; OpenCode exposes tools as cineo_<name>. Skills: core/skills/.");
    0
}

fn report(ok: bool, label: &str, detail: String) -> bool {
    println!(
        "[{}] {}{}",
        if ok { "PASS" } else { "FAIL" },
        label,
        if detail.is_empty() {
            String::new()
        } else {
            format!(" — {detail}")
        }
    );
    ok
}

fn which(binary: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

fn is_loopback(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|value| value.is_loopback())
        .unwrap_or(false)
}

fn browser_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn open_url(url: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = ProcessCommand::new("xdg-open").arg(url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = ProcessCommand::new("open").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = url;
    }
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
