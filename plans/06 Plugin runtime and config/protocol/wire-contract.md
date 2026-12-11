---
state: implemented
needs: []
touches:
  - docs/plugin-protocol.md
  - src/plugins/protocol.rs
  - src/plugins/mod.rs
  - src/lib.rs
observed-commit: b784864
---

# General plugin wire contract

## Observed state

`agentelegraph` defines storage operations solely as an in-process Rust trait `BrokerStore` (`src/storage/mod.rs`) and multiplexer title synchronization as hardcoded command builders in `src/launch/mux_title.rs` and `plugins/harnesses/opencode/agentelegraph.ts`.
No general wire schema, capability-negotiation handshake, or serialization boundary exists for running out-of-process plugins across domains.

## Desired state

- All out-of-process `agentelegraph` plugins communicate over versioned newline-delimited JSON-RPC 2.0 (NDJSON) on `stdin` and `stdout`, reserving `stderr` exclusively for plugin diagnostics.
- The JSON-RPC 2.0 wire schema is strictly host-language-agnostic, using canonical JSON objects, plain string labels (`ClientVendor`), integer epoch milliseconds (`TimestampMs`), and string maps (`metadata`) without Rust-specific serialization idioms so external plugins survive any host rewrite between Rust and Clojure or Babashka.
- Out-of-process stdio NDJSON is used instead of Wasm/Extism or in-process `dlopen`/`cdylib` FFI (preserving `#![forbid(unsafe_code)]`, local CLI/socket/LMDB access, and multi-language Rust/Clojure/Babashka/TypeScript/shell portability; see [../_1-decisions.md](../_1-decisions.md)).
- The protocol envelope uses a zero-dependency typed `serde_json` JSON-RPC 2.0 layer in `src/plugins/protocol.rs` rather than coupling to an external RPC framework such as `rpc-io`.
- Every plugin session opens with a mandatory `initialize` handshake request carrying:
  - `protocol_version`: integer (`1`).
  - `host_version`: string (`agentelegraph` version).
  - `mode`: `"long-lived"` or `"one-shot"`.
  - `options`: opaque JSON object forwarded verbatim from the plugin's YAML configuration so plugins (such as a GraalVM `native-image` Datalevin binary receiving `{ "db_path": "~/.local/share/agentelegraph/datalevin" }` or a `cmux` plugin receiving `{ "sync_workspace": false }`) never require per-setting CLI flags.
- The `initialize` response declares:
  - `protocol_version`: integer (`1`).
  - `name`: string identifying the plugin.
  - `version`: string plugin version.
  - `capabilities`: typed capability map with optional domain sections (`storage`, `multiplexer`), where each domain object advertises its supported optional operations (for example, `{ "storage": { "revoke_message": true } }` or `{ "multiplexer": { "detect": true, "set_title": true, "notify": false, "status_badge": false } }`).
- Shared lifecycle operations common to every plugin domain:
  - `initialize`: validates `protocol_version` and plugin `options`, initializes state if needed, and returns plugin identity and `capabilities`.
  - `health_check`: verifies plugin readiness (used by long-lived plugins and conformance checks).
  - `shutdown`: signals graceful flush and exit before `stdin` closes (required for long-lived plugins; optional no-op for one-shot plugins).
- Domain-specific methods are namespaced by capability domain (`storage/*` and `multiplexer/*`) so a single plugin executable can advertise multiple domains without method-name collisions.
- `src/plugins/protocol.rs` defines strongly typed `serde` envelope, handshake, capability, and error structs matching `docs/plugin-protocol.md` with golden `serde_json` round-trip tests.

## Transition

- Author `docs/plugin-protocol.md` specifying the v1 NDJSON JSON-RPC 2.0 framing, transport rationale, `initialize` handshake with `mode` and opaque `options`, typed `capabilities` map, and shared lifecycle methods (`initialize`, `health_check`, `shutdown`).
- Create `src/plugins/mod.rs` and `src/plugins/protocol.rs` containing typed `serde` DTOs for JSON-RPC 2.0 requests, responses, `InitializeParams`, `InitializeResult`, `PluginCapabilities`, `ExecutionMode`, and shared lifecycle messages, and export `pub mod plugins;` from `src/lib.rs`.
- Add unit tests verifying JSON-RPC 2.0 golden fixture round-trips, capability deserialization for single-domain and multi-domain plugins, and protocol-version mismatch handling.
