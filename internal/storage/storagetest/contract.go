// Package storagetest provides the shared BrokerStore behavioral contract test suite
// executed identically against InMemoryStore and BboltStore implementations.
package storagetest

import (
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func sid(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func sec(t *testing.T, raw string) core.SessionSecret {
	t.Helper()
	s, err := core.ParseSessionSecret(raw)
	if err != nil {
		t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
	}
	return s
}

func ts(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	v, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return v
}

func vendor(t *testing.T, raw string) core.ClientVendor {
	t.Helper()
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func nodeID(t *testing.T, raw string) core.NodeId {
	t.Helper()
	n, err := core.ParseNodeId(raw)
	if err != nil {
		t.Fatalf("ParseNodeId(%q): %v", raw, err)
	}
	return n
}

func envID(t *testing.T, nowMs int64, counter uint64) core.EnvelopeId {
	t.Helper()
	e, err := core.EnvelopeIdFromTimestampAndCounter(ts(t, nowMs), counter)
	if err != nil {
		t.Fatalf("EnvelopeIdFromTimestampAndCounter: %v", err)
	}
	return e
}

func strPtr(s string) *string                    { return &s }
func u64Ptr(v uint64) *uint64                    { return &v }
func boolPtr(v bool) *bool                       { return &v }
func intPtr(v int) *int                          { return &v }
func tsPtr(v core.TimestampMs) *core.TimestampMs { return &v }

func regInput(t *testing.T, name, v, secret string, nowMs int64, ttl uint64) core.RegisterInput {
	t.Helper()
	return core.RegisterInput{
		SessionID:         sid(t, name),
		Vendor:            vendor(t, v),
		Workspace:         "/repo/project",
		Mode:              core.RegisterModeListen,
		GeneratedSecret:   sec(t, secret),
		SessionTTLSeconds: ttl,
		Now:               ts(t, nowMs),
	}
}

// RunBrokerStoreContract executes the full BrokerStore parity suite against makeStore.
func RunBrokerStoreContract(t *testing.T, makeStore func(t *testing.T) storage.BrokerStore) {
	t.Run("health_check", func(t *testing.T) { contractHealthCheck(t, makeStore(t)) })
	t.Run("register_validation_and_secrets", func(t *testing.T) { contractRegisterValidation(t, makeStore(t)) })
	t.Run("register_refresh_reclaim_and_epoch", func(t *testing.T) { contractRegisterRefreshAndReclaim(t, makeStore(t)) })
	t.Run("static_identity_takeover", func(t *testing.T) { contractStaticIdentity(t, makeStore(t)) })
	t.Run("mark_exited_and_reclaim", func(t *testing.T) { contractMarkExited(t, makeStore(t)) })
	t.Run("list_sessions_ordering_and_unread", func(t *testing.T) { contractListSessions(t, makeStore(t)) })
	t.Run("send_and_drain_fifo", func(t *testing.T) { contractSendAndDrainFIFO(t, makeStore(t)) })
	t.Run("send_messages_batch_atomicity", func(t *testing.T) { contractSendBatchAtomicity(t, makeStore(t)) })
	t.Run("send_idempotency_keys", func(t *testing.T) { contractIdempotencyKeys(t, makeStore(t)) })
	t.Run("list_and_get_message_history", func(t *testing.T) { contractHistoryAndGetMessage(t, makeStore(t)) })
	t.Run("ack_and_lease_redelivery", func(t *testing.T) { contractAckAndRedelivery(t, makeStore(t)) })
	t.Run("drain_matching_reply", func(t *testing.T) { contractDrainMatchingReply(t, makeStore(t)) })
	t.Run("revoke_message", func(t *testing.T) { contractRevokeMessage(t, makeStore(t)) })
	t.Run("query_and_caller_awareness", func(t *testing.T) { contractQueryAndCallerAwareness(t, makeStore(t)) })
	t.Run("closed_loop_unread_resolution", func(t *testing.T) { contractUnreadResolution(t, makeStore(t)) })
	t.Run("alerts_claim_and_enqueue", func(t *testing.T) { contractAlerts(t, makeStore(t)) })
	t.Run("prune_expired", func(t *testing.T) { contractPruneExpired(t, makeStore(t)) })
	t.Run("mcp_sessions_round_trip", func(t *testing.T) { contractMcpSessions(t, makeStore(t)) })
	t.Run("federated_mirror_and_ingest", func(t *testing.T) { contractFederatedMirror(t, makeStore(t)) })
}

func contractHealthCheck(t *testing.T, store storage.BrokerStore) {
	if err := store.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck failed: %v", err)
	}
	sess, err := store.GetSession(sid(t, "missing"))
	if err != nil || sess != nil {
		t.Fatalf("expected (nil, nil) for missing session, got (%v, %v)", sess, err)
	}
	ok, err := store.VerifySessionSecret(sid(t, "missing"), sec(t, "any"))
	if err != nil || ok {
		t.Fatalf("expected (false, nil) for missing secret, got (%v, %v)", ok, err)
	}
}

func contractRegisterValidation(t *testing.T, store storage.BrokerStore) {
	inEmpty := regInput(t, "bad-empty", "codex", "sec-1", 1_000, 3600)
	inEmpty.Workspace = "   "
	if _, err := store.Register(inEmpty); !core.HasErrorCode(err, core.ErrCodeEmptyWorkspace) {
		t.Fatalf("expected ErrCodeEmptyWorkspace, got %v", err)
	}

	inNix := regInput(t, "bad-nix", "codex", "sec-1", 1_000, 3600)
	inNix.Workspace = "/nix/store/abc-pkg"
	if _, err := store.Register(inNix); !core.HasErrorCode(err, core.ErrCodeNixStoreWorkspace) {
		t.Fatalf("expected ErrCodeNixStoreWorkspace, got %v", err)
	}

	in := regInput(t, "alpha", "claude", "sec-alpha", 1_000, 3600)
	in.Workspace = "  /repo/app  "
	in.Description = strPtr("   ")
	in.ConversationID = strPtr("conv-1")
	in.Metadata = map[string]string{"role": "reviewer"}
	in.SupportsClaudeChannel = true
	in.Mode = core.RegisterModeOnDemand

	created, err := store.Register(in)
	if err != nil {
		t.Fatalf("Register failed: %v", err)
	}
	if !created.Created || created.Session.Vendor.String() != "claude-code" || created.Session.Workspace != "/repo/app" {
		t.Fatalf("unexpected created registration: %+v", created)
	}
	if created.Session.Description != nil || created.Session.ConversationID == nil || *created.Session.ConversationID != "conv-1" {
		t.Fatalf("unexpected attributes: %+v", created.Session)
	}
	if created.Session.Metadata["role"] != "reviewer" {
		t.Fatalf("expected metadata role=reviewer, got %+v", created.Session.Metadata)
	}

	fetched, err := store.GetSession(sid(t, "alpha"))
	if err != nil || fetched == nil || fetched.SessionID != sid(t, "alpha") {
		t.Fatalf("GetSession mismatch: %+v, err=%v", fetched, err)
	}
	if ok, err := store.VerifySessionSecret(sid(t, "alpha"), sec(t, "sec-alpha")); err != nil || !ok {
		t.Fatalf("expected valid secret, got ok=%v err=%v", ok, err)
	}
	if ok, err := store.VerifySessionSecret(sid(t, "alpha"), sec(t, "wrong")); err != nil || ok {
		t.Fatalf("expected invalid secret, got ok=%v err=%v", ok, err)
	}
}

func contractRegisterRefreshAndReclaim(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "peer", "agy", "sec-peer", 1_000, 60)); err != nil {
		t.Fatalf("register peer: %v", err)
	}
	if _, err := store.Register(regInput(t, "worker", "agy", "sec-old", 1_000, 60)); err != nil {
		t.Fatalf("register worker: %v", err)
	}
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: sid(t, "peer"),
		ToSession:   sid(t, "worker"),
		ThreadID:    strPtr("carryover"),
		Body:        "survives reclaim",
		Now:         ts(t, 1_500),
	}); err != nil {
		t.Fatalf("send: %v", err)
	}

	// Authorized refresh via secret preserves registered_at and secret.
	sOld := sec(t, "sec-old")
	refIn := regInput(t, "worker", "agy", "ignored", 2_000, 60)
	refIn.ProvidedSecret = &sOld
	refIn.Description = strPtr("updated")
	ref, err := store.Register(refIn)
	if err != nil {
		t.Fatalf("refresh: %v", err)
	}
	if ref.Created || !ref.SessionSecret.ConstantTimeEqual(sOld) || ref.Session.RegisteredAt != ts(t, 1_000) || ref.Session.SessionEpoch != 1 {
		t.Fatalf("unexpected refresh outcome: %+v", ref)
	}

	// Hijack at exact TTL boundary (2000 + 60_000 = 62_000) rejected.
	if _, err := store.Register(regInput(t, "worker", "codex", "hijack", 62_000, 60)); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession at boundary, got %v", err)
	}

	// Past TTL with active listener rejected.
	withListener := regInput(t, "worker", "codex", "hijack", 90_000, 60)
	withListener.HasActiveListener = true
	if _, err := store.Register(withListener); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession with active listener, got %v", err)
	}

	// Past TTL without active listener reclaims, rotates secret, increments epoch.
	reclaimed, err := store.Register(regInput(t, "worker", "codex", "sec-new", 62_001, 60))
	if err != nil {
		t.Fatalf("reclaim failed: %v", err)
	}
	if !reclaimed.Created || !reclaimed.SessionSecret.ConstantTimeEqual(sec(t, "sec-new")) || reclaimed.Session.SessionEpoch != 2 {
		t.Fatalf("unexpected reclaim outcome: %+v", reclaimed)
	}

	// Pending message survives reclaim.
	drained, err := store.DrainUnread(sid(t, "worker"), ts(t, 62_500), core.DisabledRedeliveryPolicy())
	if err != nil || len(drained) != 1 || drained[0].Body != "survives reclaim" {
		t.Fatalf("expected 1 message after reclaim, got %+v err=%v", drained, err)
	}
}

