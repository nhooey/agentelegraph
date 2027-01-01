package broker

import (
	"context"
	"log/slog"
	"maps"
	"sync"
	"sync/atomic"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

type unlockedArchiveIOStore interface {
	WithUnlockedArchiveIO(runUnlocked func(fn func() error) error) storage.BrokerStore
}

type stateFilteredMessageLister interface {
	ListMessagesByState(q core.MessageHistoryQuery, states []core.DeliveryState, includeArchive *bool) ([]core.MessageRecord, error)
}

// BrokerService coordinates storage, in-process wakeups, multi-driver push channels,
// argv-only wake_command execution, alert sweeps, and CloudEvents event dispatch.
type BrokerService struct {
	storeMu sync.Mutex
	store   storage.BrokerStore

	hub      *WakeupHub
	channels *channels.PushChannelRegistry

	sessionsConfig              config.SessionsConfig
	messagesConfig              config.MessagesConfig
	staticIdentities            map[core.SessionId]ResolvedStaticIdentity
	identityRoles               core.RoleBindings
	policy                      core.PolicyConfig
	display                     display.DisplayFormat
	clock                       Clock
	antigravityUserMarkdownSafe bool

	eventDispatcher eventlog.EventDispatcher
	eventBuilder    *eventlog.Builder

	localNode  *core.NodeId
	fedMu      sync.RWMutex
	federation FederationTransport

	mcpToolsListedCount atomic.Uint64

	shutdownCtx    context.Context
	shutdownCancel context.CancelFunc
	shuttingDown   atomic.Bool

	wakeRunner *WakeRunner
}

type brokerWakeProbe struct {
	broker *BrokerService
}

func (p *brokerWakeProbe) HasPendingMessages(_ context.Context, sessionID core.SessionId) bool {
	now, err := p.broker.clock.NowMs()
	if err != nil {
		return false
	}
	sidStr := sessionID.String()
	limit := query.MaxQueryLimit
	includeBody := false
	pendingQuery := query.Query{
		View: query.QueryViewMessages,
		Messages: &query.MessageFilter{
			ToSession: &sidStr,
			State:     []core.DeliveryState{core.DeliveryStatePending},
		},
		Limit:       &limit,
		IncludeBody: &includeBody,
	}
	ctx := query.NewStorageQueryContext(now, p.broker.sessionsConfig.TTLSeconds)

	p.broker.storeMu.Lock()
	resp, err := p.broker.store.Query(pendingQuery, ctx)
	p.broker.storeMu.Unlock()
	if err != nil || resp.View != query.QueryViewMessages {
		return false
	}
	for _, row := range resp.Messages {
		if row.ToSession == sessionID && row.FromSession.String() != core.BrokerSystemSessionID {
			return true
		}
	}
	return false
}

func (p *brokerWakeProbe) HasActiveListener(sessionID core.SessionId) bool {
	return p.broker.HasActiveListener(sessionID)
}

func (p *brokerWakeProbe) NowMs() (core.TimestampMs, bool) {
	now, err := p.broker.clock.NowMs()
	if err != nil {
		return core.TimestampMs{}, false
	}
	return now, true
}

// NewBrokerService constructs a BrokerService backed by store and configured via opts.
func NewBrokerService(store storage.BrokerStore, opts BrokerOptions) *BrokerService {
	if opts.Clock == nil {
		opts.Clock = SystemClock{}
	}
	if opts.SessionsConfig.TTLSeconds == 0 {
		opts.SessionsConfig.TTLSeconds = 300
	}
	if opts.MessagesConfig.DefaultAckTimeoutSeconds == 0 {
		opts.MessagesConfig.DefaultAckTimeoutSeconds = 60
	}
	if opts.MessagesConfig.MaxDeliveryAttempts == 0 {
		opts.MessagesConfig.MaxDeliveryAttempts = 3
	}
	if opts.MessagesConfig.UnreadAlertPollIntervalMs == 0 {
		opts.MessagesConfig.UnreadAlertPollIntervalMs = 1000
	}
	if opts.Display.RegisterPrefix == "" {
		opts.Display = display.DefaultDisplayFormat()
	}
	if opts.EventDispatcher == nil {
		opts.EventDispatcher = eventlog.NoopDispatcher{}
	}

	parentCtx := opts.ShutdownContext
	if parentCtx == nil {
		parentCtx = context.Background()
	}
	shutdownCtx, shutdownCancel := context.WithCancel(parentCtx)

	staticIDs := make(map[core.SessionId]ResolvedStaticIdentity, len(opts.StaticIdentities))
	maps.Copy(staticIDs, opts.StaticIdentities)

	roles := make(core.RoleBindings)
	allSecretEnvVars := make(map[string]struct{})
	for sid, id := range staticIDs {
		if len(id.Roles) > 0 {
			roleCopy := make(map[string]struct{}, len(id.Roles))
			maps.Copy(roleCopy, id.Roles)
			roles[sid] = roleCopy
		}
		if id.SecretEnv != nil && *id.SecretEnv != "" {
			allSecretEnvVars[*id.SecretEnv] = struct{}{}
		}
	}

	clk := opts.Clock
	eventBuilder := eventlog.NewBuilder(eventlog.BuilderOptions{
		NodeID:      opts.NodeID,
		IncludeBody: opts.EventLogIncludeBody,
		Now: func() time.Time {
			if ts, err := clk.NowMs(); err == nil {
				return time.UnixMilli(ts.Int64()).UTC()
			}
			return time.Now().UTC()
		},
	})

	var parsedLocalNode *core.NodeId
	if opts.NodeID != "" {
		if n, err := core.ParseNodeId(opts.NodeID); err == nil {
			parsedLocalNode = &n
		}
	}

	svc := &BrokerService{
		store:                       store,
		hub:                         NewWakeupHub(),
		channels:                    channels.NewPushChannelRegistry(opts.Display),
		sessionsConfig:              opts.SessionsConfig,
		messagesConfig:              opts.MessagesConfig,
		staticIdentities:            staticIDs,
		identityRoles:               roles,
		policy:                      opts.Policy,
		display:                     opts.Display,
		clock:                       clk,
		antigravityUserMarkdownSafe: opts.AntigravityUserMarkdownSafe,
		eventDispatcher:             opts.EventDispatcher,
		eventBuilder:                eventBuilder,
		localNode:                   parsedLocalNode,
		federation:                  opts.Federation,
		shutdownCtx:                 shutdownCtx,
		shutdownCancel:              shutdownCancel,
	}
	if unlockedStore, ok := store.(unlockedArchiveIOStore); ok {
		svc.store = unlockedStore.WithUnlockedArchiveIO(svc.runWithoutStoreLock)
	}
	svc.wakeRunner = NewWakeRunner(
		shutdownCtx,
		opts.WakeExecutor,
		opts.WakeEndpoint,
		allSecretEnvVars,
		&brokerWakeProbe{broker: svc},
	)
	return svc
}

// Clock returns the injectable Clock used by this BrokerService.
func (s *BrokerService) Clock() Clock {
	return s.clock
}

// PushChannels returns the PushChannelRegistry backing live push delivery.
func (s *BrokerService) PushChannels() *channels.PushChannelRegistry {
	return s.channels
}

// WakeupHub returns the WakeupHub coordinating parked wait and reply waiters.
func (s *BrokerService) WakeupHub() *WakeupHub {
	return s.hub
}

// WakeRunner returns the WakeRunner supervising per-identity wake_command execution.
func (s *BrokerService) WakeRunner() *WakeRunner {
	return s.wakeRunner
}

// DisplayFormat returns the effective DisplayFormat configured on this broker.
func (s *BrokerService) DisplayFormat() display.DisplayFormat {
	return s.display
}

// Policy returns the effective messaging PolicyConfig.
func (s *BrokerService) Policy() core.PolicyConfig {
	return s.policy
}

// MessagesConfig returns the effective MessagesConfig.
func (s *BrokerService) MessagesConfig() config.MessagesConfig {
	return s.messagesConfig
}

// SessionTTLSeconds returns the configured session liveness TTL in seconds.
func (s *BrokerService) SessionTTLSeconds() uint64 {
	return s.sessionsConfig.TTLSeconds
}

// RecordMCPToolsListed increments and returns the monotonic count of completed MCP tools/list calls.
func (s *BrokerService) RecordMCPToolsListed() uint64 {
	return s.mcpToolsListedCount.Add(1)
}

// MCPToolsListedCount returns the monotonic count of completed MCP tools/list calls.
func (s *BrokerService) MCPToolsListedCount() uint64 {
	return s.mcpToolsListedCount.Load()
}

// HasActiveListener reports whether sessionID has an active parked waiter or push subscriber.
func (s *BrokerService) HasActiveListener(sessionID core.SessionId) bool {
	return s.hub.HasActiveWaiter(sessionID) || s.channels.HasSubscriber(sessionID)
}

// ActiveListeners returns a snapshot set of all sessions with an active waiter or push subscriber.
func (s *BrokerService) ActiveListeners() map[core.SessionId]struct{} {
	listeners := s.hub.ActiveWaiterIDs()
	for sid := range s.channels.SubscriberSessionIDs() {
		listeners[sid] = struct{}{}
	}
	return listeners
}

func (s *BrokerService) runWithoutStoreLock(fn func() error) error {
	s.storeMu.Unlock()
	defer s.storeMu.Lock()
	return fn()
}

func (s *BrokerService) listPendingMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	s.storeMu.Lock()
	defer s.storeMu.Unlock()
	if lister, ok := s.store.(stateFilteredMessageLister); ok {
		return lister.ListMessagesByState(q, []core.DeliveryState{core.DeliveryStatePending}, nil)
	}
	return s.store.ListMessages(q)
}

