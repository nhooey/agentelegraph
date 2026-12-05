#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use agentelegraph::config::{FlagOverrides, SHIPPED_DEFAULTS, load_from_environment};
use agentelegraph::server::serve;
use agentelegraph::storage::sqlite::SqliteStore;
use agentelegraph::tools::BrokerService;

#[derive(Debug, Parser)]
#[command(name = "agentelegraph", version, about)]
struct Cli {
    /// Path to a sparse user TOML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(flatten)]
    overrides: CommonOverrides,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Args, Default)]
struct CommonOverrides {
    /// Loopback host address to bind (overrides server.host).
    #[arg(long, global = true)]
    host: Option<String>,

    /// TCP port to bind (overrides server.port).
    #[arg(long, global = true)]
    port: Option<u16>,

    /// HTTP mount path for the Streamable HTTP MCP endpoint (overrides server.mcp_path).
    #[arg(long, global = true)]
    mcp_path: Option<String>,

    /// SQLite database path or ":memory:" (overrides storage.db_path).
    #[arg(long, global = true)]
    db_path: Option<String>,

    /// Session TTL in seconds (overrides sessions.ttl_seconds).
    #[arg(long, global = true)]
    ttl_seconds: Option<u64>,

    /// Log level filter (overrides logging.level).
    #[arg(long, global = true)]
    log_level: Option<String>,
}

impl From<&CommonOverrides> for FlagOverrides {
    fn from(value: &CommonOverrides) -> Self {
        Self {
            host: value.host.clone(),
            port: value.port,
            mcp_path: value.mcp_path.clone(),
            db_path: value.db_path.clone(),
            ttl_seconds: value.ttl_seconds,
            log_level: value.log_level.clone(),
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the local Streamable HTTP MCP broker (default when no subcommand is given).
    Serve,
    /// Inspect shipped defaults or effective merged configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print effective configuration with per-key layer provenance, or the shipped defaults.
    Show {
        /// Print the complete shipped defaults file verbatim.
        #[arg(long)]
        defaults: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let flags = FlagOverrides::from(&cli.overrides);

    match cli.command {
        Some(Command::Config {
            action: ConfigCommand::Show { defaults: true },
        }) => {
            print!("{SHIPPED_DEFAULTS}");
            ExitCode::SUCCESS
        }
        Some(Command::Config {
            action: ConfigCommand::Show { defaults: false },
        }) => match load_from_environment(cli.config.as_deref(), &flags) {
            Ok(effective) => {
                println!("{}", effective.render_with_provenance());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("config error: {err}");
                ExitCode::FAILURE
            }
        },
        None | Some(Command::Serve) => match run_server(cli.config.as_deref(), &flags).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("agentelegraph error: {err}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn run_server(
    config_path: Option<&std::path::Path>,
    flags: &FlagOverrides,
) -> Result<(), Box<dyn std::error::Error>> {
    let effective = load_from_environment(config_path, flags)?;
    let config = effective.config;

    let filter =
        EnvFilter::try_new(&config.logging.level).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let db_path = config.resolved_db_path(home.as_deref());
    let store = SqliteStore::open(&db_path, config.storage.busy_timeout_ms)?;
    let broker = BrokerService::new(Box::new(store), config.sessions.clone());

    let bind_addr = config.bind_addr()?;
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;
    tracing::info!(
        addr = %local_addr,
        mcp_path = %config.server.mcp_path,
        db_path = %db_path.display(),
        "agentelegraph broker listening"
    );

    serve(listener, broker, &config, shutdown_signal()).await?;
    tracing::info!("agentelegraph broker stopped");
    Ok(())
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
        () = ctrl_c => {},
        () = terminate => {},
    }
}
