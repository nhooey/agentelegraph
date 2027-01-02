package core_test

import (
	"bytes"
	"encoding/json"
	"reflect"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
)

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func mustSecret(t *testing.T, raw string) core.SessionSecret {
	t.Helper()
	s, err := core.ParseSessionSecret(raw)
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	return s
}

func mustVendor(t *testing.T, raw string) core.ClientVendor {
	t.Helper()
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func TestBrokerStateRegisterSendDrainAckRevokeAndImmutability(t *testing.T) {
	s0 := core.NewBrokerState()
	t1 := mustTS(t, 1_000)
	t2 := mustTS(t, 2_000)
	t3 := mustTS(t, 3_000)

	hank := mustSID(t, "hank")
	agnes := mustSID(t, "agnes")
	hankSecret := mustSecret(t, "secret-hank-1")
	agnesSecret := mustSecret(t, "secret-agnes-1")

	s1, regHank, err := s0.Register(core.RegisterInput{
		SessionID:         hank,
		Vendor:            mustVendor(t, "claude"),
		Workspace:         "/repo/app",
		GeneratedSecret:   hankSecret,
		SessionTTLSeconds: 60,
		Now:               t1,
	})
	if err != nil {
		t.Fatalf("Register hank: %v", err)
	}
	if len(s0.Sessions) != 0 {
		t.Fatalf("Register mutated caller BrokerState")
	}
	if !regHank.Created || regHank.Session.Vendor.String() != "claude-code" {
		t.Fatalf("unexpected register outcome: %+v", regHank)
	}

	s2, _, err := s1.Register(core.RegisterInput{
		SessionID:         agnes,
		Vendor:            mustVendor(t, "agy"),
		Workspace:         "/repo/app",
		GeneratedSecret:   agnesSecret,
		SessionTTLSeconds: 60,
		Now:               t1,
	})
	if err != nil {
		t.Fatalf("Register agnes: %v", err)
	}

	// Unauthorized re-register of active session without secret fails.
	if _, _, err := s2.Register(core.RegisterInput{
		SessionID:         hank,
		Vendor:            mustVendor(t, "claude"),
		Workspace:         "/repo/app",
		GeneratedSecret:   mustSecret(t, "hijack-secret"),
		SessionTTLSeconds: 60,
		Now:               t2,
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession, got %v", err)
	}

	// Send with idempotency key and require_ack.
	idemKey, _ := core.ParseIdempotencyKey("req-1")
	ackTimeout := uint64(30)
	thread := "deploy"
	s3, sent1, err := s2.SendMessage(core.SendMessageInput{
		FromSession:       hank,
		ToSession:         agnes,
		ThreadID:          &thread,
		IdempotencyKey:    &idemKey,
		Body:              "please deploy",
		RequireAck:        true,
		AckTimeoutSeconds: &ackTimeout,
		Now:               t2,
	})
	if err != nil {
		t.Fatalf("SendMessage: %v", err)
	}
	if sent1.Deduplicated || sent1.Message.ID.Int64() != 1 {
		t.Fatalf("unexpected SendMessage outcome: %+v", sent1)
	}
	if len(s2.Messages) != 0 {
		t.Fatalf("SendMessage mutated caller BrokerState")
	}

	// Identical idempotent retry deduplicates cleanly.
	s3Dup, dupOut, err := s3.SendMessage(core.SendMessageInput{
		FromSession:       hank,
		ToSession:         agnes,
		ThreadID:          &thread,
		IdempotencyKey:    &idemKey,
		Body:              "please deploy",
		RequireAck:        true,
		AckTimeoutSeconds: &ackTimeout,
		Now:               t2,
	})
	if err != nil || !dupOut.Deduplicated || dupOut.Message.ID != sent1.Message.ID {
		t.Fatalf("expected idempotent dedup, got err=%v out=%+v", err, dupOut)
	}

	// Conflicting idempotency key fails.
	if _, _, err := s3Dup.SendMessage(core.SendMessageInput{
		FromSession:       hank,
		ToSession:         agnes,
		ThreadID:          &thread,
		IdempotencyKey:    &idemKey,
		Body:              "different body",
		RequireAck:        true,
		AckTimeoutSeconds: &ackTimeout,
		Now:               t2,
	}); !core.HasErrorCode(err, core.ErrCodeIdempotencyConflict) {
		t.Fatalf("expected IdempotencyConflict, got %v", err)
	}

	// DrainUnread delivers message and computes ack deadline.
	s4, drained := s3.DrainUnread(agnes, t3, core.DisabledRedeliveryPolicy())
	if len(drained.Delivered) != 1 || drained.Delivered[0].DeliveryAttempts != 1 || drained.Delivered[0].AckDeadlineAtMs == nil {
		t.Fatalf("unexpected DrainUnread outcome: %+v", drained)
	}
	if drained.Delivered[0].AckDeadlineAtMs.Int64() != t3.Int64()+30_000 {
		t.Fatalf("unexpected ack deadline: %d", drained.Delivered[0].AckDeadlineAtMs.Int64())
	}

	// Revoking an already-delivered message fails.
	if _, _, err := s4.RevokeMessage(hank, sent1.Message.ID, t3); !core.HasErrorCode(err, core.ErrCodeMessageNotRevocable) {
		t.Fatalf("expected MessageNotRevocable, got %v", err)
	}

	// Non-recipient cannot ack.
	if _, _, err := s4.AckMessage(core.AckMessageInput{
		CallerSession: hank,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusAccepted,
		Now:           t3,
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedAck) {
		t.Fatalf("expected UnauthorizedAck, got %v", err)
	}

	// Recipient acks accepted -> started -> finished, then further ack fails.
	note := "working on it"
	s5, ack1, err := s4.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusStarted,
		Note:          &note,
		Now:           mustTS(t, 4_000),
	})
	if err != nil || ack1.Message.AckState != core.AckStateStarted {
		t.Fatalf("unexpected AckMessage(started): err=%v out=%+v", err, ack1)
	}

	// Opt-in redelivery MUST NOT requeue a `started` message even after deadline expires!
	tExpired := mustTS(t, 100_000)
	_, redrain := s5.DrainUnread(agnes, tExpired, core.EnabledRedeliveryPolicy(3))
	if len(redrain.Delivered) != 0 {
		t.Fatalf("started message must never be auto-requeued on ack timeout")
	}

	s6, ackFin, err := s5.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusFinished,
		Now:           mustTS(t, 5_000),
	})
	if err != nil || ackFin.Message.AckState != core.AckStateFinished || ackFin.Message.AckDeadlineAtMs != nil {
		t.Fatalf("unexpected AckMessage(finished): err=%v out=%+v", err, ackFin)
	}
	if _, _, err := s6.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusFailed,
		Now:           mustTS(t, 6_000),
	}); !core.HasErrorCode(err, core.ErrCodeInvalidAckTransition) {
		t.Fatalf("expected InvalidAckTransition after terminal ack, got %v", err)
	}

	// Pending message can be revoked cleanly by sender.
	s7, sent2, err := s6.SendMessage(core.SendMessageInput{
		FromSession: hank,
		ToSession:   agnes,
		Body:        "cancel me",
		Now:         mustTS(t, 7_000),
	})
	if err != nil {
		t.Fatalf("SendMessage 2: %v", err)
	}
	s8, revOut, err := s7.RevokeMessage(hank, sent2.Message.ID, mustTS(t, 8_000))
	if err != nil || !revOut.Message.Status.IsRevoked() {
		t.Fatalf("unexpected RevokeMessage: err=%v out=%+v", err, revOut)
	}
	if len(s8.ListSessions(mustTS(t, 8_000), 60)) != 2 {
		t.Fatalf("expected 2 active sessions")
	}
}

