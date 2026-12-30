// Package muxe2e implements the declarative multiplexer integration test driver
// (`agentelegraph-mux-e2e`) using HTTP POST /query against the running broker.
package muxe2e

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/setup"
)

const (
	ExitOK      = 0
	ExitFail    = 1
	ExitUsage   = 2
	ExitTimeout = 3
)

// ErrorKind classifies DriverError into exact process exit codes.
type ErrorKind int

const (
	ErrKindUsage ErrorKind = iota
	ErrKindRuntime
	ErrKindTimeout
)

// DriverError is a typed error carrying the CLI exit code.
type DriverError struct {
	Kind    ErrorKind
	Message string
	Cause   error
}

func (e *DriverError) Error() string {
	if e.Cause != nil && e.Message != "" {
		return fmt.Sprintf("%s: %v", e.Message, e.Cause)
	}
	if e.Message != "" {
		return e.Message
	}
	if e.Cause != nil {
		return e.Cause.Error()
	}
	return "driver error"
}

func (e *DriverError) Unwrap() error { return e.Cause }

// ExitCode maps DriverError to 1 (runtime), 2 (usage), or 3 (timeout).
func (e *DriverError) ExitCode() int {
	switch e.Kind {
	case ErrKindUsage:
		return ExitUsage
	case ErrKindTimeout:
		return ExitTimeout
	default:
		return ExitFail
	}
}

// ExitCodeOf extracts the exit code from any error (defaulting to ExitFail).
func ExitCodeOf(err error) int {
	if err == nil {
		return ExitOK
	}
	var de *DriverError
	if errors.As(err, &de) {
		return de.ExitCode()
	}
	return ExitFail
}

func UsageErr(format string, args ...any) *DriverError {
	return &DriverError{Kind: ErrKindUsage, Message: fmt.Sprintf(format, args...)}
}

func RuntimeErr(format string, args ...any) *DriverError {
	return &DriverError{Kind: ErrKindRuntime, Message: fmt.Sprintf(format, args...)}
}

func TimeoutErr(format string, args ...any) *DriverError {
	return &DriverError{Kind: ErrKindTimeout, Message: fmt.Sprintf(format, args...)}
}

// Backend identifies the multiplexer backend adapter.
type Backend string

const (
	BackendTmux Backend = "tmux"
)

// ParseBackend parses --backend.
func ParseBackend(raw string) (Backend, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "", "tmux":
		return BackendTmux, nil
	default:
		return "", UsageErr("unsupported --backend %q (expected: tmux)", raw)
	}
}

// Scenario identifies mock vs live peer execution.
type Scenario string

const (
	ScenarioMock Scenario = "mock"
	ScenarioLive Scenario = "live"
)

// ParseScenario parses --scenario.
func ParseScenario(raw string) (Scenario, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "", "mock":
		return ScenarioMock, nil
	case "live":
		return ScenarioLive, nil
	default:
		return "", UsageErr("unsupported --scenario %q (expected: mock, live)", raw)
	}
}

// TransportArg selects stdio-proxy vs direct-http MCP transport for harness plugins.
type TransportArg string

const (
	TransportStdioProxy TransportArg = "stdio-proxy"
	TransportDirectHTTP TransportArg = "direct-http"
)

// ParseTransport parses --transport.
func ParseTransport(raw string) (TransportArg, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "", "stdio-proxy":
		return TransportStdioProxy, nil
	case "direct-http":
		return TransportDirectHTTP, nil
	default:
		return "", UsageErr("unsupported --transport %q (expected: stdio-proxy, direct-http)", raw)
	}
}

// ToSetupMode converts TransportArg into setup.MCPTransportMode.
func (t TransportArg) ToSetupMode() setup.MCPTransportMode {
	if t == TransportDirectHTTP {
		return setup.MCPTransportDirectHTTP
	}
	return setup.MCPTransportStdioProxy
}

// WorkflowKind selects one verification workflow.
type WorkflowKind string

const (
	WorkflowCore      WorkflowKind = "core"
	WorkflowSyncReply WorkflowKind = "sync-reply"
	WorkflowRestart   WorkflowKind = "restart"
	WorkflowContinue  WorkflowKind = "continue"
)

