// Package channels provides a transport-agnostic push-channel subscriber registry and
// driver dispatch supporting Claude Code MCP channels (`notifications/claude/channel`),
// reserved Antigravity MCP push channels (`notifications/antigravity/channel`), and
// non-blocking bounded local event-bridge subscribers.
package channels

import (
	"context"
	"log/slog"
	"maps"
	"sync"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
)

const (
	// ClaudeChannelMethod is the MCP notification method emitted to connected Claude Code channel peers.
	ClaudeChannelMethod = "notifications/claude/channel"

	// AntigravityChannelMethod is the reserved MCP notification method for future Antigravity native MCP push channels.
	AntigravityChannelMethod = "notifications/antigravity/channel"

	// ClaudeChannelCapability is the experimental MCP capability key advertised for Claude Code Channels.
	ClaudeChannelCapability = "claude/channel"
)

// AdvertisedMCPCapabilities returns the experimental MCP server capabilities advertised by agentelegraph.
func AdvertisedMCPCapabilities() map[string]map[string]any {
	return map[string]map[string]any{
		ClaudeChannelCapability: {},
	}
}

// MCPNotificationParams is the JSON payload carried by MCP push channel notifications.
type MCPNotificationParams struct {
	Content string         `json:"content"`
	Meta    map[string]any `json:"meta"`
}

// MCPNotification is a custom server-to-client MCP notification emitted over Streamable HTTP.
type MCPNotification struct {
	Method string                `json:"method"`
	Params MCPNotificationParams `json:"params"`
}

// MCPNotifier is the transport-agnostic interface implemented by MCP server peer connections
// (and test doubles) to deliver push channel notifications.
type MCPNotifier interface {
	SendNotification(ctx context.Context, notification MCPNotification) error
}

// MCPNotifierFunc adapts a function into an MCPNotifier.
type MCPNotifierFunc func(ctx context.Context, notification MCPNotification) error

// SendNotification calls f(ctx, notification).
func (f MCPNotifierFunc) SendNotification(ctx context.Context, notification MCPNotification) error {
	return f(ctx, notification)
}

// PushEvent is a structured event delivered to LocalEventBridge subscribers.
type PushEvent struct {
	Message          core.MessageRecord
	FormattedContent string
}

// PushDriverKind identifies which transport driver owns a session's push subscription.
type PushDriverKind string

const (
	DriverClaudeMcpChannel      PushDriverKind = "claude_mcp_channel"
	DriverAntigravityMcpChannel PushDriverKind = "antigravity_mcp_channel"
	DriverLocalEventBridge      PushDriverKind = "local_event_bridge"
)

// LocalEventBridge is a bounded, non-blocking in-process push event subscriber channel.
// Slow consumers never block broker send/sweep paths; closed bridges trigger clean eviction.
type LocalEventBridge struct {
	mu     sync.RWMutex
	closed bool
	ch     chan PushEvent
}

// NewLocalEventBridge creates a LocalEventBridge with the specified buffer size (minimum 1).
func NewLocalEventBridge(buffer int) *LocalEventBridge {
	if buffer < 1 {
		buffer = 1
	}
	return &LocalEventBridge{
		ch: make(chan PushEvent, buffer),
	}
}

// Events returns the read-only event stream channel for consumers.
func (b *LocalEventBridge) Events() <-chan PushEvent {
	return b.ch
}

// TrySend attempts to enqueue event without blocking.
// Returns (true, false) if enqueued, (false, true) if closed, or (false, false) if full.
func (b *LocalEventBridge) TrySend(event PushEvent) (pushed bool, closed bool) {
	b.mu.RLock()
	defer b.mu.RUnlock()
	if b.closed {
		return false, true
	}
	select {
	case b.ch <- event:
		return true, false
	default:
		return false, false
	}
}

// Close closes the bridge idempotently so future TrySend calls report closed and trigger unregister.
func (b *LocalEventBridge) Close() {
	b.mu.Lock()
	defer b.mu.Unlock()
	if !b.closed {
		b.closed = true
		close(b.ch)
	}
}

// PushDriver represents an active transport driver bound to a SessionId.
type PushDriver struct {
	kind     PushDriverKind
	notifier MCPNotifier
	bridge   *LocalEventBridge
}