func TestParseClientVendorCanonicalAliases(t *testing.T) {
	cases := []struct {
		raw  string
		want string
	}{
		{"antigravity", "antigravity"},
		{"antigravity-cli", "antigravity"},
		{"AGY", "antigravity"},
		{"claude", "claude-code"},
		{"claude-code", "claude-code"},
		{"claude_code", "claude-code"},
		{"ClaudeCode", "claude-code"},
		{"codex", "codex"},
		{"codex-cli", "codex"},
		{"grok", "grok"},
		{"grok-cli", "grok"},
		{"grok-build", "grok"},
		{"xai", "grok"},
		{"opencode", "opencode"},
		{"  open-code  ", "opencode"},
		{"custom-agent", "custom-agent"},
	}

	for _, tc := range cases {
		got, err := core.ParseClientVendor(tc.raw)
		if err != nil {
			t.Fatalf("ParseClientVendor(%q): %v", tc.raw, err)
		}
		if got.String() != tc.want {
			t.Fatalf("ParseClientVendor(%q) = %q, want %q", tc.raw, got.String(), tc.want)
		}
	}

	if _, err := core.ParseClientVendor("   "); !core.HasErrorCode(err, core.ErrCodeInvalidVendor) {
		t.Fatalf("expected ErrCodeInvalidVendor for blank vendor, got %v", err)
	}
}

