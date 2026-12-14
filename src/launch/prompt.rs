//! Pre-launch session-name collision resolution, shorthand expansion, and `/dev/tty` prompting.

use std::collections::BTreeSet;
use std::io::{BufRead, Write};

use crate::config::PromptNamePolicy;

use super::NameSource;

/// Decision produced by evaluating pre-launch name-prompt policy against launch inputs,
/// active broker sessions, and TTY availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDecision {
    /// Keep the initial resolved name without prompting (e.g. explicit flag, resume,
    /// `--dry-run`, `policy: never`, or `policy: on-collision` with no collision).
    Skip,
    /// Prompt interactively on `/dev/tty` using `default_name` as the Enter/EOF default.
    Prompt {
        default_name: String,
        colliding_name: Option<String>,
        active_sessions: Vec<String>,
    },
    /// Non-TTY fallback on collision: skip the prompt and adopt `resolved_name`
    /// (emitting a stderr notice about `colliding_name`).
    AutoRename {
        resolved_name: String,
        colliding_name: String,
    },
}

/// Input snapshot for evaluating pre-launch name-prompt eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEligibilityInput<'a> {
    pub policy: PromptNamePolicy,
    pub name_source: NameSource,
    pub is_resuming: bool,
    pub dry_run: bool,
    pub tty_available: bool,
    pub base_name: &'a str,
    pub active_sessions: Option<&'a [String]>,
}

/// Outcome of attempting to prompt the user for a session name on `/dev/tty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtyPromptOutcome {
    /// User confirmed (Enter / EOF) or entered a session name.
    Confirmed(String),
    /// User entered `-` to skip `agentelegraph` registration and launch the harness directly.
    SkipRegistration,
    /// User aborted the prompt (e.g. `Ctrl-C` / `Interrupted`).
    Aborted,
    /// `/dev/tty` was unavailable (e.g. `ENXIO` in a non-interactive environment).
    Unavailable,
}

/// Display and shorthand context for an interactive `/dev/tty` session-name prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNamePrompt<'a> {
    pub harness_exe: &'a str,
    pub default_name: &'a str,
    pub repo_basename: &'a str,
    pub colliding_name: Option<&'a str>,
    pub active_sessions: &'a [String],
    pub name_shorthand: bool,
}

/// Returns `true` when a launch invocation is eligible for pre-launch broker lookup
/// and name prompting (before inspecting active sessions or TTY availability).
#[must_use]
pub const fn should_query_broker_for_prompt(
    policy: PromptNamePolicy,
    name_source: NameSource,
    is_resuming: bool,
    dry_run: bool,
) -> bool {
    if dry_run || is_resuming {
        return false;
    }
    match (policy, name_source) {
        (
            PromptNamePolicy::Never,
            NameSource::Explicit | NameSource::WorkspaceDefault | NameSource::ResumedTitle,
        )
        | (
            PromptNamePolicy::OnCollision | PromptNamePolicy::Always,
            NameSource::Explicit | NameSource::ResumedTitle,
        ) => false,
        (
            PromptNamePolicy::OnCollision | PromptNamePolicy::Always,
            NameSource::WorkspaceDefault,
        ) => true,
    }
}

/// Returns `true` when `candidate` matches any active session name.
#[must_use]
pub fn has_session_collision<S: AsRef<str>>(candidate: &str, active_names: &[S]) -> bool {
    active_names.iter().any(|name| name.as_ref() == candidate)
}

/// Computes the first session name in `[base, "<base>-2", "<base>-3", ...]`
/// that is not present in `active_names`.
#[must_use]
pub fn next_available_session_name<S: AsRef<str>>(base: &str, active_names: &[S]) -> String {
    let active: BTreeSet<&str> = active_names.iter().map(AsRef::as_ref).collect();
    std::iter::once(base.to_owned())
        .chain((2u64..).map(|n| format!("{base}-{n}")))
        .find(|candidate| !active.contains(candidate.as_str()))
        .unwrap_or_else(|| format!("{base}-{}", active.len().saturating_add(2)))
}

