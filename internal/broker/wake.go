package broker

import (
	"context"
	"errors"
	"log/slog"
	"math"
	"net/netip"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

const (
	// MaxWakeThreadIDBytes is the maximum UTF-8 byte length exported via AGENTELEGRAPH_THREAD_ID.
	MaxWakeThreadIDBytes = 256

	// EnvWakeSessionID is exported to woken subprocesses with the target session ID.
	EnvWakeSessionID = "AGENTELEGRAPH_SESSION_ID"
	// EnvWakeMessageID is exported to woken subprocesses with the triggering message ID.
	EnvWakeMessageID = "AGENTELEGRAPH_MESSAGE_ID"
	// EnvWakeFromSession is exported to woken subprocesses with the sender session ID.
	EnvWakeFromSession = "AGENTELEGRAPH_FROM_SESSION"
	// EnvWakeThreadID is exported to woken subprocesses with the sanitized thread ID.
	EnvWakeThreadID = "AGENTELEGRAPH_THREAD_ID"
	// EnvWakeHost is exported to woken subprocesses with the broker listen host.
	EnvWakeHost = "AGENTELEGRAPH_HOST"
	// EnvWakePort is exported to woken subprocesses with the broker listen port.
	EnvWakePort = "AGENTELEGRAPH_PORT"
	// EnvServerHostOverride is exported to woken subprocesses for config host override.
	EnvServerHostOverride = "AGENTELEGRAPH__SERVER__HOST"
	// EnvServerPortOverride is exported to woken subprocesses for config port override.
	EnvServerPortOverride = "AGENTELEGRAPH__SERVER__PORT"

	shutdownWakeGrace = 5 * time.Second
)

var alwaysScrubbedWakeEnvVars = []string{
	"CLAUDECODE",
	"CLAUDE_SESSION_ID",
	"GROK_SESSION_ID",
	"AGENTELEGRAPH_SESSION_SECRET",
	"AGENTELEGRAPH_ADMIN_TOKEN",
	EnvWakeSessionID,
	EnvWakeMessageID,
	EnvWakeFromSession,
	EnvWakeThreadID,
	EnvWakeHost,
	EnvWakePort,
	EnvServerHostOverride,
	EnvServerPortOverride,
}

var alwaysScrubbedWakeEnvPrefixes = []string{
	"ANTIGRAVITY_",
	"TMUX",
}

func shouldScrubWakeEnvKey(key string, scrubSet map[string]struct{}) bool {
	if _, ok := scrubSet[key]; ok {
		return true
	}
	for _, prefix := range alwaysScrubbedWakeEnvPrefixes {
		if strings.HasPrefix(key, prefix) {
			return true
		}
	}
	return false
}

func filterWakeEnv(baseEnv []string, req WakeRequest) []string {
	scrubSet := make(map[string]struct{}, len(alwaysScrubbedWakeEnvVars)+len(req.ScrubEnvVars))
	for _, k := range alwaysScrubbedWakeEnvVars {
		scrubSet[k] = struct{}{}
	}
	for _, k := range req.ScrubEnvVars {
		scrubSet[k] = struct{}{}
	}
	filteredEnv := make([]string, 0, len(baseEnv)+8)
	for _, kv := range baseEnv {
		key, _, _ := strings.Cut(kv, "=")
		if shouldScrubWakeEnvKey(key, scrubSet) {
			continue
		}
		filteredEnv = append(filteredEnv, kv)
	}
	for _, pair := range req.EnvVars() {
		filteredEnv = append(filteredEnv, pair.Key+"="+pair.Value)
	}
	return filteredEnv
}

// ResolvedWakeConfig holds startup-resolved wake command settings for a static identity.
type ResolvedWakeConfig struct {
	Command         []string
	CooldownSeconds uint64
	TimeoutSeconds  uint64
	WorkingDir      *string
}

// WakeEndpoint is the connectable broker bind address exported to woken subprocesses.
type WakeEndpoint struct {
	Host string
	Port uint16
}

// WakeEndpointFromAddrPort normalizes wildcard bind addresses (0.0.0.0 -> 127.0.0.1, :: -> ::1).
func WakeEndpointFromAddrPort(ap netip.AddrPort) WakeEndpoint {
	addr := ap.Addr()
	if addr.IsUnspecified() {
		if addr.Is4() {
			addr = netip.AddrFrom4([4]byte{127, 0, 0, 1})
		} else {
			addr = netip.IPv6Loopback()
		}
	}
	return WakeEndpoint{
		Host: addr.String(),
		Port: ap.Port(),
	}
}

// SanitizeWakeEnvThreadID strips control characters, trims whitespace, and truncates on a
// UTF-8 rune boundary to at most MaxWakeThreadIDBytes bytes, returning nil if empty.
func SanitizeWakeEnvThreadID(raw *string) *string {
	if raw == nil {
		return nil
	}
	var b strings.Builder
	b.Grow(len(*raw))
	for _, r := range *raw {
		if !unicode.IsControl(r) {
			b.WriteRune(r)
		}
	}
	trimmed := strings.TrimSpace(b.String())
	if trimmed == "" {
		return nil
	}
	if len(trimmed) > MaxWakeThreadIDBytes {
		end := MaxWakeThreadIDBytes
		for end > 0 && !utf8.RuneStart(trimmed[end]) {
			end--
		}
		trimmed = strings.TrimRightFunc(trimmed[:end], unicode.IsSpace)
	}
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

// EnvPair is a single environment variable key-value entry.
type EnvPair struct {
	Key   string
	Value string
}

// WakeRequest is an immutable wake invocation descriptor passed to a WakeExecutor.
// Message bodies and session secrets are never interpolated into Command or EnvVars.
type WakeRequest struct {
	SessionID    core.SessionId
	MessageID    core.MessageId
	FromSession  core.SessionId
	ThreadID     *string
	Command      []string
	WorkingDir   *string
	Timeout      time.Duration
	Endpoint     *WakeEndpoint
	ScrubEnvVars []string
}

// EnvVars returns the sanitized AGENTELEGRAPH_* environment variables for the wake subprocess.
func (r WakeRequest) EnvVars() []EnvPair {
	vars := make([]EnvPair, 0, 8)
	vars = append(vars,
		EnvPair{Key: EnvWakeSessionID, Value: r.SessionID.String()},
		EnvPair{Key: EnvWakeMessageID, Value: r.MessageID.String()},
		EnvPair{Key: EnvWakeFromSession, Value: r.FromSession.String()},
	)
	if tid := SanitizeWakeEnvThreadID(r.ThreadID); tid != nil {
		vars = append(vars, EnvPair{Key: EnvWakeThreadID, Value: *tid})
	}
	if r.Endpoint != nil {
		port := strconv.FormatUint(uint64(r.Endpoint.Port), 10)
		vars = append(vars,
			EnvPair{Key: EnvWakeHost, Value: r.Endpoint.Host},
			EnvPair{Key: EnvWakePort, Value: port},
			EnvPair{Key: EnvServerHostOverride, Value: r.Endpoint.Host},
			EnvPair{Key: EnvServerPortOverride, Value: port},
		)
	}
	return vars
}

// WakeSkipReason classifies why an arrival did not spawn a wake subprocess immediately.
type WakeSkipReason string

const (
	WakeSkipShuttingDown     WakeSkipReason = "shutting_down"
	WakeSkipNoWakeCommand    WakeSkipReason = "no_wake_command"
	WakeSkipSyntheticMessage WakeSkipReason = "synthetic_message"
	WakeSkipActiveListener   WakeSkipReason = "active_listener"
	WakeSkipInFlight         WakeSkipReason = "in_flight"
	WakeSkipCooldown         WakeSkipReason = "cooldown"
)

// WakeDecision is the pure eligibility decision computed before spawning a subprocess.
type WakeDecision struct {
	Trigger bool
	Request WakeRequest
	Skip    WakeSkipReason
}

// PendingWake holds a coalesced follow-up arrival retained while a wake is in flight or cooling down.
type PendingWake struct {
	Message         core.MessageRecord
	WakeConfig      ResolvedWakeConfig
	TargetSecretEnv *string
}

// IdentityWakeState tracks per-identity single-flight, cooldown, and deferred follow-up state.
type IdentityWakeState struct {
	InFlight           bool
	LastTriggeredAt    *core.TimestampMs
	PendingFollowup    *PendingWake
	FollowupGeneration uint64
	TimerScheduled     bool
}

// IsSyntheticBrokerMessage reports whether msg is a broker-originated synthetic notification
// that must never trigger a wake_command (anti-loop invariant).
func IsSyntheticBrokerMessage(msg core.MessageRecord) bool {
	if msg.FromSession.String() == core.BrokerSystemSessionID {
		return true
	}
	_, hasAlertKind := msg.Metadata[alerts.AlertMetaKindKey]
	return hasAlertKind
}

// CooldownRemaining computes remaining cooldown duration until lastTriggeredAt + cooldownSeconds.
func CooldownRemaining(lastTriggeredAt *core.TimestampMs, cooldownSeconds uint64, now core.TimestampMs) time.Duration {
	if lastTriggeredAt == nil || cooldownSeconds == 0 {
		return 0
	}
	var cooldownMs int64
	if cooldownSeconds > uint64(math.MaxInt64)/1_000 {
		cooldownMs = math.MaxInt64
	} else {
		cooldownMs = int64(cooldownSeconds * 1_000)
	}
	elapsedMs := now.Int64() - lastTriggeredAt.Int64()
	if elapsedMs < 0 {
		elapsedMs = 0
	}
	remainingMs := cooldownMs - elapsedMs
	if remainingMs <= 0 {
		return 0
	}
	const maxDurationMs = int64(math.MaxInt64) / int64(time.Millisecond)
	if remainingMs >= maxDurationMs {
		return time.Duration(math.MaxInt64)
	}
	return time.Duration(remainingMs) * time.Millisecond
}

// SiblingSecretEnvVars returns all secret env var names except targetSecretEnv.
func SiblingSecretEnvVars(allSecretEnvVars map[string]struct{}, targetSecretEnv *string) []string {
	if len(allSecretEnvVars) == 0 {
		return nil
	}
	out := make([]string, 0, len(allSecretEnvVars))
	for name := range allSecretEnvVars {
		if targetSecretEnv != nil && *targetSecretEnv == name {
			continue
		}
		out = append(out, name)
	}
	slices.Sort(out)
	return out
}

// EvaluateWakeEligibility is the pure eligibility and cooldown evaluator for waking an idle identity.
func EvaluateWakeEligibility(
	msg core.MessageRecord,
	wakeConfig *ResolvedWakeConfig,
	hasActiveListener bool,
	state IdentityWakeState,
	now core.TimestampMs,
	shuttingDown bool,
	endpoint *WakeEndpoint,
) WakeDecision {
	if shuttingDown {
		return WakeDecision{Skip: WakeSkipShuttingDown}
	}
	if wakeConfig == nil || len(wakeConfig.Command) == 0 {
		return WakeDecision{Skip: WakeSkipNoWakeCommand}
	}
	if IsSyntheticBrokerMessage(msg) {
		return WakeDecision{Skip: WakeSkipSyntheticMessage}
	}
	if hasActiveListener {
		return WakeDecision{Skip: WakeSkipActiveListener}
	}
	if state.InFlight {
		return WakeDecision{Skip: WakeSkipInFlight}
	}
	if CooldownRemaining(state.LastTriggeredAt, wakeConfig.CooldownSeconds, now) > 0 {
		return WakeDecision{Skip: WakeSkipCooldown}
	}

	cmdCopy := make([]string, len(wakeConfig.Command))
	copy(cmdCopy, wakeConfig.Command)
	var epCopy *WakeEndpoint
	if endpoint != nil {
		e := *endpoint
		epCopy = &e
	}
	return WakeDecision{
		Trigger: true,
		Request: WakeRequest{
			SessionID:   msg.ToSession,
			MessageID:   msg.ID,
			FromSession: msg.FromSession,
			ThreadID:    SanitizeWakeEnvThreadID(msg.ThreadID),
			Command:     cmdCopy,
			WorkingDir:  cloneStrPtr(wakeConfig.WorkingDir),
			Timeout:     saturatingDurationSeconds(wakeConfig.TimeoutSeconds),
			Endpoint:    epCopy,
		},
	}
}

// WakeOutcomeKind classifies the result of executing a single wake subprocess.
type WakeOutcomeKind string

const (
	WakeOutcomeExited      WakeOutcomeKind = "exited"
	WakeOutcomeTimedOut    WakeOutcomeKind = "timed_out"
	WakeOutcomeCancelled   WakeOutcomeKind = "cancelled"
	WakeOutcomeSpawnFailed WakeOutcomeKind = "spawn_failed"
)

// WakeExecutionOutcome is the result of executing a single WakeRequest.
type WakeExecutionOutcome struct {
	Kind     WakeOutcomeKind
	ExitCode *int
	Message  string
}

// WakeExecutor is the effect boundary executing a WakeRequest.
type WakeExecutor interface {
	Execute(ctx context.Context, req WakeRequest) WakeExecutionOutcome
}

// WakeExecutorFunc adapts a function into a WakeExecutor.
type WakeExecutorFunc func(ctx context.Context, req WakeRequest) WakeExecutionOutcome

// Execute calls f(ctx, req).
func (f WakeExecutorFunc) Execute(ctx context.Context, req WakeRequest) WakeExecutionOutcome {
	return f(ctx, req)
}

// WakeReadinessProbe is queried before firing deferred follow-up wakes so already-drained
// or actively listening identities are never double-woken.
type WakeReadinessProbe interface {
	HasPendingMessages(ctx context.Context, sessionID core.SessionId) bool
	HasActiveListener(sessionID core.SessionId) bool
	NowMs() (core.TimestampMs, bool)
}

// ProcessWakeExecutor executes req.Command directly via exec.CommandContext (never via a shell),
// with process-group isolation, environment scrubbing, and bounded timeout/cancellation.
type ProcessWakeExecutor struct{}

// Execute spawns and waits for req.Command directly without shell interpolation.
func (ProcessWakeExecutor) Execute(ctx context.Context, req WakeRequest) WakeExecutionOutcome {
	if len(req.Command) == 0 || strings.TrimSpace(req.Command[0]) == "" {
		return WakeExecutionOutcome{
			Kind:    WakeOutcomeSpawnFailed,
			Message: "wake_command must not be empty",
		}
	}
	if ctx.Err() != nil {
		return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
	}

	execCtx := ctx
	var cancelTimeout context.CancelFunc
	if req.Timeout > 0 {
		execCtx, cancelTimeout = context.WithTimeout(ctx, req.Timeout)
		defer cancelTimeout()
	}

	cmd := exec.CommandContext(execCtx, req.Command[0], req.Command[1:]...)
	cmd.Stdin = nil
	cmd.Stdout = nil
	cmd.Stderr = nil
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error {
		if cmd.Process != nil && cmd.Process.Pid > 0 {
			_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
			return cmd.Process.Kill()
		}
		return nil
	}
	cmd.WaitDelay = 500 * time.Millisecond

	if req.WorkingDir != nil && *req.WorkingDir != "" {
		cmd.Dir = *req.WorkingDir
	}

	cmd.Env = filterWakeEnv(os.Environ(), req)

	if err := cmd.Start(); err != nil {
		return WakeExecutionOutcome{
			Kind:    WakeOutcomeSpawnFailed,
			Message: err.Error(),
		}
	}

	err := cmd.Wait()
	if err == nil {
		code := 0
		return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
	}
	if ctx.Err() != nil {
		return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
	}
	if errors.Is(execCtx.Err(), context.DeadlineExceeded) {
		return WakeExecutionOutcome{Kind: WakeOutcomeTimedOut}
	}
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		code := exitErr.ExitCode()
		return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
	}
	return WakeExecutionOutcome{
		Kind:    WakeOutcomeSpawnFailed,
		Message: err.Error(),
	}
}

// WakeDispatchStatus is the outcome returned by WakeRunner.MaybeWake.
type WakeDispatchStatus struct {
	Triggered bool
	Skip      WakeSkipReason
}

// WakeRunner supervises per-identity wake_command execution, single-flight coalescing,
// cooldown timers, and graceful shutdown draining via context.Context and sync.WaitGroup.
type WakeRunner struct {
	executor         WakeExecutor
	endpoint         *WakeEndpoint
	allSecretEnvVars map[string]struct{}
	probe            WakeReadinessProbe

	mu           sync.Mutex
	shuttingDown bool
	states       map[core.SessionId]*IdentityWakeState

	ctx    context.Context
	cancel context.CancelFunc
	wakeWG sync.WaitGroup
	allWG  sync.WaitGroup
}

// NewWakeRunner creates a WakeRunner with optional executor, endpoint, secret env vars, probe,
// and parent context.
func NewWakeRunner(
	parentCtx context.Context,
	executor WakeExecutor,
	endpoint *WakeEndpoint,
	allSecretEnvVars map[string]struct{},
	probe WakeReadinessProbe,
) *WakeRunner {
	if parentCtx == nil {
		parentCtx = context.Background()
	}
	if executor == nil {
		executor = ProcessWakeExecutor{}
	}
	ctx, cancel := context.WithCancel(parentCtx)
	var epCopy *WakeEndpoint
	if endpoint != nil {
		e := *endpoint
		epCopy = &e
	}
	secretVars := make(map[string]struct{}, len(allSecretEnvVars))
	for k := range allSecretEnvVars {
		secretVars[k] = struct{}{}
	}
	return &WakeRunner{
		executor:         executor,
		endpoint:         epCopy,
		allSecretEnvVars: secretVars,
		probe:            probe,
		states:           make(map[core.SessionId]*IdentityWakeState),
		ctx:              ctx,
		cancel:           cancel,
	}
}

// MaybeWake evaluates wake eligibility for msg and spawns a supervised wake goroutine when eligible.
func (r *WakeRunner) MaybeWake(
	msg core.MessageRecord,
	wakeConfig *ResolvedWakeConfig,
	hasActiveListener bool,
	now core.TimestampMs,
) WakeDispatchStatus {
	return r.MaybeWakeWithSecretEnv(msg, wakeConfig, nil, hasActiveListener, now)
}

// MaybeWakeWithSecretEnv evaluates wake eligibility while preserving targetSecretEnv and
// scrubbing sibling identities' secret_env variables from the spawned process.
func (r *WakeRunner) MaybeWakeWithSecretEnv(
	msg core.MessageRecord,
	wakeConfig *ResolvedWakeConfig,
	targetSecretEnv *string,
	hasActiveListener bool,
	now core.TimestampMs,
) WakeDispatchStatus {
	var spawnReq *WakeRequest
	var timerDelay time.Duration
	var scheduleTimer bool
	var status WakeDispatchStatus

	r.mu.Lock()
	cur := r.states[msg.ToSession]
	var curVal IdentityWakeState
	if cur != nil {
		curVal = *cur
	}
	decision := EvaluateWakeEligibility(
		msg,
		wakeConfig,
		hasActiveListener,
		curVal,
		now,
		r.shuttingDown || r.ctx.Err() != nil,
		r.endpoint,
	)

	if decision.Trigger {
		req := decision.Request
		req.ScrubEnvVars = SiblingSecretEnvVars(r.allSecretEnvVars, targetSecretEnv)
		entry := r.getOrCreateStateLocked(msg.ToSession)
		entry.InFlight = true
		ts := now
		entry.LastTriggeredAt = &ts
		entry.PendingFollowup = nil
		r.wakeWG.Add(1)
		r.allWG.Add(1)
		spawnReq = &req
		status = WakeDispatchStatus{Triggered: true}
	} else {
		status = WakeDispatchStatus{Triggered: false, Skip: decision.Skip}
		switch decision.Skip {
		case WakeSkipInFlight:
			if wakeConfig != nil {
				entry := r.getOrCreateStateLocked(msg.ToSession)
				entry.PendingFollowup = &PendingWake{
					Message:         msg.Clone(),
					WakeConfig:      *wakeConfig,
					TargetSecretEnv: cloneStrPtr(targetSecretEnv),
				}
				entry.FollowupGeneration++
			}
		case WakeSkipCooldown:
			if wakeConfig != nil {
				entry := r.getOrCreateStateLocked(msg.ToSession)
				remaining := CooldownRemaining(entry.LastTriggeredAt, wakeConfig.CooldownSeconds, now)
				entry.PendingFollowup = &PendingWake{
					Message:         msg.Clone(),
					WakeConfig:      *wakeConfig,
					TargetSecretEnv: cloneStrPtr(targetSecretEnv),
				}
				entry.FollowupGeneration++
				if !entry.TimerScheduled {
					entry.TimerScheduled = true
					r.allWG.Add(1)
					timerDelay = remaining
					scheduleTimer = true
				}
			}
		}
	}
	r.mu.Unlock()

	if spawnReq != nil {
		r.launchWakeTask(*spawnReq)
	}
	if scheduleTimer {
		r.launchCooldownTimer(msg.ToSession, timerDelay)
	}
	return status
}

func (r *WakeRunner) getOrCreateStateLocked(sid core.SessionId) *IdentityWakeState {
	entry, ok := r.states[sid]
	if !ok {
		entry = &IdentityWakeState{}
		r.states[sid] = entry
	}
	return entry
}

func (r *WakeRunner) launchWakeTask(req WakeRequest) {
	go func() {
		defer r.allWG.Done()
		defer r.wakeWG.Done()
		r.runWakeTask(req)
	}()
}

func (r *WakeRunner) launchCooldownTimer(sessionID core.SessionId, delay time.Duration) {
	go func() {
		defer r.allWG.Done()
		cleared := false
		defer func() {
			if !cleared {
				r.mu.Lock()
				if st, ok := r.states[sessionID]; ok {
					st.TimerScheduled = false
				}
				r.mu.Unlock()
			}
		}()
		if delay > 0 {
			timer := time.NewTimer(delay)
			defer timer.Stop()
			select {
			case <-r.ctx.Done():
				return
			case <-timer.C:
			}
		}
		r.mu.Lock()
		if st, ok := r.states[sessionID]; ok {
			st.TimerScheduled = false
		}
		cleared = true
		r.mu.Unlock()

		r.maybeDispatchFollowup(sessionID)
	}()
}

func (r *WakeRunner) runWakeTask(req WakeRequest) {
	cleared := false
	defer func() {
		if !cleared {
			r.mu.Lock()
			if st, ok := r.states[req.SessionID]; ok {
				st.InFlight = false
			}
			r.mu.Unlock()
		}
	}()

	outcome := r.executor.Execute(r.ctx, req)
	slog.Debug(
		"wake task completed",
		"session_id", req.SessionID.String(),
		"message_id", req.MessageID.Int64(),
		"outcome", string(outcome.Kind),
	)

	r.mu.Lock()
	if st, ok := r.states[req.SessionID]; ok {
		st.InFlight = false
	}
	cleared = true
	r.mu.Unlock()

	r.maybeDispatchFollowup(req.SessionID)
}

func (r *WakeRunner) maybeDispatchFollowup(sessionID core.SessionId) {
	if r.ctx.Err() != nil {
		return
	}

	r.mu.Lock()
	st, ok := r.states[sessionID]
	if !ok || st.InFlight || st.PendingFollowup == nil {
		r.mu.Unlock()
		return
	}
	gen := st.FollowupGeneration
	r.mu.Unlock()

	if r.probe != nil {
		if r.probe.HasActiveListener(sessionID) || !r.probe.HasPendingMessages(r.ctx, sessionID) {
			r.mu.Lock()
			if cur, exists := r.states[sessionID]; exists && cur.FollowupGeneration == gen {
				cur.PendingFollowup = nil
			}
			r.mu.Unlock()
			return
		}
	}

	var now core.TimestampMs
	if r.probe != nil {
		probeNow, valid := r.probe.NowMs()
		if !valid {
			return
		}
		now = probeNow
	} else {
		ts, tsErr := core.NewTimestampMs(time.Now().UnixMilli())
		if tsErr != nil {
			return
		}
		now = ts
	}

	var spawnReq *WakeRequest
	var timerDelay time.Duration
	var scheduleTimer bool

	r.mu.Lock()
	cur, exists := r.states[sessionID]
	if !exists || cur.InFlight || cur.PendingFollowup == nil || r.shuttingDown || r.ctx.Err() != nil {
		r.mu.Unlock()
		return
	}
	activePending := *cur.PendingFollowup
	hasListener := r.probe != nil && r.probe.HasActiveListener(sessionID)
	decision := EvaluateWakeEligibility(
		activePending.Message,
		&activePending.WakeConfig,
		hasListener,
		*cur,
		now,
		r.shuttingDown || r.ctx.Err() != nil,
		r.endpoint,
	)
	if decision.Trigger {
		req := decision.Request
		req.ScrubEnvVars = SiblingSecretEnvVars(r.allSecretEnvVars, activePending.TargetSecretEnv)
		cur.InFlight = true
		ts := now
		cur.LastTriggeredAt = &ts
		cur.PendingFollowup = nil
		r.wakeWG.Add(1)
		r.allWG.Add(1)
		spawnReq = &req
	} else if decision.Skip == WakeSkipCooldown && !cur.TimerScheduled {
		cur.TimerScheduled = true
		r.allWG.Add(1)
		timerDelay = CooldownRemaining(cur.LastTriggeredAt, activePending.WakeConfig.CooldownSeconds, now)
		scheduleTimer = true
	}
	r.mu.Unlock()

	if spawnReq != nil {
		r.launchWakeTask(*spawnReq)
	}
	if scheduleTimer {
		r.launchCooldownTimer(sessionID, timerDelay)
	}
}

// InFlightCount returns the number of identities currently running an in-flight wake task.
func (r *WakeRunner) InFlightCount() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	count := 0
	for _, st := range r.states {
		if st.InFlight {
			count++
		}
	}
	return count
}

// DrainTasks waits for all currently spawned wake execution goroutines to finish without
// cancelling them or waiting on deferred cooldown timers.
func (r *WakeRunner) DrainTasks() {
	r.wakeWG.Wait()
}

// Shutdown cancels all in-flight wake tasks and cooldown timers and waits for them to exit
// cleanly within ctx (or shutdownWakeGrace if ctx has no deadline).
func (r *WakeRunner) Shutdown(ctx context.Context) error {
	r.mu.Lock()
	r.shuttingDown = true
	r.cancel()
	r.mu.Unlock()

	done := make(chan struct{})
	go func() {
		r.allWG.Wait()
		close(done)
	}()

	if ctx == nil {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(context.Background(), shutdownWakeGrace)
		defer cancel()
	}

	select {
	case <-done:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}
