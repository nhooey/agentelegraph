# Decisions for hardening, simplification, and single-source cleanup

This document records the live-verified reuse ladder, settled architectural decisions, and honest alternatives considered for [Hardening, simplification, and single-source cleanup](_0-overview.md).

## Reuse and dependency verification

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Daemon log-level filtering (`logging.level`) | 1 | Go stdlib `log/slog` | `slog.NewTextHandler`, `slog.SetDefault`, `slog.LevelVar` |
| Comment-preserving TOML merge (`~/.grok/config.toml`) | 4 | `github.com/pelletier/go-toml/v2` `v2.4.3` (pinned in `go.mod`) | `unstable.Parser` (`KeepComments`, `NextExpression`, `Expression`, `Range`), `toml.Unmarshal` |
| XML-safe `launchd` plist rendering | 1 | Go stdlib `encoding/xml` and `text/template` | `xml.EscapeText`, `template.New`, `(*template.Template).Parse` |
| File-locked surface and credential JSON RMW | 2 | Existing `internal/client` store helpers (`syscall.Flock`) | `client.ReadLockedJSON`, `client.WriteLockedJSON`, `client.UpdateLockedJSON` |
| Shared system configuration loading | 2 | Existing `internal/config` loader | `DefaultSystemConfigPath` (`/etc/agentelegraph/config.yaml`), `SystemConfigEnvVar` (`AGENTELEGRAPH_SYSTEM_CONFIG`), `LoadFromEnvironment` |
| Nix-generated YAML config validation | 2 | Existing `agentelegraph` binary via `pkgs.runCommand` | `agentelegraph config check --system-config <path>` |
| Recursive Nix `camelCase` to `snake_case` serialization | 1 | `nixpkgs.lib` string/attr primitives + `pkgs.formats.yaml` | `lib.stringToCharacters`, `lib.upperChars`, `lib.toLower`, `lib.foldlAttrs`, `(pkgs.formats.yaml {}).generate` |
| Shared multiplexer title sync (`launch`, `hooks`, `session-title`) | 3 | Leaf package `internal/mux` | `mux.PlanTitleSync`, `mux.ApplyTitleSync`, `mux.SyncTitleFromConfig` |
| Stateless inbox waiting for `push-bridge` and OpenCode | 2 | Existing broker REST endpoint + `internal/client` | `POST /messages/wait`, `BrokerClient.WaitForMessage` |
| OpenCode TypeScript unit test execution in `nix flake check` | 1 | `pkgs.nodejs` (native type stripping + `node:test`) | `node --test plugins/opencode/agentelegraph.test.ts`, `node:assert/strict` |
| Flat wildcard glob matching in retention and core | 2 | Existing `internal/core` wrapping `github.com/gobwas/glob` `v1.1.0` | `core.CompileGlob` |
| Unique atomic temp files for archive partitions | 1 | Go stdlib `os` | `os.CreateTemp`, `os.Rename` |

## Remove phantom plugins tree and add top-level multiplexer section

- **Decision:** Delete the entire `plugins:` top-level configuration tree (`plugins.storage.*`, `--storage-backend`, `plugins.multiplexer.{order,plugins}`, `agentelegraph-mux-tmux`, `StartupMode`, `RestartPolicy`, `mkExternalPluginSubmodule`, and `docs/plugin-protocol.md`) and replace it with a top-level `multiplexer:` section (`multiplexer.sync_title: true`, `multiplexer.fallback: osc2` | `none`) wired through one leaf package `internal/mux`.
- **Drivers:** The Go rewrite runs `bbolt` storage and `tmux`/OSC 2 title sync in-process, leaving over 1,000 LOC of schema, Go config, Nix options, and documentation describing unimplemented external stdio plugins while `hooks.SyncMuxTitleFromEnv` ignored `sync_title` altogether.

### Alternatives Considered

- **Keep `plugins:` as deprecated aliases:** Rejected because maintaining dead plugin schema, Nix submodules, and validation code preserves the exact bloat and user confusion this cleanup removes.
- **Place `sync_title` and `title_fallback` under `launch:`:** Rejected because title synchronization is invoked by `launch`, `hooks`, and `session-title`, making a dedicated top-level `multiplexer:` section cleaner and self-documenting.

## Remove federation peer HTTP url and require leaf_url

- **Decision:** Delete `federation.peers.<id>.url` across defaults, JSON Schema, Go config, Nix modules, and `nix/nspawn/`, making `leaf_url` (`nats://host:port` or `tls://host:port`) the sole required remote peer address field.
- **Drivers:** Federation runs exclusively over embedded NATS JetStream Leaf Nodes, so requiring an unused Rust-era HTTP `url` beside optional `leaf_url` forces operators to configure phantom endpoints and duplicates URL validation logic.

### Alternatives Considered

- **Keep `url` optional as a fallback for deriving `leaf_url`:** Rejected because implicit port derivation hides transport mismatches (such as `tls://` vs `nats://` or non-default leaf ports) and retains dead HTTP URL validation code.

## Install shared Nix system config without clobbering user overrides

