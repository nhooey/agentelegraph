package broker

import (
	"context"
	"encoding/json"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

type recordingDispatcher struct {
	mu     sync.Mutex
	events []eventlog.Envelope
	closed bool
}

func (d *recordingDispatcher) Dispatch(_ context.Context, env eventlog.Envelope) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.events = append(d.events, env)
	return nil
}

func (d *recordingDispatcher) Close(_ context.Context) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.closed = true
	return nil
}

func (d *recordingDispatcher) snapshot() []eventlog.Envelope {
	d.mu.Lock()
	defer d.mu.Unlock()
	out := make([]eventlog.Envelope, len(d.events))
	copy(out, d.events)
	return out
}

func (d *recordingDispatcher) countType(eventType eventlog.EventType) int {
	spec, ok := eventlog.LookupSpec(eventType)
	if !ok {
		return 0
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	n := 0
	for _, ev := range d.events {
		if ev.Type == spec.CloudEventsType {
			n++
		}
	}
	return n
}

func assertValidEnvelopes(t *testing.T, envelopes []eventlog.Envelope) {
	t.Helper()
	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog: %v", err)
	}
	for _, ev := range envelopes {
		if err := catalog.ValidateEnvelope(ev); err != nil {
			t.Fatalf("invalid emitted CloudEvent %s: %v", ev.Type, err)
		}
	}
}

func newTestBroker(t *testing.T, mutate func(*BrokerOptions)) (*BrokerService, *ManualClock, *recordingDispatcher) {
	t.Helper()
	clk, err := NewManualClockMillis(1_700_000_000_000)
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}
	disp := &recordingDispatcher{}
	opts := DefaultBrokerOptions()
	opts.Clock = clk
	opts.EventDispatcher = disp
	if mutate != nil {
		mutate(&opts)
	}
	svc := NewBrokerService(storage.NewInMemoryStore(), opts)
	t.Cleanup(func() {
		_ = svc.Shutdown(context.Background())
	})
	return svc, clk, disp
}

func registerSession(t *testing.T, svc *BrokerService, id, vendor string, secret *string) RegisterResponse {
	t.Helper()
	env, err := svc.Register(context.Background(), RegisterParams{
		SessionID:     strPtr(id),
		Vendor:        vendor,
		Workspace:     "/tmp/workspace",
		SessionSecret: secret,
	}, nil, nil)
	if err != nil {
		t.Fatalf("Register(%s): %v", id, err)
	}
	return env.Data
}

func TestRegisterTakeoverReclaimAndAuth(t *testing.T) {
	staticSecret, _ := core.ParseSessionSecret("bot-permanent-secret")
	svc, clk, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.SessionsConfig.TTLSeconds = 60
		opts.StaticIdentities = map[core.SessionId]ResolvedStaticIdentity{
			mustSessionID(t, "static-bot"): {
				Secret:        staticSecret,
				AllowTakeover: true,
			},
			mustSessionID(t, "locked-bot"): {
				Secret:        staticSecret,
				AllowTakeover: false,
			},
		}
	})

	// Dynamic registration, wrong secret rejected, stale reclamation allowed.
	reg := registerSession(t, svc, "alice", "codex", nil)
	if !reg.Created || reg.Session.SessionEpoch != 1 {
		t.Fatalf("unexpected initial reg: %#v", reg)
	}

	_, err := svc.Register(context.Background(), RegisterParams{
		SessionID:     strPtr("alice"),
		Vendor:        "codex",
		Workspace:     "/tmp/workspace",
		SessionSecret: strPtr("wrong-secret"),
	}, nil, nil)
	if !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession, got %v", err)
	}

	// Advance past TTL so alice becomes stale and reclaimable.
	clk.AdvanceSecs(61)
	reclaimed := registerSession(t, svc, "alice", "codex", nil)
	if !reclaimed.Created || reclaimed.Session.SessionEpoch != 2 {
		t.Fatalf("expected epoch 2 reclamation, got %#v", reclaimed)
	}

	// Static identity takeover increments epoch and emits SessionSuperseded.
	bot1 := registerSession(t, svc, "static-bot", "claude", strPtr("bot-permanent-secret"))
	if bot1.Session.SessionEpoch != 1 {
		t.Fatalf("expected epoch 1, got %d", bot1.Session.SessionEpoch)
	}
	bot2 := registerSession(t, svc, "static-bot", "claude", strPtr("bot-permanent-secret"))
	if bot2.Session.SessionEpoch != 2 {
		t.Fatalf("expected epoch 2 after takeover, got %d", bot2.Session.SessionEpoch)
	}
	if disp.countType(eventlog.TypeSessionSuperseded) != 1 {
		t.Fatalf("expected 1 session.superseded event, got %d", disp.countType(eventlog.TypeSessionSuperseded))
	}

	// Static identity with allow_takeover=false rejects takeover while active.
	registerSession(t, svc, "locked-bot", "claude", strPtr("bot-permanent-secret"))
	_, err = svc.Register(context.Background(), RegisterParams{
		SessionID:     strPtr("locked-bot"),
		Vendor:        "claude",
		Workspace:     "/tmp/workspace",
		SessionSecret: strPtr("bot-permanent-secret"),
	}, nil, nil)
	if !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected UnauthorizedSession for locked-bot takeover, got %v", err)
	}

	// Verify all emitted CloudEvents pass schema validation.
	assertValidEnvelopes(t, disp.snapshot())
}