/// Expands a trimmed prompt input according to `launch.name_shorthand`.
///
/// When `name_shorthand` is `true`:
/// - a leading `=` escapes shorthand expansion and yields the remaining literal text;
/// - inputs containing `:` or already starting with `repo_basename` are kept verbatim;
/// - bare topic inputs expand to `<repo_basename>: <input>`.
///
/// When `name_shorthand` is `false`, the trimmed input is returned verbatim.
#[must_use]
pub fn expand_name_shorthand(input: &str, repo_basename: &str, name_shorthand: bool) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() || !name_shorthand {
        return trimmed.to_owned();
    }
    if let Some(literal) = trimmed.strip_prefix('=') {
        return literal.trim().to_owned();
    }
    if trimmed.contains(':') || (!repo_basename.is_empty() && trimmed.starts_with(repo_basename)) {
        return trimmed.to_owned();
    }
    if repo_basename.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{repo_basename}: {trimmed}")
    }
}

/// Formats raw user input from the pre-launch name prompt, falling back to `default_name`
/// on empty input (Enter / EOF) or an empty `=` escape.
#[must_use]
pub fn format_prompted_session_name(
    raw_input: &str,
    default_name: &str,
    repo_basename: &str,
    name_shorthand: bool,
) -> String {
    let expanded = expand_name_shorthand(raw_input, repo_basename, name_shorthand);
    if expanded.is_empty() {
        default_name.to_owned()
    } else {
        expanded
    }
}

/// Evaluates whether `agentelegraph launch` should skip prompting, prompt interactively
/// on `/dev/tty`, or auto-rename on collision in non-TTY environments.
#[must_use]
pub fn should_prompt_for_name(input: &PromptEligibilityInput<'_>) -> PromptDecision {
    if !should_query_broker_for_prompt(
        input.policy,
        input.name_source,
        input.is_resuming,
        input.dry_run,
    ) {
        return PromptDecision::Skip;
    }

    let colliding = input
        .active_sessions
        .is_some_and(|sessions| has_session_collision(input.base_name, sessions));
    let (colliding_name, default_name) = match (colliding, input.active_sessions) {
        (true, Some(sessions)) => (
            Some(input.base_name.to_owned()),
            next_available_session_name(input.base_name, sessions),
        ),
        (false, Some(_) | None) | (true, None) => (None, input.base_name.to_owned()),
    };
    let active_sessions = input
        .active_sessions
        .map(<[String]>::to_vec)
        .unwrap_or_default();

    match (input.policy, colliding_name, input.tty_available) {
        (PromptNamePolicy::Never, Some(_) | None, _)
        | (PromptNamePolicy::OnCollision, None, _)
        | (PromptNamePolicy::Always, None, false) => PromptDecision::Skip,
        (PromptNamePolicy::OnCollision | PromptNamePolicy::Always, Some(colliding_name), false) => {
            PromptDecision::AutoRename {
                resolved_name: default_name,
                colliding_name,
            }
        }
        (PromptNamePolicy::OnCollision, Some(colliding_name), true) => PromptDecision::Prompt {
            default_name,
            colliding_name: Some(colliding_name),
            active_sessions,
        },
        (PromptNamePolicy::Always, colliding_name, true) => PromptDecision::Prompt {
            default_name,
            colliding_name,
            active_sessions,
        },
    }
}

/// 15-space indent matching the exact width of `"agentelegraph: "`.
const PROMPT_BULLET_INDENT: &str = "               ";

/// Formats a concise collision header line listing active sessions related to `colliding_name`.
#[must_use]
pub fn format_collision_notice(colliding_name: &str, active_sessions: &[String]) -> String {
    let dash_prefix = format!("{colliding_name}-");
    let colon_prefix = format!("{colliding_name}:");
    let related: Vec<&str> = active_sessions
        .iter()
        .map(String::as_str)
        .filter(|name| {
            *name == colliding_name
                || name.starts_with(dash_prefix.as_str())
                || name.starts_with(colon_prefix.as_str())
        })
        .collect::<BTreeSet<&str>>()
        .into_iter()
        .collect();

    if related.len() > 1 {
        format!(
            "agentelegraph: session {colliding_name:?} is already active (active: {}):",
            related.join(", ")
        )
    } else {
        format!("agentelegraph: session {colliding_name:?} is already active:")
    }
}