func contractStaticIdentity(t *testing.T, store storage.BrokerStore) {
	staticSec := sec(t, "static-secret")
	badSec := sec(t, "wrong")

	// Reject wrong secret.
	badIn := regInput(t, "bot", "codex", "static-secret", 1_000, 60)
	badIn.ProvidedSecret = &badSec
	badIn.StaticIdentity = &core.StaticIdentityPolicy{Secret: staticSec, AllowTakeover: true}
	if _, err := store.Register(badIn); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession for wrong static secret, got %v", err)
	}

	// Create dormant seed (epoch 0).
	seedIn := regInput(t, "bot", "static", "static-secret", 1_000, 60)
	seedIn.ProvidedSecret = &staticSec
	seedIn.StaticIdentity = &core.StaticIdentityPolicy{Secret: staticSec, AllowTakeover: true, DormantSeed: true}
	seeded, err := store.Register(seedIn)
	if err != nil || !seeded.Created || seeded.Session.SessionEpoch != 0 || seeded.SupersededExisting {
		t.Fatalf("unexpected dormant seed: %+v err=%v", seeded, err)
	}

	// Live takeover from dormant seed -> epoch 1, SupersededExisting=false.
	liveIn := regInput(t, "bot", "codex", "static-secret", 2_000, 60)
	liveIn.ProvidedSecret = &staticSec
	liveIn.StaticIdentity = &core.StaticIdentityPolicy{Secret: staticSec, AllowTakeover: true}
	live, err := store.Register(liveIn)
	if err != nil || live.Created || live.Session.SessionEpoch != 1 || live.SupersededExisting {
		t.Fatalf("unexpected first live takeover: %+v err=%v", live, err)
	}

	// Second takeover -> epoch 2, SupersededExisting=true.
	takeoverIn := regInput(t, "bot", "claude", "static-secret", 3_000, 60)
	takeoverIn.ProvidedSecret = &staticSec
	takeoverIn.StaticIdentity = &core.StaticIdentityPolicy{Secret: staticSec, AllowTakeover: true}
	taken, err := store.Register(takeoverIn)
	if err != nil || taken.Session.SessionEpoch != 2 || !taken.SupersededExisting {
		t.Fatalf("unexpected second takeover: %+v err=%v", taken, err)
	}
}