func TestSendIdempotencyBroadcastAndPolicy(t *testing.T) {
	svc, _, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.Policy = core.PolicyConfig{
			Enforce: true,
			Grants: []core.PolicyGrant{
				{From: []string{"coord"}, To: []string{"worker-*"}, Broadcast: true},
				{From: []string{"worker-*"}, To: []string{"coord"}, Broadcast: false},
			},
		}
	})

	coord := registerSession(t, svc, "coord", "codex", nil)
	w1 := registerSession(t, svc, "worker-1", "codex", nil)
	registerSession(t, svc, "worker-2", "codex", nil)
	registerSession(t, svc, "secret-admin", "codex", nil)

	// Direct send with idempotency deduplication.
	send1, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:    strPtr("coord"),
		SessionSecret:  strPtr(coord.SessionSecret),
		ToSession:      strPtr("worker-1"),
		IdempotencyKey: strPtr("idem-1"),
		Body:           "build release",
	}, nil)
	if err != nil {
		t.Fatalf("Send 1: %v", err)
	}
	if send1.Data.Deduplicated {
		t.Fatalf("first send must not be deduplicated")
	}

	sendDup, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:    strPtr("coord"),
		SessionSecret:  strPtr(coord.SessionSecret),
		ToSession:      strPtr("worker-1"),
		IdempotencyKey: strPtr("idem-1"),
		Body:           "build release",
	}, nil)
	if err != nil {
		t.Fatalf("Send dup: %v", err)
	}
	if !sendDup.Data.Deduplicated || sendDup.Data.Message.ID != send1.Data.Message.ID {
		t.Fatalf("expected deduplicated replay with same message ID, got %#v", sendDup.Data)
	}

	// Idempotency conflict with different body fails.
	_, err = svc.Send(context.Background(), SendMessageParams{
		FromSession:    strPtr("coord"),
		SessionSecret:  strPtr(coord.SessionSecret),
		ToSession:      strPtr("worker-1"),
		IdempotencyKey: strPtr("idem-1"),
		Body:           "different body",
	}, nil)
	if !core.HasErrorCode(err, core.ErrCodeIdempotencyConflict) {
		t.Fatalf("expected IdempotencyConflict, got %v", err)
	}

	// Broadcast dry_run and actual send to worker-*.
	dryResp, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("coord"),
		SessionSecret: strPtr(coord.SessionSecret),
		ToFilter:      &query.SessionSelector{SessionID: strPtr("worker-*")},
		DryRun:        true,
		Body:          "sync now",
	}, nil)
	if err != nil {
		t.Fatalf("Send dry_run: %v", err)
	}
	if !dryResp.Data.DryRun || len(dryResp.Data.MatchedSessions) != 2 {
		t.Fatalf("unexpected dry_run response: %#v", dryResp.Data)
	}

	bcastResp, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("coord"),
		SessionSecret: strPtr(coord.SessionSecret),
		ToFilter:      &query.SessionSelector{SessionID: strPtr("worker-*")},
		Body:          "sync now",
	}, nil)
	if err != nil {
		t.Fatalf("Send broadcast: %v", err)
	}
	if len(bcastResp.Data.Deliveries) != 2 {
		t.Fatalf("expected 2 deliveries, got %d", len(bcastResp.Data.Deliveries))
	}

	// Policy denies worker-1 -> secret-admin and emits policy.denied CloudEvent.
	_, err = svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("worker-1"),
		SessionSecret: strPtr(w1.SessionSecret),
		ToSession:     strPtr("secret-admin"),
		Body:          "unauthorized",
	}, nil)
	if !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("expected PolicyDenied, got %v", err)
	}
	if disp.countType(eventlog.TypePolicyDenied) != 1 {
		t.Fatalf("expected 1 policy.denied event, got %d", disp.countType(eventlog.TypePolicyDenied))
	}

	// Broadcast denied when matched set includes uncovered target (secret-admin).
	_, err = svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("coord"),
		SessionSecret: strPtr(coord.SessionSecret),
		ToFilter:      &query.SessionSelector{},
		Body:          "all",
	}, nil)
	if !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("expected PolicyDenied for uncovered broadcast target, got %v", err)
	}

	assertValidEnvelopes(t, disp.snapshot())
}

func TestWaitDrainCancelAndBrokerRestarting(t *testing.T) {
	svc, _, disp := newTestBroker(t, nil)
	alice := registerSession(t, svc, "alice", "codex", nil)
	bob := registerSession(t, svc, "bob", "codex", nil)

	// Immediate drain (timeout_seconds = 0) when empty returns timed_out=true.
	_, drainEmpty, err := svc.Wait(context.Background(), WaitForMessageParams{
		SessionID:      strPtr("bob"),
		SessionSecret:  strPtr(bob.SessionSecret),
		TimeoutSeconds: i64Ptr(0),
	}, nil, nil)
	if err != nil {
		t.Fatalf("Wait 0 empty: %v", err)
	}
	if !drainEmpty.Data.TimedOut || len(drainEmpty.Data.Messages) != 0 {
		t.Fatalf("expected timed_out=true, got %#v", drainEmpty.Data)
	}

	// Parked unbounded wait (-1) wakes immediately when a message arrives.
	waitDone := make(chan WaitForMessageResponse, 1)
	go func() {
		_, resp, wErr := svc.Wait(context.Background(), WaitForMessageParams{
			SessionID:      strPtr("bob"),
			SessionSecret:  strPtr(bob.SessionSecret),
			TimeoutSeconds: i64Ptr(-1),
		}, nil, nil)
		if wErr != nil {
			t.Errorf("Wait -1: %v", wErr)
			return
		}
		waitDone <- resp.Data
	}()

	deadline := time.Now().Add(time.Second)
	for svc.ActiveWaiterCount() == 0 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	if svc.ActiveWaiterCount() != 1 {
		t.Fatalf("expected 1 parked waiter")
	}

	sendResp, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("bob"),
		Body:          "hello bob",
	}, nil)
	if err != nil {
		t.Fatalf("Send: %v", err)
	}
	if sendResp.Data.RecipientStatus == nil || *sendResp.Data.RecipientStatus != core.RecipientStatusListening {
		t.Fatalf("expected listening recipient status, got %v", sendResp.Data.RecipientStatus)
	}

	select {
	case got := <-waitDone:
		if len(got.Messages) != 1 || got.TimedOut || got.Cancelled {
			t.Fatalf("unexpected wait response: %#v", got)
		}
	case <-time.After(2 * time.Second):
		t.Fatalf("timed out waiting for parked waiter to receive message")
	}

	// Scoped waiter cancellation returns cancelled=true, broker_restarting=false.
	cancelDone := make(chan WaitForMessageResponse, 1)
	go func() {
		_, resp, wErr := svc.Wait(context.Background(), WaitForMessageParams{
			SessionID:      strPtr("bob"),
			SessionSecret:  strPtr(bob.SessionSecret),
			TimeoutSeconds: i64Ptr(-1),
		}, nil, nil)
		if wErr != nil {
			t.Errorf("Wait cancel: %v", wErr)
			return
		}
		cancelDone <- resp.Data
	}()
	for svc.ActiveWaiterCount() == 0 {
		time.Sleep(5 * time.Millisecond)
	}
	if !svc.CancelWaiter(mustSessionID(t, "bob")) {
		t.Fatalf("expected CancelWaiter to return true")
	}
	select {
	case got := <-cancelDone:
		if !got.Cancelled || got.BrokerRestarting {
			t.Fatalf("expected cancelled=true, broker_restarting=false, got %#v", got)
		}
	case <-time.After(2 * time.Second):
		t.Fatalf("timed out waiting for cancelled waiter")
	}

	// BeginShutdown unblocks parked waiters with broker_restarting=true.
	restartDone := make(chan WaitForMessageResponse, 1)
	go func() {
		_, resp, wErr := svc.Wait(context.Background(), WaitForMessageParams{
			SessionID:      strPtr("bob"),
			SessionSecret:  strPtr(bob.SessionSecret),
			TimeoutSeconds: i64Ptr(-1),
		}, nil, nil)
		if wErr != nil {
			t.Errorf("Wait shutdown: %v", wErr)
			return
		}
		restartDone <- resp.Data
	}()
	for svc.ActiveWaiterCount() == 0 {
		time.Sleep(5 * time.Millisecond)
	}
	if n := svc.BeginShutdown(); n != 1 {
		t.Fatalf("expected BeginShutdown to cancel 1 waiter, got %d", n)
	}
	select {
	case got := <-restartDone:
		if !got.Cancelled || !got.BrokerRestarting {
			t.Fatalf("expected cancelled=true, broker_restarting=true, got %#v", got)
		}
	case <-time.After(2 * time.Second):
		t.Fatalf("timed out waiting for broker_restarting waiter")
	}

	if disp.countType(eventlog.TypeMessageDelivered) < 1 {
		t.Fatalf("expected message.delivered CloudEvent")
	}
}

