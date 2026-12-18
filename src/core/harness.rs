//! Canonical supported interactive AI coding agent harnesses and their capabilities.
//!
//! Uses `std` alone as the single source of truth for vendor labels, CLI binary names,
//! Claude channel defaults, inbound display capabilities, and agent-context detection.

use crate::core::display::DisplayCapability;
use crate::core::env::{
    ENV_ANTIGRAVITY_CONVERSATION_ID, ENV_ANTIGRAVITY_LS_ADDRESS, ENV_CLAUDECODE, ENV_CODEX_CI,
    ENV_OPENCODE,
};

/// Environment variables set inside interactive AI coding agent sessions.
pub const AGENT_CONTEXT_ENV_VARS: &[&str] = &[
    ENV_ANTIGRAVITY_CONVERSATION_ID,
    ENV_ANTIGRAVITY_LS_ADDRESS,
    ENV_CLAUDECODE,
    ENV_CODEX_CI,
    ENV_OPENCODE,
];

/// Supported interactive AI coding agent CLI harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Harness {
    Antigravity,
    ClaudeCode,
    Codex,
    OpenCode,
}

impl Harness {
    /// All supported harnesses in canonical order.
    pub const ALL: [Self; 4] = [
        Self::Antigravity,
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
    ];

    /// Parses a case-insensitive vendor or CLI alias into a known [`Harness`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "antigravity-cli" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" | "claudecode" => Some(Self::ClaudeCode),
            "codex" | "codex-cli" => Some(Self::Codex),
            "opencode" | "open-code" => Some(Self::OpenCode),
            _ => None,
        }
    }

    /// Canonical wire and display vendor label for this harness.
    pub const fn canonical_vendor_label(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }

    /// Executable binary name on `PATH` for this harness.
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }

    /// Default value for `supports_claude_channel` when omitted during `register`.
    pub const fn default_supports_claude_channel(self) -> bool {
        matches!(self, Self::ClaudeCode)
    }

    /// Programmatic display capability for this harness.
    pub const fn display_capability(self) -> DisplayCapability {
        match self {
            Self::Antigravity => DisplayCapability::ProgrammaticInlineMarkdown,
            Self::ClaudeCode => DisplayCapability::ProgrammaticChannelAndHook,
            Self::OpenCode => DisplayCapability::ProgrammaticTuiToast,
            Self::Codex => DisplayCapability::SkillEcho,
        }
    }

    /// Backwards-compatible alias for [`Self::display_capability`].
    pub const fn inbound_display_capability(self) -> DisplayCapability {
        self.display_capability()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_aliases_and_round_trips_canonical_labels_and_binaries() {
        for harness in Harness::ALL {
            assert_eq!(
                Harness::parse(harness.canonical_vendor_label()),
                Some(harness)
            );
            assert_eq!(Harness::parse(harness.binary_name()), Some(harness));
        }

        assert_eq!(
            Harness::parse("antigravity-cli"),
            Some(Harness::Antigravity)
        );
        assert_eq!(Harness::parse("ClaudeCode"), Some(Harness::ClaudeCode));
        assert_eq!(Harness::parse("codex-cli"), Some(Harness::Codex));
        assert_eq!(Harness::parse("open-code"), Some(Harness::OpenCode));
        assert_eq!(Harness::parse("custom-agent"), None);
    }

    #[test]
    fn capabilities_and_channel_defaults_match_harness_contracts() {
        assert!(Harness::ClaudeCode.default_supports_claude_channel());
        assert!(!Harness::Antigravity.default_supports_claude_channel());
        assert!(!Harness::Codex.default_supports_claude_channel());
        assert!(!Harness::OpenCode.default_supports_claude_channel());

        assert_eq!(
            Harness::Antigravity.display_capability(),
            DisplayCapability::ProgrammaticInlineMarkdown
        );
        assert_eq!(
            Harness::ClaudeCode.display_capability(),
            DisplayCapability::ProgrammaticChannelAndHook
        );
        assert_eq!(
            Harness::OpenCode.display_capability(),
            DisplayCapability::ProgrammaticTuiToast
        );
        assert_eq!(
            Harness::Codex.display_capability(),
            DisplayCapability::SkillEcho
        );
    }
}
