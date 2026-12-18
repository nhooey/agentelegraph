---
state: proposed
needs:
  - atomic-fs-and-path-helpers
  - chrono-utc-timestamps
  - adopt-shlex-and-wildmatch
  - adopt-humantime
touches:
  - src/util/mod.rs
  - src/bin/mux_e2e/cli.rs
  - src/bin/mux_e2e/state.rs
  - src/bin/mux_e2e/mux_tmux.rs
  - src/bin/mux_e2e/reconcile.rs
  - src/bin/live_agents_test.rs
  - workarounds/harness/antigravity/Cargo.toml
  - workarounds/harness/antigravity/src/canaries/runtime.rs
observed-commit: 9c9f6b6
---

# Deduplicate auxiliary binary utilities

## Observed state

Auxiliary binaries under `src/bin/` (and the extracted `workarounds/harness/antigravity` workspace crate) re-implement utilities that already exist or belong in `agentelegraph::util` or `which`:

- `src/bin/mux_e2e/cli.rs::canonical_live_harness` duplicates `agentelegraph::core::Harness::parse`, `.binary_name()`, and `.canonical_vendor_label()`.
- `src/bin/mux_e2e/state.rs` (`is_executable_file`, `find_on_path`) duplicates executable `PATH` resolution belonging in `agentelegraph::util::path`, and `workarounds/harness/antigravity/src/canaries/runtime.rs` maintains its own `is_executable` helper (keeping `workarounds/harness/antigravity` independent of the root `agentelegraph` crate to avoid a circular workspace dependency).
- Ephemeral localhost TCP port allocation (`TcpListener::bind("127.0.0.1:0")` -> `local_addr()?.port()`) is repeated across `src/bin/live_agents_test.rs::pick_ephemeral_port` and `src/bin/mux_e2e/reconcile.rs`.

## Desired state

- `src/bin/mux_e2e/cli.rs::canonical_live_harness` delegates directly to `agentelegraph::core::Harness::parse(raw).map(|h| (h.binary_name(), h.canonical_vendor_label()))` (or call sites use `Harness` directly).
- `src/bin/mux_e2e/reconcile.rs` calls `agentelegraph::util::shell_quote` and `format_shell_command` consistently with zero duplicated shell quoting.
- `src/bin/mux_e2e/{state,mux_tmux,reconcile}.rs` import `is_executable_file` and `find_on_path` from `agentelegraph::util::path`, while `workarounds/harness/antigravity/src/canaries/runtime.rs` stays acyclic (either adopting `which` directly or keeping its minimal standalone check without depending on `agentelegraph`).
- `agentelegraph::util::pick_ephemeral_loopback_port() -> Result<u16, std::io::Error>` (in `src/util/mod.rs`) serves ephemeral port binding across `src/bin/live_agents_test.rs` and `src/bin/mux_e2e/reconcile.rs`.

## Transition

- Add `pub fn pick_ephemeral_loopback_port() -> Result<u16, std::io::Error>` to `src/util/mod.rs` with a unit test verifying a non-zero port is returned.
- Replace `canonical_live_harness` in `src/bin/mux_e2e/cli.rs` with `agentelegraph::core::Harness::parse`.
- Replace local `is_executable_file` / `find_on_path` helpers across `src/bin/mux_e2e/` with `agentelegraph::util::path`, and simplify `workarounds/harness/antigravity/src/canaries/runtime.rs` if `which` fits cleanly without introducing a circular workspace dependency.
- Replace local `TcpListener::bind("127.0.0.1:0")` port pickers in `src/bin/live_agents_test.rs` and `src/bin/mux_e2e/reconcile.rs` with `agentelegraph::util::pick_ephemeral_loopback_port`.
- Run `cargo test --workspace --all-targets` and verify `mux_e2e`, `check-agy-workarounds`, and `live_agents_test` compile and pass cleanly.
