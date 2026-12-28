//! Canonical supported interactive AI coding agent harnesses, their embedded assets,
//! and the internal [`HarnessAdapter`] trait unifying harness-specific dispatch.

mod antigravity;
mod claude;
mod codex;
mod grok;
mod opencode;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::core::display::DisplayCapability;
use crate::core::env::{
    ENV_ANTIGRAVITY_CONVERSATION_ID, ENV_ANTIGRAVITY_LS_ADDRESS, ENV_CLAUDECODE, ENV_CODEX_CI,
    ENV_GROK_SESSION_ID, ENV_OPENCODE,
};
use crate::core::model::RegisterMode;

pub use antigravity::{AntigravityAdapter, build_headless_agy_mcp_config};
pub use claude::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use grok::GrokAdapter;
pub use opencode::OpenCodeAdapter;

/// Environment variables set inside interactive AI coding agent sessions.
pub const AGENT_CONTEXT_ENV_VARS: &[&str] = &[
    ENV_ANTIGRAVITY_CONVERSATION_ID,
    ENV_ANTIGRAVITY_LS_ADDRESS,
    ENV_CLAUDECODE,
    ENV_CODEX_CI,
    ENV_GROK_SESSION_ID,
    ENV_OPENCODE,
];

/// An embedded static asset paired with its repository-relative path so tests and E2E
/// drivers can optionally override it from disk while keeping one canonical `include_str!`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedAsset {
    pub repo_relative_path: &'static str,
    pub contents: &'static str,
}

/// Canonical embedded `SKILL.md` shared across all supported harnesses.
pub const SHARED_SKILL_MD: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "skills/agentelegraph/SKILL.md",
    contents: include_str!("../../../skills/agentelegraph/SKILL.md"),
};

/// Embedded plugin, MCP config, hook config, sidecar config, and script assets owned by a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessPluginAssets {
    pub plugin_manifest: Option<EmbeddedAsset>,
    pub mcp_config: Option<EmbeddedAsset>,
    pub hooks_config: Option<EmbeddedAsset>,
    pub sidecar_config: Option<EmbeddedAsset>,
    pub plugin_script: Option<EmbeddedAsset>,
}

/// Wire schema dialect used when rendering a harness's plugin MCP config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfigSchema {
    /// Legacy Claude/Codex `.mcp.json`: omits `type` on `StdioProxy`, sets `"type": "http"` on `DirectHttp`.
    LegacyClaude,
    /// Antigravity `mcp_config.json`: omits `type` in both modes and preserves `timeoutSeconds` / `tools` hints.
    Antigravity,
    /// Portable `agent-plugins.org` v1.1.0 `mcp.json`: preserves `"$schema"`, sets `"type": "stdio"` on `StdioProxy` and `"type": "streamable-http"` on `DirectHttp`.
    AgentPluginsV1,
}

/// Declarative file-layout specification consumed by `agentelegraph setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessSetupKind {
    /// Plugin directory containing manifest, rendered MCP config, optional hooks/sidecar, and `SKILL.md`.
    PluginBundle {
        root_rel: &'static [&'static str],
        manifest_rel: &'static [&'static str],
        mcp_rel: &'static [&'static str],
        mcp_schema: McpConfigSchema,
        hooks_rel: Option<&'static [&'static str]>,
        sidecar_rel: Option<&'static [&'static str]>,
    },
    /// OpenCode config directory merging `opencode.json`, TypeScript plugin, and `SKILL.md`.
    OpenCodeConfig {
        config_dir_rel: &'static [&'static str],
        config_file_name: &'static str,
        plugin_script_rel: &'static [&'static str],
    },
}

/// JSON envelope schema used by a harness's `PreToolUse` hook stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreToolUseHookSchema {
    /// Standard Claude Code `hookSpecificOutput` envelope.
    ClaudeCode,
    /// Antigravity strict protojson `{ "decision": ..., "overwrite" | "reason": ... }` envelope.
    Antigravity,
    /// Harness does not consume a `PreToolUse` JSON stdout schema.
    None,
}

/// Pure inputs for assembling a harness's launch argument vector.
#[derive(Debug, Clone)]
pub struct HarnessLaunchArgInput<'a> {
    pub filtered_extra_args: Vec<String>,
    pub session_name: Option<String>,
    pub mode: RegisterMode,
    pub prompt: String,
    pub has_existing_prompt: bool,
    pub inject_register_prompt: bool,
    /// Minimal context hint emitted in `listen` mode when launch pre-registration succeeded before `exec`.
    pub pre_registered_hint: &'a str,
}