func (s *BrokerService) redeliveryPolicy() core.RedeliveryPolicy {
	if s.messagesConfig.RedeliverOnAckTimeout {
		return core.EnabledRedeliveryPolicy(s.messagesConfig.MaxDeliveryAttempts)
	}
	return core.DisabledRedeliveryPolicy()
}

func (s *BrokerService) shouldEchoRenderedForVendor(vendor core.ClientVendor) bool {
	policy := s.display.ProgrammaticRender
	switch policy {
	case display.ProgrammaticRenderAlways:
		return false
	case display.ProgrammaticRenderNever:
		return true
	default:
		if h, ok := harness.Parse(vendor.String()); ok && h == harness.HarnessAntigravity && !s.antigravityUserMarkdownSafe {
			return true
		}
		return harness.DisplayCapabilityForVendor(vendor).ShouldEchoRendered(policy)
	}
}

func (s *BrokerService) echoRenderedFor(sessionID *core.SessionId) (bool, error) {
	policy := s.display.ProgrammaticRender
	switch policy {
	case display.ProgrammaticRenderAlways:
		return false, nil
	case display.ProgrammaticRenderNever:
		return true, nil
	}
	if sessionID == nil {
		return true, nil
	}
	s.storeMu.Lock()
	rec, err := s.store.GetSession(*sessionID)
	s.storeMu.Unlock()
	if err != nil {
		return false, wrapError(err)
	}
	if rec == nil {
		return true, nil
	}
	return s.shouldEchoRenderedForVendor(rec.Vendor), nil
}

