#![forbid(unsafe_code)]

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use agentelegraph::config::{
    FlagOverrides, SHIPPED_DEFAULTS, SHIPPED_SCHEMA, load_from_environment,
};
use agentelegraph::core::{
    AGENT_CONTEXT_ENV_VARS, Harness, PreviewMode, RegisterMode, detect_render_target,
    render_example_exchange,
};
use agentelegraph::healthz::{
    DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS, DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS, EXIT_BROKER_UNAVAILABLE,
    HealthzError, fetch_healthz, probe_healthz,
};
use agentelegraph::hooks::{HookDecision, antigravity, claude, codex};
use agentelegraph::launch::{build_launch_spec, exec_launch};
use agentelegraph::server::serve;
use agentelegraph::setup::{
    apply_plan, detect_installed_clients, is_temporary_build_path, launchd_plist_path, plan_setup,
};
use agentelegraph::storage::sqlite::SqliteStore;
use agentelegraph::tools::BrokerService;

#[derive(Debug, Parser)]
#[command(name = "agentelegraph", version, about)]
struct Cli {
    #[command(flatten)]
    serve: ServeOverrides,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Args, Default)]
struct ServeOverrides {
    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Loopback host address to bind (overrides server.host).
    #[arg(long)]
    host: Option<String>,

    /// TCP port to bind (overrides server.port).
    #[arg(long)]
    port: Option<u16>,

    /// HTTP mount path for the Streamable HTTP MCP endpoint (overrides server.mcp_path).
    #[arg(long)]
    mcp_path: Option<String>,

    /// SQLite database path or ":memory:" (overrides storage.db_path).
    #[arg(long)]
    db_path: Option<String>,

    /// Session TTL in seconds (overrides sessions.ttl_seconds).
    #[arg(long)]
    ttl_seconds: Option<u64>,

    /// Log level filter (overrides logging.level).
    #[arg(long)]
    log_level: Option<String>,
}