func contractMarkExited(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "ephem", "codex", "sec-1", 1_000, 3600)); err != nil {
		t.Fatalf("register: %v", err)
	}
	updated, err := store.MarkSessionExited(sid(t, "ephem"), ts(t, 1_500))
	if err != nil || !updated {
		t.Fatalf("expected updated=true, got %v err=%v", updated, err)
	}
	sess, err := store.GetSession(sid(t, "ephem"))
	if err != nil || sess == nil || sess.ExitedAt == nil || *sess.ExitedAt != ts(t, 1_500) {
		t.Fatalf("expected ExitedAt=1500, got %+v err=%v", sess, err)
	}

	// Exited session is immediately reclaimable within TTL.
	reclaimed, err := store.Register(regInput(t, "ephem", "codex", "sec-2", 2_000, 3600))
	if err != nil || !reclaimed.Created || reclaimed.Session.ExitedAt != nil || reclaimed.Session.SessionEpoch != 2 {
		t.Fatalf("expected immediate reclaim, got %+v err=%v", reclaimed, err)
	}
}

func contractListSessions(t *testing.T, store storage.BrokerStore) {
	for _, item := range []struct {
		name string
		now  int64
	}{
		{"zebra", 5_000},
		{"alpha", 5_000},
		{"stale", 1_000},
		{"exited", 5_000},
	} {
		if _, err := store.Register(regInput(t, item.name, "codex", "sec-"+item.name, item.now, 60)); err != nil {
			t.Fatalf("register %s: %v", item.name, err)
		}
	}
	if _, err := store.MarkSessionExited(sid(t, "exited"), ts(t, 5_100)); err != nil {
		t.Fatalf("mark exited: %v", err)
	}
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: sid(t, "zebra"),
		ToSession:   sid(t, "alpha"),
		Body:        "hi",
		Now:         ts(t, 5_200),
	}); err != nil {
		t.Fatalf("send: %v", err)
	}

	peers, err := store.ListSessions(ts(t, 10_000), 6)
	if err != nil {
		t.Fatalf("ListSessions: %v", err)
	}
	if len(peers) != 2 || peers[0].SessionID != sid(t, "alpha") || peers[1].SessionID != sid(t, "zebra") {
		t.Fatalf("unexpected peers: %+v", peers)
	}
	if peers[0].UnreadCount != 1 || peers[1].UnreadCount != 0 {
		t.Fatalf("unexpected unread counts: %+v", peers)
	}
}

func contractSendAndDrainFIFO(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}
	// Unknown target rejected.
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: sid(t, "a"),
		ToSession:   sid(t, "ghost"),
		Body:        "hello",
		Now:         ts(t, 1_100),
	}); !core.HasErrorCode(err, core.ErrCodeUnknownTargetSession) {
		t.Fatalf("expected UnknownTargetSession, got %v", err)
	}

	for i, body := range []string{"first", "second", "third"} {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: sid(t, "a"),
			ToSession:   sid(t, "b"),
			Body:        body,
			Metadata:    map[string]string{"idx": body},
			Now:         ts(t, 1_100+int64(i)*100),
		}); err != nil {
			t.Fatalf("send %s: %v", body, err)
		}
	}

	drained, err := store.DrainUnread(sid(t, "b"), ts(t, 2_000), core.DisabledRedeliveryPolicy())
	if err != nil || len(drained) != 3 {
		t.Fatalf("expected 3 drained, got %d err=%v", len(drained), err)
	}
	if drained[0].Body != "first" || drained[1].Body != "second" || drained[2].Body != "third" {
		t.Fatalf("FIFO order violated: %+v", drained)
	}
	if drained[0].DeliveryAttempts != 1 || !drained[0].Status.IsDelivered() {
		t.Fatalf("expected delivered attempt=1, got %+v", drained[0])
	}

	again, err := store.DrainUnread(sid(t, "b"), ts(t, 2_100), core.DisabledRedeliveryPolicy())
	if err != nil || len(again) != 0 {
		t.Fatalf("expected 0 on second drain, got %d err=%v", len(again), err)
	}
}

func contractSendBatchAtomicity(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}

	// Second message targets missing session -> entire batch must roll back.
	_, err := store.SendMessagesBatch([]core.SendMessageInput{
		{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "ok", Now: ts(t, 1_100)},
		{FromSession: sid(t, "a"), ToSession: sid(t, "missing"), Body: "fail", Now: ts(t, 1_100)},
	})
	if !core.HasErrorCode(err, core.ErrCodeUnknownTargetSession) {
		t.Fatalf("expected UnknownTargetSession, got %v", err)
	}
	drained, err := store.DrainUnread(sid(t, "b"), ts(t, 1_200), core.DisabledRedeliveryPolicy())
	if err != nil || len(drained) != 0 {
		t.Fatalf("expected zero partial writes after failed batch, got %d err=%v", len(drained), err)
	}

	// Valid batch commits all messages.
	stored, err := store.SendMessagesBatch([]core.SendMessageInput{
		{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "one", Now: ts(t, 1_300)},
		{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "two", Now: ts(t, 1_300)},
	})
	if err != nil || len(stored) != 2 {
		t.Fatalf("expected 2 stored, got %d err=%v", len(stored), err)
	}
}