func (s *BrokerService) emitEnvelope(ctx context.Context, env eventlog.Envelope, buildErr error) {
	if buildErr != nil {
		slog.Warn("failed to build event log envelope", "error", buildErr)
		return
	}
	if s.eventDispatcher == nil {
		return
	}
	if ctx == nil {
		ctx = context.Background()
	}
	if err := s.eventDispatcher.Dispatch(ctx, env); err != nil {
		slog.Warn("failed to dispatch event log envelope", "event_type", env.Type, "subject", env.Subject, "error", err)
	}
}

// HealthMetrics checks storage readiness and returns live session, pending message, and channel counts.
func (s *BrokerService) HealthMetrics() (HealthMetrics, error) {
	now, err := s.clock.NowMs()
	if err != nil {
		return HealthMetrics{}, wrapError(err)
	}
	ttl := s.sessionsConfig.TTLSeconds
	activeListeners := s.ActiveListeners()
	qctx := query.NewStorageQueryContext(now, ttl).WithActiveListeners(activeListeners)

	limit := query.MaxQueryLimit
	vendorGroup := query.SummaryGroupCountsByVendor
	vendorQuery := query.Query{
		View:    query.QueryViewSummary,
		GroupBy: &vendorGroup,
		Limit:   &limit,
	}
	stateGroup := query.SummaryGroupCountsByState
	pendingQuery := query.Query{
		View: query.QueryViewSummary,
		Messages: &query.MessageFilter{
			State: []core.DeliveryState{core.DeliveryStatePending},
		},
		GroupBy: &stateGroup,
	}

	s.storeMu.Lock()
	if err := s.store.HealthCheck(); err != nil {
		s.storeMu.Unlock()
		return HealthMetrics{}, wrapError(err)
	}
	vendorResp, err := s.store.Query(vendorQuery, qctx)
	if err != nil {
		s.storeMu.Unlock()
		return HealthMetrics{}, wrapError(err)
	}
	pendingResp, err := s.store.Query(pendingQuery, qctx)
	s.storeMu.Unlock()
	if err != nil {
		return HealthMetrics{}, wrapError(err)
	}

	activeSessions := 0
	for _, b := range vendorResp.Summary {
		activeSessions += b.Count
	}
	pendingMessages := 0
	for _, b := range pendingResp.Summary {
		if b.Key == string(core.DeliveryStatePending) {
			pendingMessages = b.Count
			break
		}
	}

	return HealthMetrics{
		ActiveSessions:      activeSessions,
		PendingMessages:     pendingMessages,
		ChannelSubscribers:  s.channels.SubscriberCount(),
		MCPToolsListedCount: s.MCPToolsListedCount(),
	}, nil
}