func TestWaitReplySecondsCorrelatedDelivery(t *testing.T) {
	svc, _, _ := newTestBroker(t, nil)
	alice := registerSession(t, svc, "alice", "claude", nil)
	bob := registerSession(t, svc, "bob", "claude", nil)

	// Register a ClaudeMcpChannel push channel on alice to verify scoped reply waiter takes precedence.
	pushed := make(chan channels.MCPNotification, 4)
	svc.PushChannels().Register(mustSessionID(t, "alice"), channels.ClaudeMcpChannel(channels.MCPNotifierFunc(func(_ context.Context, n channels.MCPNotification) error {
		pushed <- n
		return nil
	})))

	replyDone := make(chan SendMessageResponse, 1)
	go func() {
		resp, err := svc.Send(context.Background(), SendMessageParams{
			FromSession:      strPtr("alice"),
			SessionSecret:    strPtr(alice.SessionSecret),
			ToSession:        strPtr("bob"),
			ThreadID:         strPtr("rpc-1"),
			Body:             "ping",
			WaitReplySeconds: u64Ptr(5),
		}, nil)
		if err != nil {
			t.Errorf("Send wait_reply: %v", err)
			return
		}
		replyDone <- resp.Data
	}()

	// Wait for alice's scoped reply waiter to be registered.
	deadline := time.Now().Add(time.Second)
	for !svc.WakeupHub().HasActiveWaiter(mustSessionID(t, "alice")) && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}

	// Bob replies on matching thread "rpc-1".
	_, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("bob"),
		SessionSecret: strPtr(bob.SessionSecret),
		ToSession:     strPtr("alice"),
		ThreadID:      strPtr("rpc-1"),
		Body:          "pong",
	}, nil)
	if err != nil {
		t.Fatalf("Bob reply Send: %v", err)
	}

	select {
	case got := <-replyDone:
		if got.Reply == nil || got.ReplyTimedOut {
			t.Fatalf("expected correlated reply, got %#v", got)
		}
		if got.Reply.Body == nil || *got.Reply.Body != "pong" {
			t.Fatalf("unexpected reply body: %#v", got.Reply)
		}
	case <-time.After(2 * time.Second):
		t.Fatalf("timed out waiting for correlated reply")
	}

	// Scoped reply waiter took precedence so push channel must NOT have received a duplicate push.
	select {
	case notif := <-pushed:
		t.Fatalf("scoped reply should not also push to channel, got %#v", notif)
	default:
	}
}

func TestAckLeasesRedeliveryRevokeAndGetMessage(t *testing.T) {
	svc, clk, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.MessagesConfig.DefaultAckTimeoutSeconds = 30
		opts.MessagesConfig.RedeliverOnAckTimeout = true
		opts.MessagesConfig.MaxDeliveryAttempts = 2
	})
	alice := registerSession(t, svc, "alice", "codex", nil)
	bob := registerSession(t, svc, "bob", "codex", nil)

	// Send with require_ack=true.
	sent, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("bob"),
		Body:          "do work",
		RequireAck:    boolPtr(true),
	}, nil)
	if err != nil {
		t.Fatalf("Send require_ack: %v", err)
	}
	msgID := sent.Data.Message.ID.Int64()

	// First drain delivers attempt 1.
	_, w1, err := svc.Wait(context.Background(), WaitForMessageParams{
		SessionID:      strPtr("bob"),
		SessionSecret:  strPtr(bob.SessionSecret),
		TimeoutSeconds: i64Ptr(0),
	}, nil, nil)
	if err != nil || len(w1.Data.Messages) != 1 || w1.Data.Messages[0].DeliveryAttempts != 1 {
		t.Fatalf("first drain failed: %v, %#v", err, w1.Data)
	}

	// Advance past 30s lease without ack; GetMessage reports ack_expired=true.
	clk.AdvanceSecs(31)
	statusResp, err := svc.GetMessage(strPtr("alice"), strPtr(alice.SessionSecret), msgID, nil)
	if err != nil || !statusResp.Message.AckExpired {
		t.Fatalf("expected AckExpired=true, got %v, %#v", err, statusResp)
	}

	// Second drain auto-redelivers attempt 2 and emits message.redelivered.
	_, w2, err := svc.Wait(context.Background(), WaitForMessageParams{
		SessionID:      strPtr("bob"),
		SessionSecret:  strPtr(bob.SessionSecret),
		TimeoutSeconds: i64Ptr(0),
	}, nil, nil)
	if err != nil || len(w2.Data.Messages) != 1 || w2.Data.Messages[0].DeliveryAttempts != 2 {
		t.Fatalf("redelivery drain failed: %v, %#v", err, w2.Data)
	}
	if disp.countType(eventlog.TypeMessageRedelivered) != 1 {
		t.Fatalf("expected 1 message.redelivered event, got %d", disp.countType(eventlog.TypeMessageRedelivered))
	}

	// Bob acknowledges finished with a note.
	ackResp, err := svc.Ack(context.Background(), AckMessageParams{
		SessionID:     strPtr("bob"),
		SessionSecret: strPtr(bob.SessionSecret),
		MessageID:     msgID,
		Status:        core.AckStatusFinished,
		Note:          strPtr("completed cleanly"),
	}, nil)
	if err != nil || ackResp.Data.Message.AckState != core.AckStateFinished {
		t.Fatalf("Ack failed: %v, %#v", err, ackResp.Data)
	}
	if disp.countType(eventlog.TypeAckUpdated) != 1 {
		t.Fatalf("expected 1 ack.updated event, got %d", disp.countType(eventlog.TypeAckUpdated))
	}

	// Send another message and revoke it before delivery.
	sent2, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("bob"),
		Body:          "cancel me",
	}, nil)
	if err != nil {
		t.Fatalf("Send 2: %v", err)
	}
	rev, err := svc.Revoke(context.Background(), RevokeMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		MessageID:     sent2.Data.Message.ID.Int64(),
	}, nil)
	if err != nil || !rev.Data.Message.Status.IsRevoked() {
		t.Fatalf("Revoke failed: %v, %#v", err, rev.Data)
	}
	if disp.countType(eventlog.TypeMessageRevoked) != 1 {
		t.Fatalf("expected 1 message.revoked event, got %d", disp.countType(eventlog.TypeMessageRevoked))
	}
	assertValidEnvelopes(t, disp.snapshot())
}