func TestMessageRecordV1CanonicalJSONCompatibility(t *testing.T) {
	id, _ := core.NewMessageId(42)
	originMsgID, _ := core.NewMessageId(7)
	from := mustSID(t, "alice")
	to := mustSID(t, "bob@node-b")
	thread := "deploy-v1"
	idem, _ := core.ParseIdempotencyKey("idem-42")
	createdAt := mustTS(t, 1_700_000_000_000)
	deliveredAt := mustTS(t, 1_700_000_001_000)
	ackUpdatedAt := mustTS(t, 1_700_000_002_000)
	ackNote := "working"
	ackTimeout := uint64(60)
	ackDeadline := mustTS(t, 1_700_000_062_000)
	unreadAlertAt := mustTS(t, 1_700_000_000_500)
	unreadAlertSentAt := mustTS(t, 1_700_000_000_600)
	ackExpiryAlertSentAt := mustTS(t, 1_700_000_070_000)
	unreadSurfacedAt := mustTS(t, 1_700_000_000_700)
	unreadResolvedNotifiedAt := mustTS(t, 1_700_000_003_000)
	originNode, _ := core.ParseNodeId("node-a")
	envID, _ := core.ParseEnvelopeId("01960000-0000-7000-8000-000000000042")

	full := core.MessageRecord{
		ID:                       id,
		FromSession:              from,
		ToSession:                to,
		ThreadID:                 &thread,
		IdempotencyKey:           &idem,
		Body:                     "hello canonical v1",
		Metadata:                 map[string]string{"a": "1", "z": "9"},
		Status:                   core.DeliveredStatus(deliveredAt),
		CreatedAt:                createdAt,
		AckState:                 core.AckStateStarted,
		AckUpdatedAtMs:           &ackUpdatedAt,
		AckNote:                  &ackNote,
		RequireAck:               true,
		AckTimeoutSeconds:        &ackTimeout,
		AckDeadlineAtMs:          &ackDeadline,
		DeliveryAttempts:         2,
		AckExpired:               true,
		UnreadAlertAt:            &unreadAlertAt,
		UnreadAlertSentAt:        &unreadAlertSentAt,
		AckExpiryAlertSentAt:     &ackExpiryAlertSentAt,
		UnreadSurfacedAt:         &unreadSurfacedAt,
		UnreadResolvedNotifiedAt: &unreadResolvedNotifiedAt,
		OriginNode:               &originNode,
		OriginMessageID:          &originMsgID,
		EnvelopeID:               &envID,
	}

	const wantFullJSON = `{"id":42,"from_session":"alice","to_session":"bob@node-b","thread_id":"deploy-v1","idempotency_key":"idem-42","body":"hello canonical v1","metadata":{"a":"1","z":"9"},"delivery_state":"delivered","delivered_at_ms":1700000001000,"created_at_ms":1700000000000,"ack_state":"started","ack_updated_at_ms":1700000002000,"ack_note":"working","require_ack":true,"ack_timeout_seconds":60,"ack_deadline_at_ms":1700000062000,"delivery_attempts":2,"ack_expired":true,"unread_alert_at_ms":1700000000500,"unread_alert_sent_at_ms":1700000000600,"ack_expiry_alert_sent_at_ms":1700000070000,"unread_surfaced_at_ms":1700000000700,"unread_resolved_notified_at_ms":1700000003000,"origin_node":"node-a","origin_message_id":7,"envelope_id":"01960000-0000-7000-8000-000000000042"}`

	encoded, err := core.MarshalMessageRecordV1(full)
	if err != nil {
		t.Fatalf("MarshalMessageRecordV1(full): %v", err)
	}
	if string(encoded) != wantFullJSON {
		t.Fatalf("canonical v1 JSON drifted:\n got: %s\nwant: %s", encoded, wantFullJSON)
	}

	decoded, err := core.UnmarshalMessageRecordV1([]byte(wantFullJSON))
	if err != nil {
		t.Fatalf("UnmarshalMessageRecordV1(full): %v", err)
	}
	if !reflect.DeepEqual(decoded, full) {
		t.Fatalf("decoded v1 MessageRecord mismatch:\n got: %#v\nwant: %#v", decoded, full)
	}

	// Minimal pending record omits optional keys and decodes with non-nil empty Metadata.
	minID, _ := core.NewMessageId(1)
	minimal := core.MessageRecord{
		ID:          minID,
		FromSession: mustSID(t, "alice"),
		ToSession:   mustSID(t, "bob"),
		Body:        "ping",
		Metadata:    map[string]string{},
		Status:      core.PendingStatus(),
		CreatedAt:   mustTS(t, 5_000),
		AckState:    core.AckStateUnacked,
	}
	const wantMinimalJSON = `{"id":1,"from_session":"alice","to_session":"bob","body":"ping","delivery_state":"pending","created_at_ms":5000,"ack_state":"unacked","require_ack":false,"delivery_attempts":0,"ack_expired":false}`
	minEncoded, err := core.MarshalMessageRecordV1(minimal)
	if err != nil {
		t.Fatalf("MarshalMessageRecordV1(minimal): %v", err)
	}
	if string(minEncoded) != wantMinimalJSON {
		t.Fatalf("minimal v1 JSON drifted:\n got: %s\nwant: %s", minEncoded, wantMinimalJSON)
	}
	minDecoded, err := core.UnmarshalMessageRecordV1([]byte(wantMinimalJSON))
	if err != nil {
		t.Fatalf("UnmarshalMessageRecordV1(minimal): %v", err)
	}
	if !reflect.DeepEqual(minDecoded, minimal) {
		t.Fatalf("decoded minimal v1 MessageRecord mismatch:\n got: %#v\nwant: %#v", minDecoded, minimal)
	}

	// Revoked record preserves revoked_at_ms and rejects mismatched state/timestamp parts.
	revokedAt := mustTS(t, 9_000)
	revoked := minimal
	revoked.Status = core.RevokedStatus(revokedAt)
	revRaw, err := core.MarshalMessageRecordV1(revoked)
	if err != nil {
		t.Fatalf("MarshalMessageRecordV1(revoked): %v", err)
	}
	if !bytes.Contains(revRaw, []byte(`"revoked_at_ms":9000`)) {
		t.Fatalf("expected revoked_at_ms in %s", revRaw)
	}
	revDecoded, err := core.UnmarshalMessageRecordV1(revRaw)
	if err != nil || !reflect.DeepEqual(revDecoded, revoked) {
		t.Fatalf("revoked round-trip failed: err=%v got=%#v", err, revDecoded)
	}

	// MessageRecordPayloadV1.Clone isolates pointers and metadata maps.
	p1 := core.NewMessageRecordPayloadV1(full)
	p2 := p1.Clone()
	*p2.ThreadID = "mutated"
	p2.Metadata["a"] = "mutated"
	*p2.DeliveredAtMs = 0
	if *p1.ThreadID != "deploy-v1" || p1.Metadata["a"] != "1" || *p1.DeliveredAtMs != 1_700_000_001_000 {
		t.Fatalf("MessageRecordPayloadV1.Clone aliased original: %+v", p1)
	}

	// Reject malformed persisted state/timestamp combinations.
	badJSON := `{"id":1,"from_session":"alice","to_session":"bob","body":"ping","delivery_state":"pending","delivered_at_ms":5001,"created_at_ms":5000,"ack_state":"unacked"}`
	if _, err := core.UnmarshalMessageRecordV1([]byte(badJSON)); err == nil {
		t.Fatal("expected error decoding pending record with delivered_at_ms")
	}
	// Wire JSON remains distinct from persistence v1 JSON.
	var wireObj map[string]any
	wireBytes, err := json.Marshal(minimal)
	if err != nil {
		t.Fatalf("json.Marshal(minimal): %v", err)
	}
	if err := json.Unmarshal(wireBytes, &wireObj); err != nil {
		t.Fatalf("unmarshal wireObj: %v", err)
	}
	if _, hasState := wireObj["state"]; !hasState {
		t.Fatalf("expected wire JSON to keep 'state' key, got %s", wireBytes)
	}
}