// PruneExpired prunes stale expired sessions from storage and emits SessionPruned events.
func (s *BrokerService) PruneExpired(ctx context.Context) (int, error) {
	now, err := s.clock.NowMs()
	if err != nil {
		return 0, wrapError(err)
	}
	ttl := s.sessionsConfig.TTLSeconds

	// Snapshot stale sessions before pruning so we can emit SessionPruned for actually-pruned rows.
	staleStatus := []core.RecipientStatus{core.RecipientStatusStale}
	limit := query.MaxQueryLimit
	staleQuery := query.Query{
		View: query.QueryViewSessions,
		Sessions: &query.SessionSelector{
			Status: staleStatus,
		},
		Limit: &limit,
	}
	qctx := query.NewStorageQueryContext(now, ttl)

	type pruneCandidate struct {
		sessionID    core.SessionId
		sessionEpoch uint64
		lastSeenAt   core.TimestampMs
	}

	s.storeMu.Lock()
	beforeResp, _ := s.store.Query(staleQuery, qctx)
	candidates := make([]pruneCandidate, 0, len(beforeResp.Sessions))
	for _, row := range beforeResp.Sessions {
		if rec, getErr := s.store.GetSession(row.SessionID); getErr == nil && rec != nil {
			candidates = append(candidates, pruneCandidate{
				sessionID:    row.SessionID,
				sessionEpoch: rec.SessionEpoch,
				lastSeenAt:   row.LastSeenAt,
			})
		}
	}
	prunedCount, err := s.store.PruneExpired(now, ttl)
	if err != nil {
		s.storeMu.Unlock()
		return 0, wrapError(err)
	}
	var prunedSessions []pruneCandidate
	if prunedCount > 0 && len(candidates) > 0 {
		for _, cand := range candidates {
			rec, getErr := s.store.GetSession(cand.sessionID)
			if getErr == nil && rec == nil {
				prunedSessions = append(prunedSessions, cand)
			}
		}
	}
	s.storeMu.Unlock()

	for _, cand := range prunedSessions {
		if cand.sessionEpoch < 1 {
			continue
		}
		env, buildErr := s.eventBuilder.SessionPruned(eventlog.SessionPrunedData{
			SessionID:    cand.sessionID.String(),
			SessionEpoch: cand.sessionEpoch,
			TTLSeconds:   ttl,
			IdleMs:       core.ElapsedMsSince(now, cand.lastSeenAt),
		})
		s.emitEnvelope(ctx, env, buildErr)
	}

	return prunedCount, nil
}

