//! End-to-end registration timing store and `/agentelegraph register` prompt matcher.
//!
//! Prompt-submit hooks (`UserPromptSubmit` / `PreInvocation`) and `agentelegraph launch`
//! write a small JSON timestamp record to `$XDG_CACHE_HOME/agentelegraph/register-timing/`
//! (or `$AGENTELEGRAPH_REGISTER_TIMING_DIR` when overridden). When `BrokerService::register`
//! completes, it atomically consumes the matching recent (`<= 5 min`) record to compute
//! end-to-end wall-clock registration duration without adding MCP tool schema parameters.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::RegisterMode;
use crate::util::fs::write_atomic;
use crate::util::xdg::{app_cache_dir, non_empty_trimmed, read_non_empty_env};

/// Maximum age in milliseconds for a recorded registration start timestamp (5 minutes).
pub const MAX_REGISTER_TIMING_AGE_MS: i64 = 5 * 60 * 1_000;

/// Optional environment variable overriding the register-timing cache directory.
pub const ENV_REGISTER_TIMING_DIR: &str = "AGENTELEGRAPH_REGISTER_TIMING_DIR";

/// Parsed result of a `/agentelegraph register` prompt invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterPromptMatch {
    /// Optional explicit session name parsed from `/agentelegraph register as "<name>"`.
    pub session_id: Option<String>,
    /// Optional explicit registration mode (`listen`, `on-demand`, or `send-only`).
    pub mode: Option<RegisterMode>,
}

/// On-disk JSON record capturing the start wall-clock timestamp of a registration flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterTimingRecord {
    pub started_at_ms: i64,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

/// Resolves the default register-timing cache directory:
/// `$AGENTELEGRAPH_REGISTER_TIMING_DIR`, else `$XDG_CACHE_HOME/agentelegraph/register-timing`,
/// else `$HOME/.cache/agentelegraph/register-timing`.
pub fn default_register_timing_dir() -> Option<PathBuf> {
    if let Some(override_dir) = read_non_empty_env(ENV_REGISTER_TIMING_DIR) {
        return Some(PathBuf::from(override_dir));
    }
    app_cache_dir().map(|dir| dir.join("register-timing"))
}

/// Normalizes a workspace path string for matching by trimming whitespace and
/// removing trailing path separators (preserving `"/"`).
pub fn normalize_workspace(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed == "/" {
        "/".to_owned()
    } else {
        trimmed.trim_end_matches('/').to_owned()
    }
}

fn workspaces_match(a: &str, b: &str) -> bool {
    let norm_a = normalize_workspace(a);
    let norm_b = normalize_workspace(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    if norm_a == norm_b {
        return true;
    }
    match (
        std::fs::canonicalize(&norm_a),
        std::fs::canonicalize(&norm_b),
    ) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Checks whether a user prompt is a `/agentelegraph register` invocation and extracts
/// an optional explicit session name from `as "<name>"` / `as '<name>'` / `as <name>`
/// plus an optional explicit registration mode (`listen`, `on-demand`, or `send-only`).
pub fn parse_register_prompt(prompt: &str) -> Option<RegisterPromptMatch> {
    let trimmed = prompt.trim();
    let after_slash = trimmed.strip_prefix('/')?;
    let cmd_end = after_slash
        .find(char::is_whitespace)
        .unwrap_or(after_slash.len());
    let (slash_cmd, trailing) = (&after_slash[..cmd_end], &after_slash[cmd_end..]);

    let rest = match_register_slash_command(slash_cmd, trailing)?;
    let (session_id, mode) = extract_session_name_and_mode(rest.trim());
    Some(RegisterPromptMatch { session_id, mode })
}

fn is_valid_plugin_namespace(ns: &str) -> bool {
    !ns.is_empty()
        && ns
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn match_register_slash_command<'a>(slash_cmd: &str, trailing: &'a str) -> Option<&'a str> {
    let mut parts = slash_cmd.split(':');
    let first = parts.next()?;
    let second = parts.next();
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }

    match (first, second, third) {
        (cmd, None, None) if cmd.eq_ignore_ascii_case("agentelegraph") => {
            let ws = trailing.strip_prefix(char::is_whitespace)?;
            strip_register_keyword(ws.trim_start())
        }
        (cmd, Some(sub), None)
            if cmd.eq_ignore_ascii_case("agentelegraph")
                && sub.eq_ignore_ascii_case("register") =>
        {
            Some(trailing)
        }
        (ns, Some(cmd), None)
            if is_valid_plugin_namespace(ns) && cmd.eq_ignore_ascii_case("agentelegraph") =>
        {
            let ws = trailing.strip_prefix(char::is_whitespace)?;
            strip_register_keyword(ws.trim_start())
        }
        (ns, Some(cmd), Some(sub))
            if is_valid_plugin_namespace(ns)
                && cmd.eq_ignore_ascii_case("agentelegraph")
                && sub.eq_ignore_ascii_case("register") =>
        {
            Some(trailing)
        }
        _ => None,
    }
}