func contractIdempotencyKeys(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}
	key, _ := core.ParseIdempotencyKey("retry-1")
	in := core.SendMessageInput{
		FromSession:    sid(t, "a"),
		ToSession:      sid(t, "b"),
		IdempotencyKey: &key,
		Body:           "hello",
		Now:            ts(t, 1_100),
	}
	first, err := store.SendMessage(in)
	if err != nil || first.Deduplicated {
		t.Fatalf("first send: %+v err=%v", first, err)
	}
	in.Now = ts(t, 1_200)
	second, err := store.SendMessage(in)
	if err != nil || !second.Deduplicated || second.Message.ID != first.Message.ID {
		t.Fatalf("expected deduplicated match, got %+v err=%v", second, err)
	}

	conflict := in
	conflict.Body = "different body"
	if _, err := store.SendMessage(conflict); !core.HasErrorCode(err, core.ErrCodeIdempotencyConflict) {
		t.Fatalf("expected IdempotencyConflict, got %v", err)
	}
}

func contractHistoryAndGetMessage(t *testing.T, store storage.BrokerStore) {
	for _, name := range []string{"a", "b", "c"} {
		if _, err := store.Register(regInput(t, name, "codex", "sec-"+name, 1_000, 3600)); err != nil {
			t.Fatalf("register %s: %v", name, err)
		}
	}
	m1, _ := store.SendMessage(core.SendMessageInput{FromSession: sid(t, "a"), ToSession: sid(t, "b"), ThreadID: strPtr("t1"), Body: "m1", Now: ts(t, 1_100)})
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "b"), ToSession: sid(t, "a"), ThreadID: strPtr("t1"), Body: "m2", Now: ts(t, 1_200)})
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "a"), ToSession: sid(t, "c"), ThreadID: strPtr("t2"), Body: "m3", Now: ts(t, 1_300)})

	// c cannot read a->b message.
	if _, err := store.GetMessage(sid(t, "c"), m1.Message.ID); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession for bystander, got %v", err)
	}
	got, err := store.GetMessage(sid(t, "b"), m1.Message.ID)
	if err != nil || got.Body != "m1" {
		t.Fatalf("GetMessage failed: %+v err=%v", got, err)
	}

	peerB := sid(t, "b")
	hist, err := store.ListMessages(core.MessageHistoryQuery{
		CallerSession: sid(t, "a"),
		Peer:          &peerB,
		SinceID:       &m1.Message.ID,
		Limit:         10,
	})
	if err != nil || len(hist) != 1 || hist[0].Body != "m2" {
		t.Fatalf("unexpected peer since history: %+v err=%v", hist, err)
	}
}

func contractAckAndRedelivery(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}

	sent, err := store.SendMessage(core.SendMessageInput{
		FromSession:       sid(t, "a"),
		ToSession:         sid(t, "b"),
		Body:              "needs ack",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(10),
		Now:               ts(t, 1_000),
	})
	if err != nil {
		t.Fatalf("send: %v", err)
	}

	// Drain sets deadline = 2000 + 10_000 = 12_000.
	drained, err := store.DrainUnread(sid(t, "b"), ts(t, 2_000), core.EnabledRedeliveryPolicy(2))
	if err != nil || len(drained) != 1 || drained[0].AckDeadlineAtMs == nil || *drained[0].AckDeadlineAtMs != ts(t, 12_000) {
		t.Fatalf("unexpected drain: %+v err=%v", drained, err)
	}

	// At 12_000, expired unacked message is requeued and redelivered (attempt 2).
	redelivered, err := store.DrainUnread(sid(t, "b"), ts(t, 12_000), core.EnabledRedeliveryPolicy(2))
	if err != nil || len(redelivered) != 1 || redelivered[0].DeliveryAttempts != 2 {
		t.Fatalf("expected redelivery attempt 2, got %+v err=%v", redelivered, err)
	}

	// Sender cannot ack.
	if _, err := store.AckMessage(core.AckMessageInput{
		CallerSession: sid(t, "a"),
		MessageID:     sent.Message.ID,
		Status:        core.AckStatusAccepted,
		Now:           ts(t, 12_500),
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedAck) {
		t.Fatalf("expected UnauthorizedAck, got %v", err)
	}

	// Recipient acks started -> finished; terminal transition rejects subsequent acks.
	started, err := store.AckMessage(core.AckMessageInput{
		CallerSession: sid(t, "b"),
		MessageID:     sent.Message.ID,
		Status:        core.AckStatusStarted,
		Note:          strPtr("working"),
		Now:           ts(t, 13_000),
	})
	if err != nil || started.AckState != core.AckStateStarted || started.AckNote == nil || *started.AckNote != "working" {
		t.Fatalf("unexpected started ack: %+v err=%v", started, err)
	}

	// Started message must NOT be redelivered even after deadline expires.
	noRedeliver, err := store.DrainUnread(sid(t, "b"), ts(t, 99_000), core.EnabledRedeliveryPolicy(5))
	if err != nil || len(noRedeliver) != 0 {
		t.Fatalf("started message must not redeliver, got %+v err=%v", noRedeliver, err)
	}

	finished, err := store.AckMessage(core.AckMessageInput{
		CallerSession: sid(t, "b"),
		MessageID:     sent.Message.ID,
		Status:        core.AckStatusFinished,
		Now:           ts(t, 14_000),
	})
	if err != nil || finished.AckState != core.AckStateFinished || finished.AckDeadlineAtMs != nil {
		t.Fatalf("unexpected finished ack: %+v err=%v", finished, err)
	}
	if _, err := store.AckMessage(core.AckMessageInput{
		CallerSession: sid(t, "b"),
		MessageID:     sent.Message.ID,
		Status:        core.AckStatusFailed,
		Now:           ts(t, 15_000),
	}); !core.HasErrorCode(err, core.ErrCodeInvalidAckTransition) {
		t.Fatalf("expected InvalidAckTransition on terminal ack, got %v", err)
	}
}

