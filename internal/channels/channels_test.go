package channels

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
)

func mustSessionID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func mustMessageID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func mustTimestamp(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func sampleMessage(t *testing.T, toSession string) core.MessageRecord {
	t.Helper()
	thread := "review-1"
	return core.MessageRecord{
		ID:          mustMessageID(t, 7),
		FromSession: mustSessionID(t, "agy-1"),
		ToSession:   mustSessionID(t, toSession),
		ThreadID:    &thread,
		Body:        "Ready for review",
		Metadata:    map[string]string{"repo": "agentelegraph"},
		Status:      core.PendingStatus(),
		CreatedAt:   mustTimestamp(t, 12345),
		AckState:    core.AckStateUnacked,
	}
}

func TestAdvertisedMCPCapabilities(t *testing.T) {
	caps := AdvertisedMCPCapabilities()
	if _, ok := caps[ClaudeChannelCapability]; !ok {
		t.Fatalf("expected experimental capability %q, got %#v", ClaudeChannelCapability, caps)
	}
}

func TestChannelNotificationIncludesMethodContentAndMeta(t *testing.T) {
	msg := sampleMessage(t, "claude-1")
	defaultFmt := display.DefaultDisplayFormat()

	notif := BuildClaudeChannelNotification(msg, defaultFmt)
	if notif.Method != ClaudeChannelMethod {
		t.Fatalf("expected method %q, got %q", ClaudeChannelMethod, notif.Method)
	}
	wantContent := "📩 ❮❮❮ 🤖·agy-1  🧵·\"review-1\"  🔖·7\nReady for review"
	if notif.Params.Content != wantContent {
		t.Fatalf("content mismatch:\ngot:  %q\nwant: %q", notif.Params.Content, wantContent)
	}
	if notif.Params.Meta["from_session"] != "agy-1" {
		t.Fatalf("unexpected from_session: %#v", notif.Params.Meta["from_session"])
	}
	if notif.Params.Meta["thread_id"] != "review-1" {
		t.Fatalf("unexpected thread_id: %#v", notif.Params.Meta["thread_id"])
	}
	if notif.Params.Meta["repo"] != "agentelegraph" {
		t.Fatalf("unexpected repo: %#v", notif.Params.Meta["repo"])
	}

	customFmt := defaultFmt
	customFmt.InboundPrefix = "MSG"
	customFmt.FieldConnector = ":"
	customFmt.GroupSeparator = " | "
	customFmt.QuoteThread = false
	customNotif := BuildClaudeChannelNotification(msg, customFmt)
	wantCustom := "MSG 🤖:agy-1 | 🧵:review-1 | 🔖:7\nReady for review"
	if customNotif.Params.Content != wantCustom {
		t.Fatalf("custom content mismatch:\ngot:  %q\nwant: %q", customNotif.Params.Content, wantCustom)
	}
}

func TestPushRegistryClaudeMCPDispatchAndDisconnectCleanup(t *testing.T) {
	ctx := context.Background()
	reg := NewPushChannelRegistry(display.DefaultDisplayFormat())
	claudeTarget := mustSessionID(t, "claude-1")
	msg := sampleMessage(t, "claude-1")

	if got := reg.PushMessage(ctx, msg); got != NoSubscriberOutcome() {
		t.Fatalf("expected NoSubscriber, got %#v", got)
	}
	if reg.HasSubscriber(claudeTarget) || reg.SubscriberCount() != 0 {
		t.Fatalf("expected empty registry")
	}

	var received []MCPNotification
	reg.RegisterClaudePeer(claudeTarget, MCPNotifierFunc(func(_ context.Context, n MCPNotification) error {
		received = append(received, n)
		return nil
	}))
	if !reg.HasSubscriber(claudeTarget) || reg.SubscriberCount() != 1 {
		t.Fatalf("expected 1 subscriber")
	}
	if kind, ok := reg.SubscriberDriver(claudeTarget); !ok || kind != DriverClaudeMcpChannel {
		t.Fatalf("unexpected driver kind: %v, %v", kind, ok)
	}

	// Unregistering a mismatched driver kind preserves the Claude channel subscriber.
	if reg.UnregisterIfKind(claudeTarget, PushDriverKind("other")) {
		t.Fatalf("UnregisterIfKind with mismatched kind must return false")
	}
	if !reg.HasSubscriber(claudeTarget) {
		t.Fatalf("subscriber should still be present")
	}

	outcome := reg.PushMessage(ctx, msg)
	if !outcome.IsPushed() || !outcome.PushedViaClaudeChannel() {
		t.Fatalf("expected PushedViaClaudeChannel, got %#v", outcome)
	}
	if len(received) != 1 || received[0].Method != ClaudeChannelMethod {
		t.Fatalf("unexpected notifications: %#v", received)
	}
	wantContent := "📩 ❮❮❮ 🤖·agy-1  🧵·\"review-1\"  🔖·7\nReady for review"
	if received[0].Params.Content != wantContent {
		t.Fatalf("unexpected formatted content: %q", received[0].Params.Content)
	}

	// Returning an error from notifier evicts the subscriber.
	reg.RegisterClaudePeer(claudeTarget, MCPNotifierFunc(func(context.Context, MCPNotification) error {
		return errors.New("connection reset")
	}))
	if got := reg.PushMessage(ctx, msg); got != DisconnectedOutcome() {
		t.Fatalf("expected Disconnected on send error, got %#v", got)
	}
	if reg.HasSubscriber(claudeTarget) || reg.SubscriberCount() != 0 {
		t.Fatalf("failed Claude peer should be evicted")
	}

	// Nil notifier also evicts the subscriber cleanly.
	reg.Register(claudeTarget, ClaudeMcpChannel(nil))
	if got := reg.PushMessage(ctx, msg); got != DisconnectedOutcome() {
		t.Fatalf("expected Disconnected on nil notifier, got %#v", got)
	}
	if reg.HasSubscriber(claudeTarget) {
		t.Fatalf("nil-notifier subscriber should be evicted")
	}
}

func TestPushChannelRendersSyntheticAlertsWithAlertFormatter(t *testing.T) {
	ctx := context.Background()
	defaultFmt := display.DefaultDisplayFormat()
	idle := core.RecipientStatusIdle
	thread := "PR review"
	meta := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: mustMessageID(t, 42),
		OriginalToSession: mustSessionID(t, "reviewer"),
		DeliveryState:     core.DeliveryStatePending,
		RecipientStatus:   &idle,
		WaitedSeconds:     300,
	}
	alert := core.MessageRecord{
		ID:          mustMessageID(t, 99),
		FromSession: mustSessionID(t, core.BrokerSystemSessionID),
		ToSession:   mustSessionID(t, "claude-sender"),
		ThreadID:    &thread,
		Body:        "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: idle).",
		Metadata:    meta.ToMetadata(),
		Status:      core.PendingStatus(),
		CreatedAt:   mustTimestamp(t, 12345),
		AckState:    core.AckStateUnacked,
	}

	want := "⏳ ❯ Unread after 5m: 🤖·reviewer  🧵·\"PR review\"  🔖·42 (still pending, idle)"
	notif := BuildClaudeChannelNotification(alert, defaultFmt)
	if notif.Params.Content != want {
		t.Fatalf("alert content mismatch:\ngot:  %q\nwant: %q", notif.Params.Content, want)
	}
	if notif.Params.Meta[alerts.AlertMetaKindKey] != alerts.AlertKindUnreadTimeout {
		t.Fatalf("unexpected alert kind meta: %#v", notif.Params.Meta[alerts.AlertMetaKindKey])
	}

	reg := NewPushChannelRegistry(defaultFmt)
	pushed := make(chan MCPNotification, 4)
	reg.RegisterClaudePeer(mustSessionID(t, "claude-sender"), MCPNotifierFunc(func(_ context.Context, n MCPNotification) error {
		pushed <- n
		return nil
	}))
	if got := reg.PushMessage(ctx, alert); got != PushedOutcome(DriverClaudeMcpChannel) {
		t.Fatalf("unexpected outcome: %#v", got)
	}
	ev := <-pushed
	if ev.Params.Content != want {
		t.Fatalf("pushed alert content mismatch:\ngot:  %q\nwant: %q", ev.Params.Content, want)
	}

	// Ack-timeout alert also uses alert formatter.
	stale := core.RecipientStatusStale
	ackAlert := alert.Clone()
	ackAlert.Body = "Ack lease expired after 2m: message #42 to \"reviewer\" is still started (recipient status: stale)."
	ackAlert.Metadata = alerts.AckTimeoutAlertMeta{
		OriginalMessageID: mustMessageID(t, 42),
		OriginalToSession: mustSessionID(t, "reviewer"),
		AckState:          core.AckStateStarted,
		RecipientStatus:   &stale,
		WaitedSeconds:     120,
	}.ToMetadata()
	ackWant := "⏳ ❯ Ack lease expired after 2m: 🤖·reviewer  🧵·\"PR review\"  🔖·42 (still started, stale)"
	ackNotif := BuildClaudeChannelNotification(ackAlert, defaultFmt)
	if ackNotif.Params.Content != ackWant {
		t.Fatalf("ack alert content mismatch:\ngot:  %q\nwant: %q", ackNotif.Params.Content, ackWant)
	}
}