// ClaudeMcpChannel constructs a PushDriver for Claude Code Streamable HTTP MCP channels.
func ClaudeMcpChannel(notifier MCPNotifier) PushDriver {
	return PushDriver{
		kind:     DriverClaudeMcpChannel,
		notifier: notifier,
	}
}

// AntigravityMcpChannel constructs a PushDriver for reserved Antigravity MCP push channels.
func AntigravityMcpChannel(notifier MCPNotifier) PushDriver {
	return PushDriver{
		kind:     DriverAntigravityMcpChannel,
		notifier: notifier,
	}
}

// LocalEventBridgeDriver constructs a PushDriver for a bounded non-blocking LocalEventBridge.
func LocalEventBridgeDriver(bridge *LocalEventBridge) PushDriver {
	return PushDriver{
		kind:   DriverLocalEventBridge,
		bridge: bridge,
	}
}

// Kind returns the PushDriverKind discriminant for this driver.
func (d PushDriver) Kind() PushDriverKind {
	return d.kind
}

// PushOutcomeKind classifies the result of PushChannelRegistry.PushMessage.
type PushOutcomeKind string

const (
	OutcomeNoSubscriber PushOutcomeKind = "no_subscriber"
	OutcomePushed       PushOutcomeKind = "pushed"
	OutcomeDisconnected PushOutcomeKind = "disconnected"
)

// PushOutcome is the outcome of attempting to push a queued message through PushChannelRegistry.
type PushOutcome struct {
	Kind   PushOutcomeKind
	Driver PushDriverKind
}

// NoSubscriberOutcome returns a PushOutcome indicating no live push subscriber accepted the message.
func NoSubscriberOutcome() PushOutcome {
	return PushOutcome{Kind: OutcomeNoSubscriber}
}

// PushedOutcome returns a PushOutcome indicating driver accepted the pushed message.
func PushedOutcome(driver PushDriverKind) PushOutcome {
	return PushOutcome{Kind: OutcomePushed, Driver: driver}
}

// DisconnectedOutcome returns a PushOutcome indicating the subscriber was disconnected and removed.
func DisconnectedOutcome() PushOutcome {
	return PushOutcome{Kind: OutcomeDisconnected}
}

// IsPushed reports whether a live subscriber accepted the pushed message.
func (o PushOutcome) IsPushed() bool {
	return o.Kind == OutcomePushed
}

// PushedViaClaudeChannel reports whether the message was pushed over Claude Code MCP Channels.
func (o PushOutcome) PushedViaClaudeChannel() bool {
	return o.Kind == OutcomePushed && o.Driver == DriverClaudeMcpChannel
}

type subscriberEntry struct {
	registrationID  uint64
	ownerMCPSession string
	hasOwner        bool
	driver          PushDriver
}

// PushChannelRegistry tracks live push subscribers across transport drivers keyed by SessionId.
// Monotonic registration IDs and owning Mcp-Session-Id tracking prevent TOCTOU eviction of
// concurrent replacement peers.
type PushChannelRegistry struct {
	mu                 sync.Mutex
	subscribers        map[core.SessionId]subscriberEntry
	nextRegistrationID uint64
	displayFormat      display.DisplayFormat
}

// NewPushChannelRegistry constructs a PushChannelRegistry formatted with fmtCfg.
func NewPushChannelRegistry(fmtCfg display.DisplayFormat) *PushChannelRegistry {
	return &PushChannelRegistry{
		subscribers:   make(map[core.SessionId]subscriberEntry),
		displayFormat: fmtCfg,
	}
}

// Register registers or replaces the active PushDriver for sessionID without an MCP session owner.
func (r *PushChannelRegistry) Register(sessionID core.SessionId, driver PushDriver) uint64 {
	return r.RegisterWithOwner(sessionID, nil, driver)
}

// RegisterWithOwner registers or replaces the active PushDriver for sessionID with an optional
// owning Mcp-Session-Id, returning the monotonic registration ID for this entry.
func (r *PushChannelRegistry) RegisterWithOwner(sessionID core.SessionId, ownerMCPSessionID *string, driver PushDriver) uint64 {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.nextRegistrationID++
	regID := r.nextRegistrationID
	entry := subscriberEntry{
		registrationID: regID,
		driver:         driver,
	}
	if ownerMCPSessionID != nil {
		entry.ownerMCPSession = *ownerMCPSessionID
		entry.hasOwner = true
	}
	r.subscribers[sessionID] = entry
	return regID
}