// MarkSessionExited marks sessionID cleanly exited in storage and emits SessionExited when updated.
func (s *BrokerService) MarkSessionExited(ctx context.Context, sessionID core.SessionId, reason string) (bool, error) {
	now, err := s.clock.NowMs()
	if err != nil {
		return false, wrapError(err)
	}
	if reason == "" {
		reason = "graceful"
	}

	s.storeMu.Lock()
	rec, err := s.store.GetSession(sessionID)
	if err != nil {
		s.storeMu.Unlock()
		return false, wrapError(err)
	}
	exited, err := s.store.MarkSessionExited(sessionID, now)
	s.storeMu.Unlock()
	if err != nil {
		return false, wrapError(err)
	}
	if exited && rec != nil && rec.SessionEpoch >= 1 {
		env, buildErr := s.eventBuilder.SessionExited(eventlog.SessionExitedData{
			SessionID:    sessionID.String(),
			SessionEpoch: rec.SessionEpoch,
			Reason:       reason,
		})
		s.emitEnvelope(ctx, env, buildErr)
	}
	return exited, nil
}

// --- MCP transport session persistence helpers ---

// LoadMCPSession loads persisted Streamable HTTP MCP transport session state.
func (s *BrokerService) LoadMCPSession(mcpSessionID string) (*storage.StoredMcpSession, error) {
	s.storeMu.Lock()
	res, err := s.store.LoadMcpSession(mcpSessionID)
	s.storeMu.Unlock()
	return res, wrapError(err)
}

// SaveMCPSession persists Streamable HTTP MCP transport session state.
func (s *BrokerService) SaveMCPSession(session storage.StoredMcpSession) error {
	s.storeMu.Lock()
	err := s.store.SaveMcpSession(session)
	s.storeMu.Unlock()
	return wrapError(err)
}

// SessionEpoch returns the active ownership epoch for sessionID if present.
func (s *BrokerService) SessionEpoch(sessionID core.SessionId) (uint64, bool, error) {
	s.storeMu.Lock()
	rec, err := s.store.GetSession(sessionID)
	s.storeMu.Unlock()
	if err != nil {
		return 0, false, wrapError(err)
	}
	if rec == nil {
		return 0, false, nil
	}
	return rec.SessionEpoch, true, nil
}

// BindMCPSession associates a persisted Mcp-Session-Id with its bound (SessionID, sessionEpoch).
func (s *BrokerService) BindMCPSession(mcpSessionID string, boundSessionID core.SessionId, sessionEpoch uint64) error {
	now, err := s.clock.NowMs()
	if err != nil {
		return wrapError(err)
	}
	s.storeMu.Lock()
	err = s.store.BindMcpSession(mcpSessionID, boundSessionID, sessionEpoch, now)
	s.storeMu.Unlock()
	return wrapError(err)
}