/// Formats the aligned multi-line header printed above the interactive `/dev/tty` prompt.
#[must_use]
pub fn format_prompt_header(
    harness_exe: &str,
    colliding_name: Option<&str>,
    active_sessions: &[String],
) -> String {
    let first_line = match colliding_name {
        Some(colliding) => format_collision_notice(colliding, active_sessions),
        None => "agentelegraph: choose a session name:".to_owned(),
    };
    format!(
        "{first_line}\n\
         {PROMPT_BULLET_INDENT}- Set session name to \"-\" to avoid registering agentelegraph.\n\
         {PROMPT_BULLET_INDENT}- Related command-line options: {harness_exe} --session-title <name> | --no-agentelegraph"
    )
}

/// Reads a single `\n`-terminated line from `reader` without retrying
/// `std::io::ErrorKind::Interrupted` (unlike `BufRead::read_line`).
///
/// Returns `Ok(None)` on immediate EOF before any bytes are read.
fn read_line_interruptible<R: BufRead>(reader: &mut R) -> Result<Option<String>, std::io::Error> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
            };
        }
        if let Some(newline_idx) = available.iter().position(|&b| b == b'\n') {
            bytes.extend_from_slice(&available[..=newline_idx]);
            reader.consume(newline_idx + 1);
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        let consumed = available.len();
        bytes.extend_from_slice(available);
        reader.consume(consumed);
    }
}

/// Prompts for a session name over an injectable reader/writer pair.
///
/// Writes the aligned `agentelegraph:` header followed by a blank line and
/// `agentelegraph session name [<default>]: `, flushes, reads a single line,
/// checks for `-` (returning [`TtyPromptOutcome::SkipRegistration`]), and
/// otherwise applies shorthand expansion via [`format_prompted_session_name`].
///
/// Empty input (Enter) or EOF (`Ctrl-D`) accepts `default_name`.
/// `std::io::ErrorKind::Interrupted` returns [`TtyPromptOutcome::Aborted`].
pub fn prompt_session_name_with_io<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt: &SessionNamePrompt<'_>,
) -> Result<TtyPromptOutcome, std::io::Error> {
    let header = format_prompt_header(
        prompt.harness_exe,
        prompt.colliding_name,
        prompt.active_sessions,
    );
    writeln!(writer, "{header}\n")?;
    write!(
        writer,
        "agentelegraph session name [{}]: ",
        prompt.default_name
    )?;
    writer.flush()?;

    match read_line_interruptible(reader) {
        Ok(None) => {
            let _ = writeln!(writer);
            let _ = writer.flush();
            Ok(TtyPromptOutcome::Confirmed(prompt.default_name.to_owned()))
        }
        Ok(Some(line)) => {
            if line.trim() == "-" {
                return Ok(TtyPromptOutcome::SkipRegistration);
            }
            let resolved = format_prompted_session_name(
                &line,
                prompt.default_name,
                prompt.repo_basename,
                prompt.name_shorthand,
            );
            Ok(TtyPromptOutcome::Confirmed(resolved))
        }
        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
            let _ = writeln!(writer);
            let _ = writer.flush();
            Ok(TtyPromptOutcome::Aborted)
        }
        Err(err) => Err(err),
    }
}

/// Returns `true` when `/dev/tty` can be opened for reading and writing.
#[cfg(unix)]
#[must_use]
pub fn is_tty_available() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .open("/dev/tty")
        .is_ok()
        && std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .is_ok()
}

/// Returns `false` on non-Unix targets where `/dev/tty` is unavailable.
#[cfg(not(unix))]
#[must_use]
pub fn is_tty_available() -> bool {
    false
}

