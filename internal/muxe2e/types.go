package muxe2e

import (
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

// DesiredMuxSpec describes the desired multiplexer target.
type DesiredMuxSpec struct {
	SocketName  string `json:"socket_name"`
	SessionName string `json:"session_name"`
	Target      string `json:"target"`
}

// DesiredBrokerSpec describes the desired broker pane and workspace paths.
type DesiredBrokerSpec struct {
	Role         string `json:"role"`
	WindowName   string `json:"window_name"`
	PaneTitle    string `json:"pane_title"`
	WorkDir      string `json:"work_dir"`
	LauncherPath string `json:"launcher_path"`
	PIDFile      string `json:"pid_file"`
}

// DesiredPeerSpec describes one desired peer pane and workspace paths.
type DesiredPeerSpec struct {
	Role         string      `json:"role"`
	Harness      PeerHarness `json:"harness"`
	Vendor       string      `json:"vendor"`
	SessionID    string      `json:"session_id"`
	WindowName   string      `json:"window_name"`
	PaneTitle    string      `json:"pane_title"`
	WorkDir      string      `json:"work_dir"`
	LauncherPath string      `json:"launcher_path"`
	PIDFile      string      `json:"pid_file"`
	ConfigMarker string      `json:"config_marker"`
}

// DesiredSpec is the full declarative target specification for a mux e2e run.
type DesiredSpec struct {
	RunID          string            `json:"run_id"`
	Prefix         string            `json:"prefix"`
	Backend        Backend           `json:"backend"`
	Scenario       Scenario          `json:"scenario"`
	Transport      TransportArg      `json:"transport"`
	Workflows      []WorkflowKind    `json:"workflows"`
	RunDir         string            `json:"run_dir"`
	DBPath         string            `json:"db_path"`
	Host           string            `json:"host"`
	TimeoutSeconds uint64            `json:"timeout_seconds"`
	Checkpoints    []CheckpointSpec  `json:"checkpoints"`
	BrokerBin      string            `json:"broker_bin"`
	Mux            DesiredMuxSpec    `json:"mux"`
	Broker         DesiredBrokerSpec `json:"broker"`
	Peers          []DesiredPeerSpec `json:"peers"`
}

// PeerStartupTiming records per-peer spawn and registration latencies.
type PeerStartupTiming struct {
	Role             string      `json:"role"`
	Harness          PeerHarness `json:"harness"`
	SessionID        string      `json:"session_id"`
	PaneSpawnMs      uint64      `json:"pane_spawn_ms"`
	RegisteredMs     uint64      `json:"registered_ms"`
	ListenerParkedMs *uint64     `json:"listener_parked_ms"`
}

// WorkspaceObserved captures filesystem state of the run workspace.
type WorkspaceObserved struct {
	RunDirExists         bool    `json:"run_dir_exists"`
	DBExists             bool    `json:"db_exists"`
	BrokerLauncherExists bool    `json:"broker_launcher_exists"`
	BrokerPort           *uint16 `json:"broker_port"`
}

// MuxWindow captures one observed tmux window.
type MuxWindow struct {
	ID        string `json:"id"`
	Name      string `json:"name"`
	PaneCount uint64 `json:"pane_count"`
}

// MuxPane captures one observed tmux pane.
type MuxPane struct {
	PaneID     string  `json:"pane_id"`
	WindowName string  `json:"window_name"`
	Title      string  `json:"title"`
	Role       string  `json:"role"`
	PID        *uint32 `json:"pid"`
	Alive      bool    `json:"alive"`
	DeadStatus *int    `json:"dead_status"`
}

// MuxObservedState captures the observed multiplexer state.
type MuxObservedState struct {
	Backend       string      `json:"backend"`
	Target        string      `json:"target"`
	ServerAlive   bool        `json:"server_alive"`
	SessionName   string      `json:"session_name"`
	SessionExists bool        `json:"session_exists"`
	Windows       []MuxWindow `json:"windows"`
	Panes         []MuxPane   `json:"panes"`
}

// ProcessObserved captures PID-file liveness for a broker or peer process.
type ProcessObserved struct {
	PID           *uint32 `json:"pid"`
	PIDAlive      bool    `json:"pid_alive"`
	PIDMatchesRun bool    `json:"pid_matches_run"`
	Command       *string `json:"command,omitempty"`
}

// BrokerObserved captures observed broker process, healthz, and HTTP sessions state.
type BrokerObserved struct {
	PID           *uint32                  `json:"pid"`
	PIDAlive      bool                     `json:"pid_alive"`
	PIDMatchesRun bool                     `json:"pid_matches_run"`
	Command       *string                  `json:"command"`
	HealthzOK     bool                     `json:"healthz_ok"`
	Healthz       *protocol.HealthResponse `json:"healthz"`
	Sessions      []query.SessionQueryRow  `json:"sessions"`
}

// StoreSessionRow holds one session row projected from POST /query (wire-compatible with sqlite.sessions).
type StoreSessionRow struct {
	SessionID      string `json:"session_id"`
	Vendor         string `json:"vendor"`
	Workspace      string `json:"workspace"`
	RegisteredAtMs int64  `json:"registered_at_ms"`
	LastSeenAtMs   int64  `json:"last_seen_at_ms"`
}

// MessageCounts aggregates message counts by delivery state.
type MessageCounts struct {
	Pending   uint64 `json:"pending"`
	Delivered uint64 `json:"delivered"`
	Revoked   uint64 `json:"revoked"`
}

// StoreSummary holds broker store summary projected from HTTP POST /query.
type StoreSummary struct {
	Sessions      []StoreSessionRow `json:"sessions"`
	MessageCounts MessageCounts     `json:"message_counts"`
}

// PeerObserved captures live observed state for one peer.
type PeerObserved struct {
	Role               string  `json:"role"`
	SessionID          string  `json:"session_id"`
	WorkDirExists      bool    `json:"work_dir_exists"`
	ConfigReady        bool    `json:"config_ready"`
	PaneExists         bool    `json:"pane_exists"`
	PaneAlive          bool    `json:"pane_alive"`
	PID                *uint32 `json:"pid"`
	PIDAlive           bool    `json:"pid_alive"`
	PIDMatchesRun      bool    `json:"pid_matches_run"`
	RegisteredInHTTP   bool    `json:"registered_in_http"`
	ListeningInHTTP    bool    `json:"listening_in_http"`
	RegisteredInSQLite bool    `json:"registered_in_sqlite"`
}

// ObservedState is the full observed state snapshot emitted by `observe`.
type ObservedState struct {
	RunID     string            `json:"run_id"`
	Backend   Backend           `json:"backend"`
	Scenario  Scenario          `json:"scenario"`
	RunDir    string            `json:"run_dir"`
	Workspace WorkspaceObserved `json:"workspace"`
	Mux       MuxObservedState  `json:"mux"`
	Broker    BrokerObserved    `json:"broker"`
	SQLite    StoreSummary      `json:"sqlite"`
	Peers     []PeerObserved    `json:"peers"`
}

// OpStatus classifies a planned operation as satisfied or pending.
type OpStatus string

const (
	OpStatusSatisfied OpStatus = "satisfied"
	OpStatusPending   OpStatus = "pending"
)

// OpKind classifies a planned operation as noop, create, or repair.
type OpKind string

const (
	OpKindNoop   OpKind = "noop"
	OpKindCreate OpKind = "create"
	OpKindRepair OpKind = "repair"
)

// PlanOperation represents one declarative reconciliation step.
type PlanOperation struct {
	ID            string   `json:"id"`
	Target        string   `json:"target"`
	DependsOn     []string `json:"depends_on"`
	Precondition  string   `json:"precondition"`
	Postcondition string   `json:"postcondition"`
	Status        OpStatus `json:"status"`
	Kind          OpKind   `json:"kind"`
	Summary       string   `json:"summary"`
}

// PlanSummary summarizes total, satisfied, pending, and convergence counts.
type PlanSummary struct {
	TotalOps     int  `json:"total_ops"`
	SatisfiedOps int  `json:"satisfied_ops"`
	PendingOps   int  `json:"pending_ops"`
	Converged    bool `json:"converged"`
}

// ReconcilePlan is the JSON output emitted by `plan --json` and `--dry-run --json`.
type ReconcilePlan struct {
	RunID       string           `json:"run_id"`
	Backend     Backend          `json:"backend"`
	Scenario    Scenario         `json:"scenario"`
	Transport   TransportArg     `json:"transport"`
	Workflows   []WorkflowKind   `json:"workflows"`
	Checkpoints []CheckpointSpec `json:"checkpoints"`
	Operations  []PlanOperation  `json:"operations"`
	Summary     PlanSummary      `json:"summary"`
}

// OpOutcome records the outcome of one applied operation.
type OpOutcome string

const (
	OpOutcomeApplied                 OpOutcome = "applied"
	OpOutcomeSkipped                 OpOutcome = "skipped"
	OpOutcomeSkippedDependencyFailed OpOutcome = "skipped_dependency_failed"
	OpOutcomeFailed                  OpOutcome = "failed"
	OpOutcomeTimedOut                OpOutcome = "timed_out"
)

// ApplyOpResult records timing and outcome for one operation in `apply`.
type ApplyOpResult struct {
	ID         string    `json:"id"`
	Outcome    OpOutcome `json:"outcome"`
	DurationMs uint64    `json:"duration_ms"`
}

// ApplyReport is the JSON report emitted by `apply --json`.
type ApplyReport struct {
	RunID        string              `json:"run_id"`
	Backend      Backend             `json:"backend"`
	Scenario     Scenario            `json:"scenario"`
	Transport    TransportArg        `json:"transport"`
	Converged    bool                `json:"converged"`
	TotalApplyMs uint64              `json:"total_apply_ms"`
	Operations   []ApplyOpResult     `json:"operations"`
	PeerStartup  []PeerStartupTiming `json:"peer_startup"`
	Summary      PlanSummary         `json:"summary"`
}

// RoundTripTiming records timing for one PING/PONG hop.
type RoundTripTiming struct {
	FromRole             string `json:"from_role"`
	ToRole               string `json:"to_role"`
	TotalMs              uint64 `json:"total_ms"`
	PingBrokerDeliveryMs *int64 `json:"ping_broker_delivery_ms"`
	PongBrokerDeliveryMs *int64 `json:"pong_broker_delivery_ms"`
	TurnAroundMs         *int64 `json:"turn_around_ms"`
}

// SyncReplyTiming records timing for the sync-reply workflow.
type SyncReplyTiming struct {
	FromRole             string `json:"from_role"`
	ToRole               string `json:"to_role"`
	TotalMs              uint64 `json:"total_ms"`
	PingBrokerDeliveryMs *int64 `json:"ping_broker_delivery_ms"`
	PongBrokerDeliveryMs *int64 `json:"pong_broker_delivery_ms"`
	ListenerPreserved    bool   `json:"listener_preserved"`
}

// BrokerRestartTiming records timing for the broker restart workflow.
type BrokerRestartTiming struct {
	BrokerRestartMs        uint64 `json:"broker_restart_ms"`
	PostRestartRoundTripMs uint64 `json:"post_restart_round_trip_ms"`
	SessionsPreserved      int    `json:"sessions_preserved"`
	PingBrokerDeliveryMs   *int64 `json:"ping_broker_delivery_ms"`
	PongBrokerDeliveryMs   *int64 `json:"pong_broker_delivery_ms"`
}

// ContinueResumeTiming records timing for one peer's --continue resume check.
type ContinueResumeTiming struct {
	Role                  string      `json:"role"`
	Harness               PeerHarness `json:"harness"`
	SessionID             string      `json:"session_id"`
	SkippedReason         *string     `json:"skipped_reason"`
	ExitMs                *uint64     `json:"exit_ms"`
	RelaunchRegisteredMs  *uint64     `json:"relaunch_registered_ms"`
	RelaunchListenerMs    *uint64     `json:"relaunch_listener_ms"`
	SessionIDPreserved    *bool       `json:"session_id_preserved"`
	PostResumeRoundTripMs *uint64     `json:"post_resume_round_trip_ms"`
	PingBrokerDeliveryMs  *int64      `json:"ping_broker_delivery_ms"`
	PongBrokerDeliveryMs  *int64      `json:"pong_broker_delivery_ms"`
}

// VerifyTimings aggregates all verification timing measurements.
type VerifyTimings struct {
	MCPProbeMs     uint64                 `json:"mcp_probe_ms"`
	ToolsAuditMs   map[string]uint64      `json:"tools_audit_ms"`
	RoundTrips     []RoundTripTiming      `json:"round_trips"`
	RevokeMs       *uint64                `json:"revoke_ms"`
	SyncReply      *SyncReplyTiming       `json:"sync_reply"`
	BrokerRestart  *BrokerRestartTiming   `json:"broker_restart"`
	ContinueResume []ContinueResumeTiming `json:"continue_resume"`
	TotalVerifyMs  uint64                 `json:"total_verify_ms"`
}

// RunBenchmarks aggregates top-level benchmark timings for `run --json`.
type RunBenchmarks struct {
	TotalRunMs   uint64              `json:"total_run_ms"`
	TotalApplyMs *uint64             `json:"total_apply_ms"`
	PeerStartup  []PeerStartupTiming `json:"peer_startup"`
	Verify       *VerifyTimings      `json:"verify"`
}

// VerifyPassReport is the JSON report emitted by `verify --json`.
type VerifyPassReport struct {
	OK             bool           `json:"ok"`
	RunID          string         `json:"run_id"`
	Backend        Backend        `json:"backend"`
	Scenario       Scenario       `json:"scenario"`
	Transport      TransportArg   `json:"transport"`
	Workflows      []WorkflowKind `json:"workflows"`
	Nonce          string         `json:"nonce"`
	Checkpoint     string         `json:"checkpoint"`
	Index          int            `json:"index"`
	Total          int            `json:"total"`
	ElapsedSeconds uint64         `json:"elapsed_seconds"`
	ElapsedMillis  uint64         `json:"elapsed_millis"`
	PeersVerified  int            `json:"peers_verified"`
	PairsVerified  int            `json:"pairs_verified"`
	MCPTools       []string       `json:"mcp_tools"`
	SessionsCount  int            `json:"sessions_count"`
	MessageCounts  MessageCounts  `json:"message_counts"`
	Timings        VerifyTimings  `json:"timings"`
}

// TeardownReport is the JSON report emitted by `teardown --json`.
type TeardownReport struct {
	OK               bool    `json:"ok"`
	RunID            string  `json:"run_id"`
	Backend          Backend `json:"backend"`
	RunDir           string  `json:"run_dir"`
	WaitersCancelled bool    `json:"waiters_cancelled"`
	MuxTornDown      bool    `json:"mux_torn_down"`
	RunDirRemoved    bool    `json:"run_dir_removed"`
	KeepTemp         bool    `json:"keep_temp"`
}
