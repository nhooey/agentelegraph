use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentelegraph::core::Harness;
use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

pub(crate) const EXIT_OK: u8 = 0;
pub(crate) const EXIT_FAIL: u8 = 1;
pub(crate) const EXIT_USAGE: u8 = 2;
pub(crate) const EXIT_TIMEOUT: u8 = 3;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DriverError {
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    Runtime(String),
    #[error("{0}")]
    Timeout(String),
}

impl DriverError {
    pub(crate) const fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => EXIT_USAGE,
            Self::Runtime(_) => EXIT_FAIL,
            Self::Timeout(_) => EXIT_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Backend {
    Tmux,
}

impl Backend {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scenario {
    Mock,
    Live,
}

impl Scenario {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Live => "live",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum TransportArg {
    #[default]
    #[value(name = "stdio-proxy")]
    StdioProxy,
    #[value(name = "direct-http")]
    DirectHttp,
}

impl TransportArg {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::StdioProxy => "stdio-proxy",
            Self::DirectHttp => "direct-http",
        }
    }

    pub(crate) const fn to_setup_mode(self) -> agentelegraph::setup::McpTransportMode {
        match self {
            Self::StdioProxy => agentelegraph::setup::McpTransportMode::StdioProxy,
            Self::DirectHttp => agentelegraph::setup::McpTransportMode::DirectHttp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum WorkflowKind {
    Core,
    SyncReply,
    Restart,
    Continue,
}

impl WorkflowKind {
    pub(crate) const ALL: [Self; 4] = [Self::Core, Self::SyncReply, Self::Restart, Self::Continue];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::SyncReply => "sync-reply",
            Self::Restart => "restart",
            Self::Continue => "continue",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowSet {
    kinds: BTreeSet<WorkflowKind>,
}

impl WorkflowSet {
    pub(crate) fn core_only() -> Self {
        Self {
            kinds: BTreeSet::from([WorkflowKind::Core]),
        }
    }

    pub(crate) fn has(&self, kind: WorkflowKind) -> bool {
        self.kinds.contains(&kind)
    }

    pub(crate) fn kinds(&self) -> Vec<WorkflowKind> {
        self.kinds.iter().copied().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandKind {
    Run,
    Plan,
    Observe,
    Apply,
    Verify,
    Teardown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CheckpointSpec {
    pub(crate) label: String,
    pub(crate) seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) millis: Option<u64>,
}

impl CheckpointSpec {
    pub(crate) const fn duration(&self) -> Duration {
        match self.millis {
            Some(ms) => Duration::from_millis(ms),
            None => Duration::from_secs(self.seconds),
        }
    }
}

/// Typed harness identifier for a mux e2e peer (either deterministic `mock` or a real [`Harness`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PeerHarness {
    Mock,
    Live(Harness),
}

impl PeerHarness {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Live(harness) => harness.binary_name(),
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("mock") {
            return Some(Self::Mock);
        }
        Harness::parse(trimmed).map(Self::Live)
    }
}

impl fmt::Display for PeerHarness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for PeerHarness {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PeerHarness {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unsupported peer harness: {raw}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerInput {
    pub(crate) role: String,
    pub(crate) harness: PeerHarness,
    pub(crate) vendor: String,
}

#[derive(Debug, Clone, Args)]
pub(crate) struct CommonOpts {
    /// Multiplexer backend adapter (default: tmux)
    #[arg(long = "backend", value_enum, default_value_t = Backend::Tmux)]
    pub(crate) backend: Backend,

    /// Test peer scenario: offline deterministic mock or real AI CLIs (default: mock)
    #[arg(long = "scenario", value_enum, default_value_t = Scenario::Mock)]
    pub(crate) scenario: Scenario,

    /// Comma-separated peer list (mock default: peer-alpha,peer-beta; live default: agy,claude,codex,opencode)
    #[arg(long = "agents")]
    pub(crate) agents: Option<String>,

    /// Unique descriptive run identifier (default: run-YYYYMMDD-HHMMSS-pid<pid>)
    #[arg(long = "run-id")]
    pub(crate) run_id: Option<String>,

    /// Bounded wait timeout in seconds (mock default: 45; live default: 120)
    #[arg(long = "timeout-seconds")]
    pub(crate) timeout_seconds: Option<String>,

    /// Strictly increasing soak durations in humantime format (e.g. 50ms,100ms or 10s,1m30s,5m,2h)
    #[arg(long = "checkpoints")]
    pub(crate) checkpoints: Option<String>,

    /// MCP transport mode for harness plugins: stdio-proxy or direct-http (default: stdio-proxy)
    #[arg(long = "transport", value_enum, default_value_t = TransportArg::StdioProxy)]
    pub(crate) transport: TransportArg,

    /// Comma-separated verification workflows: core, sync-reply, restart, continue, all (default: core)
    #[arg(long = "workflows")]
    pub(crate) workflows: Option<String>,

    /// Path to agentelegraph binary (default: resolve agentelegraph on PATH)
    #[arg(long = "broker-bin")]
    pub(crate) broker_bin: Option<String>,

    /// Parent directory for agentelegraph-e2e-<run-id> workspace (default: $TMPDIR or /tmp)
    #[arg(long = "state-dir")]
    pub(crate) state_dir: Option<PathBuf>,

    /// Preserve run workspace, SQLite database, and logs on teardown
    #[arg(long = "keep-temp")]
    pub(crate) keep_temp: bool,

    /// Preview planned operations without mutating state
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,

    /// Emit machine-readable JSON on stdout (diagnostics go to stderr)
    #[arg(long = "json")]
    pub(crate) json: bool,

    /// Show help information
    #[arg(long = "help", action = ArgAction::Help)]
    pub(crate) help: Option<bool>,
}

#[derive(Debug, Clone, Args)]
pub(crate) struct RoleLaunchArgs {
    #[arg(long = "pid-file")]
    pub(crate) pid_file: PathBuf,

    #[arg(long = "work-dir")]
    pub(crate) work_dir: PathBuf,

    #[arg(long = "env")]
    pub(crate) envs: Vec<String>,

    #[arg(last = true, required = true)]
    pub(crate) command: Vec<String>,
}

#[derive(Debug, Clone, Args)]
pub(crate) struct MockPeerArgs {
    #[arg(long = "run-id")]
    pub(crate) run_id: String,

    #[arg(long = "role")]
    pub(crate) role: String,

    #[arg(long = "session-id")]
    pub(crate) session_id: Option<String>,

    #[arg(long = "vendor", default_value = "mock")]
    pub(crate) vendor: String,

    #[arg(long = "workspace")]
    pub(crate) workspace: String,

    #[arg(long = "mcp-url")]
    pub(crate) mcp_url: String,

    #[arg(long = "transport", value_enum, default_value_t = TransportArg::DirectHttp)]
    pub(crate) transport: TransportArg,

    #[arg(long = "broker-bin")]
    pub(crate) broker_bin: Option<String>,

    #[arg(long = "state-file")]
    pub(crate) state_file: Option<PathBuf>,

    #[arg(long = "resume")]
    pub(crate) resume: bool,
}

#[derive(Debug, Parser)]
#[command(
    name = "agentelegraph-mux-e2e",
    about = "Declarative multiplexer integration test driver for agentelegraph",
    disable_help_flag = true,
    disable_help_subcommand = true,
    disable_version_flag = true,
    after_help = "EXIT CODES:\n  0  Pass / converged / help printed\n  1  Assertion or runtime failure\n  2  CLI usage or argument validation error\n  3  Bounded wait timeout exceeded"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<CliSubcommand>,

    #[command(flatten)]
    pub(crate) opts: CommonOpts,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CliSubcommand {
    /// Execute plan -> apply -> verify with automatic teardown
    #[command(
        name = "run",
        about = "agentelegraph-mux-e2e run - Execute plan -> apply -> verify with automatic teardown",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Run(CommonOpts),

    /// Print declarative reconciliation plan without mutating state
    #[command(
        name = "plan",
        about = "agentelegraph-mux-e2e plan - Print declarative reconciliation plan without mutating state",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Plan(CommonOpts),

    /// Read fresh observed state without mutating state
    #[command(
        name = "observe",
        about = "agentelegraph-mux-e2e observe - Read fresh observed state without mutating state",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Observe(CommonOpts),

    /// Idempotently converge workspace, mux panes, broker, and peers
    #[command(
        name = "apply",
        about = "agentelegraph-mux-e2e apply - Idempotently converge workspace, mux panes, broker, and peers",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Apply(CommonOpts),

    /// Verify MCP tools, sessions, round-trip delivery, and PTY output
    #[command(
        name = "verify",
        about = "agentelegraph-mux-e2e verify - Verify MCP tools, sessions, round-trip delivery, and PTY output",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Verify(CommonOpts),

    /// Stop run-owned processes, mux target, and temp workspace
    #[command(
        name = "teardown",
        about = "agentelegraph-mux-e2e teardown - Stop run-owned processes, mux target, and temp workspace",
        disable_help_flag = true,
        disable_version_flag = true
    )]
    Teardown(CommonOpts),

    /// Internal role-isolated launcher used inside mux panes.
    #[command(name = "_role-launch", hide = true, disable_help_flag = true)]
    RoleLaunch(RoleLaunchArgs),

    /// Internal interactive PTY mock MCP peer used in --scenario mock.
    #[command(name = "_mock-peer", hide = true, disable_help_flag = true)]
    MockPeer(MockPeerArgs),
}

/// Validated runtime configuration for any public subcommand.
#[derive(Debug, Clone)]
pub(crate) struct RunConfig {
    pub(crate) command: CommandKind,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) workflows: WorkflowSet,
    pub(crate) run_id: String,
    pub(crate) timeout_seconds: u64,
    pub(crate) checkpoints: Vec<CheckpointSpec>,
    pub(crate) checkpoints_raw: String,
    pub(crate) peers: Vec<PeerInput>,
    pub(crate) broker_bin_opt: Option<String>,
    pub(crate) run_dir: PathBuf,
    pub(crate) keep_temp: bool,
    pub(crate) dry_run: bool,
    pub(crate) json: bool,
}

impl RunConfig {
    pub(crate) fn prefix(&self) -> String {
        format!("agentelegraph-e2e-{}", self.run_id)
    }

    pub(crate) fn log_info(&self, msg: &str) {
        if self.json {
            eprintln!("[{}] {msg}", self.run_id);
        } else {
            println!("{msg}");
        }
    }
}

pub(crate) enum ParsedAction {
    Run(RunConfig),
    RoleLaunch(RoleLaunchArgs),
    MockPeer(MockPeerArgs),
}

pub(crate) fn resolve_cli(cli: Cli) -> Result<ParsedAction, DriverError> {
    let (command, opts) = match cli.command {
        None => (CommandKind::Run, cli.opts),
        Some(CliSubcommand::Run(o)) => (CommandKind::Run, o),
        Some(CliSubcommand::Plan(o)) => (CommandKind::Plan, o),
        Some(CliSubcommand::Observe(o)) => (CommandKind::Observe, o),
        Some(CliSubcommand::Apply(o)) => (CommandKind::Apply, o),
        Some(CliSubcommand::Verify(o)) => (CommandKind::Verify, o),
        Some(CliSubcommand::Teardown(o)) => (CommandKind::Teardown, o),
        Some(CliSubcommand::RoleLaunch(args)) => return Ok(ParsedAction::RoleLaunch(args)),
        Some(CliSubcommand::MockPeer(args)) => return Ok(ParsedAction::MockPeer(args)),
    };

    let agents_raw = opts.agents.unwrap_or_else(|| match opts.scenario {
        Scenario::Mock => "peer-alpha,peer-beta".to_owned(),
        Scenario::Live => "agy,claude,codex,opencode".to_owned(),
    });
    let peers = parse_peers_spec(&agents_raw, opts.scenario)?;

    let timeout_seconds = match opts.timeout_seconds {
        Some(raw) => parse_positive_timeout(&raw)?,
        None => match opts.scenario {
            Scenario::Mock => 45,
            Scenario::Live => 120,
        },
    };

    let run_id = match opts.run_id {
        Some(raw) => {
            validate_run_id(&raw)?;
            raw
        }
        None => generate_default_run_id(),
    };

    let checkpoints_raw = opts.checkpoints.unwrap_or_default();
    let checkpoints = parse_checkpoints(&checkpoints_raw)?;

    let workflows = match opts.workflows {
        Some(raw) => parse_workflows(&raw)?,
        None => WorkflowSet::core_only(),
    };

    let state_dir_raw = opts.state_dir.unwrap_or_else(default_state_dir);
    let state_dir_real = canonicalize_missing(&state_dir_raw);
    let run_dir = state_dir_real.join(format!("agentelegraph-e2e-{run_id}"));

    Ok(ParsedAction::Run(RunConfig {
        command,
        backend: opts.backend,
        scenario: opts.scenario,
        transport: opts.transport,
        workflows,
        run_id,
        timeout_seconds,
        checkpoints,
        checkpoints_raw,
        peers,
        broker_bin_opt: opts.broker_bin,
        run_dir,
        keep_temp: opts.keep_temp,
        dry_run: opts.dry_run,
        json: opts.json,
    }))
}

fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg);
    }
    if let Ok(tmp) = std::env::var("TMPDIR")
        && !tmp.trim().is_empty()
    {
        return PathBuf::from(tmp);
    }
    PathBuf::from("/tmp")
}

/// Canonicalizes the longest existing ancestor of `path` and re-appends missing
/// trailing components (portable equivalent of `realpath --canonicalize-missing`).
pub(crate) fn canonicalize_missing(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut missing = Vec::new();
    let mut cursor = abs.as_path();
    while let Some(parent) = cursor.parent() {
        if let Ok(real_parent) = std::fs::canonicalize(parent) {
            let mut result = real_parent;
            if let Some(name) = cursor.file_name() {
                result.push(name);
            }
            for comp in missing.into_iter().rev() {
                result.push(comp);
            }
            return result;
        }
        if let Some(name) = cursor.file_name() {
            missing.push(name.to_os_string());
        }
        cursor = parent;
    }
    abs
}

pub(crate) fn validate_run_id(raw: &str) -> Result<(), DriverError> {
    let bytes = raw.as_bytes();
    let valid_len = !bytes.is_empty() && bytes.len() <= 64;
    let first_ok = bytes.first().is_some_and(|b| b.is_ascii_alphanumeric());
    let rest_ok = bytes
        .iter()
        .skip(1)
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'));
    if valid_len && first_ok && rest_ok {
        Ok(())
    } else {
        Err(DriverError::Usage(format!(
            "--run-id must match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,63}}$ (got: {raw})"
        )))
    }
}

pub(crate) fn parse_positive_timeout(raw: &str) -> Result<u64, DriverError> {
    let bytes = raw.as_bytes();
    let first_ok = bytes.first().is_some_and(|b| matches!(*b, b'1'..=b'9'));
    let rest_ok = bytes.iter().skip(1).all(u8::is_ascii_digit);
    if first_ok
        && rest_ok
        && let Ok(val) = raw.parse::<u64>()
        && val > 0
    {
        return Ok(val);
    }
    Err(DriverError::Usage(format!(
        "--timeout-seconds must be a positive integer (got: {raw})"
    )))
}

pub(crate) fn role_slot_name(index: usize) -> String {
    match index {
        0 => "peer-alpha".to_owned(),
        1 => "peer-beta".to_owned(),
        2 => "peer-gamma".to_owned(),
        3 => "peer-delta".to_owned(),
        other => format!("peer-{}", other + 1),
    }
}

fn is_valid_mock_peer_name(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let valid_len = !bytes.is_empty() && bytes.len() <= 32;
    let first_ok = bytes
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let rest_ok = bytes
        .iter()
        .skip(1)
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    valid_len && first_ok && rest_ok
}

pub(crate) fn parse_peers_spec(
    raw_agents: &str,
    scenario: Scenario,
) -> Result<Vec<PeerInput>, DriverError> {
    let items: Vec<&str> = raw_agents.split(',').collect();
    if items.len() < 2 {
        return Err(DriverError::Usage(format!(
            "--agents must specify at least 2 peers (got: {raw_agents})"
        )));
    }

    let mut seen_roles = BTreeSet::new();
    let mut peers = Vec::with_capacity(items.len());

    for (idx, raw_item) in items.into_iter().enumerate() {
        let item = raw_item.trim();
        if item.is_empty() {
            return Err(DriverError::Usage(format!(
                "--agents contains an empty entry: {raw_agents}"
            )));
        }

        let (role, harness, vendor) = match scenario {
            Scenario::Mock => {
                let lower = item.to_ascii_lowercase();
                if !is_valid_mock_peer_name(&lower) {
                    return Err(DriverError::Usage(format!(
                        "invalid mock peer name '{item}' (allowed: [a-z0-9-])"
                    )));
                }
                let role = if lower.starts_with("peer-") {
                    lower
                } else {
                    format!("peer-{lower}")
                };
                (role, PeerHarness::Mock, "mock".to_owned())
            }
            Scenario::Live => {
                let Some(harness) = Harness::parse(item) else {
                    return Err(DriverError::Usage(format!(
                        "unsupported live agent '{item}' (expected: agy, claude, codex, grok, opencode)"
                    )));
                };
                (
                    role_slot_name(idx),
                    PeerHarness::Live(harness),
                    harness.canonical_vendor_label().to_owned(),
                )
            }
        };

        if !seen_roles.insert(role.clone()) {
            return Err(DriverError::Usage(format!(
                "duplicate peer role '{role}' derived from --agents={raw_agents}"
            )));
        }

        peers.push(PeerInput {
            role,
            harness,
            vendor,
        });
    }

    Ok(peers)
}

fn parse_checkpoint_duration(item: &str) -> Result<Duration, DriverError> {
    let duration = humantime::parse_duration(item).map_err(|err| {
        DriverError::Usage(format!(
            "invalid --checkpoints duration '{item}' ({err}; expected humantime duration such as 50ms, 10s, 1m30s, 2h)"
        ))
    })?;
    if duration.is_zero() {
        return Err(DriverError::Usage(format!(
            "invalid --checkpoints duration '{item}' (must be greater than 0)"
        )));
    }
    if duration.subsec_nanos() % 1_000_000 != 0 {
        return Err(DriverError::Usage(format!(
            "invalid --checkpoints duration '{item}' (sub-millisecond precision is not supported)"
        )));
    }
    Ok(duration)
}

fn checkpoint_spec_from_duration(
    label: &str,
    duration: Duration,
) -> Result<CheckpointSpec, DriverError> {
    let millis = if duration.subsec_nanos() == 0 {
        None
    } else {
        let ms = u64::try_from(duration.as_millis()).map_err(|_| {
            DriverError::Usage(format!(
                "invalid --checkpoints duration '{label}' (overflow)"
            ))
        })?;
        Some(ms)
    };
    Ok(CheckpointSpec {
        label: label.to_owned(),
        seconds: duration.as_secs(),
        millis,
    })
}

pub(crate) fn parse_checkpoints(raw_checkpoints: &str) -> Result<Vec<CheckpointSpec>, DriverError> {
    if raw_checkpoints.is_empty() {
        return Ok(Vec::new());
    }
    if raw_checkpoints.starts_with(',')
        || raw_checkpoints.ends_with(',')
        || raw_checkpoints.contains(",,")
    {
        return Err(DriverError::Usage(format!(
            "--checkpoints contains an empty entry: {raw_checkpoints}"
        )));
    }

    let (specs, _) = raw_checkpoints.split(',').try_fold(
        (Vec::new(), None::<Duration>),
        |(mut specs, prev), raw_item| {
            let item = raw_item.trim();
            if item.is_empty() {
                return Err(DriverError::Usage(format!(
                    "--checkpoints contains an empty entry: {raw_checkpoints}"
                )));
            }
            let duration = parse_checkpoint_duration(item)?;
            if let Some(prev_duration) = prev
                && duration <= prev_duration
            {
                return Err(DriverError::Usage(format!(
                    "--checkpoints durations must be strictly increasing (got '{item}' after {})",
                    humantime::format_duration(prev_duration)
                )));
            }
            specs.push(checkpoint_spec_from_duration(item, duration)?);
            Ok((specs, Some(duration)))
        },
    )?;

    Ok(specs)
}

pub(crate) fn parse_workflows(raw: &str) -> Result<WorkflowSet, DriverError> {
    if raw.trim().is_empty() {
        return Err(DriverError::Usage(
            "--workflows must not be empty (expected comma-separated: core, sync-reply, restart, continue, all)"
                .to_owned(),
        ));
    }
    if raw.starts_with(',') || raw.ends_with(',') || raw.contains(",,") {
        return Err(DriverError::Usage(format!(
            "--workflows contains an empty entry: {raw}"
        )));
    }

    let mut kinds = BTreeSet::new();
    for raw_item in raw.split(',') {
        let item = raw_item.trim().to_ascii_lowercase();
        match item.as_str() {
            "core" => {
                kinds.insert(WorkflowKind::Core);
            }
            "sync-reply" => {
                kinds.insert(WorkflowKind::SyncReply);
            }
            "restart" => {
                kinds.insert(WorkflowKind::Restart);
            }
            "continue" => {
                kinds.insert(WorkflowKind::Continue);
            }
            "all" => {
                kinds.extend(WorkflowKind::ALL);
            }
            "" => {
                return Err(DriverError::Usage(format!(
                    "--workflows contains an empty entry: {raw}"
                )));
            }
            other => {
                return Err(DriverError::Usage(format!(
                    "unsupported --workflows entry '{other}' (expected: core, sync-reply, restart, continue, all)"
                )));
            }
        }
    }

    Ok(WorkflowSet { kinds })
}

fn generate_default_run_id() -> String {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let pid = std::process::id();
    format!("run-{stamp}-pid{pid}")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_checkpoints_accepts_strictly_increasing_and_rejects_bad() {
        let ok = parse_checkpoints("50ms,500ms,1s500ms,10s,1m,1m30s,2h").unwrap();
        assert_eq!(
            ok,
            vec![
                CheckpointSpec {
                    label: "50ms".to_owned(),
                    seconds: 0,
                    millis: Some(50),
                },
                CheckpointSpec {
                    label: "500ms".to_owned(),
                    seconds: 0,
                    millis: Some(500),
                },
                CheckpointSpec {
                    label: "1s500ms".to_owned(),
                    seconds: 1,
                    millis: Some(1_500),
                },
                CheckpointSpec {
                    label: "10s".to_owned(),
                    seconds: 10,
                    millis: None,
                },
                CheckpointSpec {
                    label: "1m".to_owned(),
                    seconds: 60,
                    millis: None,
                },
                CheckpointSpec {
                    label: "1m30s".to_owned(),
                    seconds: 90,
                    millis: None,
                },
                CheckpointSpec {
                    label: "2h".to_owned(),
                    seconds: 7_200,
                    millis: None,
                },
            ]
        );
        assert_eq!(ok[0].duration(), Duration::from_millis(50));
        assert_eq!(ok[2].duration(), Duration::from_millis(1_500));
        assert_eq!(ok[3].duration(), Duration::from_secs(10));
        assert_eq!(ok[5].duration(), Duration::from_secs(90));
        assert_eq!(ok[6].duration(), Duration::from_secs(7_200));
        assert!(parse_checkpoints("").unwrap().is_empty());

        let spaced = parse_checkpoints("10s, 1m 30s").unwrap();
        assert_eq!(spaced[1].label, "1m 30s");
        assert_eq!(spaced[1].duration(), Duration::from_secs(90));

        for bad in [
            "5m,1m",
            "0s",
            "0ms",
            "0m0s",
            "abc",
            "1s,1s",
            "50ms,50ms",
            "1000ms,1s",
            "60s,1m",
            "90s,1m30s",
            "1s,",
            ",1s",
            "1s,,2s",
            "1s, ,2s",
            "   ",
            "-5s",
            "10",
            "500us",
            "1s500us",
            "999999999999999999999999s",
        ] {
            assert!(
                parse_checkpoints(bad).is_err(),
                "expected error for checkpoint {bad:?}"
            );
        }
    }

    #[test]
    fn parse_peers_spec_validates_mock_and_live() {
        let mock = parse_peers_spec("peer-alpha,beta", Scenario::Mock).unwrap();
        assert_eq!(mock[0].role, "peer-alpha");
        assert_eq!(mock[1].role, "peer-beta");
        assert!(parse_peers_spec("peer-alpha", Scenario::Mock).is_err());

        let live = parse_peers_spec("agy,claude,codex,opencode", Scenario::Live).unwrap();
        assert_eq!(live.len(), 4);
        assert_eq!(live[0].role, "peer-alpha");
        assert_eq!(live[0].vendor, "antigravity");
        assert_eq!(live[3].role, "peer-delta");
        assert_eq!(live[3].vendor, "opencode");
        assert!(parse_peers_spec("agy,unknown-cli", Scenario::Live).is_err());
    }

    #[test]
    fn validate_run_id_rejects_traversal() {
        assert!(validate_run_id("plan-tmux-01").is_ok());
        assert!(validate_run_id("../escape").is_err());
        assert!(validate_run_id("").is_err());
    }

    #[test]
    fn parse_workflows_accepts_valid_sets_and_rejects_bad() {
        let core = parse_workflows("core").unwrap();
        assert_eq!(core.kinds(), vec![WorkflowKind::Core]);
        assert!(core.has(WorkflowKind::Core));
        assert!(!core.has(WorkflowKind::SyncReply));

        let all = parse_workflows("all").unwrap();
        assert_eq!(
            all.kinds(),
            vec![
                WorkflowKind::Core,
                WorkflowKind::SyncReply,
                WorkflowKind::Restart,
                WorkflowKind::Continue,
            ]
        );

        let subset = parse_workflows("continue, sync-reply").unwrap();
        assert_eq!(
            subset.kinds(),
            vec![WorkflowKind::SyncReply, WorkflowKind::Continue]
        );

        for bad in [
            "",
            "   ",
            "bogus",
            "core,",
            ",core",
            "core,,restart",
            "core, ",
        ] {
            assert!(
                parse_workflows(bad).is_err(),
                "expected error for workflows {bad:?}"
            );
        }
    }

    #[test]
    fn generate_default_run_id_matches_expected_format() {
        let id = generate_default_run_id();
        assert!(validate_run_id(&id).is_ok(), "unexpected run_id: {id}");
        let expected_suffix = format!("-pid{}", std::process::id());
        let body = id
            .strip_prefix("run-")
            .and_then(|rest| rest.strip_suffix(&expected_suffix))
            .expect("run_id must match run-YYYYMMDD-HHMMSS-pid<pid>");
        let (date, time) = body.split_once('-').expect("timestamp must have '-'");
        assert_eq!(date.len(), 8);
        assert!(date.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(time.len(), 6);
        assert!(time.bytes().all(|b| b.is_ascii_digit()));
    }

    #[test]
    fn cli_help_and_usage_validation_follow_long_option_contract() {
        use clap::Parser;

        let parse_with_bin = |args: &[&str]| {
            let mut argv = Vec::with_capacity(args.len() + 1);
            argv.push("agentelegraph-mux-e2e");
            argv.extend_from_slice(args);
            Cli::try_parse_from(argv)
        };

        let top_help = parse_with_bin(&["--help"]).expect_err("--help must exit cleanly");
        assert_eq!(top_help.exit_code(), 0);
        let top_stdout = top_help.to_string();
        for expected in [
            "plan",
            "observe",
            "apply",
            "verify",
            "teardown",
            "run",
            "--backend",
            "--scenario",
            "--agents",
            "--run-id",
            "--timeout-seconds",
            "--checkpoints",
            "--transport",
            "--workflows",
            "--broker-bin",
            "--state-dir",
            "--keep-temp",
            "--dry-run",
            "--json",
            "--help",
            "0",
            "1",
            "2",
            "3",
        ] {
            assert!(
                top_stdout.contains(expected),
                "top-level --help missing {expected:?}:\n{top_stdout}"
            );
        }

        for subcmd in ["plan", "observe", "apply", "verify", "teardown", "run"] {
            let sub_help = parse_with_bin(&[subcmd, "--help"])
                .expect_err("subcommand --help must exit cleanly");
            assert_eq!(sub_help.exit_code(), 0, "{subcmd} --help failed");
            let sub_stdout = sub_help.to_string();
            assert!(
                sub_stdout.contains(&format!("agentelegraph-mux-e2e {subcmd}")),
                "{subcmd} --help missing subcommand header:\n{sub_stdout}"
            );
        }

        let bad_cases: &[&[&str]] = &[
            &["-h"],
            &["-j"],
            &["plan", "-b", "tmux"],
            &["--unknown-flag"],
            &["--backend", "screen"],
            &["--scenario", "bogus"],
            &["--timeout-seconds", "0"],
            &["--agents", "peer-alpha"],
            &["--scenario", "live", "--agents", "agy,unknown-cli"],
            &["--run-id", "../escape"],
            &["--checkpoints", "5m,1m"],
            &["--checkpoints", "0s"],
            &["--checkpoints", "abc"],
            &["--checkpoints", "1s,1s"],
            &["--checkpoints", "60s,1m"],
            &["--checkpoints", "1s,"],
            &["--checkpoints", ",1s"],
            &["--checkpoints", "-5s"],
            &["--checkpoints", "10"],
            &["--transport", "bogus"],
            &["--workflows", ""],
            &["--workflows", "bogus"],
            &["--workflows", "core,"],
            &["--workflows", ",core"],
            &["--workflows", "core,,restart"],
            &["unexpected-positional"],
        ];

        for args in bad_cases {
            let exit_code = match parse_with_bin(args) {
                Ok(parsed) => match resolve_cli(parsed) {
                    Ok(_) => {
                        panic!("expected usage error for {args:?}, but resolve_cli succeeded")
                    }
                    Err(err) => err.exit_code(),
                },
                Err(err) => {
                    if err.exit_code() == 0 {
                        EXIT_OK
                    } else {
                        EXIT_USAGE
                    }
                }
            };
            assert_eq!(
                exit_code, EXIT_USAGE,
                "expected usage exit code {EXIT_USAGE} for {args:?}, got {exit_code}"
            );
        }
    }
}
