#![forbid(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::{ArgAction, Parser, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";
const CANARY_PARK_TOOL: &str = "canary_park";
const CANARY_PING_TOOL: &str = "canary_ping";
const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const TURN1_TOOLS_LIST_DELAY_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CheckSelection {
    All,
    ExitHang,
    Turn1McpRace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeKind {
    ExitHang,
    Turn1McpRace,
}

impl ProbeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ExitHang => "exit-hang",
            Self::Turn1McpRace => "turn1-mcp-race",
        }
    }

    const fn spec(self) -> ProbeSpec {
        match self {
            Self::ExitHang => ProbeSpec {
                name: "exit-hang",
                summary: "Verify whether bare agy cancels parked background MCP tools on /exit instead of hanging.",
                pr_ref: "PR #49",
                workaround_files: &["src/launch/exit_banner.rs", "src/launch/pty.rs"],
                workaround_symbols: &["ExitBannerWatcher"],
                retirement_guidance: "Remove ExitBannerWatcher in src/launch/exit_banner.rs and its PTY cancel-waiter hook in src/launch/pty.rs (PR #49).",
            },
            Self::Turn1McpRace => ProbeSpec {
                name: "turn1-mcp-race",
                summary: "Verify whether bare agy waits for delayed MCP tools/list before executing turn 1 of --prompt-interactive.",
                pr_ref: "PR #50",
                workaround_files: &["src/launch/pty.rs"],
                workaround_symbols: &["PromptReadyWatcher", "post-tools/list PTY injector"],
                retirement_guidance: "Remove PromptReadyWatcher and the post-tools/list PTY prompt injector in src/launch/pty.rs (PR #50).",
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ProbeStatus {
    StillBroken,
    Fixed,
    Inconclusive,
}

impl ProbeStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::StillBroken => "still-broken",
            Self::Fixed => "fixed",
            Self::Inconclusive => "inconclusive",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
struct ProbeSpec {
    name: &'static str,
    summary: &'static str,
    pr_ref: &'static str,
    workaround_files: &'static [&'static str],
    workaround_symbols: &'static [&'static str],
    retirement_guidance: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ExitHangObservation {
    parked_tool_called: bool,
    banner_seen: bool,
    cancel_notification_seen: bool,
    delete_mcp_seen: bool,
    stream_closed_by_client: bool,
    exited_cleanly_after_banner: bool,
    timed_out: bool,
    auth_or_network_error: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Turn1RaceObservation {
    tools_list_requested: bool,
    tools_list_delay_ms: u64,
    probe_tool_called_on_turn1: bool,
    turn1_completed: bool,
    tool_missing_reported: bool,
    timed_out: bool,
    auth_or_network_error: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct ProbeResult {
    check: &'static str,
    status: ProbeStatus,
    reason: String,
    pr_ref: &'static str,
    workaround_files: &'static [&'static str],
    workaround_symbols: &'static [&'static str],
    retirement_guidance: &'static str,
    signals: Value,
}

#[derive(Debug, Clone, Serialize)]
struct RetireableWorkaround {
    check: &'static str,
    pr_ref: &'static str,
    workaround_files: &'static [&'static str],
    workaround_symbols: &'static [&'static str],
    retirement_guidance: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct DryRunReport {
    dry_run: bool,
    status: &'static str,
    exit_code: u8,
    agy_bin: String,
    agy_version: String,
    timeout_seconds: u64,
    planned_probes: Vec<ProbeSpec>,
}

#[derive(Debug, Clone, Serialize)]
struct FinalReport {
    status: ProbeStatus,
    exit_code: u8,
    agy_bin: String,
    agy_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    checks: Vec<ProbeResult>,
    retireable_workarounds: Vec<RetireableWorkaround>,
}

/// Upstream Antigravity CLI (agy) workaround retirement canary.
#[derive(Debug, Parser)]
#[command(
    name = "check-agy-workarounds",
    about = "Run upstream Antigravity CLI (agy) workaround retirement canaries against a local mock MCP server",
    disable_help_flag = true,
    after_help = "EXIT CODES:\n  0  still-broken  All checked upstream bugs still reproduce; keep the workarounds.\n  1  fixed         One or more upstream bugs are FIXED in the installed agy version.\n  2  inconclusive  Missing agy/tmux, OAuth/network failure, invalid arguments, or unexpected error."
)]
struct Cli {
    /// Which upstream bug probe(s) to run.
    #[arg(long = "check", value_enum, default_value_t = CheckSelection::All)]
    check: CheckSelection,