func contractDrainMatchingReply(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "b"), ToSession: sid(t, "a"), ThreadID: strPtr("other"), Body: "wrong thread", Now: ts(t, 1_100)})
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "b"), ToSession: sid(t, "a"), ThreadID: strPtr("req-1"), Body: "matched reply", Now: ts(t, 1_200)})

	reply, err := store.DrainMatchingReply(sid(t, "a"), sid(t, "b"), strPtr("req-1"), ts(t, 1_150), ts(t, 1_300), core.DisabledRedeliveryPolicy())
	if err != nil || reply == nil || reply.Body != "matched reply" {
		t.Fatalf("unexpected DrainMatchingReply: %+v err=%v", reply, err)
	}
}

func contractRevokeMessage(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}
	sent, _ := store.SendMessage(core.SendMessageInput{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "cancel me", Now: ts(t, 1_100)})

	// Non-sender cannot revoke.
	if _, err := store.RevokeMessage(sid(t, "b"), sent.Message.ID, ts(t, 1_200)); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession, got %v", err)
	}
	revoked, err := store.RevokeMessage(sid(t, "a"), sent.Message.ID, ts(t, 1_200))
	if err != nil || !revoked.Status.IsRevoked() {
		t.Fatalf("expected revoked status, got %+v err=%v", revoked, err)
	}
	// Double revoke rejected.
	if _, err := store.RevokeMessage(sid(t, "a"), sent.Message.ID, ts(t, 1_300)); !core.HasErrorCode(err, core.ErrCodeMessageNotRevocable) {
		t.Fatalf("expected MessageNotRevocable, got %v", err)
	}
}

func contractQueryAndCallerAwareness(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "alice", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register alice: %v", err)
	}
	if _, err := store.Register(regInput(t, "bob", "claude", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register bob: %v", err)
	}
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "alice"), ToSession: sid(t, "bob"), ThreadID: strPtr("t-1"), Body: "hello bob", Now: ts(t, 2_000)})
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "bob"), ToSession: sid(t, "alice"), ThreadID: strPtr("t-1"), Body: "hello alice", Now: ts(t, 3_000)})

	aliceID := sid(t, "alice")
	ctx := query.NewStorageQueryContext(ts(t, 10_000), 3600).WithCaller(&aliceID)

	sessResp, err := store.Query(query.SessionsQuery(query.SessionSelector{}), ctx)
	if err != nil || len(sessResp.Sessions) != 2 {
		t.Fatalf("sessions query: %+v err=%v", sessResp, err)
	}

	msgResp, err := store.Query(query.MessagesQuery(query.MessageFilter{ThreadID: strPtr("t-*")}), ctx)
	if err != nil || len(msgResp.Messages) != 2 || msgResp.Messages[0].Body == nil {
		t.Fatalf("messages query: %+v err=%v", msgResp, err)
	}

	noBodyQ := query.MessagesQuery(query.MessageFilter{})
	noBodyQ.IncludeBody = boolPtr(false)
	noBodyQ.Limit = intPtr(1)
	noBodyResp, err := store.Query(noBodyQ, query.NewStorageQueryContext(ts(t, 10_000), 3600))
	if err != nil || len(noBodyResp.Messages) != 1 || noBodyResp.Messages[0].Body != nil {
		t.Fatalf("metadata-only messages query: %+v err=%v", noBodyResp, err)
	}

	threadResp, err := store.Query(query.ThreadsQuery(query.MessageFilter{}), ctx)
	if err != nil || len(threadResp.Threads) != 1 || threadResp.Threads[0].MessageCount != 2 {
		t.Fatalf("threads query: %+v err=%v", threadResp, err)
	}

	sumResp, err := store.Query(query.SummaryQuery(query.SummaryGroupCountsByState), ctx)
	if err != nil || len(sumResp.Summary) != 1 || sumResp.Summary[0].Key != "pending" || sumResp.Summary[0].Count != 2 {
		t.Fatalf("summary query: %+v err=%v", sumResp, err)
	}

	aw, err := store.CallerAwareness(query.CallerAwarenessRequest{
		SessionID:         aliceID,
		Now:               ts(t, 10_000),
		SessionTTLSeconds: 3600,
		MinAgeSeconds:     5,
		MaxItems:          5,
		Order:             query.CallerAwarenessOldestFirst,
	})
	if err != nil || aw.PendingOutboundTotal != 1 || aw.PendingInboundCount != 1 || len(aw.PendingOutbound) != 1 {
		t.Fatalf("unexpected caller awareness: %+v err=%v", aw, err)
	}
}

