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
    /// No explicit session title and resuming (`--continue`/`--resume`/`-c`/`-r`): preserving existing title.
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
    let flags: &[&str] = if harness == Harness::ClaudeCode {
        &["--session-title", "--name"]
    } else {
        &["--session-title"]
    };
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

/// Derives a fallback session name from the workspace directory basename.
pub fn default_session_name(workspace: &Path) -> String {
    workspace
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("session")
        .to_owned()
}

/// Returns true when `extra_args` includes a resume/continue flag (`--continue`, `--resume`, `-c`, `-r`).
pub fn is_resuming_session(extra_args: &[String]) -> bool {
    extra_args.iter().any(|arg| {
        matches!(arg.as_str(), "--continue" | "--resume" | "-c" | "-r")
            || arg.starts_with("--resume=")
            || arg.starts_with("--continue=")
    })
}

/// Returns true when `extra_args` already carries a prompt flag for `harness`
/// so re-entrant wrapper launches do not append a duplicate prompt.
///
/// Scanning stops at a literal `--` separator.
#[must_use]
pub fn has_existing_prompt_arg(harness: Harness, extra_args: &[String]) -> bool {
    for arg in extra_args {
        if arg == "--" {
            break;
        }
        match harness {
            Harness::Antigravity => {
                if matches!(arg.as_str(), "--prompt-interactive" | "-i")
                    || arg.starts_with("--prompt-interactive=")
                {
                    return true;
                }
            }
            Harness::OpenCode => {
                if arg == "--prompt" || arg.starts_with("--prompt=") {
                    return true;
                }
            }
            Harness::ClaudeCode | Harness::Codex => {}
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
///    (`--continue`, `--resume`, `-c`, or `-r`), no session name is forced so the resumed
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
            default_session_name(Path::new("/repos/agentelegraph")),
            "agentelegraph"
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
            "-c",
            "-r",
            "--resume=abc123",
            "--continue=xyz",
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
}