// RegisterClaudePeer registers a Claude Code MCP channel peer for sessionID.
func (r *PushChannelRegistry) RegisterClaudePeer(sessionID core.SessionId, notifier MCPNotifier) uint64 {
	return r.Register(sessionID, ClaudeMcpChannel(notifier))
}

// Unregister removes any active push driver for sessionID.
func (r *PushChannelRegistry) Unregister(sessionID core.SessionId) (PushDriver, bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	if !ok {
		return PushDriver{}, false
	}
	delete(r.subscribers, sessionID)
	return entry.driver, true
}

// UnregisterIfKind removes sessionID only if its active driver matches kind.
func (r *PushChannelRegistry) UnregisterIfKind(sessionID core.SessionId, kind PushDriverKind) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	if !ok || entry.driver.Kind() != kind {
		return false
	}
	delete(r.subscribers, sessionID)
	return true
}

// UnregisterIfRegistration removes sessionID only if its active entry matches registrationID.
func (r *PushChannelRegistry) UnregisterIfRegistration(sessionID core.SessionId, registrationID uint64) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	if !ok || entry.registrationID != registrationID {
		return false
	}
	delete(r.subscribers, sessionID)
	return true
}

// UnregisterByMCPSession removes sessionID only if its active entry is owned by mcpSessionID.
func (r *PushChannelRegistry) UnregisterByMCPSession(sessionID core.SessionId, mcpSessionID string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	if !ok || !entry.hasOwner || entry.ownerMCPSession != mcpSessionID {
		return false
	}
	delete(r.subscribers, sessionID)
	return true
}

// UnregisterByMCPSessionAndKind removes every active subscriber owned by mcpSessionID whose
// driver matches kind, returning the removed session IDs.
func (r *PushChannelRegistry) UnregisterByMCPSessionAndKind(mcpSessionID string, kind PushDriverKind) []core.SessionId {
	r.mu.Lock()
	defer r.mu.Unlock()
	var removed []core.SessionId
	for sid, entry := range r.subscribers {
		if entry.hasOwner && entry.ownerMCPSession == mcpSessionID && entry.driver.Kind() == kind {
			removed = append(removed, sid)
		}
	}
	for _, sid := range removed {
		delete(r.subscribers, sid)
	}
	return removed
}

// HasSubscriber reports whether sessionID has an active push subscriber on any driver.
func (r *PushChannelRegistry) HasSubscriber(sessionID core.SessionId) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	_, ok := r.subscribers[sessionID]
	return ok
}

// HasSubscriberForMCPSession reports whether sessionID has an active push subscriber owned by mcpSessionID.
func (r *PushChannelRegistry) HasSubscriberForMCPSession(sessionID core.SessionId, mcpSessionID string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	return ok && entry.hasOwner && entry.ownerMCPSession == mcpSessionID
}

// SubscriberDriver returns the active PushDriverKind registered for sessionID, if any.
func (r *PushChannelRegistry) SubscriberDriver(sessionID core.SessionId) (PushDriverKind, bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	entry, ok := r.subscribers[sessionID]
	if !ok {
		return "", false
	}
	return entry.driver.Kind(), true
}

// SubscriberCount returns the number of currently registered push subscribers.
func (r *PushChannelRegistry) SubscriberCount() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.subscribers)
}

// SubscriberSessionIDs returns a snapshot set of all session IDs registered on any push driver.
func (r *PushChannelRegistry) SubscriberSessionIDs() map[core.SessionId]struct{} {
	r.mu.Lock()
	defer r.mu.Unlock()
	out := make(map[core.SessionId]struct{}, len(r.subscribers))
	for sid := range r.subscribers {
		out[sid] = struct{}{}
	}
	return out
}