func contractUnreadResolution(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register a: %v", err)
	}
	if _, err := store.Register(regInput(t, "b", "codex", "sec-b", 1_000, 3600)); err != nil {
		t.Fatalf("register b: %v", err)
	}
	m1, _ := store.SendMessage(core.SendMessageInput{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "one", Now: ts(t, 1_000)})
	m2, _ := store.SendMessage(core.SendMessageInput{FromSession: sid(t, "a"), ToSession: sid(t, "b"), Body: "two", Now: ts(t, 1_500)})

	marked, err := store.MarkOutboundUnreadSurfaced(sid(t, "a"), []core.MessageId{m1.Message.ID, m2.Message.ID}, ts(t, 2_000))
	if err != nil || marked != 2 {
		t.Fatalf("expected 2 marked, got %d err=%v", marked, err)
	}
	// Idempotent second call marks 0.
	markedAgain, err := store.MarkOutboundUnreadSurfaced(sid(t, "a"), []core.MessageId{m1.Message.ID, m2.Message.ID}, ts(t, 2_500))
	if err != nil || markedAgain != 0 {
		t.Fatalf("expected 0 marked again, got %d err=%v", markedAgain, err)
	}

	// Revoke m2, deliver m1.
	_, _ = store.RevokeMessage(sid(t, "a"), m2.Message.ID, ts(t, 3_000))
	_, _ = store.DrainUnread(sid(t, "b"), ts(t, 4_000), core.DisabledRedeliveryPolicy())

	resolved, err := store.ClaimResolvedOutboundUnreads(sid(t, "a"), ts(t, 5_000))
	if err != nil || len(resolved) != 2 {
		t.Fatalf("expected 2 resolved, got %+v err=%v", resolved, err)
	}
	if resolved[0].MessageID != m1.Message.ID || resolved[0].State != query.ResolvedOutboundDelivered || resolved[0].WaitedSeconds == nil || *resolved[0].WaitedSeconds != 3 {
		t.Fatalf("unexpected resolved[0]: %+v", resolved[0])
	}
	if resolved[1].MessageID != m2.Message.ID || resolved[1].State != query.ResolvedOutboundRevoked || resolved[1].WaitedSeconds != nil {
		t.Fatalf("unexpected resolved[1]: %+v", resolved[1])
	}

	// One-time claim: second call returns empty.
	again, err := store.ClaimResolvedOutboundUnreads(sid(t, "a"), ts(t, 6_000))
	if err != nil || len(again) != 0 {
		t.Fatalf("expected 0 on second claim, got %+v err=%v", again, err)
	}
}

func contractAlerts(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "sender", "codex", "sec-s", 1_000, 3600)); err != nil {
		t.Fatalf("register sender: %v", err)
	}
	if _, err := store.Register(regInput(t, "receiver", "codex", "sec-r", 1_000, 3600)); err != nil {
		t.Fatalf("register receiver: %v", err)
	}
	sendOnly := regInput(t, "fire-and-forget", "codex", "sec-f", 1_000, 3600)
	sendOnly.Mode = core.RegisterModeSendOnly
	if _, err := store.Register(sendOnly); err != nil {
		t.Fatalf("register send-only: %v", err)
	}

	m1, _ := store.SendMessage(core.SendMessageInput{
		FromSession:   sid(t, "sender"),
		ToSession:     sid(t, "receiver"),
		Body:          "alert me",
		UnreadAlertAt: tsPtr(ts(t, 5_000)),
		Now:           ts(t, 1_000),
	})
	_, _ = store.SendMessage(core.SendMessageInput{
		FromSession:   sid(t, "fire-and-forget"),
		ToSession:     sid(t, "receiver"),
		Body:          "suppressed",
		UnreadAlertAt: tsPtr(ts(t, 5_000)),
		Now:           ts(t, 1_000),
	})

	sweep, err := store.ClaimAndEnqueueDueAlerts(alerts.AlertSweepUnreadTimeout, storage.AlertSweepContext{
		Now:               ts(t, 6_000),
		Limit:             10,
		SessionTTLSeconds: 3600,
	})
	if err != nil {
		t.Fatalf("ClaimAndEnqueueDueAlerts: %v", err)
	}
	if sweep.ClaimedCount != 2 || len(sweep.Enqueued) != 1 || len(sweep.Suppressed) != 1 {
		t.Fatalf("unexpected sweep outcome: %+v", sweep)
	}
	if !alerts.IsUnreadTimeoutAlert(sweep.Enqueued[0]) || sweep.Suppressed[0].Reason != alerts.SuppressionSenderSendOnly {
		t.Fatalf("unexpected alert/suppression: %+v", sweep)
	}
	// Original message should have been marked surfaced so closed-loop resolution fires on drain.
	gotM1, err := store.GetMessage(sid(t, "sender"), m1.Message.ID)
	if err != nil || gotM1.UnreadSurfacedAt == nil || *gotM1.UnreadSurfacedAt != ts(t, 6_000) {
		t.Fatalf("expected UnreadSurfacedAt=6000 on m1, got %+v err=%v", gotM1, err)
	}

	// Ack-expiry alert sweep.
	ackMsg, _ := store.SendMessage(core.SendMessageInput{
		FromSession:       sid(t, "sender"),
		ToSession:         sid(t, "receiver"),
		Body:              "long job",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(10),
		Now:               ts(t, 10_000),
	})
	_, _ = store.AckMessage(core.AckMessageInput{
		CallerSession: sid(t, "receiver"),
		MessageID:     ackMsg.Message.ID,
		Status:        core.AckStatusStarted,
		Now:           ts(t, 11_000),
	})
	ackSweep, err := store.ClaimAndEnqueueDueAlerts(alerts.AlertSweepAckExpiry, storage.AlertSweepContext{
		Now:               ts(t, 25_000),
		Limit:             10,
		SessionTTLSeconds: 3600,
	})
	if err != nil || ackSweep.ClaimedCount != 1 || len(ackSweep.Enqueued) != 1 || !alerts.IsAckTimeoutAlert(ackSweep.Enqueued[0]) {
		t.Fatalf("unexpected ack expiry sweep: %+v err=%v", ackSweep, err)
	}
}

func contractPruneExpired(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "stale", "codex", "sec-1", 1_000, 30)); err != nil {
		t.Fatalf("register stale: %v", err)
	}
	if _, err := store.Register(regInput(t, "dormant", "static", "sec-2", 1_000, 30)); err != nil {
		t.Fatalf("register dormant: %v", err)
	}
	if _, err := store.Register(regInput(t, "active", "codex", "sec-3", 50_000, 30)); err != nil {
		t.Fatalf("register active: %v", err)
	}
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "active"), ToSession: sid(t, "stale"), Body: "pruned", Now: ts(t, 50_100)})
	_, _ = store.SendMessage(core.SendMessageInput{FromSession: sid(t, "active"), ToSession: sid(t, "dormant"), Body: "kept", Now: ts(t, 50_200)})

	removed, err := store.PruneExpired(ts(t, 60_000), 30)
	if err != nil || removed != 1 {
		t.Fatalf("expected 1 pruned, got %d err=%v", removed, err)
	}
	if sess, _ := store.GetSession(sid(t, "stale")); sess != nil {
		t.Fatalf("expected stale session removed")
	}
	if sess, _ := store.GetSession(sid(t, "dormant")); sess == nil {
		t.Fatalf("expected static vendor session preserved")
	}
	if drained, _ := store.DrainUnread(sid(t, "dormant"), ts(t, 60_100), core.DisabledRedeliveryPolicy()); len(drained) != 1 {
		t.Fatalf("expected dormant message preserved, got %d", len(drained))
	}
}

