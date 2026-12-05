#![forbid(unsafe_code)]

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use agentelegraph::config::{FlagOverrides, SHIPPED_DEFAULTS, load_from_environment};
use agentelegraph::hooks::{HookDecision, antigravity, claude, codex};
use agentelegraph::launch::{
    LaunchHarness, RegisterMode, build_launch_spec, default_session_name, exec_launch,
};
use agentelegraph::server::serve;
use agentelegraph::setup::{SetupClient, apply_plan, detect_installed_clients, plan_setup};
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
    /// Check whether the local broker is running and print health metrics.
    Status {
        /// Output raw JSON from the broker's /healthz endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Inspect shipped defaults or effective merged configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Run a client PreToolUse / session-name parity hook.
    Hook {
        #[command(subcommand)]
        action: HookCommand,
    },
    /// Install plugins, shared skill, and optional launchd plist for non-Nix setups.
    Setup {
        /// Preview planned writes without modifying disk.
        #[arg(long)]
        dry_run: bool,
        /// Clients to configure (auto-detects installed CLIs on PATH when omitted).
        #[arg(long, value_delimiter = ',')]
        clients: Option<Vec<SetupClient>>,
        /// Also write ~/Library/LaunchAgents/io.github.nhooey.agentelegraph.plist.
        #[arg(long)]
        service: bool,
    },
    /// Launch a supported AI CLI from PATH pre-named and registered with agentelegraph.
    Launch {
        /// AI CLI harness to exec from PATH.
        harness: LaunchHarness,
        /// Session name to register under (defaults to `<cwd-basename>-<harness>`).
        #[arg(long)]
        name: Option<String>,
        /// Registration mode controlling how inbound messages are handled.
        #[arg(long, value_enum, default_value_t = RegisterMode::Listen)]
        mode: RegisterMode,
        /// Print the resolved command without executing it.
        #[arg(long)]
        dry_run: bool,
        /// Extra arguments passed through to the underlying CLI (place after `--`).
        #[arg(last = true)]
        extra_args: Vec<String>,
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

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Enforce Claude Code session custom-title parity on `register` (reads PreToolUse JSON from stdin).
    ClaudePreRegister,
    /// Enforce Antigravity conversation title parity on `register` via local ConversationService.
    AntigravityPreRegister,
    /// Verify a Codex rollout JSONL file's title matches `session_id`.
    CodexCheckSession {
        /// Path to the Codex rollout JSONL file.
        #[arg(long)]
        rollout: PathBuf,
        /// Requested `session_id` to verify.
        #[arg(long)]
        session_id: String,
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
        Some(Command::Hook { action }) => run_hook(action).await,
        Some(Command::Setup {
            dry_run,
            clients,
            service,
        }) => run_setup(dry_run, clients, service),
        Some(Command::Launch {
            harness,
            name,
            mode,
            dry_run,
            extra_args,
        }) => run_launch(harness, name, mode, dry_run, &extra_args),
        Some(Command::Status { json }) => run_status(cli.config.as_deref(), &flags, json).await,
        None | Some(Command::Serve) => match run_server(cli.config.as_deref(), &flags).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("agentelegraph error: {err}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn run_hook(action: HookCommand) -> ExitCode {
    match action {
        HookCommand::ClaudePreRegister => {
            let mut input = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut input) {
                eprintln!("hook error: {err}");
                return ExitCode::FAILURE;
            }
            match claude::evaluate_payload(&input) {
                Ok(decision) => emit_hook_decision(&decision),
                Err(err) => {
                    eprintln!("hook error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        HookCommand::AntigravityPreRegister => {
            let mut input = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut input) {
                eprintln!("hook error: {err}");
                return ExitCode::FAILURE;
            }
            let env = match antigravity::ConversationServiceEnv::from_env() {
                Ok(env) => env,
                Err(err) => {
                    eprintln!("hook error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match antigravity::evaluate_payload(&input, &env).await {
                Ok(decision) => emit_hook_decision(&decision),
                Err(err) => {
                    eprintln!("hook error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        HookCommand::CodexCheckSession {
            rollout,
            session_id,
        } => {
            let decision = codex::check_rollout_file(&rollout, &session_id);
            match decision {
                HookDecision::Allow => ExitCode::SUCCESS,
                HookDecision::Deny { reason } => {
                    eprintln!("{reason}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn emit_hook_decision(decision: &HookDecision) -> ExitCode {
    if let Some(json_out) = decision.to_pre_tool_use_json() {
        println!("{json_out}");
    }
    ExitCode::SUCCESS
}

fn run_setup(dry_run: bool, clients: Option<Vec<SetupClient>>, service: bool) -> ExitCode {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("setup error: HOME is not set");
        return ExitCode::FAILURE;
    };
    let bin_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("setup error: failed to resolve current executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    let selected =
        clients.unwrap_or_else(|| detect_installed_clients(std::env::var_os("PATH").as_deref()));
    let files = plan_setup(&selected, service, &home, &bin_path);
    if files.is_empty() {
        println!(
            "No clients detected or selected; pass --clients claude,agy,codex,opencode or --service."
        );
        return ExitCode::SUCCESS;
    }
    for file in &files {
        let verb = if dry_run { "would write" } else { "write" };
        println!("{verb}: {}", file.path.display());
    }
    match apply_plan(&files, dry_run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("setup error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_launch(
    harness: LaunchHarness,
    name: Option<String>,
    mode: RegisterMode,
    dry_run: bool,
    extra_args: &[String],
) -> ExitCode {
    let workspace = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("launch error: failed to determine current directory: {err}");
            return ExitCode::FAILURE;
        }
    };
    let session_name = name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_session_name(&workspace, harness));
    let spec = build_launch_spec(harness, &session_name, &workspace, mode, extra_args);

    if dry_run {
        println!("{}", format_shell_command(&spec.program, &spec.args));
        return ExitCode::SUCCESS;
    }

    match exec_launch(&spec) {
        Ok(code) => code,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("launch error: \"{}\" not found on PATH", spec.program);
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("launch error: failed to exec {:?}: {err}", spec.program);
            ExitCode::FAILURE
        }
    }
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'+' | b'@'
                )
        })
    {
        return arg.to_owned();
    }
    let escaped = arg.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

fn format_shell_command(program: &str, args: &[String]) -> String {
    std::iter::once(shell_quote(program))
        .chain(args.iter().map(|arg| shell_quote(arg)))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn run_status(
    config_path: Option<&std::path::Path>,
    flags: &FlagOverrides,
    json_output: bool,
) -> ExitCode {
    let effective = match load_from_environment(config_path, flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let url = format!("http://{bind_addr}/healthz");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let resp = match client.get(&url).send().await {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("broker unreachable at {url}: {err}");
            eprintln!("hint: start the broker with `agentelegraph serve` (or pass --host/--port)");
            return ExitCode::FAILURE;
        }
    };

    let http_status = resp.status();
    let body: serde_json::Value = match resp.json().await {
        Ok(val) => val,
        Err(err) => {
            eprintln!("broker at {url} returned invalid JSON (HTTP {http_status}): {err}");
            return ExitCode::FAILURE;
        }
    };

    if json_output {
        match serde_json::to_string_pretty(&body) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("status error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let status = body
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        println!("status: {status}");
        println!("endpoint: {url}");
        if let Some(version) = body.get("version").and_then(serde_json::Value::as_str) {
            println!("version: {version}");
        }
        if let Some(sessions) = body
            .get("active_sessions")
            .and_then(serde_json::Value::as_u64)
        {
            println!("active_sessions: {sessions}");
        }
        if let Some(pending) = body
            .get("pending_messages")
            .and_then(serde_json::Value::as_u64)
        {
            println!("pending_messages: {pending}");
        }
        if let Some(subscribers) = body
            .get("channel_subscribers")
            .and_then(serde_json::Value::as_u64)
        {
            println!("channel_subscribers: {subscribers}");
        }
        if let Some(error) = body.get("error").and_then(serde_json::Value::as_str) {
            println!("error: {error}");
        }
    }

    if http_status.is_success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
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
    let listener = TcpListener::bind(bind_addr).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::AddrInUse {
            std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!(
                    "address {bind_addr} is already in use; a broker may already be running (pass --port to override)"
                ),
            )
        } else {
            err
        }
    })?;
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_preserves_safe_tokens_and_quotes_multiline_or_apostrophes() {
        assert_eq!(shell_quote("claude"), "claude");
        assert_eq!(shell_quote("--name"), "--name");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(
            shell_quote("line 1\nline 2 with 'quotes'"),
            "'line 1\nline 2 with '\"'\"'quotes'\"'\"''"
        );
        assert_eq!(
            format_shell_command(
                "agy",
                &["--prompt".to_owned(), "hello world\nsecond line".to_owned()]
            ),
            "agy --prompt 'hello world\nsecond line'"
        );
    }
}