func TestAlertSweeperUnreadTimeoutAndAckExpiryOnFakeClock(t *testing.T) {
	svc, clk, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.MessagesConfig.DefaultUnreadAlertAfterSeconds = 20
		opts.MessagesConfig.DefaultAckTimeoutSeconds = 15
		opts.MessagesConfig.UnreadAlertPollIntervalMs = 10
	})
	alice := registerSession(t, svc, "alice", "claude", nil)
	bob := registerSession(t, svc, "bob", "claude", nil)

	// Attach ClaudeMcpChannel to alice to observe alert push fan-out.
	pushed := make(chan channels.MCPNotification, 8)
	svc.PushChannels().Register(mustSessionID(t, "alice"), channels.ClaudeMcpChannel(channels.MCPNotifierFunc(func(_ context.Context, n channels.MCPNotification) error {
		pushed <- n
		return nil
	})))

	// Message 1: unread timeout alert after 20s.
	_, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("bob"),
		Body:          "please read",
	}, nil)
	if err != nil {
		t.Fatalf("Send 1: %v", err)
	}

	// Message 2: require_ack=true, delivered and marked started, then lease expires after 15s.
	sentAck, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:                strPtr("alice"),
		SessionSecret:              strPtr(alice.SessionSecret),
		ToSession:                  strPtr("bob"),
		Body:                       "long task",
		RequireAck:                 boolPtr(true),
		NotifyIfUnreadAfterSeconds: u64Ptr(0),
	}, nil)
	if err != nil {
		t.Fatalf("Send 2: %v", err)
	}
	_, err = svc.Ack(context.Background(), AckMessageParams{
		SessionID:     strPtr("bob"),
		SessionSecret: strPtr(bob.SessionSecret),
		MessageID:     sentAck.Data.Message.ID.Int64(),
		Status:        core.AckStatusStarted,
	}, nil)
	if err != nil {
		t.Fatalf("Ack started: %v", err)
	}

	// Advance fake clock by 25s (past both 15s ack lease and 20s unread timeout).
	clk.AdvanceSecs(25)

	// Start supervised background AlertSweeper and wait for both alerts to arrive on alice's push channel.
	sweeper := svc.StartAlertSweeper(context.Background())
	defer sweeper.Stop()

	receivedKinds := map[string]bool{}
	timeout := time.After(2 * time.Second)
	for len(receivedKinds) < 2 {
		select {
		case notif := <-pushed:
			if kind, ok := notif.Params.Meta[alerts.AlertMetaKindKey].(string); ok {
				receivedKinds[kind] = true
			}
		case <-timeout:
			t.Fatalf("timed out waiting for alert sweeps; received: %#v", receivedKinds)
		}
	}

	if !receivedKinds[alerts.AlertKindUnreadTimeout] || !receivedKinds[alerts.AlertKindAckTimeout] {
		t.Fatalf("expected both unread_timeout and ack_timeout alerts, got %#v", receivedKinds)
	}
	if disp.countType(eventlog.TypeAlertUnreadTimeout) != 1 || disp.countType(eventlog.TypeAlertAckExpiry) != 1 {
		t.Fatalf("expected 1 unread_timeout and 1 ack_expiry CloudEvent, got unread=%d ack=%d",
			disp.countType(eventlog.TypeAlertUnreadTimeout),
			disp.countType(eventlog.TypeAlertAckExpiry))
	}

	sweeper.Stop()
	assertValidEnvelopes(t, disp.snapshot())
}

func TestWakeRunnerCooldownTimeoutAndDirectArgvExecution(t *testing.T) {
	// Part 1: Cooldown + single-flight coalescing + cold-start seeding with mock WakeExecutor.
	var invocations atomic.Int32
	gate := make(chan struct{})
	firstStarted := make(chan WakeRequest, 1)

	botSecret, _ := core.ParseSessionSecret("wake-bot-secret")
	svc, clk, _ := newTestBroker(t, func(opts *BrokerOptions) {
		opts.StaticIdentities = map[core.SessionId]ResolvedStaticIdentity{
			mustSessionID(t, "wake-bot"): {
				Secret:        botSecret,
				SecretEnv:     strPtr("WAKE_BOT_SECRET"),
				AllowTakeover: true,
				Wake: &ResolvedWakeConfig{
					Command:         []string{"/bin/echo", "wake"},
					CooldownSeconds: 30,
					TimeoutSeconds:  10,
				},
			},
			mustSessionID(t, "other-bot"): {
				Secret:        botSecret,
				SecretEnv:     strPtr("OTHER_BOT_SECRET"),
				AllowTakeover: true,
			},
		}
		opts.WakeExecutor = WakeExecutorFunc(func(ctx context.Context, req WakeRequest) WakeExecutionOutcome {
			n := invocations.Add(1)
			if n == 1 {
				firstStarted <- req
				select {
				case <-gate:
				case <-ctx.Done():
					return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
				}
			}
			code := 0
			return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
		})
	})

	alice := registerSession(t, svc, "alice", "codex", nil)

	// Cold-start send to unregistered static identity wake-bot seeds dormant row and wakes it.
	_, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("wake-bot"),
		Body:          "wake up 1",
	}, nil)
	if err != nil {
		t.Fatalf("Send 1 to wake-bot: %v", err)
	}

	var req1 WakeRequest
	select {
	case req1 = <-firstStarted:
	case <-time.After(time.Second):
		t.Fatalf("expected first wake invocation")
	}
	// Sibling secret env var must be scrubbed, while target's own secret_env is preserved.
	if len(req1.ScrubEnvVars) != 1 || req1.ScrubEnvVars[0] != "OTHER_BOT_SECRET" {
		t.Fatalf("unexpected ScrubEnvVars: %#v", req1.ScrubEnvVars)
	}

	// Second send while first is in-flight coalesces (single-flight).
	_, err = svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("wake-bot"),
		Body:          "wake up 2",
	}, nil)
	if err != nil {
		t.Fatalf("Send 2 to wake-bot: %v", err)
	}
	if invocations.Load() != 1 {
		t.Fatalf("expected single-flight (1 invocation), got %d", invocations.Load())
	}

	// Finish first wake; still within 30s cooldown so it won't immediately fire a second wake.
	close(gate)
	svc.WakeRunner().DrainTasks()
	if invocations.Load() != 1 {
		t.Fatalf("expected cooldown to suppress immediate second wake, got %d", invocations.Load())
	}

	// Advance past cooldown and send again -> triggers second wake.
	clk.AdvanceSecs(31)
	_, err = svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("wake-bot"),
		Body:          "wake up 3",
	}, nil)
	if err != nil {
		t.Fatalf("Send 3 to wake-bot: %v", err)
	}
	svc.WakeRunner().DrainTasks()
	if invocations.Load() != 2 {
		t.Fatalf("expected 2 wake invocations after cooldown, got %d", invocations.Load())
	}

	// Part 2: ProcessWakeExecutor direct argv execution + working_dir + timeout enforcement.
	tmpDir := t.TempDir()
	outFile := filepath.Join(tmpDir, "ran.txt")
	exec := ProcessWakeExecutor{}
	outcome := exec.Execute(context.Background(), WakeRequest{
		SessionID:   mustSessionID(t, "wake-bot"),
		MessageID:   func() core.MessageId { id, _ := core.NewMessageId(1); return id }(),
		FromSession: mustSessionID(t, "alice"),
		Command:     []string{"/usr/bin/touch", outFile},
		WorkingDir:  &tmpDir,
		Timeout:     5 * time.Second,
	})
	if outcome.Kind != WakeOutcomeExited || outcome.ExitCode == nil || *outcome.ExitCode != 0 {
		t.Fatalf("expected clean exit 0 from ProcessWakeExecutor, got %#v", outcome)
	}
	if _, err := os.Stat(outFile); err != nil {
		t.Fatalf("expected touch to create %s: %v", outFile, err)
	}

	// Timeout enforcement on slow process.
	timedOut := exec.Execute(context.Background(), WakeRequest{
		SessionID:   mustSessionID(t, "wake-bot"),
		MessageID:   func() core.MessageId { id, _ := core.NewMessageId(2); return id }(),
		FromSession: mustSessionID(t, "alice"),
		Command:     []string{"/bin/sleep", "5"},
		Timeout:     50 * time.Millisecond,
	})
	if timedOut.Kind != WakeOutcomeTimedOut {
		t.Fatalf("expected WakeOutcomeTimedOut, got %#v", timedOut)
	}
}

