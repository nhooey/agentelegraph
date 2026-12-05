//! PreToolUse hook handlers enforcing native session-name parity before `register`.

pub mod antigravity;
pub mod claude;
pub mod codex;

use serde_json::{Value, json};

/// Outcome of a `PreToolUse` session-name parity check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    Deny { reason: String },
}

impl HookDecision {
    /// Serializes a deny decision as the standard Claude Code `PreToolUse` JSON envelope.
    pub fn to_pre_tool_use_json(&self) -> Option<Value> {
        match self {
            Self::Allow => None,
            Self::Deny { reason } => Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            })),
        }
    }

    /// Serializes an allow or deny decision in Antigravity's `PreToolUse` JSON schema.
    pub fn to_antigravity_pre_tool_use_json(&self) -> Value {
        match self {
            Self::Allow => json!({ "decision": "allow" }),
            Self::Deny { reason } => json!({
                "decision": "deny",
                "reason": reason,
            }),
        }
    }
}

/// Typed errors returned by hook subcommands.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("failed to read hook payload from stdin: {0}")]
    Stdin(#[from] std::io::Error),
    #[error("failed to parse hook JSON payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("failed to query local Antigravity ConversationService: {0}")]
    Http(#[from] reqwest::Error),
}

/// Pure parity check ensuring a native session title exists and matches `session_id`.
pub fn validate_session_name_parity(
    requested_session_id: Option<&str>,
    native_title: Option<&str>,
    rename_hint: &str,
) -> HookDecision {
    let Some(title) = native_title.map(str::trim).filter(|s| !s.is_empty()) else {
        return HookDecision::Deny {
            reason: format!(
                "no native session name is set; name this session first ({rename_hint}), then call `register` with that exact `session_id`"
            ),
        };
    };

    let Some(requested) = requested_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return HookDecision::Deny {
            reason: format!(
                "`register` must specify `session_id` equal to this session's native name ({title:?})"
            ),
        };
    };

    if requested != title {
        return HookDecision::Deny {
            reason: format!(
                "`session_id` ({requested:?}) does not match this session's native name ({title:?}); pass `session_id: {title:?}` or rename the session first ({rename_hint})"
            ),
        };
    }

    HookDecision::Allow
}

/// Returns true when a hook's `tool_name` targets `agentelegraph`'s `register` tool.
pub fn is_register_tool_name(tool_name: &str) -> bool {
    tool_name == "register"
        || tool_name.ends_with("__register")
        || tool_name.ends_with("_register")
        || tool_name.ends_with(":register")
        || tool_name.ends_with("/register")
}

/// Returns true when a hook's `tool_name` targets `agentelegraph`'s `wait_for_message` tool.
pub fn is_wait_for_message_tool_name(tool_name: &str) -> bool {
    tool_name == "wait_for_message"
        || tool_name.ends_with("__wait_for_message")
        || tool_name.ends_with("_wait_for_message")
        || tool_name.ends_with(":wait_for_message")
        || tool_name.ends_with("/wait_for_message")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parity_allows_exact_match_and_denies_missing_or_mismatched() {
        assert_eq!(
            validate_session_name_parity(Some("my-session"), Some("my-session"), "/rename <name>"),
            HookDecision::Allow
        );

        let missing = validate_session_name_parity(Some("my-session"), None, "/rename <name>");
        assert!(matches!(missing, HookDecision::Deny { .. }));

        let mismatch =
            validate_session_name_parity(Some("other"), Some("my-session"), "/rename <name>");
        match mismatch {
            HookDecision::Deny { reason } => {
                assert!(reason.contains("\"other\""));
                assert!(reason.contains("\"my-session\""));
            }
            HookDecision::Allow => panic!("expected deny on mismatch"),
        }
    }
}