/// Pure inputs for building a headless invocation in `agentelegraph-live-test`.
#[derive(Debug, Clone, Copy)]
pub struct LiveHeadlessInput<'a> {
    pub root: &'a Path,
    pub workdir: &'a Path,
    pub mcp_url: &'a str,
    pub prompt: &'a str,
    pub timeout_seconds: u64,
    pub keep_unarchived_for_continue: bool,
    pub resume_continue: bool,
}

/// Pure command, environment, and staged-file description for `agentelegraph-live-test`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveHeadlessInvocation {
    pub staged_files: Vec<(PathBuf, String)>,
    pub extra_env: Vec<(String, String)>,
    pub args: Vec<String>,
}

/// Asset transformation required when staging a file for a live `mux_e2e` peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxE2eStagedAssetKind {
    Verbatim(EmbeddedAsset),
    RenderedMcp {
        asset: EmbeddedAsset,
        schema: McpConfigSchema,
    },
    RewrittenHooks(EmbeddedAsset),
    SkillMd,
    OpenCodeRemoteMcpConfig,
}

/// Single file staged for a live `mux_e2e` peer before launching its harness CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxE2eStagedFile {
    pub destination: PathBuf,
    pub kind: MuxE2eStagedAssetKind,
}

/// Pure inputs for building the harness-specific portion of a live `mux_e2e` launch command.
#[derive(Debug, Clone, Copy)]
pub struct MuxE2eLaunchInput<'a> {
    pub run_dir: &'a Path,
    pub work_dir: &'a Path,
    pub role: &'a str,
    pub resume: bool,
    pub codex_mcp_override: Option<&'a str>,
    pub opencode_compact_config: Option<&'a str>,
}

/// Harness-specific env overrides and trailing CLI arguments appended after `--` in `mux_e2e`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxE2eLaunchFragment {
    pub extra_env: Vec<(String, String)>,
    pub trailing_args: Vec<String>,
}

/// Internal adapter unifying harness-specific identity, embedded assets, setup layout,
/// hook schemas, launch argument assembly, and live E2E harness invocation plans.
pub trait HarnessAdapter: Sync {
    /// Canonical [`Harness`] enum variant represented by this adapter.
    fn harness(&self) -> Harness;

    /// Canonical wire and display vendor label (`"antigravity"`, `"claude-code"`, `"codex"`, `"grok"`, `"opencode"`).
    fn canonical_vendor_label(&self) -> &'static str;

    /// Executable binary name on `PATH` (`"agy"`, `"claude"`, `"codex"`, `"grok"`, `"opencode"`).
    fn binary_name(&self) -> &'static str;

    /// Subdirectory name under `$XDG_STATE_HOME/agentelegraph/` storing this harness's state and credentials.
    fn state_subdir(&self) -> &'static str {
        self.canonical_vendor_label()
    }

    /// Environment variable carrying this harness's ambient session ID for direct credential cache lookup.
    fn ambient_session_id_env_var(&self) -> Option<&'static str> {
        None
    }

    /// Inherited environment variables scrubbed on fresh (non-resume) launches so nested sessions
    /// cannot inherit a parent session's native thread or session identity.
    fn fresh_launch_scrub_env_vars(&self) -> &'static [&'static str] {
        &[]
    }

    /// Returns `true` when `agentelegraph launch` should attempt loopback HTTP pre-registration
    /// before `exec` when `launch.hook_pre_register` is enabled.
    fn supports_launch_pre_register(&self) -> bool {
        false
    }

    /// Case-insensitive vendor and CLI aliases recognized by [`Harness::parse`].
    fn aliases(&self) -> &'static [&'static str];

    /// Default value for `supports_claude_channel` when omitted during `register`.
    fn default_supports_claude_channel(&self) -> bool {
        false
    }

    /// Programmatic display capability for this harness.
    fn display_capability(&self) -> DisplayCapability;

    /// Canonical embedded plugin, MCP config, hooks, and script assets for this harness.
    fn plugin_assets(&self) -> HarnessPluginAssets;

    /// Declarative installation layout for `agentelegraph setup`.
    fn setup_kind(&self) -> HarnessSetupKind;

    /// JSON stdout schema expected by this harness's `PreToolUse` hook.
    fn pre_tool_use_hook_schema(&self) -> PreToolUseHookSchema {
        PreToolUseHookSchema::None
    }

    /// Human-readable hint telling users how to name or rename a native session in this harness.
    fn rename_hint(&self) -> &'static str;

    /// CLI flags intercepted from `extra_args` as the session title during `agentelegraph launch`.
    fn session_title_flags(&self) -> &'static [&'static str] {
        &["--session-title"]
    }

    /// CLI flag names indicating `extra_args` already carries an initial prompt.
    fn prompt_flag_prefixes(&self) -> &'static [&'static str] {
        &[]
    }

    /// Returns `true` when bare `--continue`/`-c` should be rewritten using per-surface state.
    fn supports_surface_continue_rewrite(&self) -> bool {
        false
    }

    /// Returns whether `agentelegraph launch` should inject a Turn 1 `/agentelegraph register` prompt.
    fn should_inject_register_prompt(
        &self,
        mode: RegisterMode,
        pre_registration_enabled: bool,
        pre_registered_before_exec: bool,
    ) -> bool;

    /// Assembles the harness CLI argument vector for `agentelegraph launch`.
    fn build_launch_args(&self, input: HarnessLaunchArgInput<'_>) -> Vec<String>;

    /// Returns `Ok(())` when the harness CLI supports `--continue` session resumption,
    /// or `Err(reason)` explaining why `--continue` is unsupported.
    fn supports_continue_resume(&self) -> Result<(), &'static str> {
        Ok(())
    }

    /// Maximum seconds `mux_e2e` waits for a registered live peer to park its listener.
    fn live_listener_grace_secs(&self) -> u64 {
        45
    }

    /// Returns `true` when `mux_e2e` should retry registration if startup thoughts appear before MCP init.
    fn needs_agy_startup_retry(&self) -> bool {
        false
    }

    /// Default deterministic session ID used by `agentelegraph-live-test`.
    fn live_test_session_id(&self) -> &'static str;

    /// Purely computes staged files, env vars, and CLI args for headless `agentelegraph-live-test` runs.
    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str>;

    /// Purely computes files to stage for a live `mux_e2e` peer.
    fn plan_mux_e2e_staging(
        &self,
        run_dir: &Path,
        work_dir: &Path,
        role: &str,
    ) -> Vec<MuxE2eStagedFile>;

    /// Purely computes extra env vars and trailing CLI arguments for a live `mux_e2e` peer command.
    fn build_mux_e2e_launch_fragment(
        &self,
        input: &MuxE2eLaunchInput<'_>,
    ) -> Result<MuxE2eLaunchFragment, &'static str>;
}