func TestQueryBodyScopeAndHealthMetrics(t *testing.T) {
	svc, _, _ := newTestBroker(t, nil)
	alice := registerSession(t, svc, "alice", "codex", nil)
	registerSession(t, svc, "bob", "codex", nil)
	registerSession(t, svc, "eve", "codex", nil)

	_, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:   strPtr("alice"),
		SessionSecret: strPtr(alice.SessionSecret),
		ToSession:     strPtr("bob"),
		Body:          "private",
	}, nil)
	if err != nil {
		t.Fatalf("Send: %v", err)
	}

	eveID := mustSessionID(t, "eve")
	aliceID := mustSessionID(t, "alice")

	// Eve cannot query message bodies between alice and bob.
	_, err = svc.Query(context.Background(), query.MessagesQuery(query.MessageFilter{
		FromSession: strPtr("alice"),
		ToSession:   strPtr("bob"),
	}), &eveID)
	if !HasBrokerErrorKind(err, ErrKindForbiddenBodyScope) {
		t.Fatalf("expected ForbiddenBodyScope for eve, got %v", err)
	}

	// Alice can query her own messages.
	aliceMsgs, err := svc.Query(context.Background(), query.MessagesQuery(query.MessageFilter{
		FromSession: strPtr("alice"),
		ToSession:   strPtr("bob"),
	}), &aliceID)
	if err != nil || len(aliceMsgs.Data.Messages) != 1 {
		t.Fatalf("expected 1 message for alice, got %v, %#v", err, aliceMsgs.Data)
	}

	// Eve can query metadata-only (include_body=false).
	metaOnly := query.MessagesQuery(query.MessageFilter{
		FromSession: strPtr("alice"),
		ToSession:   strPtr("bob"),
	})
	metaOnly.IncludeBody = boolPtr(false)
	if _, err := svc.Query(context.Background(), metaOnly, &eveID); err != nil {
		t.Fatalf("expected metadata-only query to succeed for eve, got %v", err)
	}

	metrics, err := svc.HealthMetrics()
	if err != nil {
		t.Fatalf("HealthMetrics: %v", err)
	}
	if metrics.ActiveSessions != 3 || metrics.PendingMessages != 1 {
		t.Fatalf("unexpected HealthMetrics: %#v", metrics)
	}
}

func TestPruneExpiredEmitsValidCloudEvent(t *testing.T) {
	svc, clk, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.SessionsConfig.TTLSeconds = 60
	})
	registerSession(t, svc, "ephemeral", "codex", nil)

	// Advance past TTL so ephemeral becomes stale and eligible for pruning.
	clk.AdvanceSecs(61)

	pruned, err := svc.PruneExpired(context.Background())
	if err != nil {
		t.Fatalf("PruneExpired: %v", err)
	}
	if pruned != 1 {
		t.Fatalf("expected 1 pruned session, got %d", pruned)
	}
	if disp.countType(eventlog.TypeSessionPruned) != 1 {
		t.Fatalf("expected 1 session.pruned CloudEvent, got %d", disp.countType(eventlog.TypeSessionPruned))
	}
	assertValidEnvelopes(t, disp.snapshot())
}

func TestWakeRunnerConcurrentMaybeWakeAndShutdown(t *testing.T) {
	now, err := core.NewTimestampMs(1_700_000_000_000)
	if err != nil {
		t.Fatalf("NewTimestampMs: %v", err)
	}
	mid, err := core.NewMessageId(1)
	if err != nil {
		t.Fatalf("NewMessageId: %v", err)
	}
	wakeCfg := &ResolvedWakeConfig{
		Command:         []string{"/usr/bin/true"},
		CooldownSeconds: 1,
		TimeoutSeconds:  5,
	}

	for iter := range 20 {
		runner := NewWakeRunner(
			context.Background(),
			WakeExecutorFunc(func(ctx context.Context, _ WakeRequest) WakeExecutionOutcome {
				select {
				case <-ctx.Done():
					return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
				case <-time.After(2 * time.Millisecond):
					code := 0
					return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
				}
			}),
			nil,
			nil,
			nil,
		)

		var producers sync.WaitGroup
		for g := range 6 {
			producers.Add(1)
			go func(idx int) {
				defer producers.Done()
				sid := mustSessionID(t, "bot-"+string(rune('a'+idx)))
				msg := core.MessageRecord{
					ID:          mid,
					FromSession: mustSessionID(t, "alice"),
					ToSession:   sid,
					Body:        "ping",
					Status:      core.PendingStatus(),
					CreatedAt:   now,
				}
				for range 10 {
					runner.MaybeWake(msg, wakeCfg, false, now)
				}
			}(g)
		}

		// Concurrently trigger Shutdown while producers are racing MaybeWake.
		if err := runner.Shutdown(context.Background()); err != nil {
			t.Fatalf("iter %d Shutdown: %v", iter, err)
		}
		producers.Wait()
	}
}