func contractMcpSessions(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "peer-1", "codex", "sec-1", 1_000, 3600)); err != nil {
		t.Fatalf("register peer-1: %v", err)
	}
	if got, err := store.LoadMcpSession("mcp-1"); err != nil || got != nil {
		t.Fatalf("expected nil initially, got %+v err=%v", got, err)
	}
	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-1",
		InitializeParamsJSON: `{"protocolVersion":"2025-03-26"}`,
		SessionEpoch:         1,
		UpdatedAtMs:          ts(t, 1_000),
	}); err != nil {
		t.Fatalf("SaveMcpSession: %v", err)
	}
	if err := store.BindMcpSession("mcp-1", sid(t, "peer-1"), 1, ts(t, 1_500)); err != nil {
		t.Fatalf("BindMcpSession: %v", err)
	}
	// Re-saving with nil BoundSessionID preserves existing binding and epoch.
	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-1",
		InitializeParamsJSON: `{"protocolVersion":"2025-06-18"}`,
		BoundSessionID:       nil,
		SessionEpoch:         1,
		UpdatedAtMs:          ts(t, 2_000),
	}); err != nil {
		t.Fatalf("SaveMcpSession preserve: %v", err)
	}
	loaded, err := store.LoadMcpSession("mcp-1")
	if err != nil || loaded == nil || loaded.BoundSessionID == nil || *loaded.BoundSessionID != sid(t, "peer-1") {
		t.Fatalf("expected preserved binding, got %+v err=%v", loaded, err)
	}
	count, err := store.CountMcpSessionsForBinding(sid(t, "peer-1"), 1)
	if err != nil || count != 1 {
		t.Fatalf("expected count=1, got %d err=%v", count, err)
	}

	// Detached MCP session pruning (TTL + cap).
	for i := 0; i < 3; i++ {
		_ = store.SaveMcpSession(storage.StoredMcpSession{
			McpSessionID:         "detached-" + string(rune('a'+i)),
			InitializeParamsJSON: "{}",
			SessionEpoch:         1,
			UpdatedAtMs:          ts(t, 2_000+int64(i)*100),
		})
	}
	pruned, err := store.PruneDetachedMcpSessions(ts(t, 2_500), 3600, 1)
	if err != nil || pruned != 2 {
		t.Fatalf("expected 2 detached pruned by cap, got %d err=%v", pruned, err)
	}
	// Active bound session must survive detached pruning.
	if still, _ := store.LoadMcpSession("mcp-1"); still == nil {
		t.Fatalf("active bound mcp_session must survive detached pruning")
	}

	if err := store.DeleteMcpSession("mcp-1"); err != nil {
		t.Fatalf("DeleteMcpSession: %v", err)
	}
	if gone, _ := store.LoadMcpSession("mcp-1"); gone != nil {
		t.Fatalf("expected deleted mcp_session to be nil")
	}
}