var allWorkflows = []WorkflowKind{WorkflowCore, WorkflowSyncReply, WorkflowRestart, WorkflowContinue}

// WorkflowSet is an ordered set of enabled verification workflows.
type WorkflowSet struct {
	kinds []WorkflowKind
}

// CoreOnlyWorkflows returns a WorkflowSet containing only WorkflowCore.
func CoreOnlyWorkflows() WorkflowSet {
	return WorkflowSet{kinds: []WorkflowKind{WorkflowCore}}
}

// Has reports whether kind is enabled.
func (w WorkflowSet) Has(kind WorkflowKind) bool {
	return slices.Contains(w.kinds, kind)
}

// Kinds returns a copy of enabled workflow kinds in canonical order.
func (w WorkflowSet) Kinds() []WorkflowKind {
	out := make([]WorkflowKind, len(w.kinds))
	copy(out, w.kinds)
	return out
}

// CommandKind identifies the public subcommand being executed.
type CommandKind string

const (
	CmdRun      CommandKind = "run"
	CmdPlan     CommandKind = "plan"
	CmdObserve  CommandKind = "observe"
	CmdApply    CommandKind = "apply"
	CmdVerify   CommandKind = "verify"
	CmdTeardown CommandKind = "teardown"
)

// CheckpointSpec describes one soak checkpoint duration.
type CheckpointSpec struct {
	Label   string  `json:"label"`
	Seconds uint64  `json:"seconds"`
	Millis  *uint64 `json:"millis,omitempty"`
}

// Duration returns the exact soak duration for c.
func (c CheckpointSpec) Duration() time.Duration {
	if c.Millis != nil {
		return time.Duration(*c.Millis) * time.Millisecond
	}
	return time.Duration(c.Seconds) * time.Second
}

// PeerHarness is either "mock" or a canonical live harness binary name.
type PeerHarness string

const PeerHarnessMock PeerHarness = "mock"

// LiveHarness resolves h to a live harness.Harness when h != PeerHarnessMock.
func (h PeerHarness) LiveHarness() (harness.Harness, bool) {
	if h == PeerHarnessMock {
		return "", false
	}
	return harness.Parse(string(h))
}

// PeerInput holds one validated peer entry derived from --agents.
type PeerInput struct {
	Role    string      `json:"role"`
	Harness PeerHarness `json:"harness"`
	Vendor  string      `json:"vendor"`
}

// RunConfig holds validated runtime configuration for any public subcommand.
type RunConfig struct {
	Command        CommandKind
	Backend        Backend
	Scenario       Scenario
	Transport      TransportArg
	Workflows      WorkflowSet
	RunID          string
	TimeoutSeconds uint64
	Checkpoints    []CheckpointSpec
	CheckpointsRaw string
	Peers          []PeerInput
	BrokerBinOpt   string
	RunDir         string
	KeepTemp       bool
	DryRun         bool
	JSON           bool
	Stdout         io.Writer
	Stderr         io.Writer
}

// Prefix returns the run-scoped resource prefix `agentelegraph-e2e-<run-id>`.
func (c *RunConfig) Prefix() string {
	return "agentelegraph-e2e-" + c.RunID
}

// LogInfo writes a progress line to stderr in --json mode or stdout otherwise.
func (c *RunConfig) LogInfo(msg string) {
	if c.JSON {
		if c.Stderr != nil {
			_, _ = fmt.Fprintf(c.Stderr, "[%s] %s\n", c.RunID, msg)
		}
		return
	}
	if c.Stdout != nil {
		_, _ = fmt.Fprintln(c.Stdout, msg)
	}
}

// ValidateRunID validates ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$.
func ValidateRunID(raw string) error {
	if len(raw) == 0 || len(raw) > 64 {
		return UsageErr("--run-id must match ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$ (got: %s)", raw)
	}
	for i := 0; i < len(raw); i++ {
		b := raw[i]
		isAlnum := (b >= 'A' && b <= 'Z') || (b >= 'a' && b <= 'z') || (b >= '0' && b <= '9')
		if i == 0 && !isAlnum {
			return UsageErr("--run-id must match ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$ (got: %s)", raw)
		}
		if !isAlnum && b != '.' && b != '_' && b != '-' {
			return UsageErr("--run-id must match ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$ (got: %s)", raw)
		}
	}
	return nil
}