- **Decision:** Include Nix-configured top-level service options (`host` → `server.host`, `port` → `server.port`, `mcpPath` → `server.mcp_path`, `ttlSeconds` → `sessions.ttl_seconds`, `logLevel` → `logging.level`) alongside structured sections in `mkSystemConfigFile` (dropping those redundant CLI flags from `mkProgramArguments` so sparse user config retains consistent precedence over system YAML), install `/etc/agentelegraph/config.yaml` via `environment.etc` on NixOS and `nix-darwin`, and install a dedicated generated file under XDG config (`xdg.configFile."agentelegraph/system.yaml"`) exported via `home.sessionVariables.AGENTELEGRAPH_SYSTEM_CONFIG` on Home Manager while leaving `~/.config/agentelegraph/config.yaml` untouched for sparse user overrides.
- **Drivers:** `internal/config/loader.go` already layers `defaults → system YAML (/etc/agentelegraph/config.yaml or AGENTELEGRAPH_SYSTEM_CONFIG) → user YAML → env → flags`; installing the generated system YAML lets CLI subcommands, hooks, `mcp-proxy`, and `archive` inherit Nix-managed host, port, display, storage, and multiplexer settings automatically.

### Alternatives Considered

- **Write `~/.config/agentelegraph/config.yaml` from Home Manager:** Rejected because Home Manager's read-only Nix store symlink would clobber or block sparse user-local overrides.
- **Keep passing settings only as CLI flags on `serve`:** Rejected because CLI, hooks, `mcp-proxy`, and `archive` cannot see service-unit flags and silently target default `127.0.0.1:7337` when Nix configures a different host, port, or storage path.

## Replace Nix regex validators with build-time config check

- **Decision:** Replace hand-written Nix `builtins.match` regex validators (`nix/modules/common/validators.nix` and `assertions.nix`) and negative Nix evaluation bloat (`dev/checks/modules/invalid-cases.nix`) with a build-time derivation running `agentelegraph config check --system-config <generated.yaml>`, keeping only Nix-specific store-path checks (`!(isStorePathStr ...)`) as Nix assertions.
- **Drivers:** Live inspection showed `nixpkgs.lib` has `toCamelCase` but no `toSnakeCase`, and maintaining two parallel config validators (Go JSON Schema + semantic validator vs 510 LOC of Nix regexes) causes continuous schema drift and ~1,200 LOC of duplicated test fixtures.

### Alternatives Considered

- **Retain Nix eval-time assertions for every field:** Rejected because `agentelegraph config check` already enforces the canonical Draft 2020-12 schema and every Go semantic invariant in one place and runs offline during `nix build` and `nix flake check`.

## Replace custom MCP clients in push-bridge and OpenCode with HTTP wait

- **Decision:** Replace the bespoke stateful Streamable HTTP MCP JSON-RPC + SSE clients in `internal/cli/push_bridge_cmd.go` (extracted into `internal/pushbridge`) and `plugins/opencode/agentelegraph/listener.ts` with stateless loopback `POST /messages/wait` calls, and collapse `plugins/opencode/agentelegraph/` back to standalone `plugins/opencode/agentelegraph.ts` if removing the MCP client and redundant formatters brings total size cleanly under `1,000` LOC.
- **Drivers:** Neither `push-bridge` nor the OpenCode background listener registers MCP tools or consumes `notifications/claude/channel`; maintaining two custom MCP session state machines adds ~1,200 LOC of fragile reconnect and teardown logic when `POST /messages/wait` already supports authenticated blocking waits and graceful restart draining.

### Alternatives Considered

- **Share `internal/proxy` or `modelcontextprotocol/go-sdk` client in `push-bridge`:** Rejected because `push-bridge` still does not need MCP session lifecycles or SSE streams when `BrokerClient.WaitForMessage` already calls `POST /messages/wait` over plain HTTP.
- **Keep the 8-file OpenCode split unconditionally:** Rejected when single-file LOC drops below `1,000`, because collapsing removes multi-file helper-directory packaging plumbing across `flake.nix`, `assets.go`, `internal/setup/`, `internal/muxe2e/`, and `dev/checks/default.nix`.

## Preserve TOML comments via go-toml unstable parser byte ranges

- **Decision:** Update `MergeGrokPluginsEnabledTOML` in `internal/setup/` to parse `~/.grok/config.toml` with the already-pinned `github.com/pelletier/go-toml/v2/unstable.Parser` (`KeepComments = true`, `Node.Raw` byte ranges) to splice only the `[plugins].enabled` array (or append `[plugins]` when absent) and validate the resulting document with `toml.Unmarshal`.
- **Drivers:** Live `go doc` verification against pinned `github.com/pelletier/go-toml/v2@v2.4.3` confirmed `toml.Marshal` discards user comments and `unstable/edit` does not exist in `v2.4.3`, whereas `unstable.Parser` already exposes exact `Range` offsets for tables and key-value nodes with zero new Go dependencies or `vendorHash` churn.

### Alternatives Considered

- **Add a second TOML CST dependency to `go.mod`:** Rejected because `pelletier/go-toml/v2/unstable` is already vendored and provides exact AST byte ranges for a single key update without expanding the dependency closure.
- **Edit `~/.grok/config.toml` with ad-hoc regular expressions:** Rejected per `design-hygiene` (`parsers-over-regular-expressions`) because regexes mishandle multiline arrays, quoted strings containing `#`, and inline tables.
