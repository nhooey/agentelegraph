---
state: implemented
needs:
  - antigravity-resume-and-secret-cache
touches:
  - src/launch/exit_banner.rs
  - src/launch/pty/mod.rs
  - src/launch/pty/state_machine.rs
  - src/launch/pty/io.rs
  - src/launch/mod.rs
  - tests/launch_cli.rs
  - tests/fixtures/agy/mock_agy_exit_hang.sh
observed-commit: 233591c
---

# Tighten PTY exit banner detection and scope waiter cancellation

## Observed state

`ExitBannerWatcher` in `src/launch/exit_banner.rs` matches `AGY_EXIT_BANNER` (`Resume with -c (or command below):`) as a bare ANSI-stripped substring anywhere in PTY stdout.
Whenever an assistant reply, `read_file` output, `git diff`, or `cmux read-screen` prints that literal phrase mid-session, `ExitBannerWatcher` fires a false positive, immediately cancels the session's parked `wait_for_message` listener, and trips the single-shot cancel latch in `src/launch/pty.rs` so the real `/exit` later cannot cancel a re-parked waiter.
`cancel_agy_session_waiters` in `src/launch/pty.rs` tries `POST /cancel-waiters` for `ctx.session_name` first, and whenever `ctx.session_name` is `None` (such as `agy --continue` or `--resume`) or the targeted call returns `cancelled == 0`, it falls back to querying `GET /sessions` and cancelling every active `antigravity` session in the same workspace.
Because `cancelled == 0` is normal whenever an exiting session has no active parked waiter (idle, mid-turn, or already unparked), closing or restarting any sibling `agy` session in a shared workspace collateral-cancels every other listening `antigravity` session in that workspace.

## Desired state

- `ExitBannerWatcher` in `src/launch/exit_banner.rs` matches only the real two-line `agy` exit footer rather than a bare inline substring:
  - Line 1 must match `AGY_EXIT_BANNER` as a standalone line after ANSI stripping and CR/LF trimming, with no arbitrary surrounding prose on the same line.
  - Line 2 must immediately follow with `agy --conversation=<conversation_id>` as a standalone line, extracting `<conversation_id>` and delivering it in the PTY exit-banner event.
  - Mid-session terminal output quoting the banner string inline (such as assistant replies, diffs, or screen captures) never triggers `ExitBannerWatcher` and never consumes the exit-cancel latch.
- `cancel_agy_session_waiters` in `src/launch/pty.rs` cancels only the session owned by the exiting PTY and never performs a workspace-wide `antigravity` cancellation sweep:
  - When the exit footer supplies a `conversation_id`, read `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (persisted by `antigravity-resume-and-secret-cache`) to resolve the exact `session_id` even after `--continue`/`--resume` or mid-session `/rename`, and call `POST /cancel-waiters` for that `session_id` alone.
  - Otherwise, when `ctx.session_name` is set, call `POST /cancel-waiters` for `ctx.session_name` alone and return immediately even when `cancelled == 0`.
  - When neither a cached `conversation_id` mapping nor `ctx.session_name` is available (for example, `SIGTERM`/`SIGHUP` on a `--continue` session with no cached state file), leave sibling listeners in the workspace untouched instead of cancelling by workspace path.
- Unit and integration tests cover inline-prose non-triggers, chunk-split two-line footer matching and `conversation_id` extraction, `cancelled == 0` named exits preserving sibling workspace waiters, and `--continue`/renamed exits cancelling only the `conversation_id`-mapped session.

## Transition

- Update `ExitBannerWatcher` in `src/launch/exit_banner.rs` to track ANSI-stripped line boundaries and require the standalone two-line `AGY_EXIT_BANNER` plus `agy --conversation=<id>` footer, returning the extracted `conversation_id` on match.
- Thread the extracted `Option<String>` `conversation_id` through the PTY exit-banner event and effect in `src/launch/pty.rs` into `cancel_agy_session_waiters`.
- Update `cancel_agy_session_waiters` in `src/launch/pty.rs` to look up the bound `session_id` from `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` when `conversation_id` is available, fall back to `ctx.session_name` when set, and remove the workspace-wide `GET /sessions` cancellation loop so `cancelled == 0` or `session_name: None` never cancels sibling sessions.
- Update tests in `src/launch/exit_banner.rs`, `src/launch/pty.rs`, and `tests/launch_cli.rs` (replacing the legacy bare-substring match assertion and workspace-wide fallback assertion) to verify inline false-positive immunity, chunk-split two-line footer parsing, `conversation_id`-resolved cancellation, and sibling-session isolation in shared workspaces.