/// Opens `/dev/tty` with separate read and write handles (preserving `termios`
/// across `exec` handoff) and runs [`prompt_session_name_with_io`].
///
/// Returns [`TtyPromptOutcome::Unavailable`] when `/dev/tty` cannot be opened
/// (for example `ENXIO` in detached/headless environments) so callers never hang.
#[cfg(unix)]
#[must_use]
pub fn prompt_session_name_on_tty(prompt: &SessionNamePrompt<'_>) -> TtyPromptOutcome {
    let Ok(tty_read) = std::fs::OpenOptions::new().read(true).open("/dev/tty") else {
        return TtyPromptOutcome::Unavailable;
    };
    let Ok(mut tty_write) = std::fs::OpenOptions::new().write(true).open("/dev/tty") else {
        return TtyPromptOutcome::Unavailable;
    };
    let mut reader = std::io::BufReader::new(tty_read);
    match prompt_session_name_with_io(&mut reader, &mut tty_write, prompt) {
        Ok(outcome) => outcome,
        Err(_) => TtyPromptOutcome::Unavailable,
    }
}

/// Returns [`TtyPromptOutcome::Unavailable`] on non-Unix targets where `/dev/tty` does not exist.
#[cfg(not(unix))]
#[must_use]
pub fn prompt_session_name_on_tty(_prompt: &SessionNamePrompt<'_>) -> TtyPromptOutcome {
    TtyPromptOutcome::Unavailable
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::io::{self, BufRead, Cursor, Read};

    use super::*;

    struct InterruptedReader;

    impl Read for InterruptedReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::Interrupted, "SIGINT"))
        }
    }

    impl BufRead for InterruptedReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            Err(io::Error::new(io::ErrorKind::Interrupted, "SIGINT"))
        }

        fn consume(&mut self, _amt: usize) {}
    }

    #[test]
    fn next_available_session_name_auto_increments_past_gaps_and_occupied_suffixes() {
        let empty: [&str; 0] = [];
        assert_eq!(next_available_session_name("repo", &empty), "repo");
        assert_eq!(next_available_session_name("repo", &["other"]), "repo");
        assert_eq!(next_available_session_name("repo", &["repo"]), "repo-2");
        assert_eq!(
            next_available_session_name("repo", &["repo", "repo-2"]),
            "repo-3"
        );
        assert_eq!(
            next_available_session_name("repo", &["repo", "repo-2", "repo-3"]),
            "repo-4"
        );
        // Reuses the first available gap (`repo-2`) if `repo-3` is occupied.
        assert_eq!(
            next_available_session_name("repo", &["repo", "repo-3"]),
            "repo-2"
        );
    }

    #[test]
    fn expand_name_shorthand_and_format_prompted_session_name_cover_full_table() {
        // name_shorthand: true
        assert_eq!(
            format_prompted_session_name("", "agentelegraph-2", "agentelegraph", true),
            "agentelegraph-2"
        );
        assert_eq!(
            format_prompted_session_name("   \n", "agentelegraph-2", "agentelegraph", true),
            "agentelegraph-2"
        );
        assert_eq!(
            expand_name_shorthand("research", "agentelegraph", true),
            "agentelegraph: research"
        );
        assert_eq!(
            expand_name_shorthand("other-repo: bugfix", "agentelegraph", true),
            "other-repo: bugfix"
        );
        assert_eq!(
            expand_name_shorthand("agentelegraph-plan", "agentelegraph", true),
            "agentelegraph-plan"
        );
        assert_eq!(
            expand_name_shorthand("=custom-name", "agentelegraph", true),
            "custom-name"
        );
        assert_eq!(
            format_prompted_session_name("=   ", "agentelegraph-2", "agentelegraph", true),
            "agentelegraph-2"
        );

        // name_shorthand: false
        assert_eq!(
            format_prompted_session_name("", "agentelegraph-2", "agentelegraph", false),
            "agentelegraph-2"
        );
        assert_eq!(
            expand_name_shorthand("research", "agentelegraph", false),
            "research"
        );
        assert_eq!(
            expand_name_shorthand("other-repo: bugfix", "agentelegraph", false),
            "other-repo: bugfix"
        );
        assert_eq!(
            expand_name_shorthand("agentelegraph-plan", "agentelegraph", false),
            "agentelegraph-plan"
        );
        assert_eq!(
            expand_name_shorthand("=custom-name", "agentelegraph", false),
            "=custom-name"
        );
    }

    #[test]
    fn should_prompt_for_name_respects_policy_matrix_and_skip_rules() {
        let active = vec!["agentelegraph".to_owned(), "agentelegraph-2".to_owned()];
        let unrelated = vec!["other-repo".to_owned()];

        // Unconditional skips: explicit, resumed, dry-run, policy=never.
        for input in [
            PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::Explicit,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            },
            PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: true,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            },
            PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::ResumedTitle,
                is_resuming: true,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            },
            PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: true,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            },
            PromptEligibilityInput {
                policy: PromptNamePolicy::Never,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            },
        ] {
            assert_eq!(should_prompt_for_name(&input), PromptDecision::Skip);
        }

        // OnCollision + collision + TTY -> Prompt with auto-incremented default.
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::OnCollision,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            }),
            PromptDecision::Prompt {
                default_name: "agentelegraph-3".to_owned(),
                colliding_name: Some("agentelegraph".to_owned()),
                active_sessions: active.clone(),
            }
        );

        // OnCollision + collision + non-TTY -> AutoRename.
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::OnCollision,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: false,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            }),
            PromptDecision::AutoRename {
                resolved_name: "agentelegraph-3".to_owned(),
                colliding_name: "agentelegraph".to_owned(),
            }
        );

        // OnCollision + no collision -> Skip.
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::OnCollision,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: Some(&unrelated),
            }),
            PromptDecision::Skip
        );

        // OnCollision + unreachable broker (None) -> Skip (degrade gracefully).
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::OnCollision,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: None,
            }),
            PromptDecision::Skip
        );

        // Always + unreachable broker (None) + TTY -> still prompts with <cwd-basename>.
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: true,
                base_name: "agentelegraph",
                active_sessions: None,
            }),
            PromptDecision::Prompt {
                default_name: "agentelegraph".to_owned(),
                colliding_name: None,
                active_sessions: Vec::new(),
            }
        );

        // Always + no collision + non-TTY -> Skip (never hang).
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: false,
                base_name: "agentelegraph",
                active_sessions: Some(&unrelated),
            }),
            PromptDecision::Skip
        );

        // Always + collision + non-TTY -> AutoRename.
        assert_eq!(
            should_prompt_for_name(&PromptEligibilityInput {
                policy: PromptNamePolicy::Always,
                name_source: NameSource::WorkspaceDefault,
                is_resuming: false,
                dry_run: false,
                tty_available: false,
                base_name: "agentelegraph",
                active_sessions: Some(&active),
            }),
            PromptDecision::AutoRename {
                resolved_name: "agentelegraph-3".to_owned(),
                colliding_name: "agentelegraph".to_owned(),
            }
        );
    }

    #[test]
    fn prompt_session_name_with_io_handles_enter_shorthand_skip_escape_eof_and_interrupt() {
        let single_active = vec!["agentelegraph".to_owned()];
        let multi_active = vec!["agentelegraph".to_owned(), "agentelegraph-2".to_owned()];

        // Single collision: exact aligned format with 15-space bullets and <exe>.
        let mut reader = Cursor::new(b"\n".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "agy",
                default_name: "agentelegraph-2",
                repo_basename: "agentelegraph",
                colliding_name: Some("agentelegraph"),
                active_sessions: &single_active,
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(
            outcome,
            TtyPromptOutcome::Confirmed("agentelegraph-2".to_owned())
        );
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "agentelegraph: session \"agentelegraph\" is already active:\n\
             \x20              - Set session name to \"-\" to avoid registering agentelegraph.\n\
             \x20              - Related command-line options: agy --session-title <name> | --no-agentelegraph\n\
             \n\
             agentelegraph session name [agentelegraph-2]: "
        );

        // Multiple related active sessions preserve active-sessions list on line 1.
        let mut reader = Cursor::new(b"\n".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "claude",
                default_name: "agentelegraph-3",
                repo_basename: "agentelegraph",
                colliding_name: Some("agentelegraph"),
                active_sessions: &multi_active,
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(
            outcome,
            TtyPromptOutcome::Confirmed("agentelegraph-3".to_owned())
        );
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "agentelegraph: session \"agentelegraph\" is already active (active: agentelegraph, agentelegraph-2):\n\
             \x20              - Set session name to \"-\" to avoid registering agentelegraph.\n\
             \x20              - Related command-line options: claude --session-title <name> | --no-agentelegraph\n\
             \n\
             agentelegraph session name [agentelegraph-3]: "
        );

        // Entering "-" (with surrounding whitespace) returns SkipRegistration.
        let mut reader = Cursor::new(b"  -  \n".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "agy",
                default_name: "agentelegraph-2",
                repo_basename: "agentelegraph",
                colliding_name: Some("agentelegraph"),
                active_sessions: &single_active,
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(outcome, TtyPromptOutcome::SkipRegistration);

        // Entering "=-" via the `=` escape yields literal session name "-".
        let mut reader = Cursor::new(b"=-\n".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "agy",
                default_name: "agentelegraph-2",
                repo_basename: "agentelegraph",
                colliding_name: Some("agentelegraph"),
                active_sessions: &single_active,
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(outcome, TtyPromptOutcome::Confirmed("-".to_owned()));

        // Shorthand expansion on topic input with no collision (`policy == Always`).
        let mut reader = Cursor::new(b"research\n".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "codex",
                default_name: "agentelegraph",
                repo_basename: "agentelegraph",
                colliding_name: None,
                active_sessions: &[],
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(
            outcome,
            TtyPromptOutcome::Confirmed("agentelegraph: research".to_owned())
        );
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "agentelegraph: choose a session name:\n\
             \x20              - Set session name to \"-\" to avoid registering agentelegraph.\n\
             \x20              - Related command-line options: codex --session-title <name> | --no-agentelegraph\n\
             \n\
             agentelegraph session name [agentelegraph]: "
        );

        // EOF (Ctrl-D) accepts default and emits a trailing newline.
        let mut reader = Cursor::new(b"".as_slice());
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "opencode",
                default_name: "agentelegraph-2",
                repo_basename: "agentelegraph",
                colliding_name: None,
                active_sessions: &[],
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(
            outcome,
            TtyPromptOutcome::Confirmed("agentelegraph-2".to_owned())
        );
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "agentelegraph: choose a session name:\n\
             \x20              - Set session name to \"-\" to avoid registering agentelegraph.\n\
             \x20              - Related command-line options: opencode --session-title <name> | --no-agentelegraph\n\
             \n\
             agentelegraph session name [agentelegraph-2]: \n"
        );

        // Interrupted (Ctrl-C) aborts cleanly.
        let mut reader = InterruptedReader;
        let mut output = Vec::new();
        let outcome = prompt_session_name_with_io(
            &mut reader,
            &mut output,
            &SessionNamePrompt {
                harness_exe: "agy",
                default_name: "agentelegraph-2",
                repo_basename: "agentelegraph",
                colliding_name: None,
                active_sessions: &[],
                name_shorthand: true,
            },
        )
        .unwrap();
        assert_eq!(outcome, TtyPromptOutcome::Aborted);
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "agentelegraph: choose a session name:\n\
             \x20              - Set session name to \"-\" to avoid registering agentelegraph.\n\
             \x20              - Related command-line options: agy --session-title <name> | --no-agentelegraph\n\
             \n\
             agentelegraph session name [agentelegraph-2]: \n"
        );
    }
}
