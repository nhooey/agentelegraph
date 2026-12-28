package alerts_test

import (
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

func mustSID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func mustMID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func TestUnreadAndAckAlertMetaRoundTrip(t *testing.T) {
	idle := core.RecipientStatusIdle
	unread := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: mustMID(t, 42),
		OriginalToSession: mustSID(t, "peer-b"),
		DeliveryState:     core.DeliveryStatePending,
		RecipientStatus:   &idle,
		WaitedSeconds:     180,
	}
	encoded := unread.ToMetadata()
	if !alerts.IsUnreadTimeoutAlertMetadata(encoded) || !alerts.IsBrokerAlertMetadata(encoded) {
		t.Fatalf("expected unread alert metadata classification, got %v", encoded)
	}
	if _, hasDeliveryState := encoded[alerts.AlertMetaDeliveryStateKey]; hasDeliveryState {
		t.Fatalf("local pending unread alert with recipient_status should omit delivery_state key")
	}
	parsed, ok := alerts.ParseUnreadTimeoutAlertMeta(encoded)
	if !ok {
		t.Fatalf("ParseUnreadTimeoutAlertMeta failed for %v", encoded)
	}
	if parsed.OriginalMessageID != unread.OriginalMessageID ||
		parsed.OriginalToSession != unread.OriginalToSession ||
		parsed.DeliveryState != core.DeliveryStatePending ||
		parsed.RecipientStatus == nil || *parsed.RecipientStatus != core.RecipientStatusIdle ||
		parsed.WaitedSeconds != 180 {
		t.Fatalf("round-trip mismatch: got %+v, want %+v", parsed, unread)
	}

	queued := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: mustMID(t, 99),
		OriginalToSession: mustSID(t, "worker@node-b"),
		DeliveryState:     core.DeliveryStateQueuedForPeer,
		RecipientStatus:   nil,
		WaitedSeconds:     65,
	}
	qEncoded := queued.ToMetadata()
	if qEncoded[alerts.AlertMetaDeliveryStateKey] != string(core.DeliveryStateQueuedForPeer) {
		t.Fatalf("expected delivery_state=queued_for_peer, got %v", qEncoded)
	}
	qParsed, ok := alerts.ParseUnreadTimeoutAlertMeta(qEncoded)
	if !ok || qParsed.RecipientStatus != nil || qParsed.DeliveryState != core.DeliveryStateQueuedForPeer {
		t.Fatalf("remote queued_for_peer round-trip failed: ok=%v got=%+v", ok, qParsed)
	}

	ackMeta := alerts.AckTimeoutAlertMeta{
		OriginalMessageID: mustMID(t, 77),
		OriginalToSession: mustSID(t, "worker"),
		AckState:          core.AckStateStarted,
		RecipientStatus:   &idle,
		WaitedSeconds:     120,
	}
	aEncoded := ackMeta.ToMetadata()
	if !alerts.IsAckTimeoutAlertMetadata(aEncoded) || !alerts.IsBrokerAlertMetadata(aEncoded) {
		t.Fatalf("expected ack alert metadata classification, got %v", aEncoded)
	}
	aParsed, ok := alerts.ParseAckTimeoutAlertMeta(aEncoded)
	if !ok || aParsed.AckState != core.AckStateStarted || aParsed.WaitedSeconds != 120 {
		t.Fatalf("ack meta round-trip failed: ok=%v got=%+v", ok, aParsed)
	}
}

