---
state: implemented
needs:
  - collapse-config-schema-and-multiplexer-contract
  - packaging-dry-buildsrc-split-and-single-version-stamp
  - daemon-lifecycle-mcp-sessions-and-eventlog-resilience
touches:
  - internal/mux/
  - internal/launch/mux_title.go
  - internal/launch/launch_test.go
  - internal/hooks/hooks.go
  - internal/cli/session_title_cmd.go
  - internal/cli/launch_cmd.go
  - internal/cli/root.go
  - internal/cli/archive_cmd.go
  - internal/cli/archive_subcmd_test.go
  - internal/cli/query_cmds.go
  - internal/cli/activity_cmd.go
  - internal/core/query/activity.go
  - cmd/agentelegraph/main.go
  - cmd/agentelegraph/archive.go
  - cmd/agentelegraph/archive_test.go
  - internal/server/daemon.go
  - internal/broker/options.go
  - internal/broker/options_test.go
observed-commit: d4dd0e8
---

# Logging archive CLI display overrides and unified mux

## Observed state

`logging.level` and `--log-level` never configure `slog.SetDefault`, making every `slog.Debug` log unreachable.
`cmd/agentelegraph/archive.go` lives outside `internal/cli/` via `extraCmds` and omits `~/` expansion on `bbolt_path` and `archive.dir`, `DisplayFormatFromConfig` ignores explicit `""` overrides, `activity` lacks a deterministic sort tie-break, `unread` lacks `--no-body`, and `hooks.SyncMuxTitleFromEnv` duplicates `launch/mux_title.go` while ignoring `sync_title: false`, `--`, command timeouts, and OSC 2 fallback.

## Desired state

- `runServe` and `RunDaemonWithOptions` configure Go stdlib `log/slog` (`slog.NewTextHandler` on `stderr` + `slog.SetDefault`) according to effective `logging.level` (`error`, `warn`, `info`, `debug`, `trace`).
- `agentelegraph archive` commands live in `internal/cli/archive_cmd.go` (removing `extraCmds` from `internal/cli/root.go` and `cmd/agentelegraph/main.go`) and expand leading `~/` on `bbolt_path` and `archive.dir` via `config.ExpandTildePath`.
- `broker.DisplayFormatFromConfig` preserves explicit empty-string overrides from `config.DisplayConfig`, `activity` breaks equal-timestamp ties deterministically by `session_id`, and `agentelegraph unread` accepts `--no-body` cleanly alongside `--include-body`.
- Leaf package `internal/mux` implements `PlanTitleSync`, `ApplyTitleSync`, and `SyncTitleFromConfig` honoring `multiplexer.{sync_title,fallback}` (per [Remove phantom plugins tree and add top-level multiplexer section](../_1-decisions.md#remove-phantom-plugins-tree-and-add-top-level-multiplexer-section)), `--` in `tmux rename-window`, bounded `500ms` timeouts, and OSC 2 fallback, replacing the duplicated title-sync code across `internal/launch/`, `internal/hooks/hooks.go`, `internal/cli/launch_cmd.go`, and `internal/cli/session_title_cmd.go` (and removing blank `var _` keepers in `internal/cli/launch_cmd.go`).

### Check

- `go test -race ./internal/mux/... ./internal/cli/... ./internal/broker/... ./internal/hooks/... ./internal/launch/... ./internal/server/... ./cmd/agentelegraph/...` passes tests verifying `slog` level filtering, `archive` `~/` expansion, empty-string `DisplayFormatFromConfig` overrides, deterministic `activity` tie-breaking, `unread --no-body`, and `internal/mux` `sync_title: false` / `fallback: none` / `--` / OSC 2 behavior.

## Transition

1. Extract `internal/mux` from `internal/launch/mux_title.go`, add `multiplexer.fallback` (`osc2` | `none`) support, rewire `internal/launch/` (including `launch_test.go`), `internal/hooks/hooks.go`, `internal/cli/launch_cmd.go`, and `internal/cli/session_title_cmd.go`, and delete blank `var _` keepers in `internal/cli/launch_cmd.go`.
2. Move `cmd/agentelegraph/archive.go` into `internal/cli/archive_cmd.go` and `cmd/agentelegraph/archive_test.go` into `internal/cli/archive_subcmd_test.go` (leaving existing `internal/cli/archive_cmd_test.go` untouched), expand `~/` via `config.ExpandTildePath`, and remove `extraCmds` from `NewRootCmd` / `Execute`.
3. Configure `slog` in `internal/cli/root.go` and `internal/server/daemon.go`, add empty-string override tests in `internal/broker/options_test.go` alongside fixing `internal/broker/options.go`, add `activity` tie-break sorting, and add `unread --no-body`.