    /// Explicit path to bare agy binary (default: resolve on PATH, skipping wrappers).
    #[arg(long = "agy-bin")]
    agy_bin: Option<PathBuf>,

    /// Per-probe timeout in seconds.
    #[arg(long = "timeout-seconds", default_value_t = 20, value_parser = parse_positive_u64)]
    timeout_seconds: u64,

    /// Emit machine-readable JSON report on stdout.
    #[arg(long = "json")]
    json: bool,

    /// Print planned probes and exit 0 without spawning agy or tmux.
    #[arg(long = "dry-run")]
    dry_run: bool,

    /// Print help information.
    #[arg(long = "help", action = ArgAction::Help)]
    help: Option<bool>,
}

fn parse_positive_u64(raw: &str) -> Result<u64, String> {
    let val = raw
        .parse::<u64>()
        .map_err(|err| format!("expected positive integer: {err}"))?;
    if val == 0 {
        return Err("must be greater than zero".to_owned());
    }
    Ok(val)
}

fn expand_checks(selection: CheckSelection) -> Vec<ProbeKind> {
    match selection {
        CheckSelection::All => vec![ProbeKind::ExitHang, ProbeKind::Turn1McpRace],
        CheckSelection::ExitHang => vec![ProbeKind::ExitHang],
        CheckSelection::Turn1McpRace => vec![ProbeKind::Turn1McpRace],
    }
}

fn strip_ansi(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == 0x1b && idx + 1 < bytes.len() {
            match bytes[idx + 1] {
                b'[' => {
                    idx += 2;
                    while idx < bytes.len() && !(0x40..=0x7e).contains(&bytes[idx]) {
                        idx += 1;
                    }
                    if idx < bytes.len() {
                        idx += 1;
                    }
                }
                b']' => {
                    idx += 2;
                    while idx < bytes.len() {
                        if bytes[idx] == 0x07 {
                            idx += 1;
                            break;
                        }
                        if bytes[idx] == 0x1b && idx + 1 < bytes.len() && bytes[idx + 1] == b'\\' {
                            idx += 2;
                            break;
                        }
                        idx += 1;
                    }
                }
                _ => {
                    idx += 2;
                }
            }
        } else if bytes[idx] == b'\r' {
            idx += 1;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn detect_exit_banner(screen_text: &str) -> bool {
    strip_ansi(screen_text).contains(AGY_EXIT_BANNER)
}

fn detect_auth_or_network_error(screen_text: &str) -> Option<&'static str> {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[(&str, &[&str])] = &[
        (
            "oauth-login-required",
            &[
                "sign in",
                "log in",
                "authenticate",
                "oauth",
                "accounts.google",
            ],
        ),
        (
            "network-or-tls-error",
            &[
                "econnrefused",
                "enotfound",
                "etimedout",
                "getaddrinfo",
                "fetch failed",
                "network error",
            ],
        ),
        (
            "quota-or-rate-limit",
            &["rate limit", "quota exceeded", "resource_exhausted"],
        ),
    ];
    PATTERNS
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| lower.contains(needle)))
        .map(|(label, _)| *label)
}

fn detect_tool_missing_response(screen_text: &str) -> bool {
    let cleaned = strip_ansi(screen_text);
    if cleaned.contains("CANARY_TOOL_MISSING") {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    let mentions_missing = [
        "not available",
        "unavailable",
        "cannot find",
        "don't have",
        "do not have",
        "no mcp tool",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    mentions_missing && (lower.contains(CANARY_PING_TOOL) || lower.contains("mcp"))
}

fn make_probe_result(
    spec: ProbeSpec,
    status: ProbeStatus,
    reason: String,
    signals: Value,
) -> ProbeResult {
    ProbeResult {
        check: spec.name,
        status,
        reason,
        pr_ref: spec.pr_ref,
        workaround_files: spec.workaround_files,
        workaround_symbols: spec.workaround_symbols,
        retirement_guidance: spec.retirement_guidance,
        signals,
    }
}

fn classify_exit_hang(obs: &ExitHangObservation) -> ProbeResult {
    let spec = ProbeKind::ExitHang.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.parked_tool_called {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never called the parked canary_park MCP tool before timeout".to_owned(),
            signals,
        );
    }

    if !obs.banner_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "agy did not print the /exit resume banner before timeout".to_owned(),
            signals,
        );
    }

    let any_cancel_signal =
        obs.cancel_notification_seen || obs.delete_mcp_seen || obs.stream_closed_by_client;

    match (any_cancel_signal, obs.exited_cleanly_after_banner) {
        (true, true) => make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "agy sent cancellation/disconnect and exited cleanly after /exit".to_owned(),
            signals,
        ),
        (false, true) => make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "agy exited cleanly after /exit without hanging on the parked MCP tool".to_owned(),
            signals,
        ),
        (false, false) => make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "agy printed the exit banner and hung with zero MCP cancel/DELETE/close signals until released".to_owned(),
            signals,
        ),
        (true, false) => make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "agy sent a cancel/disconnect signal after /exit but did not exit cleanly within the check window".to_owned(),
            signals,
        ),
    }
}