impl From<&ServeOverrides> for FlagOverrides {
    fn from(value: &ServeOverrides) -> Self {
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

#[derive(Debug, Args, Default)]
struct BrokerEndpointArgs {
    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Loopback host address of the running broker (overrides server.host).
    #[arg(long)]
    host: Option<String>,

    /// TCP port of the running broker (overrides server.port).
    #[arg(long)]
    port: Option<u16>,
}

impl From<&BrokerEndpointArgs> for FlagOverrides {
    fn from(value: &BrokerEndpointArgs) -> Self {
        Self {
            host: value.host.clone(),
            port: value.port,
            ..Self::default()
        }
    }
}

#[derive(Debug, Args, Default)]
struct BrokerUrlArgs {
    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Loopback host address to embed in generated client configs (overrides server.host).
    #[arg(long)]
    host: Option<String>,

    /// TCP port to embed in generated client configs (overrides server.port).
    #[arg(long)]
    port: Option<u16>,

    /// Streamable HTTP MCP path to embed in generated client configs (overrides server.mcp_path).
    #[arg(long)]
    mcp_path: Option<String>,
}

impl From<&BrokerUrlArgs> for FlagOverrides {
    fn from(value: &BrokerUrlArgs) -> Self {
        Self {
            host: value.host.clone(),
            port: value.port,
            mcp_path: value.mcp_path.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the local Streamable HTTP MCP broker (default when no subcommand is given).
    Serve {
        #[command(flatten)]
        overrides: ServeOverrides,
    },
    /// Check whether the local broker is running and print health metrics.
    Status {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Output raw JSON from the broker's /healthz endpoint.
        #[arg(long)]
        json: bool,
    },
    /// List active registered sessions from the local broker.
    #[command(visible_alias = "list")]
    Sessions {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Output raw JSON from the broker's /sessions endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Cancel parked `wait_for_message` listeners on the local broker.
    CancelWaiter {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Session ID whose parked `wait_for_message` listener should be cancelled.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        session_id: Option<String>,
        /// Cancel all parked `wait_for_message` listeners across all sessions.
        #[arg(long, conflicts_with = "session_id")]
        all: bool,
        /// Output raw JSON from the broker's /waiters/cancel endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Inspect shipped defaults, YAML schema, or effective merged configuration.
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
        #[command(flatten)]
        broker: BrokerUrlArgs,
        /// Preview planned writes without modifying disk.
        #[arg(long)]
        dry_run: bool,
        /// Clients to configure (auto-detects installed CLIs on PATH when omitted).
        #[arg(long, value_delimiter = ',')]
        clients: Option<Vec<HarnessArg>>,
        /// Also write ~/Library/LaunchAgents/io.github.nhooey.agentelegraph.plist.
        #[arg(long)]
        service: bool,
    },
    /// Launch a supported AI CLI pre-named and registered with agentelegraph.
    Launch {
        /// AI CLI harness to exec (resolved from PATH unless `--bin` is given).
        harness: HarnessArg,
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Explicit path to the target executable to exec instead of resolving `<harness>` from PATH.
        #[arg(long = "bin", value_name = "PATH")]
        bin: Option<PathBuf>,
        /// Session name to register under (defaults to `<cwd-basename>`).
        #[arg(long)]
        name: Option<String>,
        /// Registration mode controlling how inbound messages are handled.
        #[arg(long, value_enum, default_value_t = RegisterModeArg::Listen)]
        mode: RegisterModeArg,
        /// Probe the broker's `/healthz` endpoint before launching and fail fast if unreachable or unhealthy.
        #[arg(long = "check-broker", alias = "require-broker")]
        check_broker: bool,
        /// Timeout in milliseconds for the `--check-broker` `/healthz` probe.
        #[arg(
            long = "healthz-timeout-ms",
            default_value_t = DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS,
            value_parser = clap::value_parser!(u64).range(1..),
            value_name = "MS"
        )]
        healthz_timeout_ms: u64,
        /// Print the resolved command without executing it.
        #[arg(long)]
        dry_run: bool,
        /// Extra arguments passed through to the underlying CLI (place after `--`).
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Render a sample peer exchange using the effective `display` configuration.
    Preview {
        /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Output rendering target (`auto` detects Antigravity/agent context vs interactive TTY).
        #[arg(long, value_enum, default_value_t = PreviewFormatArg::Auto)]
        format: PreviewFormatArg,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum HarnessArg {
    Agy,
    Claude,
    Codex,
    Opencode,
}

impl From<HarnessArg> for Harness {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::Agy => Self::Antigravity,
            HarnessArg::Claude => Self::ClaudeCode,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Opencode => Self::OpenCode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RegisterModeArg {
    Listen,
    OnDemand,
    SendOnly,
}

impl From<RegisterModeArg> for RegisterMode {
    fn from(value: RegisterModeArg) -> Self {
        match value {
            RegisterModeArg::Listen => Self::Listen,
            RegisterModeArg::OnDemand => Self::OnDemand,
            RegisterModeArg::SendOnly => Self::SendOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PreviewFormatArg {
    Auto,
    Terminal,
    Markdown,
}

impl From<PreviewFormatArg> for PreviewMode {
    fn from(value: PreviewFormatArg) -> Self {
        match value {
            PreviewFormatArg::Auto => Self::Auto,
            PreviewFormatArg::Terminal => Self::Terminal,
            PreviewFormatArg::Markdown => Self::Markdown,
        }
    }
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print effective configuration with per-key layer provenance, or the shipped defaults.
    Show {
        #[command(flatten)]
        overrides: ServeOverrides,
        /// Print the complete shipped defaults file verbatim.
        #[arg(long)]
        defaults: bool,
    },
    /// Print the JSON Schema (serialized as YAML) for editor autocomplete and validation.
    Schema,
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    /// Enforce Claude Code session custom-title parity on `register` (reads PreToolUse JSON from stdin).
    ClaudePreRegister,
    /// Display inbound `wait_for_message` results via Claude Code's PostToolUse `systemMessage`.
    ClaudePostWaitForMessage,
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

    match cli.command {
        Some(Command::Config {
            action: ConfigCommand::Schema,
        }) => {
            print!("{SHIPPED_SCHEMA}");
            ExitCode::SUCCESS
        }
        Some(Command::Config {
            action: ConfigCommand::Show { defaults: true, .. },
        }) => {
            print!("{SHIPPED_DEFAULTS}");
            ExitCode::SUCCESS
        }
        Some(Command::Config {
            action:
                ConfigCommand::Show {
                    overrides,
                    defaults: false,
                },
        }) => {
            let flags = FlagOverrides::from(&overrides);
            match load_from_environment(overrides.config.as_deref(), &flags) {
                Ok(effective) => {
                    println!("{}", effective.render_with_provenance());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("config error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Hook { action }) => run_hook(action).await,
        Some(Command::Setup {
            broker,
            dry_run,
            clients,
            service,
        }) => {
            let harnesses =
                clients.map(|items| items.into_iter().map(Harness::from).collect::<Vec<_>>());
            run_setup(&broker, dry_run, harnesses, service)
        }
        Some(Command::Launch {
            harness,
            broker,
            bin,
            name,
            mode,
            check_broker,
            healthz_timeout_ms,
            dry_run,
            extra_args,
        }) => {
            run_launch(LaunchRequest {
                harness: harness.into(),
                broker: &broker,
                bin: bin.as_deref(),
                name: name.as_deref(),
                mode: mode.into(),
                check_broker,
                healthz_timeout_ms,
                dry_run,
                extra_args: &extra_args,
            })
            .await
        }
        Some(Command::Preview { config, format }) => run_preview(config.as_deref(), format),
        Some(Command::Status { broker, json }) => {
            let flags = FlagOverrides::from(&broker);
            run_status(broker.config.as_deref(), &flags, json).await
        }
        Some(Command::Sessions { broker, json }) => {
            let flags = FlagOverrides::from(&broker);
            run_sessions(broker.config.as_deref(), &flags, json).await
        }
        Some(Command::CancelWaiter {
            broker,
            session_id,
            all,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            run_cancel_waiter(
                broker.config.as_deref(),
                &flags,
                session_id.as_deref(),
                all,
                json,
            )
            .await
        }
        Some(Command::Serve { overrides }) => {
            let flags = FlagOverrides::from(&overrides);
            match run_server(overrides.config.as_deref(), &flags).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("agentelegraph error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        None => {
            let flags = FlagOverrides::from(&cli.serve);
            match run_server(cli.serve.config.as_deref(), &flags).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("agentelegraph error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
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
        HookCommand::ClaudePostWaitForMessage => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let display_fmt = load_from_environment(None, &FlagOverrides::default())
                    .map(|effective| effective.config.display.to_display_format())
                    .unwrap_or_default();
                if let Some(json_out) =
                    claude::evaluate_post_wait_for_message_with_style(&input, &display_fmt)
                {
                    println!("{json_out}");
                }
            }
            ExitCode::SUCCESS
        }
        HookCommand::AntigravityPreRegister => {
            let mut input = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut input) {
                eprintln!("hook error: {err}");
                return ExitCode::FAILURE;
            }
            let env = antigravity::ConversationServiceEnv::from_env();
            match antigravity::evaluate_payload(&input, env.as_ref()).await {
                Ok(decision) => {
                    println!("{}", decision.to_antigravity_pre_tool_use_json());
                    ExitCode::SUCCESS
                }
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

fn run_setup(
    broker: &BrokerUrlArgs,
    dry_run: bool,
    clients: Option<Vec<Harness>>,
    service: bool,
) -> ExitCode {
    let flags = FlagOverrides::from(broker);
    let effective = match load_from_environment(broker.config.as_deref(), &flags) {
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
    let broker_url = format!("http://{bind_addr}{}", effective.config.server.mcp_path);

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
    if is_temporary_build_path(&bin_path) {
        eprintln!(
            "warning: current executable ({}) looks like a temporary target/debug/ build path; install a stable binary before running setup",
            bin_path.display()
        );
    }
    if service && !cfg!(target_os = "macos") {
        eprintln!(
            "warning: --service generates a macOS launchd plist, which is not used on this OS"
        );
    }
    let selected =
        clients.unwrap_or_else(|| detect_installed_clients(std::env::var_os("PATH").as_deref()));
    let files = plan_setup(&selected, service, &home, &bin_path, &broker_url);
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
        Ok(()) => {
            if service && !dry_run && cfg!(target_os = "macos") {
                let plist_path = launchd_plist_path(&home);
                println!(
                    "Next step: load the launchd agent with:\n  launchctl bootstrap gui/$(id -u) {}",
                    shell_quote(&plist_path.display().to_string())
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("setup error: {err}");
            ExitCode::FAILURE
        }
    }
}

struct LaunchRequest<'a> {
    harness: Harness,
    broker: &'a BrokerEndpointArgs,
    bin: Option<&'a std::path::Path>,
    name: Option<&'a str>,
    mode: RegisterMode,
    check_broker: bool,
    healthz_timeout_ms: u64,
    dry_run: bool,
    extra_args: &'a [String],
}

async fn run_launch(req: LaunchRequest<'_>) -> ExitCode {
    if req.check_broker {
        let flags = FlagOverrides::from(req.broker);
        let effective = match load_from_environment(req.broker.config.as_deref(), &flags) {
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
        if let Err(err) =
            probe_healthz(bind_addr, Duration::from_millis(req.healthz_timeout_ms)).await
        {
            eprintln!("launch error: {err}");
            return ExitCode::from(EXIT_BROKER_UNAVAILABLE);
        }
    }

    let workspace = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("launch error: failed to determine current directory: {err}");
            return ExitCode::FAILURE;
        }
    };
    let spec = build_launch_spec(
        req.harness,
        req.name,
        &workspace,
        req.mode,
        req.extra_args,
        req.bin,
    );

    if req.dry_run {
        println!("{}", format_shell_command(&spec.program, &spec.args));
        return ExitCode::SUCCESS;
    }

    match exec_launch(&spec) {
        Ok(code) => code,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if req.bin.is_some_and(|p| !p.as_os_str().is_empty()) {
                eprintln!("launch error: executable {:?} not found", spec.program);
            } else {
                eprintln!("launch error: \"{}\" not found on PATH", spec.program);
            }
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
    let resp = match fetch_healthz(
        bind_addr,
        Duration::from_millis(DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS),
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("{err}");
            if matches!(
                err,
                HealthzError::Unreachable { .. } | HealthzError::TimedOut { .. }
            ) {
                eprintln!(
                    "hint: start the broker with `agentelegraph serve` (or pass --host/--port)"
                );
            }
            return ExitCode::FAILURE;
        }
    };

    let url = resp.url;
    let status_code = resp.status_code;
    let body = resp.body;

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

    if (200..300).contains(&status_code) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run_sessions(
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
    let url = format!("http://{bind_addr}/sessions");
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
                eprintln!("sessions error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if !http_status.is_success() {
        let error = body
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown broker error");
        eprintln!("sessions error (HTTP {http_status}): {error}");
    } else {
        let sessions = body
            .get("sessions")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        println!("{}", format_sessions_table(sessions));
    }

    if http_status.is_success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run_cancel_waiter(
    config_path: Option<&std::path::Path>,
    flags: &FlagOverrides,
    session_id: Option<&str>,
    all: bool,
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
    let url = format!("http://{bind_addr}/waiters/cancel");
    let payload = if all {
        serde_json::json!({ "all": true })
    } else if let Some(id) = session_id {
        serde_json::json!({ "session_id": id })
    } else {
        eprintln!("cancel-waiter error: pass <session_id> or --all");
        return ExitCode::FAILURE;
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let resp = match client.post(&url).json(&payload).send().await {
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
                eprintln!("cancel-waiter error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if !http_status.is_success() {
        let error = body
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown broker error");
        eprintln!("cancel-waiter error (HTTP {http_status}): {error}");
    } else {
        let cancelled = body
            .get("cancelled")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        println!("Cancelled {cancelled} parked wait_for_message listener(s).");
    }

    if http_status.is_success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn format_sessions_table(sessions: &[serde_json::Value]) -> String {
    if sessions.is_empty() {
        return "No active sessions.".to_owned();
    }

    let rows: Vec<[String; 5]> = sessions
        .iter()
        .map(|s| {
            let id = s
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-");
            let vendor = s
                .get("vendor")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-");
            let unread = s
                .get("unread_count")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
                .to_string();
            let workspace = s
                .get("workspace")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-");
            let description = s
                .get("description")
                .and_then(serde_json::Value::as_str)
                .filter(|d| !d.trim().is_empty())
                .unwrap_or("-");
            [
                id.to_owned(),
                vendor.to_owned(),
                unread,
                workspace.to_owned(),
                description.to_owned(),
            ]
        })
        .collect();

    let headers = ["SESSION", "VENDOR", "UNREAD", "WORKSPACE", "DESCRIPTION"];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    let format_row = |cells: &[&str; 5]| -> String {
        format!(
            "{:<w0$}  {:<w1$}  {:>w2$}  {:<w3$}  {}",
            cells[0],
            cells[1],
            cells[2],
            cells[3],
            cells[4],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
        )
        .trim_end()
        .to_owned()
    };

    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(format_row(&headers));
    for row in &rows {
        let refs = [
            row[0].as_str(),
            row[1].as_str(),
            row[2].as_str(),
            row[3].as_str(),
            row[4].as_str(),
        ];
        lines.push(format_row(&refs));
    }
    lines.join("\n")
}

async fn run_server(
    config_path: Option<&std::path::Path>,
    flags: &FlagOverrides,
) -> Result<(), Box<dyn std::error::Error>> {
    let effective = load_from_environment(config_path, flags)?;
    let config = effective.config;

    let filter = EnvFilter::try_new(config.logging.level.as_str())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let db_path = config.resolved_db_path(home.as_deref());
    let store = SqliteStore::open(&db_path, config.storage.busy_timeout_ms)?;
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.to_display_format(),
    );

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

fn run_preview(config_path: Option<&std::path::Path>, format: PreviewFormatArg) -> ExitCode {
    let effective = match load_from_environment(config_path, &FlagOverrides::default()) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let is_tty = std::io::stdout().is_terminal();
    let in_agent_context = AGENT_CONTEXT_ENV_VARS
        .iter()
        .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()));
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());

    let target = detect_render_target(format.into(), is_tty, in_agent_context, no_color);
    let display_fmt = effective.config.display.to_display_format();
    println!("{}", render_example_exchange(&display_fmt, target));
    ExitCode::SUCCESS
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

    #[test]
    fn cli_scopes_server_overrides_per_subcommand() {
        assert!(Cli::try_parse_from(["agentelegraph", "--port", "8080"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "serve", "--port", "8080"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "status", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from(["agentelegraph", "sessions", "--port", "8080", "--json"]).is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "list", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "cancel-waiter",
                "agy-main",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "cancel-waiter", "--all", "--port", "8080"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "cancel-waiter"]).is_err());
        assert!(
            Cli::try_parse_from(["agentelegraph", "cancel-waiter", "agy-main", "--all"]).is_err()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "setup",
                "--port",
                "8080",
                "--mcp-path",
                "/custom"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--bin",
                "/opt/wrappers/agy-env",
                "--check-broker",
                "--healthz-timeout-ms",
                "250",
                "--port",
                "8080",
                "--dry-run"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--require-broker"]).is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--healthz-timeout-ms",
                "0"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--db-path", ":memory:"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "hook",
                "claude-pre-register",
                "--port",
                "8080"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "preview"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "markdown"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "preview",
                "--format",
                "terminal",
                "--config",
                "/tmp/config.yaml"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "invalid"]).is_err());
        assert!(Cli::try_parse_from(["agentelegraph", "config", "show"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "config", "show", "--defaults"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "config", "schema"]).is_ok());
    }

    #[test]
    fn format_sessions_table_renders_empty_and_populated_rows() {
        assert_eq!(format_sessions_table(&[]), "No active sessions.");
        let rows = vec![
            serde_json::json!({
                "session_id": "agy-main",
                "vendor": "antigravity",
                "unread_count": 2,
                "workspace": "/repo",
                "description": "broker work"
            }),
            serde_json::json!({
                "session_id": "claude-review",
                "vendor": "claude-code",
                "unread_count": 0,
                "workspace": "/repo",
                "description": null
            }),
        ];
        let table = format_sessions_table(&rows);
        assert!(table.contains("SESSION"));
        assert!(table.contains("agy-main"));
        assert!(table.contains("antigravity"));
        assert!(table.contains("claude-review"));
        assert!(table.contains("broker work"));
    }

    #[test]
    fn format_shell_command_quotes_bin_override_paths_with_spaces() {
        let ws = std::path::Path::new("/tmp/my-repo");
        let spec = build_launch_spec(
            Harness::Antigravity,
            Some("my-agy"),
            ws,
            RegisterMode::Listen,
            &[],
            Some(std::path::Path::new("/opt/my wrappers/agy-env")),
        );
        assert_eq!(
            format_shell_command(&spec.program, &spec.args),
            "'/opt/my wrappers/agy-env' --prompt-interactive '/agentelegraph register as \"my-agy\"'"
        );
    }

    #[tokio::test]
    async fn run_launch_check_broker_succeeds_when_healthy_and_fails_with_69_when_unavailable() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;

        // 1. Healthy broker -> ExitCode::SUCCESS with --dry-run
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "status": "ok" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let broker = BrokerEndpointArgs {
            config: None,
            host: Some(addr.ip().to_string()),
            port: Some(addr.port()),
        };
        let ok_code = run_launch(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &broker,
            bin: Some(std::path::Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: RegisterMode::Listen,
            check_broker: true,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(ok_code, ExitCode::SUCCESS);
        server.abort();

        // 2. Closed port -> EXIT_BROKER_UNAVAILABLE (69)
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let closed_broker = BrokerEndpointArgs {
            config: None,
            host: Some(closed_addr.ip().to_string()),
            port: Some(closed_addr.port()),
        };
        let closed_code = run_launch(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &closed_broker,
            bin: Some(std::path::Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: RegisterMode::Listen,
            check_broker: true,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(closed_code, ExitCode::from(EXIT_BROKER_UNAVAILABLE));

        // 3. Without --check-broker, --dry-run succeeds even on a closed port
        let unchecked_code = run_launch(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &closed_broker,
            bin: Some(std::path::Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: RegisterMode::Listen,
            check_broker: false,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(unchecked_code, ExitCode::SUCCESS);
    }
}
