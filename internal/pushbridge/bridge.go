// Package pushbridge implements the opt-in Antigravity.app sidecar bridge that discovers idle
// listening sessions, drains unread messages over stateless HTTP POST /messages/wait, persists
// them to an owner-only outbox, and injects them via `agentapi send-message`.
package pushbridge

import (
	"context"
	"fmt"
	"io"
	"maps"
	"slices"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

const (
	// HarnessAntigravityApp is the supported desktop harness adapter name.
	HarnessAntigravityApp = "antigravity-app"

	// DefaultPollInterval is the default delay between broker discovery cycles.
	DefaultPollInterval = time.Second

	// DefaultAgentAPITimeout bounds each `agentapi` subprocess invocation.
	DefaultAgentAPITimeout = 10 * time.Second

	// MaxBackoffDelay caps exponential backoff on repeated failures or broker restarts.
	MaxBackoffDelay = 30 * time.Second
)

// Config holds runtime parameters for a push-bridge instance.
type Config struct {
	Harness                  string
	BaseURL                  string
	StateDir                 string
	BridgeHostRuntime        string
	BridgeAppDataDir         string
	Display                  display.DisplayFormat
	PollInterval             time.Duration
	AgentAPITimeout          time.Duration
	BrokerTimeout            time.Duration
	OwnershipCacheTTL        time.Duration
	OwnershipCacheMaxEntries int
	Once                     bool
	Now                      func() time.Time
}

func (c Config) normalized() Config {
	if strings.TrimSpace(c.Harness) == "" {
		c.Harness = HarnessAntigravityApp
	}
	if c.PollInterval <= 0 {
		c.PollInterval = DefaultPollInterval
	}
	if c.AgentAPITimeout <= 0 {
		c.AgentAPITimeout = DefaultAgentAPITimeout
	}
	if c.BrokerTimeout <= 0 {
		c.BrokerTimeout = client.DefaultClientTimeout
	}
	if c.OwnershipCacheTTL <= 0 {
		c.OwnershipCacheTTL = DefaultOwnershipCacheTTL
	}
	if c.OwnershipCacheMaxEntries <= 0 {
		c.OwnershipCacheMaxEntries = DefaultOwnershipCacheMaxEntries
	}
	if c.Now == nil {
		c.Now = time.Now
	}
	return c
}

// CycleReport summarizes the outcome of a single push-bridge discovery and delivery cycle.
type CycleReport struct {
	Delivered  int
	Failed     int
	Restarting bool
}

type backoffState struct {
	base    time.Duration
	max     time.Duration
	current time.Duration
}

func newBackoff(base, maxDelay time.Duration) *backoffState {
	if maxDelay < base {
		maxDelay = base
	}
	return &backoffState{base: base, max: maxDelay, current: base}
}

func (b *backoffState) nextDelay(shouldBackoff bool) time.Duration {
	if !shouldBackoff {
		b.current = b.base
		return b.base
	}
	d := b.current
	b.current = min(b.current*2, b.max)
	return d
}

// Bridge orchestrates outbox replay, session discovery, bounded ownership caching,
// and stateless HTTP POST /messages/wait delivery.
type Bridge struct {
	cfg          Config
	brokerClient *client.BrokerClient
	runner       AgentAPIRunner
	ownership    *OwnershipCache
	unpersisted  map[string][]OutboxEntry
	backoff      *backoffState
	stderr       io.Writer
	now          func() time.Time
	persistFn    func(stateDir, sessionID, conversationID, payload string) (string, error)
}

// New constructs a Bridge ready to execute single or continuous delivery cycles.
func New(cfg Config, runner AgentAPIRunner, stderr io.Writer) *Bridge {
	norm := cfg.normalized()
	if stderr == nil {
		stderr = io.Discard
	}
	return &Bridge{
		cfg:          norm,
		brokerClient: client.FromBaseURL(norm.BaseURL, norm.BrokerTimeout),
		runner:       runner,
		ownership:    NewOwnershipCache(norm.OwnershipCacheTTL, norm.OwnershipCacheMaxEntries),
		unpersisted:  make(map[string][]OutboxEntry),
		backoff:      newBackoff(norm.PollInterval, MaxBackoffDelay),
		stderr:       stderr,
		now:          norm.Now,
		persistFn:    PersistOutboxEntry,
	}
}

// Run constructs a Bridge and executes it until ctx is cancelled (or once when cfg.Once is true).
func Run(ctx context.Context, cfg Config, runner AgentAPIRunner, stderr io.Writer) error {
	return New(cfg, runner, stderr).Run(ctx)
}

// OwnershipCacheLen returns the number of entries currently held in the bounded ownership cache.
func (b *Bridge) OwnershipCacheLen() int {
	return b.ownership.Len()
}

// UnpersistedCount returns the number of drained deliveries retained in memory pending outbox persistence.
func (b *Bridge) UnpersistedCount() int {
	total := 0
	for _, entries := range b.unpersisted {
		total += len(entries)
	}
	return total
}

func (b *Bridge) logf(format string, args ...any) {
	_, _ = fmt.Fprintf(b.stderr, format, args...)
}

// Run starts the push-bridge lifecycle, exiting cleanly when running inside a non-App Antigravity
// runtime or when `agentapi` is absent from PATH.
func (b *Bridge) Run(ctx context.Context) error {
	if b.cfg.Harness == HarnessAntigravityApp && (b.cfg.BridgeHostRuntime == "cli" || b.cfg.BridgeHostRuntime == "ide") {
		b.logf("agentelegraph push-bridge (%s): detected non-App Antigravity runtime (%s); exiting cleanly\n", b.cfg.Harness, b.cfg.BridgeHostRuntime)
		return nil
	}

	executable, found := b.runner.ResolveExecutable()
	if !found {
		b.logf("agentelegraph push-bridge (%s): `%s` executable not found on PATH; exiting cleanly\n", b.cfg.Harness, AgentAPIExecutable)
		return nil
	}

	for {
		if ctx.Err() != nil {
			return nil
		}
		report := b.RunCycle(ctx, executable)
		if b.cfg.Once {
			if report.Failed > 0 {
				return fmt.Errorf("push-bridge cycle completed with %d failure(s)", report.Failed)
			}
			if report.Restarting {
				return fmt.Errorf("push-bridge cycle interrupted: broker is restarting")
			}
			return nil
		}

		delay := b.backoff.nextDelay(report.Failed > 0 || report.Restarting)
		timer := time.NewTimer(delay)
		select {
		case <-ctx.Done():
			timer.Stop()
			return nil
		case <-timer.C:
		}
	}
}

// RunCycle executes one discovery, replay, verification, HTTP wait drain, and delivery cycle.
func (b *Bridge) RunCycle(ctx context.Context, executable string) CycleReport {
	var report CycleReport
	b.ownership.EvictExpired(b.now())

	blockedConvs := make(map[string]bool)
	if b.cfg.StateDir != "" {
		if !b.replayPending(ctx, executable, blockedConvs, &report) {
			return report
		}
	}

	sessions, err := b.querySessions(ctx, "")
	if err != nil {
		if ctx.Err() == nil {
			b.logf("agentelegraph push-bridge (%s): query broker sessions failed: %v\n", b.cfg.Harness, err)
			report.Failed++
		}
		return report
	}
	if b.cfg.StateDir == "" {
		return report
	}

	mappings := loadAntigravitySessionMappings(b.cfg.StateDir)
	targets := matchAntigravityTargets(sessions, mappings, b.cfg.BridgeAppDataDir)
	for _, target := range targets {
		if ctx.Err() != nil {
			return report
		}
		if blockedConvs[target.conversationID] {
			continue
		}

		owned, ok := b.verifyOwnership(ctx, executable, target, &report)
		if !ok || !owned {
			continue
		}

		sidStr := target.sessionID.String()
		// Re-check liveness before draining so a newly parked wait listener is never raced.
		recheckSessions, err := b.querySessions(ctx, sidStr)
		if err != nil {
			if ctx.Err() == nil {
				b.logf("agentelegraph push-bridge (%s): recheck liveness for session %s failed: %v\n", b.cfg.Harness, sidStr, err)
				report.Failed++
			}
			continue
		}
		if !hasEligibleSession(recheckSessions, sidStr) {
			continue
		}

		// Verify outbox writability before draining so unread mail remains in the broker when storage is unavailable.
		if _, err := PrepareOutboxConversationDir(b.cfg.StateDir, target.conversationID); err != nil {
			b.logf("agentelegraph push-bridge (%s): outbox not writable for session %s (conversation %s): %v\n", b.cfg.Harness, sidStr, target.conversationID, err)
			blockedConvs[target.conversationID] = true
			report.Failed++
			continue
		}

		var drainTimeout int64
		waitResp, err := b.brokerClient.WaitForMessage(ctx, broker.WaitForMessageParams{
			SessionID:      &sidStr,
			SessionSecret:  &target.sessionSecret,
			TimeoutSeconds: &drainTimeout,
		})
		if err != nil {
			if ctx.Err() != nil {
				return report
			}
			b.logf("agentelegraph push-bridge (%s): POST /messages/wait for session %s failed: %v\n", b.cfg.Harness, sidStr, err)
			report.Failed++
			if client.IsBrokerConnectivityError(err) {
				break
			}
			continue
		}
		if !waitResp.IsSuccess() {
			b.logf(
				"agentelegraph push-bridge (%s): POST /messages/wait for session %s rejected: %v\n",
				b.cfg.Harness,
				sidStr,
				formatBrokerAPIError("POST /messages/wait", waitResp.StatusCode, waitResp.APIError),
			)
			report.Failed++
			continue
		}

		waitData := waitResp.Data.Data
		if waitData.BrokerRestarting {
			b.logf("agentelegraph push-bridge (%s): broker is restarting while draining session %s; will retry on next cycle\n", b.cfg.Harness, sidStr)
			report.Restarting = true
			break
		}
		if waitData.Cancelled || waitData.TimedOut || len(waitData.Messages) == 0 {
			continue
		}

		payload, ok := FormatPayload(*waitResp.Data, b.cfg.Display)
		if !ok {
			continue
		}

		outboxPath, err := b.persistFn(b.cfg.StateDir, sidStr, target.conversationID, payload)
		if err != nil {
			b.logf("agentelegraph push-bridge (%s): failed to persist outbox entry for session %s (conversation %s); retaining in memory for retry: %v\n", b.cfg.Harness, sidStr, target.conversationID, err)
			b.enqueueUnpersisted(sidStr, target.conversationID, payload)
			blockedConvs[target.conversationID] = true
			report.Failed++
			continue
		}

		if err := b.runner.SendMessage(ctx, executable, target.conversationID, payload, b.cfg.AgentAPITimeout); err != nil {
			b.logf("agentelegraph push-bridge (%s): agentapi send-message for conversation %s failed (kept in outbox %s): %v\n", b.cfg.Harness, target.conversationID, outboxPath, err)
			blockedConvs[target.conversationID] = true
			report.Failed++
			continue
		}
		if err := RemoveOutboxEntry(outboxPath); err != nil {
			b.logf("agentelegraph push-bridge (%s): failed to remove delivered outbox entry %s: %v\n", b.cfg.Harness, outboxPath, err)
		}
		report.Delivered++
	}

	return report
}

func (b *Bridge) replayPending(
	ctx context.Context,
	executable string,
	blockedConvs map[string]bool,
	report *CycleReport,
) bool {
	pending, err := LoadPendingOutboxEntries(b.cfg.StateDir)
	if err != nil {
		b.logf("agentelegraph push-bridge (%s): failed to load pending outbox entries: %v\n", b.cfg.Harness, err)
		report.Failed++
		return false
	}

	for _, convID := range slices.Sorted(maps.Keys(pending)) {
		for _, stored := range pending[convID] {
			if ctx.Err() != nil {
				return false
			}
			if err := b.runner.SendMessage(ctx, executable, stored.Entry.ConversationID, stored.Entry.Payload, b.cfg.AgentAPITimeout); err != nil {
				b.logf("agentelegraph push-bridge (%s): outbox replay for conversation %s failed: %v\n", b.cfg.Harness, convID, err)
				report.Failed++
				blockedConvs[convID] = true
				break
			}
			if err := RemoveOutboxEntry(stored.Path); err != nil {
				b.logf("agentelegraph push-bridge (%s): failed to remove replayed outbox entry %s: %v\n", b.cfg.Harness, stored.Path, err)
			}
			report.Delivered++
		}
	}

	for _, convID := range slices.Sorted(maps.Keys(b.unpersisted)) {
		if blockedConvs[convID] {
			continue
		}
		entries := b.unpersisted[convID]
		for i, entry := range entries {
			if ctx.Err() != nil {
				b.unpersisted[convID] = entries[i:]
				return false
			}
			outboxPath, err := b.persistFn(b.cfg.StateDir, entry.SessionID, entry.ConversationID, entry.Payload)
			if err != nil {
				b.logf("agentelegraph push-bridge (%s): retry persist outbox entry for session %s (conversation %s) failed: %v\n", b.cfg.Harness, entry.SessionID, convID, err)
				b.unpersisted[convID] = entries[i:]
				blockedConvs[convID] = true
				report.Failed++
				break
			}
			remaining := entries[i+1:]
			if len(remaining) == 0 {
				delete(b.unpersisted, convID)
			} else {
				b.unpersisted[convID] = append([]OutboxEntry(nil), remaining...)
			}
			if err := b.runner.SendMessage(ctx, executable, entry.ConversationID, entry.Payload, b.cfg.AgentAPITimeout); err != nil {
				b.logf("agentelegraph push-bridge (%s): agentapi send-message for recovered conversation %s failed (kept in outbox %s): %v\n", b.cfg.Harness, convID, outboxPath, err)
				blockedConvs[convID] = true
				report.Failed++
				break
			}
			if err := RemoveOutboxEntry(outboxPath); err != nil {
				b.logf("agentelegraph push-bridge (%s): failed to remove recovered outbox entry %s: %v\n", b.cfg.Harness, outboxPath, err)
			}
			report.Delivered++
		}
	}
	return true
}

func (b *Bridge) enqueueUnpersisted(sessionID, conversationID, payload string) {
	b.unpersisted[conversationID] = append(b.unpersisted[conversationID], OutboxEntry{
		SessionID:      sessionID,
		ConversationID: conversationID,
		Payload:        payload,
		CreatedAtMs:    b.now().UnixMilli(),
		Sequence:       outboxSequence.Add(1),
	})
}

func (b *Bridge) verifyOwnership(
	ctx context.Context,
	executable string,
	target bridgeTarget,
	report *CycleReport,
) (bool, bool) {
	now := b.now()
	if owned, hit := b.ownership.Get(target.conversationID, target.updatedAtMs, now); hit {
		return owned, true
	}
	isOwned, err := b.runner.VerifyConversation(ctx, executable, target.conversationID, b.cfg.AgentAPITimeout)
	if err != nil {
		if ctx.Err() == nil {
			b.logf("agentelegraph push-bridge (%s): verify conversation %s ownership failed: %v\n", b.cfg.Harness, target.conversationID, err)
			report.Failed++
		}
		return false, false
	}
	b.ownership.Set(target.conversationID, target.updatedAtMs, isOwned, b.now())
	return isOwned, true
}

func (b *Bridge) querySessions(ctx context.Context, sessionID string) ([]query.SessionQueryRow, error) {
	q := query.Query{View: query.QueryViewSessions}
	if sid := strings.TrimSpace(sessionID); sid != "" {
		q.Sessions = &query.SessionSelector{SessionID: &sid}
	}
	resp, err := b.brokerClient.Query(ctx, q)
	if err != nil {
		return nil, err
	}
	if !resp.IsSuccess() {
		return nil, formatBrokerAPIError("POST /query", resp.StatusCode, resp.APIError)
	}
	if resp.Data.Data.View != query.QueryViewSessions {
		return nil, nil
	}
	return resp.Data.Data.Sessions, nil
}

func hasEligibleSession(rows []query.SessionQueryRow, sessionID string) bool {
	for _, row := range rows {
		if row.SessionID.String() == sessionID && IsSessionEligibleForDrain(row) {
			return true
		}
	}
	return false
}

func formatBrokerAPIError(endpoint string, statusCode int, apiErr *protocol.ApiErrorResponse) error {
	if apiErr != nil && strings.TrimSpace(apiErr.Error) != "" {
		return fmt.Errorf("%s HTTP %d: %s", endpoint, statusCode, strings.TrimSpace(apiErr.Error))
	}
	return fmt.Errorf("%s HTTP %d", endpoint, statusCode)
}
