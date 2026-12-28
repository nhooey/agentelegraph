//! CLI, environment, and workspace input normalization for `agentelegraph launch`.

use std::path::Path;

use crate::core::Harness;

/// How the session name in a `launch` prompt was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// Explicit `--session-title "<name>"` / `--name "<name>"` (or Claude's native `--name`) was passed.
    Explicit,
    /// No explicit session title and not resuming: defaulted to `<cwd-basename>`.
    WorkspaceDefault,
    /// No explicit session title and resuming (`--continue`/`--resume`/`--conversation`/`-c`/`-r`): preserving existing title.
    ResumedTitle,
}

/// Resolved session name and provenance computed before assembling a [`super::LaunchSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedName {
    pub session_name: Option<String>,
    pub name_source: NameSource,
}

/// Parsed and normalized launch inputs produced before finalizing the session name
/// and assembling a concrete [`super::LaunchSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchInputs {
    pub harness: Harness,
    pub filtered_extra_args: Vec<String>,
    pub is_resuming: bool,
    pub initial_name: ResolvedName,
}

fn trim_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Returns `true` when `raw` enables `AGENTELEGRAPH_DISABLE` (`1`, `true`, `yes`, or `on`,
/// case-insensitive after trimming).
#[must_use]
pub fn is_disable_env_value(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Intercepts `--no-agentelegraph` and its alias `--no-register` from `extra_args`
/// before a literal `--` separator, returning `(bypass_requested, filtered_args)`.
///
/// Scanning stops at a literal `--` separator so positional arguments after `--`
/// are forwarded verbatim.
#[must_use]
pub fn extract_no_agentelegraph_from_extra_args(extra_args: &[String]) -> (bool, Vec<String>) {
    let mut bypass = false;
    let mut filtered = Vec::with_capacity(extra_args.len());
    let mut iter = extra_args.iter();

    while let Some(arg) = iter.next() {
        if arg == "--" {
            filtered.push(arg.clone());
            filtered.extend(iter.cloned());
            break;
        }
        if matches!(arg.as_str(), "--no-agentelegraph" | "--no-register") {
            bypass = true;
            continue;
        }
        filtered.push(arg.clone());
    }

    (bypass, filtered)
}

fn extract_value_flags_from_extra_args(
    flags: &[&str],
    extra_args: &[String],
) -> (Option<String>, Vec<String>) {
    let mut extracted: Option<String> = None;
    let mut filtered = Vec::with_capacity(extra_args.len());
    let mut iter = extra_args.iter();

    while let Some(arg) = iter.next() {
        if arg == "--" {
            filtered.push(arg.clone());
            filtered.extend(iter.cloned());
            break;
        }
        if let Some(value) = flags.iter().find_map(|flag| {
            if arg == flag {
                Some(iter.next().map(String::as_str))
            } else {
                arg.strip_prefix(flag)
                    .and_then(|rest| rest.strip_prefix('='))
                    .map(Some)
            }
        }) {
            if let Some(trimmed) = value.and_then(trim_non_empty) {
                extracted = Some(trimmed.to_owned());
            }
            continue;
        }
        filtered.push(arg.clone());
    }

    (extracted, filtered)
}

/// Strips universal `--session-title` flags (`--session-title <value>` and
/// `--session-title=<value>`) before a literal `--` separator without touching
/// harness-native flags such as Claude Code's `--name`.
#[must_use]
pub fn strip_universal_session_title_from_extra_args(extra_args: &[String]) -> Vec<String> {
    extract_value_flags_from_extra_args(&["--session-title"], extra_args).1
}

/// Intercepts universal `--session-title` (and, for Claude Code, native `--name`)
/// flags from `extra_args` before they are forwarded to the child harness CLI.
///
/// Recognized forms:
/// - `--session-title <value>` and `--session-title=<value>` for all harnesses
/// - `--name <value>` and `--name=<value>` for `Harness::ClaudeCode` only
///
/// Scanning stops at a literal `--` separator so positional arguments after `--`
/// are forwarded verbatim. When multiple naming flags appear in `extra_args`,
/// the last non-empty value wins. Stripped flags are omitted from the returned
/// argument vector so child CLIs never receive an unknown `--session-title` flag
/// or duplicate `--name` flags.
#[must_use]
pub fn extract_session_title_from_extra_args(
    harness: Harness,
    extra_args: &[String],
) -> (Option<String>, Vec<String>) {
    let flags = harness.adapter().session_title_flags();
    extract_value_flags_from_extra_args(flags, extra_args)
}

/// Derives a fallback session name from the workspace directory basename.
///
/// Avoids colliding with the reserved broker system session ID (`"_broker"`).
pub fn default_session_name(workspace: &Path) -> String {
    let base = workspace
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("session");
    if base == crate::core::BROKER_SYSTEM_SESSION_ID {
        format!("{base}-dev")
    } else {
        base.to_owned()
    }
}

/// Returns true when `extra_args` includes a resume/continue flag
/// (`--continue`, `--resume`, `--conversation`, `-c`, or `-r`, including `=<id>` forms).
///
/// Scanning stops at a literal `--` separator.
pub fn is_resuming_session(extra_args: &[String]) -> bool {
    for arg in extra_args {
        if arg == "--" {
            break;
        }
        if matches!(
            arg.as_str(),
            "--continue" | "--resume" | "--conversation" | "-c" | "-r"
        ) || arg.starts_with("--resume=")
            || arg.starts_with("--continue=")
            || arg.starts_with("--conversation=")
        {
            return true;
        }
    }
    false
}

fn is_explicit_conversation_flag(arg: &str) -> bool {
    matches!(arg, "--conversation" | "--resume" | "-r")
        || arg.starts_with("--conversation=")
        || arg.starts_with("--resume=")
}

fn is_bare_continue_flag(arg: &str) -> bool {
    matches!(arg, "--continue" | "-c")
}

/// Rewrites bare `--continue` / `-c` flags in Antigravity `extra_args` to
/// `--conversation=<conversation_id>` when a per-surface conversation mapping exists
/// and no explicit `--conversation`, `--resume`, or `-r` flag is already present before `--`.
///
/// Returns `extra_args` unchanged when:
/// - `harness != Harness::Antigravity`
/// - `conversation_id` is `None` or blank
/// - an explicit conversation/resume flag already appears before `--`
/// - no bare `--continue` or `-c` appears before `--`
#[must_use]
pub fn rewrite_agy_continue_arg(
    harness: Harness,
    extra_args: &[String],
    conversation_id: Option<&str>,
) -> Vec<String> {
    if !harness.adapter().supports_surface_continue_rewrite() {
        return extra_args.to_vec();
    }
    let Some(conv_id) = conversation_id.and_then(trim_non_empty) else {
        return extra_args.to_vec();
    };

    let scan_end = extra_args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(extra_args.len());
    let before_dash = &extra_args[..scan_end];

    if before_dash
        .iter()
        .any(|arg| is_explicit_conversation_flag(arg))
        || !before_dash.iter().any(|arg| is_bare_continue_flag(arg))
    {
        return extra_args.to_vec();
    }

    let replacement = format!("--conversation={conv_id}");
    let mut rewritten = Vec::with_capacity(extra_args.len());
    let mut replaced = false;
    for arg in before_dash {
        if is_bare_continue_flag(arg) {
            if !replaced {
                rewritten.push(replacement.clone());
                replaced = true;
            }
        } else {
            rewritten.push(arg.clone());
        }
    }
    rewritten.extend_from_slice(&extra_args[scan_end..]);
    rewritten
}

/// Returns true when `extra_args` already carries a prompt flag for `harness`
/// so re-entrant wrapper launches do not append a duplicate prompt.
///
/// Scanning stops at a literal `--` separator.
#[must_use]
pub fn has_existing_prompt_arg(harness: Harness, extra_args: &[String]) -> bool {
    let prefixes = harness.adapter().prompt_flag_prefixes();
    if prefixes.is_empty() {
        return false;
    }
    for arg in extra_args {
        if arg == "--" {
            break;
        }
        if prefixes.iter().any(|prefix| {
            arg == prefix
                || arg
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('='))
        }) {
            return true;
        }
    }
    false
}

/// Resolves launch inputs (filtered arguments, resume detection, and initial session name)
/// before assembling a concrete [`super::LaunchSpec`].
///
/// Session title precedence:
/// 1. Explicit `explicit_name` (`--session-title` / `--name` passed before `--`)
/// 2. `--session-title` (all harnesses) or native `--name` (Claude Code only) intercepted
///    from `extra_args` (last non-empty wins; stripped from forwarded args)
/// 3. Inherited `inherited_name` (e.g. `AGENTELEGRAPH_LAUNCH_NAME` on wrapper re-entry)
/// 4. When none of the above are given and `extra_args` resumes an existing conversation
///    (`--continue`, `--resume`, `--conversation`, `-c`, or `-r`), no session name is forced so the resumed
///    session keeps its existing native title
/// 5. Otherwise, defaults to the workspace directory basename
#[must_use]
pub fn resolve_launch_inputs(
    harness: Harness,
    explicit_name: Option<&str>,
    inherited_name: Option<&str>,
    workspace: &Path,
    extra_args: &[String],
) -> LaunchInputs {
    let (extracted_title, filtered_extra_args) =
        extract_session_title_from_extra_args(harness, extra_args);
    let is_resuming = is_resuming_session(&filtered_extra_args);
    let trimmed_explicit = explicit_name
        .and_then(trim_non_empty)
        .or(extracted_title.as_deref())
        .or_else(|| inherited_name.and_then(trim_non_empty));
    let initial_name = match trimmed_explicit {
        Some(name) => ResolvedName {
            session_name: Some(name.to_owned()),
            name_source: NameSource::Explicit,
        },
        None if is_resuming => ResolvedName {
            session_name: None,
            name_source: NameSource::ResumedTitle,
        },
        None => ResolvedName {
            session_name: Some(default_session_name(workspace)),
            name_source: NameSource::WorkspaceDefault,
        },
    };

    LaunchInputs {
        harness,
        filtered_extra_args,
        is_resuming,
        initial_name,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn default_session_name_uses_workspace_basename_without_harness_suffix() {
        assert_eq!(
            default_session_name(Path::new("/repos/my-project")),
            "my-project"
        );
        assert_eq!(
            default_session_name(Path::new("/repos/agentelegraph")),
            "agentelegraph"
        );
        assert_eq!(
            default_session_name(Path::new("/repos/_broker")),
            "_broker-dev"
        );
        assert_eq!(default_session_name(Path::new("/")), "session");
    }

    #[test]
    fn nested_double_dash_stops_session_title_scanning() {
        let (title, filtered) = extract_session_title_from_extra_args(
            Harness::Antigravity,
            &[
                "--model".to_owned(),
                "fast".to_owned(),
                "--".to_owned(),
                "--session-title".to_owned(),
                "literal-arg".to_owned(),
            ],
        );
        assert_eq!(title, None);
        assert_eq!(
            filtered,
            ["--model", "fast", "--", "--session-title", "literal-arg"]
        );
    }

    #[test]
    fn resolve_launch_inputs_extracts_flags_detects_resume_and_applies_precedence() {
        let ws = Path::new("/tmp/my-repo");

        // 1. Default workspace name when no explicit, inherited, or resume flags are present.
        let defaulted = resolve_launch_inputs(
            Harness::Antigravity,
            None,
            None,
            ws,
            &["--model".to_owned(), "fast".to_owned()],
        );
        assert_eq!(defaulted.harness, Harness::Antigravity);
        assert_eq!(defaulted.filtered_extra_args, ["--model", "fast"]);
        assert!(!defaulted.is_resuming);
        assert_eq!(
            defaulted.initial_name,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
        );

        // 2. Resuming without an explicit/inherited name sets `is_resuming` and `ResumedTitle`.
        for flag in [
            "--continue",
            "--resume",
            "--conversation",
            "-c",
            "-r",
            "--resume=abc123",
            "--continue=xyz",
            "--conversation=conv-123",
        ] {
            let resumed = resolve_launch_inputs(
                Harness::ClaudeCode,
                None,
                None,
                ws,
                &[flag.to_owned(), "--verbose".to_owned()],
            );
            assert!(resumed.is_resuming, "expected is_resuming for {flag}");
            assert_eq!(resumed.filtered_extra_args, [flag, "--verbose"]);
            assert_eq!(
                resumed.initial_name,
                ResolvedName {
                    session_name: None,
                    name_source: NameSource::ResumedTitle,
                }
            );
        }

        // `--conversation <id>` (two-token form) also triggers resume mode.
        let conv_two_token = resolve_launch_inputs(
            Harness::Antigravity,
            None,
            None,
            ws,
            &["--conversation".to_owned(), "conv-456".to_owned()],
        );
        assert!(conv_two_token.is_resuming);
        assert_eq!(
            conv_two_token.initial_name,
            ResolvedName {
                session_name: None,
                name_source: NameSource::ResumedTitle,
            }
        );

        // Resume flags after `--` are treated as positional args, not resume flags.
        assert!(!is_resuming_session(&[
            "--".to_owned(),
            "--conversation=conv-after-dash".to_owned(),
        ]));

        // 3. Claude native `--name` and universal `--session-title` are extracted and stripped;
        //    non-Claude harnesses leave `--name` untouched.
        let claude_extracted = resolve_launch_inputs(
            Harness::ClaudeCode,
            None,
            Some("inherited-name"),
            ws,
            &[
                "--continue".to_owned(),
                "--name".to_owned(),
                "  claude-title  ".to_owned(),
                "--verbose".to_owned(),
            ],
        );
        assert!(claude_extracted.is_resuming);
        assert_eq!(
            claude_extracted.filtered_extra_args,
            ["--continue", "--verbose"]
        );
        assert_eq!(
            claude_extracted.initial_name,
            ResolvedName {
                session_name: Some("claude-title".to_owned()),
                name_source: NameSource::Explicit,
            }
        );

        let codex_untouched_name = resolve_launch_inputs(
            Harness::Codex,
            None,
            Some("inherited-name"),
            ws,
            &["--name".to_owned(), "other-flag-val".to_owned()],
        );
        assert_eq!(
            codex_untouched_name.filtered_extra_args,
            ["--name", "other-flag-val"]
        );
        assert_eq!(
            codex_untouched_name.initial_name,
            ResolvedName {
                session_name: Some("inherited-name".to_owned()),
                name_source: NameSource::Explicit,
            }
        );

        // 4. Explicit name before `--` beats extracted `--session-title`, inherited name, and resume.
        let explicit_wins = resolve_launch_inputs(
            Harness::OpenCode,
            Some("  top-level  "),
            Some("inherited-name"),
            ws,
            &[
                "--resume".to_owned(),
                "--session-title=from-extra".to_owned(),
                "--model".to_owned(),
                "pro".to_owned(),
            ],
        );
        assert!(explicit_wins.is_resuming);
        assert_eq!(
            explicit_wins.filtered_extra_args,
            ["--resume", "--model", "pro"]
        );
        assert_eq!(
            explicit_wins.initial_name,
            ResolvedName {
                session_name: Some("top-level".to_owned()),
                name_source: NameSource::Explicit,
            }
        );
    }

    #[test]
    fn rewrite_agy_continue_arg_rewrites_bare_continue_and_respects_guards() {
        // Rewrites `--continue` and `-c` for Antigravity when conversation_id is present.
        assert_eq!(
            rewrite_agy_continue_arg(
                Harness::Antigravity,
                &["--model".to_owned(), "fast".to_owned(), "-c".to_owned()],
                Some("conv-surface-1"),
            ),
            vec!["--model", "fast", "--conversation=conv-surface-1"]
        );
        assert_eq!(
            rewrite_agy_continue_arg(
                Harness::Antigravity,
                &[
                    "--continue".to_owned(),
                    "--model".to_owned(),
                    "fast".to_owned()
                ],
                Some("  conv-surface-2  "),
            ),
            vec!["--conversation=conv-surface-2", "--model", "fast"]
        );

        // Collapses duplicate bare continue flags into a single `--conversation=<id>`.
        assert_eq!(
            rewrite_agy_continue_arg(
                Harness::Antigravity,
                &["-c".to_owned(), "--continue".to_owned()],
                Some("conv-dedup"),
            ),
            vec!["--conversation=conv-dedup"]
        );

        // Passthrough when mapping is absent or blank.
        for missing in [None, Some(""), Some("   ")] {
            assert_eq!(
                rewrite_agy_continue_arg(Harness::Antigravity, &["-c".to_owned()], missing),
                vec!["-c"]
            );
        }

        // Passthrough for non-Antigravity harnesses.
        for other_harness in [Harness::ClaudeCode, Harness::Codex, Harness::OpenCode] {
            assert_eq!(
                rewrite_agy_continue_arg(
                    other_harness,
                    &["--continue".to_owned()],
                    Some("conv-ignored"),
                ),
                vec!["--continue"]
            );
        }

        // No rewrite when explicit `--conversation` / `--resume` / `-r` is already present.
        for explicit in [
            vec!["-c".to_owned(), "--conversation=explicit-1".to_owned()],
            vec![
                "--continue".to_owned(),
                "--conversation".to_owned(),
                "explicit-2".to_owned(),
            ],
            vec![
                "-c".to_owned(),
                "--resume".to_owned(),
                "explicit-3".to_owned(),
            ],
            vec!["-c".to_owned(), "--resume=explicit-4".to_owned()],
            vec!["-c".to_owned(), "-r".to_owned(), "explicit-5".to_owned()],
        ] {
            assert_eq!(
                rewrite_agy_continue_arg(Harness::Antigravity, &explicit, Some("conv-surface")),
                explicit
            );
        }

        // Never rewrites `-c` after `--`, and preserves args after `--` verbatim.
        assert_eq!(
            rewrite_agy_continue_arg(
                Harness::Antigravity,
                &["--".to_owned(), "-c".to_owned()],
                Some("conv-surface"),
            ),
            vec!["--", "-c"]
        );
        assert_eq!(
            rewrite_agy_continue_arg(
                Harness::Antigravity,
                &["-c".to_owned(), "--".to_owned(), "-c".to_owned()],
                Some("conv-surface"),
            ),
            vec!["--conversation=conv-surface", "--", "-c"]
        );
    }

    #[test]
    fn has_existing_prompt_arg_detects_all_agy_and_opencode_forms_before_double_dash() {
        for flag_args in [
            vec!["--prompt-interactive".to_owned(), "hi".to_owned()],
            vec!["--prompt-interactive=hi".to_owned()],
            vec!["-i".to_owned(), "hi".to_owned()],
            vec!["-i=hi".to_owned()],
        ] {
            assert!(
                has_existing_prompt_arg(Harness::Antigravity, &flag_args),
                "expected existing prompt arg for {flag_args:?}"
            );
        }
        assert!(!has_existing_prompt_arg(
            Harness::Antigravity,
            &["--".to_owned(), "-i=hi".to_owned()]
        ));
        assert!(has_existing_prompt_arg(
            Harness::OpenCode,
            &["--prompt=hi".to_owned()]
        ));
    }

    #[test]
    fn extract_no_agentelegraph_strips_flags_and_stops_at_double_dash() {
        let (bypass, filtered) = extract_no_agentelegraph_from_extra_args(&[
            "--model".to_owned(),
            "fast".to_owned(),
            "--no-agentelegraph".to_owned(),
            "--verbose".to_owned(),
        ]);
        assert!(bypass);
        assert_eq!(filtered, ["--model", "fast", "--verbose"]);

        let (bypass_alias, filtered_alias) = extract_no_agentelegraph_from_extra_args(&[
            "--no-register".to_owned(),
            "--continue".to_owned(),
        ]);
        assert!(bypass_alias);
        assert_eq!(filtered_alias, ["--continue"]);

        let (after_dash, filtered_after_dash) = extract_no_agentelegraph_from_extra_args(&[
            "--model".to_owned(),
            "fast".to_owned(),
            "--".to_owned(),
            "--no-agentelegraph".to_owned(),
            "--no-register".to_owned(),
        ]);
        assert!(!after_dash);
        assert_eq!(
            filtered_after_dash,
            [
                "--model",
                "fast",
                "--",
                "--no-agentelegraph",
                "--no-register"
            ]
        );
    }

    #[test]
    fn is_disable_env_value_parses_truthy_and_falsy_values() {
        for truthy in ["1", " 1 ", "true", "TRUE", "yes", "Yes", "on", "ON"] {
            assert!(
                is_disable_env_value(truthy),
                "expected {truthy:?} to be truthy"
            );
        }
        for falsy in ["", "   ", "0", "false", "no", "off", "2", "disabled"] {
            assert!(
                !is_disable_env_value(falsy),
                "expected {falsy:?} to be falsy"
            );
        }
    }
}