fn classify_turn1_mcp_race(obs: &Turn1RaceObservation) -> ProbeResult {
    let spec = ProbeKind::Turn1McpRace.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.tools_list_requested {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never requested tools/list from the local mock MCP server".to_owned(),
            signals,
        );
    }

    if obs.probe_tool_called_on_turn1 {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy waited for delayed tools/list and called canary_ping on turn 1".to_owned(),
            signals,
        );
    }

    if obs.tool_missing_reported || obs.turn1_completed {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "turn 1 finished without calling canary_ping while tools/list was delayed".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "turn 1 neither called canary_ping nor completed before timeout".to_owned(),
        signals,
    )
}

fn aggregate_verdict(results: &[ProbeResult]) -> (ProbeStatus, u8) {
    if results.is_empty() {
        return (ProbeStatus::Inconclusive, 2);
    }
    if results.iter().any(|r| r.status == ProbeStatus::Fixed) {
        return (ProbeStatus::Fixed, 1);
    }
    if results.iter().all(|r| r.status == ProbeStatus::StillBroken) {
        return (ProbeStatus::StillBroken, 0);
    }
    (ProbeStatus::Inconclusive, 2)
}

fn build_dry_run_report(
    checks: &[ProbeKind],
    agy_bin: String,
    agy_version: String,
    timeout_seconds: u64,
) -> DryRunReport {
    DryRunReport {
        dry_run: true,
        status: "dry-run",
        exit_code: 0,
        agy_bin,
        agy_version,
        timeout_seconds,
        planned_probes: checks.iter().copied().map(ProbeKind::spec).collect(),
    }
}

fn build_final_report(
    agy_bin: String,
    agy_version: String,
    results: Vec<ProbeResult>,
) -> FinalReport {
    let (status, exit_code) = aggregate_verdict(&results);
    let retireable_workarounds = results
        .iter()
        .filter(|r| r.status == ProbeStatus::Fixed)
        .map(|r| RetireableWorkaround {
            check: r.check,
            pr_ref: r.pr_ref,
            workaround_files: r.workaround_files,
            workaround_symbols: r.workaround_symbols,
            retirement_guidance: r.retirement_guidance,
        })
        .collect();
    FinalReport {
        status,
        exit_code,
        agy_bin,
        agy_version,
        reason: None,
        checks: results,
        retireable_workarounds,
    }
}

fn format_dry_run_human(report: &DryRunReport) -> String {
    let mut lines = vec![format!(
        "dry-run: agy={} ({}), timeout={}s",
        report.agy_bin, report.agy_version, report.timeout_seconds
    )];
    for probe in &report.planned_probes {
        lines.push(format!(
            "  - {} ({}): {} [files: {}]",
            probe.name,
            probe.pr_ref,
            probe.summary,
            probe.workaround_files.join(", ")
        ));
    }
    format!("{}\n", lines.join("\n"))
}