func TestWakeRunnerFollowupPreservesSingleFlightInFlight(t *testing.T) {
	now, err := core.NewTimestampMs(1_700_000_000_000)
	if err != nil {
		t.Fatalf("NewTimestampMs: %v", err)
	}
	sid := mustSessionID(t, "sf-bot")
	from := mustSessionID(t, "alice")
	mid1, _ := core.NewMessageId(1)
	mid2, _ := core.NewMessageId(2)
	mid3, _ := core.NewMessageId(3)

	var concurrent atomic.Int32
	var maxConcurrent atomic.Int32
	var totalRuns atomic.Int32

	wake1Started := make(chan struct{})
	wake1Release := make(chan struct{})
	wake2Started := make(chan struct{})
	wake2Release := make(chan struct{})

	runner := NewWakeRunner(
		context.Background(),
		WakeExecutorFunc(func(ctx context.Context, _ WakeRequest) WakeExecutionOutcome {
			cur := concurrent.Add(1)
			defer concurrent.Add(-1)
			for {
				prev := maxConcurrent.Load()
				if cur <= prev || maxConcurrent.CompareAndSwap(prev, cur) {
					break
				}
			}
			run := totalRuns.Add(1)
			switch run {
			case 1:
				close(wake1Started)
				select {
				case <-wake1Release:
				case <-ctx.Done():
					return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
				}
			case 2:
				close(wake2Started)
				select {
				case <-wake2Release:
				case <-ctx.Done():
					return WakeExecutionOutcome{Kind: WakeOutcomeCancelled}
				}
			}
			code := 0
			return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
		}),
		nil,
		nil,
		nil,
	)
	defer func() { _ = runner.Shutdown(context.Background()) }()

	wakeCfg := &ResolvedWakeConfig{
		Command:         []string{"/usr/bin/true"},
		CooldownSeconds: 0,
		TimeoutSeconds:  5,
	}

	makeMsg := func(id core.MessageId) core.MessageRecord {
		return core.MessageRecord{
			ID:          id,
			FromSession: from,
			ToSession:   sid,
			Body:        "ping",
			Status:      core.PendingStatus(),
			CreatedAt:   now,
		}
	}

	if st := runner.MaybeWake(makeMsg(mid1), wakeCfg, false, now); !st.Triggered {
		t.Fatalf("expected wake 1 to trigger, got %+v", st)
	}
	<-wake1Started

	// Enqueue follow-up while wake 1 is still running.
	if st := runner.MaybeWake(makeMsg(mid2), wakeCfg, false, now); st.Triggered || st.Skip != WakeSkipInFlight {
		t.Fatalf("expected wake 2 to coalesce as WakeSkipInFlight, got %+v", st)
	}

	// Complete wake 1 -> immediately launches wake 2 inside runWakeTask's maybeDispatchFollowup.
	close(wake1Release)
	select {
	case <-wake2Started:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for follow-up wake 2 to start")
	}

	// Give wake 1's goroutine a moment to unwind its defer; wake 2 must keep InFlight == true.
	time.Sleep(15 * time.Millisecond)
	if got := runner.InFlightCount(); got != 1 {
		t.Fatalf("InFlightCount during wake 2 = %d, want 1 (wake 1 defer clobbered InFlight)", got)
	}

	// A third arrival during wake 2 must be skipped as WakeSkipInFlight, never spawned concurrently.
	if st := runner.MaybeWake(makeMsg(mid3), wakeCfg, false, now); st.Triggered || st.Skip != WakeSkipInFlight {
		t.Fatalf("expected wake 3 during wake 2 to skip as WakeSkipInFlight, got %+v", st)
	}

	close(wake2Release)
	runner.DrainTasks()

	if maxConcurrent.Load() != 1 {
		t.Fatalf("single-flight violated: maxConcurrent = %d, want 1", maxConcurrent.Load())
	}
	if totalRuns.Load() != 3 {
		t.Fatalf("totalRuns = %d, want 3 (wake 1, follow-up wake 2, follow-up wake 3)", totalRuns.Load())
	}
}

type fakeWakeProbe struct {
	mu      sync.Mutex
	now     core.TimestampMs
	pending bool
}

func (p *fakeWakeProbe) HasPendingMessages(_ context.Context, _ core.SessionId) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.pending
}

func (p *fakeWakeProbe) HasActiveListener(_ core.SessionId) bool { return false }

func (p *fakeWakeProbe) NowMs() (core.TimestampMs, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.now, true
}

func (p *fakeWakeProbe) advance(ms int64) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.now, _ = core.NewTimestampMs(p.now.Int64() + ms)
}

func TestWakeRunnerCooldownTimerReschedulesWhenClearedBeforeFollowup(t *testing.T) {
	start, _ := core.NewTimestampMs(1_700_000_000_000)
	probe := &fakeWakeProbe{now: start, pending: true}
	sid := mustSessionID(t, "timer-bot")
	from := mustSessionID(t, "alice")
	mid1, _ := core.NewMessageId(1)
	mid2, _ := core.NewMessageId(2)

	var runs atomic.Int32
	wake2Done := make(chan struct{})

	runner := NewWakeRunner(
		context.Background(),
		WakeExecutorFunc(func(_ context.Context, _ WakeRequest) WakeExecutionOutcome {
			if runs.Add(1) == 2 {
				close(wake2Done)
			}
			code := 0
			return WakeExecutionOutcome{Kind: WakeOutcomeExited, ExitCode: &code}
		}),
		nil,
		nil,
		probe,
	)
	defer func() { _ = runner.Shutdown(context.Background()) }()

	wakeCfg := &ResolvedWakeConfig{
		Command:         []string{"/usr/bin/true"},
		CooldownSeconds: 1,
		TimeoutSeconds:  5,
	}

	// Trigger wake 1 at t=0.
	if st := runner.MaybeWake(core.MessageRecord{
		ID: mid1, FromSession: from, ToSession: sid, Body: "1", Status: core.PendingStatus(), CreatedAt: start,
	}, wakeCfg, false, start); !st.Triggered {
		t.Fatalf("expected wake 1 to trigger, got %+v", st)
	}
	runner.DrainTasks()

	// Advance fake clock to 990ms (10ms left in 1s cooldown) so the cooldown timer fires in 10ms,
	// while probe.now is still 990ms (10ms short of cooldown expiry!). Because TimerScheduled
	// is cleared BEFORE maybeDispatchFollowup, the timer MUST reschedule a new 10ms timer
	// instead of stranding the pending follow-up forever.
	probe.advance(990)
	now990, _ := probe.NowMs()
	if st := runner.MaybeWake(core.MessageRecord{
		ID: mid2, FromSession: from, ToSession: sid, Body: "2", Status: core.PendingStatus(), CreatedAt: now990,
	}, wakeCfg, false, now990); st.Triggered || st.Skip != WakeSkipCooldown {
		t.Fatalf("expected WakeSkipCooldown at 990ms, got %+v", st)
	}

	// Let the first 10ms timer fire while fake clock is still at 990ms, forcing a reschedule.
	time.Sleep(35 * time.Millisecond)
	if runs.Load() != 1 {
		t.Fatalf("expected wake 2 not to run before cooldown elapsed, got %d", runs.Load())
	}

	// Now advance fake clock past 1000ms; the rescheduled timer must wake and run wake 2!
	probe.advance(20)
	select {
	case <-wake2Done:
	case <-time.After(2 * time.Second):
		t.Fatal("pending follow-up wake was stranded because TimerScheduled stayed true across maybeDispatchFollowup")
	}
}