// DeleteMCPSession removes a persisted Mcp-Session-Id, cancelling only waiters/channels owned
// by mcpSessionID and marking the bound session exited if no live binding or listener remains.
func (s *BrokerService) DeleteMCPSession(ctx context.Context, mcpSessionID string) error {
	now, err := s.clock.NowMs()
	if err != nil {
		return wrapError(err)
	}
	var exitedSession *core.SessionRecord

	s.storeMu.Lock()
	stored, err := s.store.LoadMcpSession(mcpSessionID)
	if err != nil {
		s.storeMu.Unlock()
		return wrapError(err)
	}
	if err := s.store.DeleteMcpSession(mcpSessionID); err != nil {
		s.storeMu.Unlock()
		return wrapError(err)
	}
	if stored != nil && stored.BoundSessionID != nil {
		sid := *stored.BoundSessionID
		rec, getErr := s.store.GetSession(sid)
		if getErr != nil {
			s.storeMu.Unlock()
			return wrapError(getErr)
		}
		if rec != nil && rec.SessionEpoch == stored.SessionEpoch {
			s.channels.UnregisterByMCPSession(sid, mcpSessionID)
			s.hub.CancelWaiterIfOwner(sid, mcpSessionID)
			remaining, countErr := s.store.CountMcpSessionsForBinding(sid, stored.SessionEpoch)
			if countErr != nil {
				s.storeMu.Unlock()
				return wrapError(countErr)
			}
			if remaining == 0 && !s.HasActiveListener(sid) {
				exited, markErr := s.store.MarkSessionExited(sid, now)
				if markErr != nil {
					s.storeMu.Unlock()
					return wrapError(markErr)
				}
				if exited {
					cp := rec.Clone()
					exitedSession = &cp
				}
			}
		}
	}
	s.storeMu.Unlock()

	if exitedSession != nil && exitedSession.SessionEpoch >= 1 {
		env, buildErr := s.eventBuilder.SessionExited(eventlog.SessionExitedData{
			SessionID:    exitedSession.SessionID.String(),
			SessionEpoch: exitedSession.SessionEpoch,
			Reason:       "disconnected",
		})
		s.emitEnvelope(ctx, env, buildErr)
	}
	return nil
}

// ReregisterClaudeChannelIfSupported re-registers a ClaudeMcpChannel driver for (sessionID, boundEpoch)
// if the stored session still matches boundEpoch, is not exited, and supports Claude channels.
func (s *BrokerService) ReregisterClaudeChannelIfSupported(
	sessionID core.SessionId,
	boundEpoch uint64,
	mcpSessionID string,
	notifier channels.MCPNotifier,
) (bool, error) {
	s.storeMu.Lock()
	rec, err := s.store.GetSession(sessionID)
	s.storeMu.Unlock()
	if err != nil {
		return false, wrapError(err)
	}
	if rec != nil && rec.SessionEpoch == boundEpoch && rec.ExitedAt == nil && rec.SupportsClaudeChannel {
		owner := mcpSessionID
		s.channels.RegisterWithOwner(sessionID, &owner, channels.ClaudeMcpChannel(notifier))
		return true, nil
	}
	return false, nil
}

// UnregisterClaudeChannelByMCPSession removes any ClaudeMcpChannel subscriber owned by mcpSessionID.
func (s *BrokerService) UnregisterClaudeChannelByMCPSession(mcpSessionID string) []core.SessionId {
	return s.channels.UnregisterByMCPSessionAndKind(mcpSessionID, channels.DriverClaudeMcpChannel)
}

// PruneDetachedMCPSessions prunes detached mcp_sessions rows older than ttlSeconds relative to now.
func (s *BrokerService) PruneDetachedMCPSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	s.storeMu.Lock()
	n, err := s.store.PruneDetachedMcpSessions(now, ttlSeconds, maxDetached)
	s.storeMu.Unlock()
	return n, wrapError(err)
}