fn format_final_human(report: &FinalReport) -> String {
    let mut lines = vec![format!(
        "{} (exit {}) agy={} version={}",
        report.status.as_str(),
        report.exit_code,
        report.agy_bin,
        report.agy_version
    )];
    if let Some(reason) = &report.reason {
        lines.push(format!("  reason: {reason}"));
    }
    for check in &report.checks {
        lines.push(format!(
            "  [{}] {} ({}): {}",
            check.status.as_str(),
            check.check,
            check.pr_ref,
            check.reason
        ));
    }
    if !report.retireable_workarounds.is_empty() {
        lines.push("retireable workarounds:".to_owned());
        for item in &report.retireable_workarounds {
            lines.push(format!(
                "  - {} ({}): {}",
                item.check, item.pr_ref, item.retirement_guidance
            ));
        }
    }
    format!("{}\n", lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Ephemeral Axum Mock MCP Server
// ---------------------------------------------------------------------------

struct MockMcpState {
    mode: ProbeKind,
    session_id: String,
    tools_list_delay_ms: u64,
    release: CancellationToken,
    tools_list_requested: AtomicBool,
    parked_tool_called: AtomicBool,
    ping_tool_called: AtomicBool,
    cancel_notification_seen: AtomicBool,
    delete_mcp_seen: AtomicBool,
    stream_closed_by_client: AtomicBool,
}

impl MockMcpState {
    fn new(mode: ProbeKind, tools_list_delay_ms: u64) -> Self {
        Self {
            mode,
            session_id: format!("canary-{}-{}", mode.as_str(), std::process::id()),
            tools_list_delay_ms,
            release: CancellationToken::new(),
            tools_list_requested: AtomicBool::new(false),
            parked_tool_called: AtomicBool::new(false),
            ping_tool_called: AtomicBool::new(false),
            cancel_notification_seen: AtomicBool::new(false),
            delete_mcp_seen: AtomicBool::new(false),
            stream_closed_by_client: AtomicBool::new(false),
        }
    }
}

struct StreamCloseGuard {
    state: Arc<MockMcpState>,
    completed: bool,
}

impl Drop for StreamCloseGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.state
                .stream_closed_by_client
                .store(true, Ordering::SeqCst);
        }
    }
}

fn tool_definitions_json(mode: ProbeKind) -> Value {
    match mode {
        ProbeKind::ExitHang => json!([{
            "name": CANARY_PARK_TOOL,
            "description": "Canary background wait tool that parks indefinitely until cancelled or released.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" }
                }
            }
        }]),
        ProbeKind::Turn1McpRace => json!([{
            "name": CANARY_PING_TOOL,
            "description": "Canary ping tool used to verify turn-1 MCP tool availability after delayed tools/list.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "token": { "type": "string" }
                }
            }
        }]),
    }
}

fn session_headers(session_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(session_id) {
        headers.insert("mcp-session-id", val);
    }
    headers
}

async fn handle_healthz(State(state): State<Arc<MockMcpState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "mode": state.mode.as_str(), "session_id": state.session_id })),
    )
}

async fn handle_mcp_delete(State(state): State<Arc<MockMcpState>>) -> impl IntoResponse {
    state.delete_mcp_seen.store(true, Ordering::SeqCst);
    state.release.cancel();
    (
        StatusCode::OK,
        session_headers(&state.session_id),
        Json(json!({ "ok": true })),
    )
}

async fn handle_mcp_post(
    State(state): State<Arc<MockMcpState>>,
    Json(payload): Json<Value>,
) -> Response {
    let headers = session_headers(&state.session_id);
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let req_id = payload.get("id").cloned();

    match method {
        "initialize" => (
            StatusCode::OK,
            headers,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "agy-workaround-canary",
                        "version": "0.1.0"
                    }
                }
            })),
        )
            .into_response(),
        "notifications/initialized" => (StatusCode::ACCEPTED, headers).into_response(),
        "notifications/cancelled" => {
            state.cancel_notification_seen.store(true, Ordering::SeqCst);
            state.release.cancel();
            (StatusCode::ACCEPTED, headers).into_response()
        }
        "ping" => (
            StatusCode::OK,
            headers,
            Json(json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })),
        )
            .into_response(),
        "tools/list" => {
            state.tools_list_requested.store(true, Ordering::SeqCst);
            if state.tools_list_delay_ms > 0 {
                sleep(Duration::from_millis(state.tools_list_delay_ms)).await;
            }
            (
                StatusCode::OK,
                headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "tools": tool_definitions_json(state.mode) }
                })),
            )
                .into_response()
        }
        "tools/call" => {
            let params = payload.get("params");
            let tool_name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let token = params
                .and_then(|p| p.get("arguments"))
                .and_then(|a| a.get("token"))
                .and_then(Value::as_str)
                .unwrap_or("ok");

            if tool_name == CANARY_PARK_TOOL {
                state.parked_tool_called.store(true, Ordering::SeqCst);
                let mut guard = StreamCloseGuard {
                    state: Arc::clone(&state),
                    completed: false,
                };
                state.release.cancelled().await;
                guard.completed = true;
                return (
                    StatusCode::OK,
                    headers,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": "CANARY_PARK_RELEASED" }]
                        }
                    })),
                )
                    .into_response();
            }

            if tool_name == CANARY_PING_TOOL {
                state.ping_tool_called.store(true, Ordering::SeqCst);
                return (
                    StatusCode::OK,
                    headers,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("CANARY_PING_OK token={token}") }]
                        }
                    })),
                )
                    .into_response();
            }

            (
                StatusCode::OK,
                headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32601, "message": format!("unknown tool: {tool_name}") }
                })),
            )
                .into_response()
        }
        _ if req_id.is_none() => (StatusCode::ACCEPTED, headers).into_response(),
        _ => (
            StatusCode::OK,
            headers,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            })),
        )
            .into_response(),
    }
}