func contractFederatedMirror(t *testing.T, store storage.BrokerStore) {
	if _, err := store.Register(regInput(t, "local-a", "codex", "sec-a", 1_000, 3600)); err != nil {
		t.Fatalf("register local-a: %v", err)
	}

	nodeA := nodeID(t, "node-a")
	nodeB := nodeID(t, "node-b")
	nodeC := nodeID(t, "node-c")
	outEnv := envID(t, 1_100, 1)

	// Outbound mirror recorded as queued_for_peer, deduplicated on (origin_node, envelope_id).
	out1, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:        nodeA,
		EnvelopeID:        outEnv,
		FromSession:       sid(t, "local-a"),
		ToSession:         sid(t, "remote-b@node-b"),
		Body:              "cross-node hello",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(30),
		Now:               ts(t, 1_100),
	})
	if err != nil || out1.Deduplicated || !out1.Message.Status.IsQueuedForPeer() {
		t.Fatalf("RecordFederatedOutbound: %+v err=%v", out1, err)
	}
	outDup, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:        nodeA,
		EnvelopeID:        outEnv,
		FromSession:       sid(t, "local-a"),
		ToSession:         sid(t, "remote-b@node-b"),
		Body:              "cross-node hello",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(30),
		Now:               ts(t, 1_150),
	})
	if err != nil || !outDup.Deduplicated || outDup.Message.ID != out1.Message.ID {
		t.Fatalf("expected dedup outbound mirror, got %+v err=%v", outDup, err)
	}

	// Promote queued_for_peer -> pending.
	prom, err := store.PromoteFederatedOutboundToPending(nodeA, outEnv)
	if err != nil || prom.Status != storage.FederatedStateApplied || !prom.Message.Status.IsPending() {
		t.Fatalf("PromoteFederatedOutboundToPending: %+v err=%v", prom, err)
	}

	// Cross-peer delivery_receipt forgery (wrong RemoteNode or empty RemoteNode) fails closed
	// without mutating message state.
	for _, forgedNode := range []core.NodeId{nodeC, {}} {
		if _, err := store.ApplyFederatedDeliveryReceipt(storage.ApplyFederatedDeliveryReceiptInput{
			OriginNode:  nodeA,
			EnvelopeID:  outEnv,
			RemoteNode:  forgedNode,
			DeliveredAt: ts(t, 1_250),
		}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
			t.Fatalf("expected UnauthorizedSession for forged receipt from %q, got %v", forgedNode, err)
		}
		if _, err := store.ApplyFederatedAck(storage.ApplyFederatedAckInput{
			OriginNode: nodeA,
			EnvelopeID: outEnv,
			RemoteNode: forgedNode,
			AckStatus:  core.AckStatusFinished,
			UpdatedAt:  ts(t, 1_260),
		}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
			t.Fatalf("expected UnauthorizedSession for forged ack from %q, got %v", forgedNode, err)
		}
	}
	unmutated, err := store.GetMessage(sid(t, "local-a"), out1.Message.ID)
	if err != nil || !unmutated.Status.IsPending() || unmutated.AckState != core.AckStateUnacked {
		t.Fatalf("forged updates must not mutate message state: %+v err=%v", unmutated, err)
	}

	// Apply legitimate delivery receipt from node-b -> delivered.
	rcpt, err := store.ApplyFederatedDeliveryReceipt(storage.ApplyFederatedDeliveryReceiptInput{
		OriginNode:  nodeA,
		EnvelopeID:  outEnv,
		RemoteNode:  nodeB,
		DeliveredAt: ts(t, 1_300),
	})
	if err != nil || rcpt.Status != storage.FederatedStateApplied || !rcpt.Message.Status.IsDelivered() {
		t.Fatalf("ApplyFederatedDeliveryReceipt: %+v err=%v", rcpt, err)
	}
	// Post-delivery forged receipt from node-c must still fail closed (not return AlreadyApplied).
	if _, err := store.ApplyFederatedDeliveryReceipt(storage.ApplyFederatedDeliveryReceiptInput{
		OriginNode:  nodeA,
		EnvelopeID:  outEnv,
		RemoteNode:  nodeC,
		DeliveredAt: ts(t, 1_350),
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession for post-delivery forged receipt from node-c, got %v", err)
	}

	// Apply federated ack -> started, then duplicate/stale -> AlreadyApplied, then finished.
	ack1, err := store.ApplyFederatedAck(storage.ApplyFederatedAckInput{
		OriginNode: nodeA,
		EnvelopeID: outEnv,
		RemoteNode: nodeB,
		AckStatus:  core.AckStatusStarted,
		AckNote:    strPtr("on it"),
		UpdatedAt:  ts(t, 1_400),
	})
	if err != nil || ack1.Status != storage.FederatedStateApplied || ack1.Message.AckState != core.AckStateStarted || ack1.PreviousAckState != core.AckStateUnacked {
		t.Fatalf("ApplyFederatedAck started: %+v err=%v", ack1, err)
	}
	// Forged ack from node-c after started must fail closed without mutating AckState,
	// including when the forged payload carries an oversized ack_note (auth before payload validation).
	oversizedNote := strings.Repeat("x", core.MaxAckNoteBytes+1)
	if _, err := store.ApplyFederatedAck(storage.ApplyFederatedAckInput{
		OriginNode: nodeA,
		EnvelopeID: outEnv,
		RemoteNode: nodeC,
		AckStatus:  core.AckStatusFinished,
		AckNote:    &oversizedNote,
		UpdatedAt:  ts(t, 1_450),
	}); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession for forged ack with oversized note from node-c, got %v", err)
	}
	ackDup, err := store.ApplyFederatedAck(storage.ApplyFederatedAckInput{
		OriginNode: nodeA,
		EnvelopeID: outEnv,
		RemoteNode: nodeB,
		AckStatus:  core.AckStatusStarted,
		AckNote:    strPtr("on it"),
		UpdatedAt:  ts(t, 1_400),
	})
	if err != nil || ackDup.Status != storage.FederatedStateAlreadyApplied {
		t.Fatalf("expected AlreadyApplied on dup ack, got %+v err=%v", ackDup, err)
	}
	ack2, err := store.ApplyFederatedAck(storage.ApplyFederatedAckInput{
		OriginNode: nodeA,
		EnvelopeID: outEnv,
		RemoteNode: nodeB,
		AckStatus:  core.AckStatusFinished,
		AckNote:    strPtr("done"),
		UpdatedAt:  ts(t, 1_500),
	})
	if err != nil || ack2.Status != storage.FederatedStateApplied || ack2.Message.AckState != core.AckStateFinished || ack2.PreviousAckState != core.AckStateStarted {
		t.Fatalf("ApplyFederatedAck finished: %+v err=%v", ack2, err)
	}

	// Inbound federated message ingest + revoke.
	inEnv := envID(t, 2_000, 2)
	in1, err := store.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:  nodeB,
		EnvelopeID:  inEnv,
		FromSession: sid(t, "remote-b@node-b"),
		ToSession:   sid(t, "local-a"),
		Body:        "inbound remote",
		Now:         ts(t, 2_000),
	})
	if err != nil || in1.Deduplicated || !in1.Message.Status.IsPending() {
		t.Fatalf("IngestFederatedMessage: %+v err=%v", in1, err)
	}
	inDup, err := store.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:  nodeB,
		EnvelopeID:  inEnv,
		FromSession: sid(t, "remote-b@node-b"),
		ToSession:   sid(t, "local-a"),
		Body:        "inbound remote",
		Now:         ts(t, 2_050),
	})
	if err != nil || !inDup.Deduplicated || inDup.Message.ID != in1.Message.ID {
		t.Fatalf("expected dedup inbound ingest, got %+v err=%v", inDup, err)
	}

	rev, err := store.ApplyFederatedRevoke(storage.ApplyFederatedRevokeInput{
		OriginNode: nodeB,
		EnvelopeID: inEnv,
		RevokedAt:  ts(t, 2_100),
	})
	if err != nil || rev.Status != storage.FederatedStateApplied || !rev.Message.Status.IsRevoked() {
		t.Fatalf("ApplyFederatedRevoke: %+v err=%v", rev, err)
	}
}