func TestProcessWakeExecutorScrubsSensitiveAndHarnessEnvVars(t *testing.T) {
	mid, _ := core.NewMessageId(7)
	req := WakeRequest{
		SessionID:    mustSessionID(t, "wake-bot"),
		MessageID:    mid,
		FromSession:  mustSessionID(t, "alice"),
		ScrubEnvVars: []string{"OTHER_BOT_SECRET"},
	}

	baseEnv := []string{
		"PATH=/usr/bin:/bin",
		"WAKE_BOT_SECRET=keep-me",
		"OTHER_BOT_SECRET=scrub-sibling",
		"CLAUDECODE=1",
		"CLAUDE_SESSION_ID=claude-123",
		"ANTIGRAVITY_CONVERSATION_ID=conv-1",
		"ANTIGRAVITY_LS_ADDRESS=127.0.0.1:9999",
		"ANTIGRAVITY_CSRF_TOKEN=csrf-secret",
		"GROK_SESSION_ID=grok-123",
		"TMUX=/tmp/tmux-1000/default,1,0",
		"TMUX_PANE=%3",
		"TMUX_TMPDIR=/tmp/tmux",
		"AGENTELEGRAPH_ADMIN_TOKEN=admin-secret",
		"AGENTELEGRAPH_SESSION_SECRET=session-secret",
	}

	filtered := filterWakeEnv(baseEnv, req)
	envMap := make(map[string]string, len(filtered))
	for _, kv := range filtered {
		k, v, _ := strings.Cut(kv, "=")
		envMap[k] = v
	}

	mustBeScrubbed := []string{
		"OTHER_BOT_SECRET",
		"CLAUDECODE",
		"CLAUDE_SESSION_ID",
		"ANTIGRAVITY_CONVERSATION_ID",
		"ANTIGRAVITY_LS_ADDRESS",
		"ANTIGRAVITY_CSRF_TOKEN",
		"GROK_SESSION_ID",
		"TMUX",
		"TMUX_PANE",
		"TMUX_TMPDIR",
		"AGENTELEGRAPH_ADMIN_TOKEN",
		"AGENTELEGRAPH_SESSION_SECRET",
	}
	for _, key := range mustBeScrubbed {
		if val, exists := envMap[key]; exists {
			t.Fatalf("expected %s to be scrubbed from wake env, got %q", key, val)
		}
	}
	if envMap["WAKE_BOT_SECRET"] != "keep-me" {
		t.Fatalf("expected WAKE_BOT_SECRET to be preserved, got %q", envMap["WAKE_BOT_SECRET"])
	}
	if envMap[EnvWakeSessionID] != "wake-bot" {
		t.Fatalf("expected %s=wake-bot, got %q", EnvWakeSessionID, envMap[EnvWakeSessionID])
	}

	// End-to-end subprocess verification when printenv is available.
	printenvPath, err := exec.LookPath("printenv")
	if err != nil {
		return
	}
	t.Setenv("CLAUDECODE", "1")
	t.Setenv("ANTIGRAVITY_LS_ADDRESS", "127.0.0.1:9999")
	t.Setenv("GROK_SESSION_ID", "grok-1")
	t.Setenv("TMUX_PANE", "%1")
	t.Setenv("AGENTELEGRAPH_ADMIN_TOKEN", "admin-tok")
	t.Setenv("WAKE_BOT_SECRET", "keep-me")

	execRunner := ProcessWakeExecutor{}
	for _, scrubbedKey := range []string{"CLAUDECODE", "ANTIGRAVITY_LS_ADDRESS", "GROK_SESSION_ID", "TMUX_PANE", "AGENTELEGRAPH_ADMIN_TOKEN"} {
		r := req
		r.Command = []string{printenvPath, scrubbedKey}
		r.Timeout = 5 * time.Second
		out := execRunner.Execute(context.Background(), r)
		if out.Kind != WakeOutcomeExited || out.ExitCode == nil || *out.ExitCode == 0 {
			t.Fatalf("expected scrubbed env %s to be absent in child subprocess, got %+v", scrubbedKey, out)
		}
	}
	keepReq := req
	keepReq.Command = []string{printenvPath, "WAKE_BOT_SECRET"}
	keepReq.Timeout = 5 * time.Second
	if out := execRunner.Execute(context.Background(), keepReq); out.Kind != WakeOutcomeExited || out.ExitCode == nil || *out.ExitCode != 0 {
		t.Fatalf("expected WAKE_BOT_SECRET to be preserved in child subprocess, got %+v", out)
	}
}

func TestResolveWaitTimeoutClampsOverflow(t *testing.T) {
	// MaxUint64 maxWaitSeconds with unbounded requested (-1) clamps to MaxInt64 duration (positive).
	negOne := int64(-1)
	got, err := resolveWaitTimeout(&negOne, math.MaxUint64)
	if err != nil || got == nil || *got != time.Duration(math.MaxInt64) {
		t.Fatalf("resolveWaitTimeout(-1, MaxUint64) = (%v, %v), want (%v, nil)", got, err, time.Duration(math.MaxInt64))
	}

	// MaxInt64 requested with finite maxWaitSeconds clamps to maxWaitSeconds.
	maxI64 := int64(math.MaxInt64)
	got, err = resolveWaitTimeout(&maxI64, 45)
	if err != nil || got == nil || *got != 45*time.Second {
		t.Fatalf("resolveWaitTimeout(MaxInt64, 45) = (%v, %v), want (45s, nil)", got, err)
	}

	// MaxInt64 requested with unlimited maxWaitSeconds (0) clamps to MaxInt64 duration (positive).
	got, err = resolveWaitTimeout(&maxI64, 0)
	if err != nil || got == nil || *got != time.Duration(math.MaxInt64) {
		t.Fatalf("resolveWaitTimeout(MaxInt64, 0) = (%v, %v), want (%v, nil)", got, err, time.Duration(math.MaxInt64))
	}

	// Finite requested with MaxUint64 maxWaitSeconds preserves requested duration.
	thirty := int64(30)
	got, err = resolveWaitTimeout(&thirty, math.MaxUint64)
	if err != nil || got == nil || *got != 30*time.Second {
		t.Fatalf("resolveWaitTimeout(30, MaxUint64) = (%v, %v), want (30s, nil)", got, err)
	}

	// Heartbeat interval clamps large uint64 TTL safely to 300s without overflow.
	if hb := waitHeartbeatInterval(math.MaxUint64); hb != 300*time.Second {
		t.Fatalf("waitHeartbeatInterval(MaxUint64) = %v, want 300s", hb)
	}
}