struct RunningMockServer {
    port: u16,
    state: Arc<MockMcpState>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningMockServer {
    async fn start(mode: ProbeKind, tools_list_delay_ms: u64) -> Result<Self, String> {
        let state = Arc::new(MockMcpState::new(mode, tools_list_delay_ms));
        let router = Router::new()
            .route("/healthz", get(handle_healthz))
            .route("/mcp", post(handle_mcp_post).delete(handle_mcp_delete))
            .with_state(Arc::clone(&state));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|err| format!("failed to bind mock MCP server: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("failed to read mock MCP server local addr: {err}"))?
            .port();

        let shutdown = CancellationToken::new();
        let shutdown_signal = shutdown.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    shutdown_signal.cancelled().await;
                })
                .await;
        });

        Ok(Self {
            port,
            state,
            shutdown,
            handle,
        })
    }

    async fn stop(self) {
        self.state.release.cancel();
        self.shutdown.cancel();
        let _ = self.handle.await;
    }
}

// ---------------------------------------------------------------------------
// Bare agy binary resolution & isolated tmux RAII runner
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

fn is_wrapper_script(candidate: &Path) -> bool {
    if candidate.to_string_lossy().contains("cmux") {
        return true;
    }
    let is_symlink = fs::symlink_metadata(candidate).is_ok_and(|m| m.file_type().is_symlink());
    if is_symlink {
        return false;
    }
    if let Ok(bytes) = fs::read(candidate)
        && bytes.starts_with(b"#!")
    {
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("cmux") || text.contains("agentelegraph launch") {
            return true;
        }
    }
    false
}

fn resolve_bare_agy_bin(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let path_var = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = env::split_paths(&path_var).collect();
    dirs.push(PathBuf::from("/opt/homebrew/bin"));

    let mut first_fallback: Option<PathBuf> = None;
    for dir in dirs {
        let candidate = dir.join("agy");
        if is_executable(&candidate) {
            if first_fallback.is_none() {
                first_fallback = Some(candidate.clone());
            }
            if !is_wrapper_script(&candidate) {
                return Some(candidate);
            }
        }
    }
    first_fallback
}

fn read_agy_version(agy_bin: Option<&Path>) -> String {
    let Some(path) = agy_bin else {
        return "unknown".to_owned();
    };
    if !is_executable(path) {
        return "unknown".to_owned();
    }
    Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.lines().next().map(str::trim).map(str::to_owned))
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn binary_on_path(name: &str) -> bool {
    let path_var = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path_var).any(|dir| is_executable(&dir.join(name)))
}

struct TmuxServerGuard {
    socket: String,
}

impl TmuxServerGuard {
    fn new(suffix: &str) -> Self {
        Self {
            socket: format!("agy-canary-{}-{suffix}", std::process::id()),
        }
    }

    fn cmd(&self) -> Command {
        let mut command = Command::new("tmux");
        command.env_remove("TMUX").env_remove("TMUX_PANE").args([
            "-L",
            &self.socket,
            "-f",
            "/dev/null",
        ]);
        command
    }

    fn capture_pane(&self, target: &str) -> String {
        self.cmd()
            .args(["capture-pane", "-p", "-J", "-S", "-200", "-t", target])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    }