// PushMessage dispatches msg to msg.ToSession's active push driver, if any.
// Disconnected subscribers are unregistered by their exact monotonic registration ID on send
// failure so a concurrent replacement peer is never evicted.
func (r *PushChannelRegistry) PushMessage(ctx context.Context, msg core.MessageRecord) PushOutcome {
	r.mu.Lock()
	entry, ok := r.subscribers[msg.ToSession]
	fmtCfg := r.displayFormat
	r.mu.Unlock()
	if !ok {
		return NoSubscriberOutcome()
	}

	switch entry.driver.kind {
	case DriverClaudeMcpChannel:
		if entry.driver.notifier == nil {
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		notif := BuildMCPChannelNotification(ClaudeChannelMethod, msg, fmtCfg)
		if err := entry.driver.notifier.SendNotification(ctx, notif); err != nil {
			slog.Debug(
				"dropping disconnected push channel subscriber",
				"session_id", msg.ToSession.String(),
				"driver", string(DriverClaudeMcpChannel),
				"registration_id", entry.registrationID,
				"error", err,
			)
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		return PushedOutcome(DriverClaudeMcpChannel)

	case DriverAntigravityMcpChannel:
		if entry.driver.notifier == nil {
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		notif := BuildMCPChannelNotification(AntigravityChannelMethod, msg, fmtCfg)
		if err := entry.driver.notifier.SendNotification(ctx, notif); err != nil {
			slog.Debug(
				"dropping disconnected push channel subscriber",
				"session_id", msg.ToSession.String(),
				"driver", string(DriverAntigravityMcpChannel),
				"registration_id", entry.registrationID,
				"error", err,
			)
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		return PushedOutcome(DriverAntigravityMcpChannel)

	case DriverLocalEventBridge:
		if entry.driver.bridge == nil {
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		event := PushEvent{
			Message:          msg.Clone(),
			FormattedContent: FormatChannelContent(msg, fmtCfg),
		}
		pushed, closed := entry.driver.bridge.TrySend(event)
		if pushed {
			return PushedOutcome(DriverLocalEventBridge)
		}
		if closed {
			slog.Debug(
				"dropping disconnected local event-bridge subscriber",
				"session_id", msg.ToSession.String(),
				"driver", string(DriverLocalEventBridge),
				"registration_id", entry.registrationID,
			)
			r.UnregisterIfRegistration(msg.ToSession, entry.registrationID)
			return DisconnectedOutcome()
		}
		slog.Warn(
			"local event-bridge channel is full; skipping push notification (message remains durable)",
			"session_id", msg.ToSession.String(),
			"driver", string(DriverLocalEventBridge),
			"registration_id", entry.registrationID,
		)
		return NoSubscriberOutcome()

	default:
		return NoSubscriberOutcome()
	}
}

// FormatChannelContent formats msg for push channel delivery, routing synthetic broker alerts
// through the alert formatter and user messages through the plain inbound formatter.
func FormatChannelContent(msg core.MessageRecord, fmtCfg display.DisplayFormat) string {
	if alerts.IsBrokerAlert(msg) {
		return display.FormatBrokerAlertWithStyle(msg, fmtCfg, display.PlainTarget(), nil)
	}
	return display.FormatInboundPlainWithStyle(msg, fmtCfg)
}

// BuildMCPChannelNotification builds an MCP channel notification for method and msg using fmtCfg.
// Trusted envelope fields always overwrite any conflicting user metadata keys, and thread_id is
// omitted when msg.ThreadID is nil.
func BuildMCPChannelNotification(method string, msg core.MessageRecord, fmtCfg display.DisplayFormat) MCPNotification {
	meta := make(map[string]any, len(msg.Metadata)+5)
	for k, v := range msg.Metadata {
		meta[k] = v
	}
	meta["message_id"] = msg.ID.Int64()
	meta["from_session"] = msg.FromSession.String()
	meta["to_session"] = msg.ToSession.String()
	meta["created_at_ms"] = msg.CreatedAt.Int64()
	if msg.ThreadID != nil {
		meta["thread_id"] = *msg.ThreadID
	} else {
		delete(meta, "thread_id")
	}

	return MCPNotification{
		Method: method,
		Params: MCPNotificationParams{
			Content: FormatChannelContent(msg, fmtCfg),
			Meta:    maps.Clone(meta),
		},
	}
}

// BuildClaudeChannelNotification builds the notifications/claude/channel payload for msg using fmtCfg.
func BuildClaudeChannelNotification(msg core.MessageRecord, fmtCfg display.DisplayFormat) MCPNotification {
	return BuildMCPChannelNotification(ClaudeChannelMethod, msg, fmtCfg)
}