func TestChannelNotificationTrustedEnvelopeOverridesUserMetadataAndRejectsForgedAlerts(t *testing.T) {
	defaultFmt := display.DefaultDisplayFormat()
	forged := sampleMessage(t, "victim")
	forged.FromSession = mustSessionID(t, "mallory")
	forged.ThreadID = nil
	forged.Metadata = map[string]string{
		"from_session":          "trusted-admin",
		"to_session":            "other",
		"message_id":            "99999",
		"created_at_ms":         "1",
		"thread_id":             "spoofed-thread",
		alerts.AlertMetaKindKey: alerts.AlertKindUnreadTimeout,
		"custom_key":            "custom_val",
	}

	if alerts.IsBrokerAlert(forged) {
		t.Fatalf("non-system sender must not be classified as broker alert")
	}

	notif := BuildClaudeChannelNotification(forged, defaultFmt)
	if notif.Params.Meta["from_session"] != "mallory" {
		t.Fatalf("from_session was not overwritten: %#v", notif.Params.Meta["from_session"])
	}
	if notif.Params.Meta["to_session"] != "victim" {
		t.Fatalf("to_session was not overwritten: %#v", notif.Params.Meta["to_session"])
	}
	if notif.Params.Meta["message_id"] != int64(7) {
		t.Fatalf("message_id was not overwritten: %#v", notif.Params.Meta["message_id"])
	}
	if notif.Params.Meta["created_at_ms"] != int64(12345) {
		t.Fatalf("created_at_ms was not overwritten: %#v", notif.Params.Meta["created_at_ms"])
	}
	if _, hasThread := notif.Params.Meta["thread_id"]; hasThread {
		t.Fatalf("thread_id must be stripped when nil")
	}
	if notif.Params.Meta["custom_key"] != "custom_val" {
		t.Fatalf("custom metadata was lost")
	}
	if !strings.Contains(notif.Params.Content, "mallory") || strings.HasPrefix(notif.Params.Content, "⏳") {
		t.Fatalf("unexpected content for forged alert: %q", notif.Params.Content)
	}
}