fn strip_ascii_prefix_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() {
        return None;
    }
    let (head, tail) = input.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

fn strip_register_keyword(input: &str) -> Option<&str> {
    let tail = strip_ascii_prefix_ci(input, "register")?;
    if tail.is_empty() || tail.starts_with(char::is_whitespace) {
        Some(tail)
    } else {
        None
    }
}

fn extract_session_name_and_mode(rest: &str) -> (Option<String>, Option<RegisterMode>) {
    if let Some((session_id, tail)) = extract_as_session_name_with_tail(rest) {
        let mode = extract_leading_mode(tail.trim());
        return (Some(session_id), mode);
    }
    if let Some((mode, tail)) = strip_leading_mode_token(rest) {
        let session_id = extract_as_session_name_with_tail(tail.trim()).map(|(name, _)| name);
        return (session_id, Some(mode));
    }
    (None, extract_leading_mode(rest))
}

fn extract_as_session_name_with_tail(rest: &str) -> Option<(String, &str)> {
    let after_as = strip_ascii_prefix_ci(rest, "as")?;
    if !after_as.starts_with(char::is_whitespace) {
        return None;
    }
    let value = after_as.trim_start();
    if let Some(quoted) = value.strip_prefix('"') {
        let end = quoted.find('"')?;
        let name = quoted[..end].trim();
        let tail = &quoted[end + 1..];
        return (!name.is_empty()).then(|| (name.to_owned(), tail));
    }
    if let Some(quoted) = value.strip_prefix('\'') {
        let end = quoted.find('\'')?;
        let name = quoted[..end].trim();
        let tail = &quoted[end + 1..];
        return (!name.is_empty()).then(|| (name.to_owned(), tail));
    }
    let end = value.find(char::is_whitespace).unwrap_or(value.len());
    let token = value[..end].trim();
    let tail = &value[end..];
    (!token.is_empty()).then(|| (token.to_owned(), tail))
}

fn strip_leading_mode_token(input: &str) -> Option<(RegisterMode, &str)> {
    let trimmed = input.trim_start();
    let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let token = &trimmed[..end];
    let mode = RegisterMode::parse(token).ok()?;
    Some((mode, &trimmed[end..]))
}

fn extract_leading_mode(input: &str) -> Option<RegisterMode> {
    let trimmed = input.trim_start();
    if let Some((mode, _)) = strip_leading_mode_token(trimmed) {
        return Some(mode);
    }
    // Also recognize launch-generated parenthesized/blockquote hints such as
    // `(on-demand)`, `(on-demand; ...)`, or `> (send-only; ...)`.
    let without_quote = trimmed.strip_prefix('>').map_or(trimmed, str::trim_start);
    let inside_parens = without_quote.strip_prefix('(')?;
    let end = inside_parens
        .find(|c: char| c.is_whitespace() || c == ';' || c == ')')
        .unwrap_or(inside_parens.len());
    RegisterMode::parse(&inside_parens[..end]).ok()
}

