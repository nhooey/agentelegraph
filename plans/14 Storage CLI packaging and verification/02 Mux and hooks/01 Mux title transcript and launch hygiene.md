---
state: proposed
needs:
  - 13 Security and reliability hardening/pre-reg-and-hook-hardening
touches:
  - src/launch/mux_title.rs
  - src/cli/harness/session_title.rs
  - src/cli/harness/hook/antigravity.rs
  - src/cli/harness/hook/claude.rs
  - src/cli/harness/launch/mod.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/antigravity/state_cache/transcript.rs
  - src/util/shell.rs
observed-commit: d0c971c
---

# Pane-targeted async mux titles, bounded transcript reads, and Codex launch hygiene

## Observed state

`src/launch/mux_title.rs` never passes `-t <TMUX_PANE>` to `tmux rename-window` (renaming whichever window the user is viewing during background hooks), omits `--` before `<title>` in both `tmux` and `cmux`, and blocks Tokio worker threads for up to 500–1000 ms via synchronous `std::thread::sleep` inside `sync_mux_title_from_env`.
Additionally, nested `agentelegraph launch codex` steals parent `CODEX_THREAD_ID` and `rollout_path` before spawning a fresh child (`src/cli/harness/launch/mod.rs`), Claude hooks `read_to_string` entire `.jsonl` transcripts on every hook invocation (`src/hooks/claude/pre_register.rs`), Antigravity stops reading at 64 KiB even when `last_user_step_index` is `None` (`transcript.rs`), and `format_shell_command_with_env` (`src/util/shell.rs`) does not validate environment variable names.

## Desired state

- `src/launch/mux_title.rs` passes `["rename-window", "-t", pane, "--", trimmed]` when `TMUX_PANE` is set (and `--` before `<title>` in `cmux` commands) and runs asynchronously via `tokio::process::Command` or `tokio::task::spawn_blocking` so Tokio runtime workers never block on `std::thread::sleep` or subprocess waits in `session_title.rs` and hook handlers.
- Fresh `agentelegraph launch codex` launches scrub inherited `CODEX_THREAD_ID` before spawning the child process so nested launches never hijack the parent session's thread or rollout path.
- Claude transcript lookup (`src/hooks/claude/pre_register.rs`) reads via a bounded tail seek instead of `read_to_string` on full `.jsonl` files, and Antigravity transcript lookup (`src/hooks/antigravity/state_cache/transcript.rs`) expands its tail window (`64 KiB → 256 KiB → 1 MiB`) whenever `last_user_step_index` is not yet found.
- `format_shell_command_with_env` (`src/util/shell.rs`) validates POSIX environment variable names (`[A-Za-z_][A-Za-z0-9_]*`), rejecting invalid keys cleanly.

### Check

- Unit tests in `src/launch/mux_title.rs`, `src/util/shell.rs`, `src/hooks/claude/pre_register.rs`, and `src/hooks/antigravity/state_cache/transcript.rs` verify `-t <TMUX_PANE> --` and `cmux --` argv construction, leading-dash titles, invalid env-var rejection, bounded Claude tail reads on large transcripts, and Antigravity 64 KiB → 256 KiB → 1 MiB expansion.
- `async_audit.py` reports zero blocking calls on Tokio worker threads across `src/launch/mux_title.rs`, `src/cli/harness/session_title.rs`, and `src/cli/harness/hook/{antigravity,claude}.rs`, and `launch` tests confirm fresh nested Codex invocations scrub `CODEX_THREAD_ID`.

## Transition

1. Update `src/launch/mux_title.rs` to pass `-t <TMUX_PANE> --` and `cmux --`, and switch `sync_mux_title_from_env` callers (`session_title.rs`, `hook/antigravity.rs`, `hook/claude.rs`) onto `tokio::task::spawn_blocking` or async `tokio::process::Command`.
2. Scrub inherited `CODEX_THREAD_ID` for fresh non-resume Codex launches in `src/cli/harness/launch/mod.rs` and add POSIX env-name validation in `src/util/shell.rs`.
3. Replace full-file `read_to_string` in `src/hooks/claude/pre_register.rs` with bounded tail reads and add progressive tail-window expansion (`64 KiB → 256 KiB → 1 MiB`) in `src/hooks/antigravity/state_cache/transcript.rs`.
4. Add unit tests for all four areas and verify zero Tokio-blocking findings.