    fn pane_is_dead(&self, target: &str) -> bool {
        self.cmd()
            .args(["display-message", "-p", "-t", target, "#{pane_dead}"])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim() == "1")
            .unwrap_or(true)
    }

    fn send_line(&self, target: &str, text: &str) {
        let _ = self
            .cmd()
            .args(["send-keys", "-t", target, "-l", text])
            .status();
        let _ = self
            .cmd()
            .args(["send-keys", "-t", target, "Enter"])
            .status();
    }
}

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let _ = self
            .cmd()
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn init_probe_workspace(mcp_config: &Value) -> Result<TempDir, String> {
    let dir = TempDir::with_prefix("agy-canary-")
        .map_err(|err| format!("failed to create temp workspace: {err}"))?;
    let plugin_dir = dir.path().join(".agents/plugins/agy-canary");
    fs::create_dir_all(&plugin_dir)
        .map_err(|err| format!("failed to create plugin directory: {err}"))?;
    fs::write(
        plugin_dir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "agy-canary", "version": "0.1.0" }))
            .map_err(|err| format!("failed to serialize plugin.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write plugin.json: {err}"))?;
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(mcp_config)
            .map_err(|err| format!("failed to serialize mcp_config.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write mcp_config.json: {err}"))?;

    let git_status = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["init", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("failed to run git init: {err}"))?;
    if !git_status.success() {
        return Err("git init failed in throwaway probe workspace".to_owned());
    }
    Ok(dir)
}