/// Writes a [`RegisterTimingRecord`] atomically into `timing_dir`.
///
/// When `dedupe_conversation` is `true` and `record.conversation_id` is `Some`,
/// skips writing if an unexpired record for the same `conversation_id` and `workspace`
/// already exists (used by Antigravity `PreInvocation`, which fires on every model step).
///
/// Returns `Ok(true)` when a new record was written, `Ok(false)` when skipped.
pub fn record_register_timing(
    timing_dir: &Path,
    record: &RegisterTimingRecord,
    dedupe_conversation: bool,
) -> Result<bool, std::io::Error> {
    let workspace = normalize_workspace(&record.workspace);
    if workspace.is_empty() {
        return Ok(false);
    }

    std::fs::create_dir_all(timing_dir)?;

    if dedupe_conversation
        && let Some(ref conv_id) = record.conversation_id
        && has_unexpired_conversation_record(timing_dir, conv_id, &workspace, record.started_at_ms)
    {
        return Ok(false);
    }

    let normalized = RegisterTimingRecord {
        started_at_ms: record.started_at_ms,
        workspace,
        session_id: record
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        conversation_id: record
            .conversation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    };

    let payload = serde_json::to_vec(&normalized)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

    let final_path = timing_dir.join(format!(
        "timing-{}-{}.json",
        normalized.started_at_ms,
        uuid::Uuid::new_v4().simple()
    ));

    write_atomic(&final_path, &payload)?;
    Ok(true)
}

/// Records a registration start timestamp in `timing_dir` when `prompt` is a
/// `/agentelegraph register` invocation and `workspace` is non-empty.
///
/// Never blocks or returns an error: missing inputs, non-matching prompts, or
/// unwritable directories return `false` silently.
pub fn record_prompt_submit_timing(
    timing_dir: Option<&Path>,
    prompt: Option<&str>,
    workspace: Option<&str>,
    conversation_id: Option<String>,
    now_ms: i64,
    dedupe_conversation: bool,
) -> bool {
    let Some(dir) = timing_dir else {
        return false;
    };
    let Some(matched) = prompt.and_then(parse_register_prompt) else {
        return false;
    };
    let Some(workspace) = non_empty_trimmed(workspace) else {
        return false;
    };
    let record = RegisterTimingRecord {
        started_at_ms: now_ms,
        workspace: workspace.to_owned(),
        session_id: matched.session_id,
        conversation_id,
    };
    record_register_timing(dir, &record, dedupe_conversation).unwrap_or(false)
}

fn has_unexpired_conversation_record(
    timing_dir: &Path,
    conversation_id: &str,
    workspace: &str,
    now_ms: i64,
) -> bool {
    let Ok(entries) = std::fs::read_dir(timing_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(rec) = serde_json::from_str::<RegisterTimingRecord>(&contents) else {
            continue;
        };
        let age_ms = now_ms.saturating_sub(rec.started_at_ms);
        if !(0..=MAX_REGISTER_TIMING_AGE_MS).contains(&age_ms) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if rec.conversation_id.as_deref() == Some(conversation_id)
            && workspaces_match(&rec.workspace, workspace)
        {
            return true;
        }
    }
    false
}