static ANTIGRAVITY_ADAPTER: AntigravityAdapter = AntigravityAdapter;
static CLAUDE_CODE_ADAPTER: ClaudeCodeAdapter = ClaudeCodeAdapter;
static CODEX_ADAPTER: CodexAdapter = CodexAdapter;
static GROK_ADAPTER: GrokAdapter = GrokAdapter;
static OPENCODE_ADAPTER: OpenCodeAdapter = OpenCodeAdapter;

/// Supported interactive AI coding agent CLI harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Harness {
    Antigravity,
    ClaudeCode,
    Codex,
    Grok,
    OpenCode,
}

impl Harness {
    /// All supported harnesses in canonical order.
    pub const ALL: [Self; 5] = [
        Self::Antigravity,
        Self::ClaudeCode,
        Self::Codex,
        Self::Grok,
        Self::OpenCode,
    ];

    /// Returns the static [`HarnessAdapter`] implementation for this harness.
    #[must_use]
    pub fn adapter(self) -> &'static dyn HarnessAdapter {
        match self {
            Self::Antigravity => &ANTIGRAVITY_ADAPTER,
            Self::ClaudeCode => &CLAUDE_CODE_ADAPTER,
            Self::Codex => &CODEX_ADAPTER,
            Self::Grok => &GROK_ADAPTER,
            Self::OpenCode => &OPENCODE_ADAPTER,
        }
    }

    /// Parses a case-insensitive vendor or CLI alias into a known [`Harness`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|harness| harness.adapter().aliases().contains(&normalized.as_str()))
    }

    /// Canonical wire and display vendor label for this harness.
    #[must_use]
    pub const fn canonical_vendor_label(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
        }
    }

    /// Executable binary name on `PATH` for this harness.
    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
        }
    }

    /// Default value for `supports_claude_channel` when omitted during `register`.
    #[must_use]
    pub const fn default_supports_claude_channel(self) -> bool {
        matches!(self, Self::ClaudeCode)
    }

    /// Programmatic display capability for this harness.
    #[must_use]
    pub const fn display_capability(self) -> DisplayCapability {
        match self {
            Self::Antigravity => DisplayCapability::ProgrammaticInlineMarkdown,
            Self::ClaudeCode => DisplayCapability::ProgrammaticChannelAndHook,
            Self::OpenCode => DisplayCapability::ProgrammaticTuiToast,
            Self::Codex | Self::Grok => DisplayCapability::SkillEcho,
        }
    }

    /// Backwards-compatible alias for [`Self::display_capability`].
    #[must_use]
    pub const fn inbound_display_capability(self) -> DisplayCapability {
        self.display_capability()
    }
}
