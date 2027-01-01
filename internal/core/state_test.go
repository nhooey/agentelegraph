package core_test

import (
	"fmt"
	"strings"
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

	s1, regHank, ev1, err := s0.Register(core.RegisterInput{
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
	if !regHank.Created || regHank.Session.Vendor.String() != "claude-code" || len(ev1) != 1 || ev1[0].Kind != core.EventSessionRegistered {
		t.Fatalf("unexpected register outcome: %+v, events: %+v", regHank, ev1)
	}
	if strings.Contains(fmt.Sprintf("%+v", ev1), "secret-hank-1") {
		t.Fatalf("DomainEvent leaked session secret")
	}

	s2, _, _, err := s1.Register(core.RegisterInput{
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
	if _, _, _, err := s2.Register(core.RegisterInput{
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
	s3, sent1, evSend, err := s2.SendMessage(core.SendMessageInput{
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
	if sent1.Deduplicated || sent1.Message.ID.Int64() != 1 || len(evSend) != 1 || evSend[0].Kind != core.EventMessageSent {
		t.Fatalf("unexpected SendMessage outcome: %+v, %+v", sent1, evSend)
	}
	if len(s2.Messages) != 0 {
		t.Fatalf("SendMessage mutated caller BrokerState")
	}

	// Identical idempotent retry deduplicates cleanly.
	s3Dup, dupOut, dupEvs, err := s3.SendMessage(core.SendMessageInput{
		FromSession:       hank,
		ToSession:         agnes,
		ThreadID:          &thread,
		IdempotencyKey:    &idemKey,
		Body:              "please deploy",
		RequireAck:        true,
		AckTimeoutSeconds: &ackTimeout,
		Now:               t2,
	})
	if err != nil || !dupOut.Deduplicated || dupOut.Message.ID != sent1.Message.ID || len(dupEvs) != 0 {
		t.Fatalf("expected idempotent dedup, got err=%v out=%+v evs=%+v", err, dupOut, dupEvs)
	}

	// Conflicting idempotency key fails.
	if _, _, _, err := s3Dup.SendMessage(core.SendMessageInput{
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
	s4, drained, evDrain := s3.DrainUnread(agnes, t3, core.DisabledRedeliveryPolicy())
	if len(drained.Delivered) != 1 || drained.Delivered[0].DeliveryAttempts != 1 || drained.Delivered[0].AckDeadlineAtMs == nil {
		t.Fatalf("unexpected DrainUnread outcome: %+v", drained)
	}
	if len(evDrain) != 1 || evDrain[0].Kind != core.EventMessageDelivered {
		t.Fatalf("unexpected DrainUnread events: %+v", evDrain)
	}
	if drained.Delivered[0].AckDeadlineAtMs.Int64() != t3.Int64()+30_000 {
		t.Fatalf("unexpected ack deadline: %d", drained.Delivered[0].AckDeadlineAtMs.Int64())
	}

	// Revoking an already-delivered message fails.
	if _, _, _, err := s4.RevokeMessage(hank, sent1.Message.ID, t3); !core.HasErrorCode(err, core.ErrCodeMessageNotRevocable) {
		t.Fatalf("expected MessageNotRevocable, got %v", err)
	}

	// Non-recipient cannot ack.
	if _, _, _, err := s4.AckMessage(core.AckMessageInput{
		CallerSession: hank,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusAccepted,
		Now:           t3,
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedAck) {
		t.Fatalf("expected UnauthorizedAck, got %v", err)
	}

	// Recipient acks accepted -> started -> finished, then further ack fails.
	note := "working on it"
	s5, ack1, evAck, err := s4.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusStarted,
		Note:          &note,
		Now:           mustTS(t, 4_000),
	})
	if err != nil || ack1.Message.AckState != core.AckStateStarted || len(evAck) != 1 || evAck[0].Kind != core.EventAckUpdated {
		t.Fatalf("unexpected AckMessage(started): err=%v out=%+v ev=%+v", err, ack1, evAck)
	}

	// Opt-in redelivery MUST NOT requeue a `started` message even after deadline expires!
	tExpired := mustTS(t, 100_000)
	_, redrain, _ := s5.DrainUnread(agnes, tExpired, core.EnabledRedeliveryPolicy(3))
	if len(redrain.Delivered) != 0 {
		t.Fatalf("started message must never be auto-requeued on ack timeout")
	}

	s6, ackFin, _, err := s5.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusFinished,
		Now:           mustTS(t, 5_000),
	})
	if err != nil || ackFin.Message.AckState != core.AckStateFinished || ackFin.Message.AckDeadlineAtMs != nil {
		t.Fatalf("unexpected AckMessage(finished): err=%v out=%+v", err, ackFin)
	}
	if _, _, _, err := s6.AckMessage(core.AckMessageInput{
		CallerSession: agnes,
		MessageID:     sent1.Message.ID,
		Status:        core.AckStatusFailed,
		Now:           mustTS(t, 6_000),
	}); !core.HasErrorCode(err, core.ErrCodeInvalidAckTransition) {
		t.Fatalf("expected InvalidAckTransition after terminal ack, got %v", err)
	}

	// Pending message can be revoked cleanly by sender.
	s7, sent2, _, err := s6.SendMessage(core.SendMessageInput{
		FromSession: hank,
		ToSession:   agnes,
		Body:        "cancel me",
		Now:         mustTS(t, 7_000),
	})
	if err != nil {
		t.Fatalf("SendMessage 2: %v", err)
	}
	s8, revOut, evRev, err := s7.RevokeMessage(hank, sent2.Message.ID, mustTS(t, 8_000))
	if err != nil || !revOut.Message.Status.IsRevoked() || len(evRev) != 1 || evRev[0].Kind != core.EventMessageRevoked {
		t.Fatalf("unexpected RevokeMessage: err=%v out=%+v ev=%+v", err, revOut, evRev)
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