/// Looks up and atomically consumes a matching recent (`<= 5 min` old) registration
/// start timestamp for `(workspace, session_id)` at `now_ms`.
///
/// Prefers records whose `session_id` matches `Some(session_id)` over wildcard
/// (`session_id: None`) records, and picks the most recent timestamp among ties.
/// Stale records (`> 5 min` old) are pruned opportunistically.
pub fn consume_register_timing(
    timing_dir: &Path,
    workspace: &str,
    session_id: &str,
    now_ms: i64,
) -> Option<u64> {
    let norm_workspace = normalize_workspace(workspace);
    if norm_workspace.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(timing_dir).ok()?;

    let mut candidates: Vec<(bool, i64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(rec) = serde_json::from_str::<RegisterTimingRecord>(&contents) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        let age_ms = now_ms.saturating_sub(rec.started_at_ms);
        if age_ms > MAX_REGISTER_TIMING_AGE_MS {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if age_ms < 0 {
            continue;
        }
        if !workspaces_match(&rec.workspace, &norm_workspace) {
            continue;
        }
        let exact_session_match = match rec.session_id.as_deref() {
            Some(recorded_sid) if recorded_sid == session_id => true,
            Some(_) => continue,
            None => false,
        };
        candidates.push((exact_session_match, rec.started_at_ms, path));
    }

    // Sort highest priority first: exact session_id match, then most recent started_at_ms.
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (_, started_at_ms, path) in candidates {
        if std::fs::remove_file(&path).is_ok() {
            let elapsed = now_ms.saturating_sub(started_at_ms).max(0);
            return u64::try_from(elapsed).ok();
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn parse_register_prompt_matches_expected_forms_and_ignores_others() {
        assert_eq!(
            parse_register_prompt("/agentelegraph register"),
            Some(RegisterPromptMatch {
                session_id: None,
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("  /agentelegraph register on-demand  "),
            Some(RegisterPromptMatch {
                session_id: None,
                mode: Some(RegisterMode::OnDemand),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register send-only"),
            Some(RegisterPromptMatch {
                session_id: None,
                mode: Some(RegisterMode::SendOnly),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register listen"),
            Some(RegisterPromptMatch {
                session_id: None,
                mode: Some(RegisterMode::Listen),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as \"foo\""),
            Some(RegisterPromptMatch {
                session_id: Some("foo".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as \"foo\" on-demand"),
            Some(RegisterPromptMatch {
                session_id: Some("foo".to_owned()),
                mode: Some(RegisterMode::OnDemand),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as \"foo\" send-only"),
            Some(RegisterPromptMatch {
                session_id: Some("foo".to_owned()),
                mode: Some(RegisterMode::SendOnly),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as \"foo\" listen"),
            Some(RegisterPromptMatch {
                session_id: Some("foo".to_owned()),
                mode: Some(RegisterMode::Listen),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register on-demand as \"foo\""),
            Some(RegisterPromptMatch {
                session_id: Some("foo".to_owned()),
                mode: Some(RegisterMode::OnDemand),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as \"my-agy\" (on-demand)"),
            Some(RegisterPromptMatch {
                session_id: Some("my-agy".to_owned()),
                mode: Some(RegisterMode::OnDemand),
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as 'bar'"),
            Some(RegisterPromptMatch {
                session_id: Some("bar".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph register as baz"),
            Some(RegisterPromptMatch {
                session_id: Some("baz".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph:register as \"ns-peer\""),
            Some(RegisterPromptMatch {
                session_id: Some("ns-peer".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("/agentelegraph:agentelegraph register as \"dup-ns\""),
            Some(RegisterPromptMatch {
                session_id: Some("dup-ns".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt(
                "/agentelegraph-e2e:agentelegraph register as \"opt-alpha\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
            ),
            Some(RegisterPromptMatch {
                session_id: Some("opt-alpha".to_owned()),
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt(
                "/agentelegraph-e2e:agentelegraph register\n> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
            ),
            Some(RegisterPromptMatch {
                session_id: None,
                mode: None,
            })
        );
        assert_eq!(
            parse_register_prompt("/my_plugin.v1:agentelegraph:register as \"beta\" on-demand"),
            Some(RegisterPromptMatch {
                session_id: Some("beta".to_owned()),
                mode: Some(RegisterMode::OnDemand),
            })
        );
        // Launch-generated prompts with name-source hints must match in both
        // single-line and two-line aligned (15-space indent under `register`) forms.
        let workspace_hint = "(defaulted from workspace directory; pass --session-title \"<name>\" | --no-agentelegraph at launch, or cancel, /rename, and re-run /agentelegraph register)";
        let explicit_hint =
            "(from --session-title; to change later, /rename and re-run /agentelegraph register)";
        let on_demand_hint = "(on-demand; from --session-title; to change later, /rename and re-run /agentelegraph register)";
        let resumed_hint = "(preserving resumed session title; to change, /rename and re-run /agentelegraph register)";

        let launch_cases = [
            (
                "/agentelegraph register as \"example-repo\"",
                workspace_hint,
                Some("example-repo"),
                None,
            ),
            (
                "/agentelegraph register as \"example-repo: cleanup\"",
                explicit_hint,
                Some("example-repo: cleanup"),
                None,
            ),
            (
                "/agentelegraph register as \"example-repo\"",
                on_demand_hint,
                Some("example-repo"),
                Some(RegisterMode::OnDemand),
            ),
            (
                "/agentelegraph register as \"example-repo: cleanup\"",
                on_demand_hint,
                Some("example-repo: cleanup"),
                Some(RegisterMode::OnDemand),
            ),
            ("/agentelegraph register", resumed_hint, None, None),
            (
                "/agentelegraph register on-demand",
                resumed_hint,
                None,
                Some(RegisterMode::OnDemand),
            ),
            (
                "/agentelegraph register send-only",
                resumed_hint,
                None,
                Some(RegisterMode::SendOnly),
            ),
        ];
        for sep in [" ", "\n> ", "\n               "] {
            for (cmd, hint, expected_sid, expected_mode) in launch_cases {
                let prompt = format!("{cmd}{sep}{hint}");
                assert_eq!(
                    parse_register_prompt(&prompt),
                    Some(RegisterPromptMatch {
                        session_id: expected_sid.map(str::to_owned),
                        mode: expected_mode,
                    }),
                    "failed for prompt: {prompt:?}"
                );
            }
        }

        // Non-matching prompts must be ignored.
        assert_eq!(parse_register_prompt(""), None);
        assert_eq!(parse_register_prompt("hello world"), None);
        assert_eq!(parse_register_prompt("/agentelegraph"), None);
        assert_eq!(parse_register_prompt("/agentelegraph list"), None);
        assert_eq!(parse_register_prompt("/agentelegraph send peer hi"), None);
        assert_eq!(parse_register_prompt("/agentelegraph registering"), None);
        assert_eq!(parse_register_prompt("/agentelegraph-e2e register"), None);
        assert_eq!(parse_register_prompt("/:agentelegraph register"), None);
        assert_eq!(parse_register_prompt("/other:register"), None);
        assert_eq!(parse_register_prompt("/a:b:agentelegraph:register"), None);
        assert_eq!(
            parse_register_prompt("please run /agentelegraph register later"),
            None
        );
    }

    #[test]
    fn timing_consume_once_prefers_exact_session_and_expires_stale_records() {
        let dir = tempdir().unwrap();

        // Record a wildcard and an exact-session timing for the same workspace.
        let wrote_wild = record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 10_000,
                workspace: "/repo/agentelegraph/".to_owned(),
                session_id: None,
                conversation_id: None,
            },
            false,
        )
        .unwrap();
        assert!(wrote_wild);

        let wrote_exact = record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 12_000,
                workspace: "/repo/agentelegraph".to_owned(),
                session_id: Some("agy-main".to_owned()),
                conversation_id: None,
            },
            false,
        )
        .unwrap();
        assert!(wrote_exact);

        // Exact session match wins first (14_200 - 12_000 = 2_200ms).
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/agentelegraph", "agy-main", 14_200),
            Some(2_200)
        );
        // Second call consumes the remaining wildcard record (14_500 - 10_000 = 4_500ms).
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/agentelegraph", "agy-main", 14_500),
            Some(4_500)
        );
        // Third call finds nothing (consume-once).
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/agentelegraph", "agy-main", 15_000),
            None
        );

        // Stale record (> 5 minutes old) is expired and pruned.
        record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 1_000,
                workspace: "/repo/agentelegraph".to_owned(),
                session_id: Some("stale-peer".to_owned()),
                conversation_id: None,
            },
            false,
        )
        .unwrap();
        let after_five_min = 1_000 + MAX_REGISTER_TIMING_AGE_MS + 1;
        assert_eq!(
            consume_register_timing(
                dir.path(),
                "/repo/agentelegraph",
                "stale-peer",
                after_five_min
            ),
            None
        );
        // Stale file should have been pruned from disk.
        let remaining_json = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
            .count();
        assert_eq!(remaining_json, 0);
    }

    #[test]
    fn dedupe_conversation_preserves_first_pre_invocation_timestamp() {
        let dir = tempdir().unwrap();

        let first = record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 50_000,
                workspace: "/repo/app".to_owned(),
                session_id: Some("agy-1".to_owned()),
                conversation_id: Some("conv-42".to_owned()),
            },
            true,
        )
        .unwrap();
        assert!(first);

        // Subsequent PreInvocation in the same conversation must not overwrite the start time.
        let second = record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 53_000,
                workspace: "/repo/app".to_owned(),
                session_id: Some("agy-1".to_owned()),
                conversation_id: Some("conv-42".to_owned()),
            },
            true,
        )
        .unwrap();
        assert!(!second);

        assert_eq!(
            consume_register_timing(dir.path(), "/repo/app", "agy-1", 54_200),
            Some(4_200)
        );
    }

    #[test]
    fn session_id_mismatch_is_not_consumed() {
        let dir = tempdir().unwrap();
        record_register_timing(
            dir.path(),
            &RegisterTimingRecord {
                started_at_ms: 20_000,
                workspace: "/repo/app".to_owned(),
                session_id: Some("peer-a".to_owned()),
                conversation_id: None,
            },
            false,
        )
        .unwrap();

        assert_eq!(
            consume_register_timing(dir.path(), "/repo/app", "peer-b", 21_000),
            None
        );
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/app", "peer-a", 21_500),
            Some(1_500)
        );
    }

    #[test]
    fn record_prompt_submit_timing_validates_inputs_and_respects_dedupe() {
        let dir = tempdir().unwrap();

        // Missing directory, prompt, non-matching prompt, or blank workspace returns false.
        assert!(!record_prompt_submit_timing(
            None,
            Some("/agentelegraph register"),
            Some("/repo/app"),
            None,
            10_000,
            false,
        ));
        assert!(!record_prompt_submit_timing(
            Some(dir.path()),
            None,
            Some("/repo/app"),
            None,
            10_000,
            false,
        ));
        assert!(!record_prompt_submit_timing(
            Some(dir.path()),
            Some("hello world"),
            Some("/repo/app"),
            None,
            10_000,
            false,
        ));
        assert!(!record_prompt_submit_timing(
            Some(dir.path()),
            Some("/agentelegraph register"),
            Some("   "),
            None,
            10_000,
            false,
        ));

        // Deduplicated recording preserves the first timestamp for the same conversation.
        assert!(record_prompt_submit_timing(
            Some(dir.path()),
            Some("/agentelegraph register as \"peer-dedupe\""),
            Some("  /repo/app/  "),
            Some("conv-1".to_owned()),
            10_000,
            true,
        ));
        assert!(!record_prompt_submit_timing(
            Some(dir.path()),
            Some("/agentelegraph register as \"peer-dedupe\""),
            Some("/repo/app"),
            Some("conv-1".to_owned()),
            12_000,
            true,
        ));
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/app", "peer-dedupe", 14_500),
            Some(4_500)
        );

        // Non-deduplicated recording writes distinct entries even for the same conversation.
        assert!(record_prompt_submit_timing(
            Some(dir.path()),
            Some("/agentelegraph register as \"peer-multi\""),
            Some("/repo/app"),
            Some("conv-2".to_owned()),
            20_000,
            false,
        ));
        assert!(record_prompt_submit_timing(
            Some(dir.path()),
            Some("/agentelegraph register as \"peer-multi\""),
            Some("/repo/app"),
            Some("conv-2".to_owned()),
            21_000,
            false,
        ));
        // Consumes most recent timestamp first (22_500 - 21_000 = 1_500ms).
        assert_eq!(
            consume_register_timing(dir.path(), "/repo/app", "peer-multi", 22_500),
            Some(1_500)
        );
    }
}