func TestRejectsForgedSendersAndReservedMetadata(t *testing.T) {
	brokerSID := mustSID(t, core.BrokerSystemSessionID)
	aliceSID := mustSID(t, "alice")
	idle := core.RecipientStatusIdle

	validMeta := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: mustMID(t, 1),
		OriginalToSession: mustSID(t, "bob"),
		DeliveryState:     core.DeliveryStatePending,
		RecipientStatus:   &idle,
		WaitedSeconds:     30,
	}.ToMetadata()

	// Non-system sender claiming alert metadata is NOT a broker alert and fails ValidateSystemAlert.
	forged := core.MessageRecord{
		ID:          mustMID(t, 2),
		FromSession: aliceSID,
		ToSession:   mustSID(t, "bob"),
		Body:        "forged",
		Metadata:    validMeta,
		Status:      core.PendingStatus(),
		CreatedAt:   mustTS(t, 1000),
		AckState:    core.AckStateUnacked,
	}
	if alerts.IsBrokerAlert(forged) || alerts.IsUnreadTimeoutAlert(forged) {
		t.Fatalf("forged non-system sender must not classify as broker alert")
	}
	if err := alerts.ValidateSystemAlert(forged); !core.HasErrorCode(err, core.ErrCodeInvalidSessionID) {
		t.Fatalf("expected ErrCodeInvalidSessionID for forged sender, got %v", err)
	}

	// User submission with _broker sender or agentelegraph.* metadata must be rejected.
	if err := alerts.ValidateUserSubmission(brokerSID, nil); !core.HasErrorCode(err, core.ErrCodeInvalidSessionID) {
		t.Fatalf("expected ErrCodeInvalidSessionID for _broker user submission, got %v", err)
	}
	if err := alerts.ValidateUserSubmission(aliceSID, validMeta); !core.HasErrorCode(err, core.ErrCodeInvalidMessageMetadata) {
		t.Fatalf("expected ErrCodeInvalidMessageMetadata for reserved agentelegraph.* key, got %v", err)
	}
	if err := alerts.ValidateUserSubmission(aliceSID, map[string]string{"priority": "high"}); err != nil {
		t.Fatalf("valid user metadata should succeed, got %v", err)
	}
}