// GenerateDefaultRunID creates a descriptive default run identifier.
func GenerateDefaultRunID() string {
	return fmt.Sprintf("run-%s-pid%d", time.Now().UTC().Format("20060102-150405"), os.Getpid())
}

// ParsePositiveTimeout validates a positive integer timeout string.
func ParsePositiveTimeout(raw string) (uint64, error) {
	if raw == "" || raw[0] < '1' || raw[0] > '9' {
		return 0, UsageErr("--timeout-seconds must be a positive integer (got: %s)", raw)
	}
	for i := 1; i < len(raw); i++ {
		if raw[i] < '0' || raw[i] > '9' {
			return 0, UsageErr("--timeout-seconds must be a positive integer (got: %s)", raw)
		}
	}
	val, err := strconv.ParseUint(raw, 10, 64)
	if err != nil || val == 0 {
		return 0, UsageErr("--timeout-seconds must be a positive integer (got: %s)", raw)
	}
	return val, nil
}

// RoleSlotName returns the deterministic peer slot name for live scenarios.
func RoleSlotName(index int) string {
	switch index {
	case 0:
		return "peer-alpha"
	case 1:
		return "peer-beta"
	case 2:
		return "peer-gamma"
	case 3:
		return "peer-delta"
	default:
		return fmt.Sprintf("peer-%d", index+1)
	}
}

func isValidMockPeerName(lower string) bool {
	if len(lower) == 0 || len(lower) > 32 {
		return false
	}
	for i := 0; i < len(lower); i++ {
		b := lower[i]
		isLowerOrDigit := (b >= 'a' && b <= 'z') || (b >= '0' && b <= '9')
		if i == 0 && !isLowerOrDigit {
			return false
		}
		if !isLowerOrDigit && b != '-' {
			return false
		}
	}
	return true
}

// ParsePeersSpec parses --agents into validated PeerInput entries.
func ParsePeersSpec(rawAgents string, scenario Scenario) ([]PeerInput, error) {
	items := strings.Split(rawAgents, ",")
	if len(items) < 2 {
		return nil, UsageErr("--agents must specify at least 2 peers (got: %s)", rawAgents)
	}
	seenRoles := map[string]bool{}
	peers := make([]PeerInput, 0, len(items))
	for idx, rawItem := range items {
		item := strings.TrimSpace(rawItem)
		if item == "" {
			return nil, UsageErr("--agents contains an empty entry: %s", rawAgents)
		}
		var role, vendor string
		var h PeerHarness
		switch scenario {
		case ScenarioMock:
			lower := strings.ToLower(item)
			if !isValidMockPeerName(lower) {
				return nil, UsageErr("invalid mock peer name '%s' (allowed: [a-z0-9-])", item)
			}
			if strings.HasPrefix(lower, "peer-") {
				role = lower
			} else {
				role = "peer-" + lower
			}
			h = PeerHarnessMock
			vendor = "mock"
		case ScenarioLive:
			adapter, ok := harness.LookupByAlias(item)
			if !ok {
				return nil, UsageErr("unsupported live agent '%s' (expected: agy, claude, codex, grok, opencode)", item)
			}
			role = RoleSlotName(idx)
			h = PeerHarness(adapter.BinaryName)
			vendor = adapter.CanonicalVendorLabel
		}
		if seenRoles[role] {
			return nil, UsageErr("duplicate peer role '%s' derived from --agents=%s", role, rawAgents)
		}
		seenRoles[role] = true
		peers = append(peers, PeerInput{Role: role, Harness: h, Vendor: vendor})
	}
	return peers, nil
}