func TestAlertCloudEventsReportConfiguredTimeoutsAndDeliveryAttempts(t *testing.T) {
	svc, clk, disp := newTestBroker(t, func(opts *BrokerOptions) {
		opts.MessagesConfig.DefaultUnreadAlertAfterSeconds = 60
		opts.MessagesConfig.DefaultAckTimeoutSeconds = 45
		opts.MessagesConfig.RedeliverOnAckTimeout = true
		opts.MessagesConfig.MaxDeliveryAttempts = 3
	})
	alice := registerSession(t, svc, "alice", "claude", nil)
	bob := registerSession(t, svc, "bob", "claude", nil)
	registerSession(t, svc, "charlie", "claude", nil)

	// 1. Unread timeout with explicit per-message notify_if_unread_after_seconds = 12.
	_, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:                strPtr("alice"),
		SessionSecret:              strPtr(alice.SessionSecret),
		ToSession:                  strPtr("charlie"),
		Body:                       "stays unread",
		NotifyIfUnreadAfterSeconds: u64Ptr(12),
	}, nil)
	if err != nil {
		t.Fatalf("Send unread to charlie: %v", err)
	}

	// 2. Require-ack message with explicit per-message ack_timeout_seconds = 10,
	//    delivered twice (attempt 1 expires -> redelivered as attempt 2 -> marked started -> expires).
	sentAck, err := svc.Send(context.Background(), SendMessageParams{
		FromSession:                strPtr("alice"),
		SessionSecret:              strPtr(alice.SessionSecret),
		ToSession:                  strPtr("bob"),
		Body:                       "redelivered ack task",
		RequireAck:                 boolPtr(true),
		AckTimeoutSeconds:          u64Ptr(10),
		NotifyIfUnreadAfterSeconds: u64Ptr(0),
	}, nil)
	if err != nil {
		t.Fatalf("Send ack: %v", err)
	}

	// Drain bob (attempt 1), advance 11s to expire unacked lease, drain bob again (redelivery attempt 2),
	// then ack started and advance 25s + 345ms so both unread (charlie) and ack-expiry (bob) fire well past deadline.
	_, w1, err := svc.Wait(context.Background(), WaitForMessageParams{
		SessionID:      strPtr("bob"),
		SessionSecret:  strPtr(bob.SessionSecret),
		TimeoutSeconds: i64Ptr(0),
	}, nil, nil)
	if err != nil || len(w1.Data.Messages) != 1 {
		t.Fatalf("first drain bob: err=%v count=%d", err, len(w1.Data.Messages))
	}
	clk.AdvanceSecs(11)
	_, w2, err := svc.Wait(context.Background(), WaitForMessageParams{
		SessionID:      strPtr("bob"),
		SessionSecret:  strPtr(bob.SessionSecret),
		TimeoutSeconds: i64Ptr(0),
	}, nil, nil)
	if err != nil || len(w2.Data.Messages) != 1 || w2.Data.Messages[0].DeliveryAttempts != 2 {
		t.Fatalf("redelivery drain bob: err=%v msgs=%+v", err, w2.Data.Messages)
	}
	if _, err := svc.Ack(context.Background(), AckMessageParams{
		SessionID:     strPtr("bob"),
		SessionSecret: strPtr(bob.SessionSecret),
		MessageID:     sentAck.Data.Message.ID.Int64(),
		Status:        core.AckStatusStarted,
	}, nil); err != nil {
		t.Fatalf("Ack started: %v", err)
	}

	clk.AdvanceMs(25_345)
	now, _ := clk.NowMs()

	if n, err := svc.ProcessDueUnreadAlerts(context.Background(), now); err != nil || n != 1 {
		t.Fatalf("ProcessDueUnreadAlerts = (%d, %v), want (1, nil)", n, err)
	}
	if n, err := svc.ProcessDueAckExpiryAlerts(context.Background(), now); err != nil || n != 1 {
		t.Fatalf("ProcessDueAckExpiryAlerts = (%d, %v), want (1, nil)", n, err)
	}

	var gotUnread *eventlog.AlertUnreadTimeoutData
	var gotAck *eventlog.AlertAckExpiryData
	unreadSpec, _ := eventlog.LookupSpec(eventlog.TypeAlertUnreadTimeout)
	ackSpec, _ := eventlog.LookupSpec(eventlog.TypeAlertAckExpiry)
	for _, ev := range disp.snapshot() {
		switch ev.Type {
		case unreadSpec.CloudEventsType:
			var d eventlog.AlertUnreadTimeoutData
			if err := json.Unmarshal(ev.Data, &d); err != nil {
				t.Fatalf("unmarshal unread event: %v", err)
			}
			gotUnread = &d
		case ackSpec.CloudEventsType:
			var d eventlog.AlertAckExpiryData
			if err := json.Unmarshal(ev.Data, &d); err != nil {
				t.Fatalf("unmarshal ack event: %v", err)
			}
			gotAck = &d
		}
	}

	if gotUnread == nil {
		t.Fatal("missing alert.unread_timeout CloudEvent")
	}
	if gotUnread.NotifyAfterSeconds != 12 {
		t.Fatalf("unread NotifyAfterSeconds = %d, want configured 12 (not elapsed waited seconds)", gotUnread.NotifyAfterSeconds)
	}
	if gotUnread.AgeMs != 36_345 {
		t.Fatalf("unread AgeMs = %d, want exact 36345", gotUnread.AgeMs)
	}

	if gotAck == nil {
		t.Fatal("missing alert.ack_expiry CloudEvent")
	}
	if gotAck.AckTimeoutSeconds != 10 {
		t.Fatalf("ack AckTimeoutSeconds = %d, want configured 10 (not elapsed waited seconds)", gotAck.AckTimeoutSeconds)
	}
	if gotAck.DeliveryAttempt != 2 {
		t.Fatalf("ack DeliveryAttempt = %d, want 2 after redelivery", gotAck.DeliveryAttempt)
	}
	if gotAck.RedeliveryEligible {
		t.Fatalf("ack RedeliveryEligible = true for started message, want false")
	}

	assertValidEnvelopes(t, disp.snapshot())
}