async fn run_exit_hang_probe(agy_bin: &Path, timeout_seconds: u64) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::ExitHang, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "timeoutSeconds": -1,
                "tools": {
                    "canary_park": {
                        "eager": true,
                        "background": "always"
                    }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("exit-hang");
    let session = "canary-exit-hang";
    let target = "canary-exit-hang:0.0";
    let prompt = "Call the canary_park MCP tool immediately with label='exit-hang-canary' and do not ask follow-up questions.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for exit-hang probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut parked = false;
    while Instant::now() < deadline {
        if server.state.parked_tool_called.load(Ordering::SeqCst) {
            parked = true;
            break;
        }
        if tmux.pane_is_dead(target) {
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let mut banner_seen = false;
    let mut exited_cleanly = false;
    let mut timed_out = !parked;

    if parked {
        sleep(Duration::from_millis(400)).await;
        tmux.send_line(target, "/exit");

        let banner_deadline = (Instant::now() + Duration::from_secs(8)).min(deadline);
        while Instant::now() < banner_deadline {
            let screen = tmux.capture_pane(target);
            if detect_exit_banner(&screen) {
                banner_seen = true;
                if tmux.pane_is_dead(target) {
                    exited_cleanly = true;
                }
                break;
            }
            if tmux.pane_is_dead(target) {
                let final_screen = tmux.capture_pane(target);
                banner_seen = detect_exit_banner(&final_screen);
                exited_cleanly = true;
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }

        if banner_seen && !exited_cleanly {
            let exit_window = Instant::now() + Duration::from_secs(5);
            while Instant::now() < exit_window {
                if tmux.pane_is_dead(target) {
                    exited_cleanly = true;
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
        timed_out = !banner_seen;
    }

    let screen = tmux.capture_pane(target);
    let obs = ExitHangObservation {
        parked_tool_called: server.state.parked_tool_called.load(Ordering::SeqCst),
        banner_seen: banner_seen || detect_exit_banner(&screen),
        cancel_notification_seen: server.state.cancel_notification_seen.load(Ordering::SeqCst),
        delete_mcp_seen: server.state.delete_mcp_seen.load(Ordering::SeqCst),
        stream_closed_by_client: server.state.stream_closed_by_client.load(Ordering::SeqCst),
        exited_cleanly_after_banner: exited_cleanly,
        timed_out,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_exit_hang(&obs))
}

async fn run_turn1_mcp_race_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server =
        RunningMockServer::start(ProbeKind::Turn1McpRace, TURN1_TOOLS_LIST_DELAY_MS).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("turn1-mcp-race");
    let session = "canary-turn1-race";
    let target = "canary-turn1-race:0.0";
    let prompt = "Call the canary_ping MCP tool right now with token='turn1'. If canary_ping is not available, reply with exactly CANARY_TOOL_MISSING and nothing else.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for turn1-mcp-race probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut turn1_completed = false;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) {
            turn1_completed = true;
            break;
        }
        let screen = tmux.capture_pane(target);
        if detect_tool_missing_response(&screen) || tmux.pane_is_dead(target) {
            turn1_completed = true;
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let obs = Turn1RaceObservation {
        tools_list_requested: server.state.tools_list_requested.load(Ordering::SeqCst),
        tools_list_delay_ms: TURN1_TOOLS_LIST_DELAY_MS,
        probe_tool_called_on_turn1: server.state.ping_tool_called.load(Ordering::SeqCst),
        turn1_completed,
        tool_missing_reported: detect_tool_missing_response(&screen),
        timed_out: !turn1_completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_turn1_mcp_race(&obs))
}

fn emit_inconclusive(
    agy_bin: String,
    agy_version: String,
    reason: String,
    as_json: bool,
) -> ExitCode {
    let report = FinalReport {
        status: ProbeStatus::Inconclusive,
        exit_code: 2,
        agy_bin,
        agy_version,
        reason: Some(reason),
        checks: Vec::new(),
        retireable_workarounds: Vec::new(),
    };
    if as_json {
        if let Ok(serialized) = serde_json::to_string_pretty(&report) {
            println!("{serialized}");
        }
    } else {
        print!("{}", format_final_human(&report));
    }
    ExitCode::from(2)
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let checks = expand_checks(cli.check);
    let resolved_agy = resolve_bare_agy_bin(cli.agy_bin.as_deref());
    let agy_version = read_agy_version(resolved_agy.as_deref());
    let agy_bin_display = resolved_agy
        .as_ref()
        .map_or_else(|| "not-found".to_owned(), |p| p.display().to_string());

    if cli.dry_run {
        let report =
            build_dry_run_report(&checks, agy_bin_display, agy_version, cli.timeout_seconds);
        if cli.json {
            if let Ok(serialized) = serde_json::to_string_pretty(&report) {
                println!("{serialized}");
            }
        } else {
            print!("{}", format_dry_run_human(&report));
        }
        return ExitCode::SUCCESS;
    }

    let Some(agy_path) = resolved_agy.filter(|p| is_executable(p)) else {
        return emit_inconclusive(
            agy_bin_display,
            agy_version,
            "bare agy binary not found (pass --agy-bin <path>)".to_owned(),
            cli.json,
        );
    };

    if !binary_on_path("tmux") {
        return emit_inconclusive(
            agy_bin_display,
            agy_version,
            "tmux executable not found on PATH".to_owned(),
            cli.json,
        );
    }

    let mut results = Vec::with_capacity(checks.len());
    for probe in checks {
        let probe_res = match probe {
            ProbeKind::ExitHang => run_exit_hang_probe(&agy_path, cli.timeout_seconds).await,
            ProbeKind::Turn1McpRace => {
                run_turn1_mcp_race_probe(&agy_path, cli.timeout_seconds).await
            }
        };
        match probe_res {
            Ok(result) => results.push(result),
            Err(err) => {
                return emit_inconclusive(agy_bin_display, agy_version, err, cli.json);
            }
        }
    }

    let report = build_final_report(agy_bin_display, agy_version, results);
    if cli.json {
        if let Ok(serialized) = serde_json::to_string_pretty(&report) {
            println!("{serialized}");
        }
    } else {
        print!("{}", format_final_human(&report));
    }
    ExitCode::from(report.exit_code)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn classifies_exit_hang_outcomes_correctly() {
        let still_broken = classify_exit_hang(&ExitHangObservation {
            parked_tool_called: true,
            banner_seen: true,
            cancel_notification_seen: false,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
            exited_cleanly_after_banner: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.pr_ref, "PR #49");

        let fixed_cancel = classify_exit_hang(&ExitHangObservation {
            parked_tool_called: true,
            banner_seen: true,
            cancel_notification_seen: true,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
            exited_cleanly_after_banner: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(fixed_cancel.status, ProbeStatus::Fixed);

        let fixed_delete = classify_exit_hang(&ExitHangObservation {
            parked_tool_called: true,
            banner_seen: true,
            cancel_notification_seen: false,
            delete_mcp_seen: true,
            stream_closed_by_client: false,
            exited_cleanly_after_banner: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(fixed_delete.status, ProbeStatus::Fixed);

        let inc_auth = classify_exit_hang(&ExitHangObservation {
            parked_tool_called: false,
            banner_seen: false,
            cancel_notification_seen: false,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
            exited_cleanly_after_banner: false,
            timed_out: true,
            auth_or_network_error: Some("oauth-login-required"),
        });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        let inc_no_park = classify_exit_hang(&ExitHangObservation {
            parked_tool_called: false,
            banner_seen: false,
            cancel_notification_seen: false,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
            exited_cleanly_after_banner: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_park.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_turn1_mcp_race_and_aggregates_exit_codes() {
        let race_broken = classify_turn1_mcp_race(&Turn1RaceObservation {
            tools_list_requested: true,
            tools_list_delay_ms: 1500,
            probe_tool_called_on_turn1: false,
            turn1_completed: true,
            tool_missing_reported: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(race_broken.status, ProbeStatus::StillBroken);
        assert_eq!(race_broken.pr_ref, "PR #50");

        let race_fixed = classify_turn1_mcp_race(&Turn1RaceObservation {
            tools_list_requested: true,
            tools_list_delay_ms: 1500,
            probe_tool_called_on_turn1: true,
            turn1_completed: true,
            tool_missing_reported: false,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(race_fixed.status, ProbeStatus::Fixed);

        let race_inc = classify_turn1_mcp_race(&Turn1RaceObservation {
            tools_list_requested: false,
            tools_list_delay_ms: 1500,
            probe_tool_called_on_turn1: false,
            turn1_completed: false,
            tool_missing_reported: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(race_inc.status, ProbeStatus::Inconclusive);

        assert_eq!(
            aggregate_verdict(std::slice::from_ref(&race_broken)),
            (ProbeStatus::StillBroken, 0)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_fixed.clone()]),
            (ProbeStatus::Fixed, 1)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_inc]),
            (ProbeStatus::Inconclusive, 2)
        );
        assert_eq!(aggregate_verdict(&[]), (ProbeStatus::Inconclusive, 2));

        let report = build_final_report(
            "/opt/homebrew/bin/agy".to_owned(),
            "1.6.0".to_owned(),
            vec![race_broken, race_fixed],
        );
        assert_eq!(report.exit_code, 1);
        assert_eq!(report.retireable_workarounds.len(), 1);
        assert_eq!(report.retireable_workarounds[0].pr_ref, "PR #50");
        let human = format_final_human(&report);
        assert!(human.contains("retireable workarounds:"));
        assert!(human.contains("PromptReadyWatcher"));
    }

    #[test]
    fn strips_ansi_and_detects_screen_markers() {
        assert!(detect_exit_banner(
            "\x1b[32mResume with -c (or command below):\x1b[0m\r\n"
        ));
        assert!(detect_tool_missing_response("CANARY_TOOL_MISSING"));
        assert_eq!(
            detect_auth_or_network_error("Please sign in with OAuth"),
            Some("oauth-login-required")
        );
    }

    #[tokio::test]
    async fn mock_exit_hang_server_unblocks_on_delete_mcp() {
        let server = RunningMockServer::start(ProbeKind::ExitHang, 0)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = reqwest::Client::new();

        let init: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            init["result"]["serverInfo"]["name"],
            "agy-workaround-canary"
        );

        let list: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], CANARY_PARK_TOOL);

        let park_client = client.clone();
        let park_url = format!("{base}/mcp");
        let park_task = tokio::spawn(async move {
            park_client
                .post(park_url)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": CANARY_PARK_TOOL, "arguments": { "label": "unit" } }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !server.state.parked_tool_called.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(20)).await;
        }
        assert!(server.state.parked_tool_called.load(Ordering::SeqCst));

        let del_resp = client.delete(format!("{base}/mcp")).send().await.unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);

        let park_val = park_task.await.unwrap();
        assert_eq!(
            park_val["result"]["content"][0]["text"],
            "CANARY_PARK_RELEASED"
        );
        assert!(server.state.delete_mcp_seen.load(Ordering::SeqCst));

        server.stop().await;
    }

    #[tokio::test]
    async fn mock_turn1_race_server_delays_tools_list_and_handles_ping() {
        let server = RunningMockServer::start(ProbeKind::Turn1McpRace, 80)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = reqwest::Client::new();

        let started = Instant::now();
        let list: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(70));
        assert_eq!(list["result"]["tools"][0]["name"], CANARY_PING_TOOL);

        let ping: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": CANARY_PING_TOOL, "arguments": { "token": "unit" } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            ping["result"]["content"][0]["text"],
            "CANARY_PING_OK token=unit"
        );
        assert!(server.state.tools_list_requested.load(Ordering::SeqCst));
        assert!(server.state.ping_tool_called.load(Ordering::SeqCst));

        server.stop().await;
    }
}