// ParseCheckpoints parses strictly increasing Go duration checkpoints.
func ParseCheckpoints(raw string) ([]CheckpointSpec, error) {
	if raw == "" {
		return []CheckpointSpec{}, nil
	}
	if strings.HasPrefix(raw, ",") || strings.HasSuffix(raw, ",") || strings.Contains(raw, ",,") {
		return nil, UsageErr("--checkpoints contains an empty entry: %s", raw)
	}
	parts := strings.Split(raw, ",")
	specs := make([]CheckpointSpec, 0, len(parts))
	var prev time.Duration
	hasPrev := false
	for _, rawItem := range parts {
		item := strings.TrimSpace(rawItem)
		if item == "" {
			return nil, UsageErr("--checkpoints contains an empty entry: %s", raw)
		}
		d, err := time.ParseDuration(item)
		if err != nil {
			return nil, UsageErr("invalid --checkpoints duration '%s' (%v)", item, err)
		}
		if d <= 0 {
			return nil, UsageErr("invalid --checkpoints duration '%s' (must be greater than 0)", item)
		}
		if d%time.Millisecond != 0 {
			return nil, UsageErr("invalid --checkpoints duration '%s' (sub-millisecond precision is not supported)", item)
		}
		if hasPrev && d <= prev {
			return nil, UsageErr("--checkpoints durations must be strictly increasing (got '%s' after %s)", item, prev)
		}
		spec := CheckpointSpec{
			Label:   item,
			Seconds: uint64(d / time.Second),
		}
		if d%time.Second != 0 {
			ms := uint64(d / time.Millisecond)
			spec.Millis = &ms
		}
		specs = append(specs, spec)
		prev = d
		hasPrev = true
	}
	return specs, nil
}

// ParseWorkflows parses comma-separated workflow names (core, sync-reply, restart, continue, all).
func ParseWorkflows(raw string) (WorkflowSet, error) {
	if strings.TrimSpace(raw) == "" {
		return WorkflowSet{}, UsageErr("--workflows must not be empty (expected comma-separated: core, sync-reply, restart, continue, all)")
	}
	if strings.HasPrefix(raw, ",") || strings.HasSuffix(raw, ",") || strings.Contains(raw, ",,") {
		return WorkflowSet{}, UsageErr("--workflows contains an empty entry: %s", raw)
	}
	enabled := map[WorkflowKind]bool{}
	for rawItem := range strings.SplitSeq(raw, ",") {
		switch strings.ToLower(strings.TrimSpace(rawItem)) {
		case "core":
			enabled[WorkflowCore] = true
		case "sync-reply":
			enabled[WorkflowSyncReply] = true
		case "restart":
			enabled[WorkflowRestart] = true
		case "continue":
			enabled[WorkflowContinue] = true
		case "all":
			for _, w := range allWorkflows {
				enabled[w] = true
			}
		case "":
			return WorkflowSet{}, UsageErr("--workflows contains an empty entry: %s", raw)
		default:
			return WorkflowSet{}, UsageErr("unsupported workflow %q (expected: core, sync-reply, restart, continue, all)", rawItem)
		}
	}
	ordered := make([]WorkflowKind, 0, len(enabled))
	for _, w := range allWorkflows {
		if enabled[w] {
			ordered = append(ordered, w)
		}
	}
	return WorkflowSet{kinds: ordered}, nil
}

// DefaultStateDir resolves the default parent directory for e2e run workspaces.
func DefaultStateDir() string {
	if xdg := strings.TrimSpace(os.Getenv("XDG_RUNTIME_DIR")); xdg != "" {
		return xdg
	}
	if tmp := strings.TrimSpace(os.Getenv("TMPDIR")); tmp != "" {
		return tmp
	}
	return "/tmp"
}

// CanonicalizeMissing resolves symlinks on the longest existing ancestor and re-appends missing components.
func CanonicalizeMissing(path string) string {
	if resolved, err := filepath.EvalSymlinks(path); err == nil {
		if abs, err := filepath.Abs(resolved); err == nil {
			return abs
		}
		return resolved
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		abs = filepath.Clean(path)
	}
	var missing []string
	cursor := abs
	for {
		parent := filepath.Dir(cursor)
		if parent == cursor {
			return abs
		}
		if resolvedParent, err := filepath.EvalSymlinks(parent); err == nil {
			parts := append([]string{resolvedParent, filepath.Base(cursor)}, missing...)
			return filepath.Join(parts...)
		}
		missing = append([]string{filepath.Base(cursor)}, missing...)
		cursor = parent
	}
}