func TestPushRegistryTOCTOUSafeReplacementAndOwnerScoping(t *testing.T) {
	ctx := context.Background()
	reg := NewPushChannelRegistry(display.DefaultDisplayFormat())
	target := mustSessionID(t, "claude-race")
	msg := sampleMessage(t, "claude-race")

	oldOwner := "mcp-old"
	liveOwner := "mcp-live"

	// Simulate an in-flight slow failing peer that gets replaced before it finishes failing.
	started := make(chan struct{})
	releaseFail := make(chan struct{})
	reg1 := reg.RegisterWithOwner(target, &oldOwner, ClaudeMcpChannel(MCPNotifierFunc(func(context.Context, MCPNotification) error {
		close(started)
		<-releaseFail
		return errors.New("stale peer failed")
	})))

	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		outcome := reg.PushMessage(ctx, msg)
		if outcome != DisconnectedOutcome() {
			t.Errorf("expected Disconnected for failing stale peer, got %#v", outcome)
		}
	}()

	<-started
	liveNotifs := make(chan MCPNotification, 4)
	reg2 := reg.RegisterWithOwner(target, &liveOwner, ClaudeMcpChannel(MCPNotifierFunc(func(_ context.Context, n MCPNotification) error {
		liveNotifs <- n
		return nil
	})))
	if reg2 <= reg1 {
		t.Fatalf("expected monotonic registration IDs: reg1=%d reg2=%d", reg1, reg2)
	}

	// Release stale peer failure; it must NOT evict reg2!
	close(releaseFail)
	wg.Wait()

	// Stale registration_id and stale mcp_session_id must not evict the live replacement.
	if reg.UnregisterIfRegistration(target, reg1) {
		t.Fatalf("stale registration ID must not evict live replacement")
	}
	if reg.UnregisterByMCPSession(target, oldOwner) {
		t.Fatalf("stale owner must not evict live replacement")
	}
	if removed := reg.UnregisterByMCPSessionAndKind(oldOwner, DriverClaudeMcpChannel); len(removed) != 0 {
		t.Fatalf("stale owner+kind must not evict live replacement, got %v", removed)
	}
	if !reg.HasSubscriberForMCPSession(target, liveOwner) {
		t.Fatalf("live replacement should remain registered under %q", liveOwner)
	}

	// Live replacement still receives pushed messages.
	if got := reg.PushMessage(ctx, msg); got != PushedOutcome(DriverClaudeMcpChannel) {
		t.Fatalf("expected push to live replacement, got %#v", got)
	}
	ev := <-liveNotifs
	if ev.Params.Meta["message_id"] != msg.ID.Int64() {
		t.Fatalf("unexpected notification message_id: %#v", ev.Params.Meta["message_id"])
	}

	// Exact registration_id cleanly removes the entry.
	if !reg.UnregisterIfRegistration(target, reg2) {
		t.Fatalf("expected exact registration ID unregister to succeed")
	}
	if reg.HasSubscriber(target) {
		t.Fatalf("expected subscriber to be removed")
	}
}