func TestDecideUnreadAlertAndBuilders(t *testing.T) {
	aliceSID := mustSID(t, "alice")
	bobSID := mustSID(t, "bob")
	now := mustTS(t, 120_000)

	orig := core.MessageRecord{
		ID:          mustMID(t, 10),
		FromSession: aliceSID,
		ToSession:   bobSID,
		Body:        "ping",
		Status:      core.PendingStatus(),
		CreatedAt:   mustTS(t, 60_000),
		AckState:    core.AckStateUnacked,
	}

	// Unregistered sender -> suppressed.
	if d := alerts.DecideUnreadAlert(orig, nil, false, now, 300); d.Enqueue || d.SuppressionReason != alerts.SuppressionSenderUnregistered {
		t.Fatalf("expected SuppressionSenderUnregistered, got %+v", d)
	}

	// Send-only sender -> suppressed.
	sendOnly := &core.SessionRecord{
		SessionID:  aliceSID,
		Mode:       core.RegisterModeSendOnly,
		LastSeenAt: now,
	}
	if d := alerts.DecideUnreadAlert(orig, sendOnly, false, now, 300); d.Enqueue || d.SuppressionReason != alerts.SuppressionSenderSendOnly {
		t.Fatalf("expected SuppressionSenderSendOnly, got %+v", d)
	}

	// Stale sender without listener -> suppressed.
	stale := &core.SessionRecord{
		SessionID:  aliceSID,
		Mode:       core.RegisterModeListen,
		LastSeenAt: mustTS(t, 1_000),
	}
	if d := alerts.DecideUnreadAlert(orig, stale, false, now, 30); d.Enqueue || d.SuppressionReason != alerts.SuppressionSenderInactive {
		t.Fatalf("expected SuppressionSenderInactive, got %+v", d)
	}

	// Active listener upgrades stale session -> enqueue.
	if d := alerts.DecideUnreadAlert(orig, stale, true, now, 30); !d.Enqueue {
		t.Fatalf("expected Enqueue with active listener, got %+v", d)
	}

	// Build unread alert input and verify anti-loop invariants.
	idle := core.RecipientStatusIdle
	input, err := alerts.AlertSweepUnreadTimeout.BuildInput(orig, &idle, now)
	if err != nil {
		t.Fatalf("BuildInput(UnreadTimeout): %v", err)
	}
	if input.FromSession.String() != core.BrokerSystemSessionID ||
		input.ToSession != aliceSID ||
		input.RequireAck ||
		input.UnreadAlertAt != nil ||
		input.IdempotencyKey != nil {
		t.Fatalf("unexpected unread alert input: %+v", input)
	}
	if input.Body != `Unread after 1m: message #10 to "bob" is still pending (recipient status: idle).` {
		t.Fatalf("unexpected unread alert body: %q", input.Body)
	}

	// Synthetic alert itself must be suppressed (anti-loop).
	synthRecord := core.MessageRecord{
		ID:          mustMID(t, 11),
		FromSession: input.FromSession,
		ToSession:   input.ToSession,
		Body:        input.Body,
		Metadata:    input.Metadata,
		Status:      core.PendingStatus(),
		CreatedAt:   now,
		AckState:    core.AckStateUnacked,
	}
	if err := alerts.ValidateSystemAlert(synthRecord); err != nil {
		t.Fatalf("ValidateSystemAlert failed: %v", err)
	}
	if d := alerts.DecideUnreadAlert(synthRecord, stale, true, now, 30); d.Enqueue || d.SuppressionReason != alerts.SuppressionSyntheticAlert {
		t.Fatalf("expected SuppressionSyntheticAlert for anti-loop, got %+v", d)
	}

	// Build ack timeout alert input.
	deliveredAt := mustTS(t, 70_000)
	ackUpdated := mustTS(t, 75_000)
	origAck := core.MessageRecord{
		ID:             mustMID(t, 12),
		FromSession:    aliceSID,
		ToSession:      mustSID(t, "worker@node-b"),
		Body:           "work",
		Status:         core.DeliveredStatus(deliveredAt),
		CreatedAt:      mustTS(t, 60_000),
		AckState:       core.AckStateStarted,
		AckUpdatedAtMs: &ackUpdated,
	}
	ackInput, err := alerts.AlertSweepAckExpiry.BuildInput(origAck, nil, now)
	if err != nil {
		t.Fatalf("BuildInput(AckExpiry): %v", err)
	}
	if ackInput.Body != `Ack lease expired after 45s: message #12 to "worker@node-b" is still started on peer node-b.` {
		t.Fatalf("unexpected ack alert body: %q", ackInput.Body)
	}
}

func TestUnreadAlertDeadlineAndCountdown(t *testing.T) {
	now := mustTS(t, 10_000)
	zero := uint64(0)
	thirty := uint64(30)

	if d := alerts.ResolveUnreadAlertDeadline(&zero, 60, now); d != nil {
		t.Fatalf("explicit 0 should disable unread alert, got %v", d)
	}
	if d := alerts.ResolveUnreadAlertDeadline(nil, 0, now); d != nil {
		t.Fatalf("default 0 should disable unread alert, got %v", d)
	}
	d := alerts.ResolveUnreadAlertDeadline(&thirty, 60, now)
	if d == nil || d.Int64() != 40_000 {
		t.Fatalf("expected deadline 40_000, got %v", d)
	}

	// Sub-second remaining rounds up to 1s; at deadline -> 0s; once sent -> nil.
	at39_500 := mustTS(t, 39_500)
	rem := alerts.ComputeUnreadAlertInSeconds(d, nil, at39_500)
	if rem == nil || *rem != 1 {
		t.Fatalf("expected 1s remaining at 39_500ms, got %v", rem)
	}
	at40_000 := mustTS(t, 40_000)
	remDue := alerts.ComputeUnreadAlertInSeconds(d, nil, at40_000)
	if remDue == nil || *remDue != 0 {
		t.Fatalf("expected 0s remaining at 40_000ms, got %v", remDue)
	}
	if sent := alerts.ComputeUnreadAlertInSeconds(d, &at40_000, at40_000); sent != nil {
		t.Fatalf("expected nil once unread_alert_sent_at is set, got %v", *sent)
	}
}
