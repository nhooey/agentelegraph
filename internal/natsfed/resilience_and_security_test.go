package natsfed_test

import (
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/natsfed"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
)

func TestPartitionPreHandoffRevokeAndPostHandoffRevoke(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-partition-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	// Start ONLY laptop-a (laptop-b is partitioned / offline).
	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeA.close(t)

	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	send1, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "cancel me before handoff",
	}, nil)
	if err != nil {
		t.Fatalf("Send M1 while partitioned: %v", err)
	}
	if send1.Data.Message.State != core.DeliveryStateQueuedForPeer {
		t.Fatalf("expected queued_for_peer while partitioned, got %s", send1.Data.Message.State)
	}

	// Pre-handoff local revoke must delete from FED_OUT via DeleteMsg and NOT queue remote revoke.
	rev1, err := nodeA.svc.Revoke(context.Background(), broker.RevokeMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		MessageID:     send1.Data.Message.ID.Int64(),
	}, nil)
	if err != nil {
		t.Fatalf("Revoke M1: %v", err)
	}
	if rev1.Data.RemoteRevokeQueued {
		t.Fatalf("expected RemoteRevokeQueued=false for pre-handoff local revoke")
	}
	if st := nodeA.engine.Status(); st.NATS.FedOutMessages != 0 {
		t.Fatalf("expected FED_OUT to have 0 messages after DeleteMsg, got %d", st.NATS.FedOutMessages)
	}

	// Heal partition by starting laptop-b.
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	// Wait for peers to connect, then confirm M1 was NEVER delivered.
	waitUntil(t, 5*time.Second, "laptop-b connects to laptop-a", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].Connected
	})
	time.Sleep(100 * time.Millisecond)
	_, wr1, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr1.Data.Messages) != 0 {
		t.Fatalf("expected 0 messages on laptop-b after pre-handoff revoke, got %d (err=%v)", len(wr1.Data.Messages), err)
	}

	// Now send M2 while connected, wait for handoff (pending), then post-handoff revoke!
	send2, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "revoke me after handoff",
	}, nil)
	if err != nil {
		t.Fatalf("Send M2: %v", err)
	}
	waitUntil(t, 5*time.Second, "M2 promoted to pending on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, send2.Data.Message.ID.Int64(), nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStatePending
	})

	rev2, err := nodeA.svc.Revoke(context.Background(), broker.RevokeMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		MessageID:     send2.Data.Message.ID.Int64(),
	}, nil)
	if err != nil {
		t.Fatalf("Revoke M2: %v", err)
	}
	if !rev2.Data.RemoteRevokeQueued {
		t.Fatalf("expected RemoteRevokeQueued=true for post-handoff revoke")
	}

	// Verify M2 becomes revoked on laptop-b before bob drains it.
	includeBodyFalse := false
	waitUntil(t, 5*time.Second, "M2 revoked on laptop-b via remote tombstone", func() bool {
		resp, err := nodeB.svc.Query(context.Background(), query.Query{
			View: query.QueryViewMessages,
			Messages: &query.MessageFilter{
				ToSession: &bobID,
				State:     []core.DeliveryState{core.DeliveryStateRevoked},
			},
			IncludeBody: &includeBodyFalse,
		}, nil)
		return err == nil && len(resp.Data.Messages) == 1
	})
	_, wr2, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr2.Data.Messages) != 0 {
		t.Fatalf("expected 0 drainable messages for bob after post-handoff revoke, got %d (err=%v)", len(wr2.Data.Messages), err)
	}
}

func TestDisjointSleepViaRelay(t *testing.T) {
	portRelay := reserveFreePort(t)
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{
		"SECRET_A": "test-relay-a",
		"SECRET_B": "test-relay-b",
	}

	relayPeers := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("SECRET_A"),
		},
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("SECRET_B"),
		},
	}
	peersA := map[string]config.FederationPeerConfig{
		"relay": {
			URL:           fmt.Sprintf("http://127.0.0.1:%d", portRelay),
			LeafURL:       strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRelay)),
			SecretEnv:     strPtr("SECRET_A"),
			TrustedRelay:  true,
			RelayForNodes: []string{"laptop-b"},
		},
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			SecretEnv: strPtr("SECRET_A"),
			Via:       strPtr("relay"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"relay": {
			URL:           fmt.Sprintf("http://127.0.0.1:%d", portRelay),
			LeafURL:       strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRelay)),
			SecretEnv:     strPtr("SECRET_B"),
			TrustedRelay:  true,
			RelayForNodes: []string{"laptop-a"},
		},
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			SecretEnv: strPtr("SECRET_B"),
			Via:       strPtr("relay"),
		},
	}

	relay := startTestNode(t, "relay", config.FederationModeRelay, portRelay, filepath.Join(t.TempDir(), "nats-relay"), relayPeers, secrets, core.PolicyConfig{}, nil, nil)
	defer relay.close(t)

	// Phase 1: ONLY laptop-a is awake (laptop-b has never started / is asleep).
	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "buffered while laptop-b slept",
	}, nil); err != nil {
		t.Fatalf("Send via relay: %v", err)
	}

	// Wait until relay buffers the message in FED_RELAY FileStorage and emits federation.relayed.v1.
	waitUntil(t, 10*time.Second, "relay buffers envelope in FED_RELAY", func() bool {
		return relay.engine.Status().NATS.FedRelayMessages == 1 &&
			relay.sink.countType(eventlog.TypeFederationRelayed) == 1
	})

	// Verify relay did NOT write into its local BrokerStore messages.
	includeBody := false
	relayMsgs, err := relay.svc.Query(context.Background(), query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: &includeBody,
	}, nil)
	if err != nil || len(relayMsgs.Data.Messages) != 0 {
		t.Fatalf("relay must not write relayed envelopes into local messages; got %d (err=%v)", len(relayMsgs.Data.Messages), err)
	}

	// Phase 2: laptop-a goes to SLEEP (completely closed before laptop-b wakes).
	nodeA.close(t)

	// Phase 3: laptop-b WAKES UP and must drain from FED_RELAY rapidly.
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	var connectedAt time.Time
	var drainedAt time.Time
	waitUntil(t, 5*time.Second, "bob drains message from FED_RELAY", func() bool {
		if connectedAt.IsZero() {
			if st := nodeB.engine.Status(); len(st.Peers) > 0 {
				for _, p := range st.Peers {
					if p.NodeID == "relay" && p.Connected {
						connectedAt = time.Now()
					}
				}
			}
		}
		_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
			SessionID:      &bobID,
			SessionSecret:  &bobSec,
			TimeoutSeconds: int64Ptr(0),
		})
		if err == nil && len(wr.Data.Messages) == 1 && wr.Data.Messages[0].FromSession.String() == "alice@laptop-a" {
			drainedAt = time.Now()
			return true
		}
		return false
	})
	if !connectedAt.IsZero() {
		if drainLatency := drainedAt.Sub(connectedAt); drainLatency > 100*time.Millisecond {
			t.Logf("note: drain latency after relay connect was %v", drainLatency)
		}
	}
}

func TestDuplicateReplayIdempotency(t *testing.T) {
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-dup-token"}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       "http://127.0.0.1:7337",
			LeafURL:   strPtr("nats://127.0.0.1:7422"),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	botID, _ := core.ParseSessionId("bot-b")
	botSecret, _ := core.ParseSessionSecret("bot-b-secret")
	staticIDsB := map[core.SessionId]broker.ResolvedStaticIdentity{
		botID: {
			Secret:        botSecret,
			AllowTakeover: true,
			Wake: &broker.ResolvedWakeConfig{
				Command:         []string{"/bin/echo", "wake"},
				CooldownSeconds: 30,
				TimeoutSeconds:  60,
			},
		},
	}

	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, staticIDsB, nil)
	defer nodeB.close(t)

	originNode, _ := core.ParseNodeId("laptop-a")
	now, _ := core.NewTimestampMs(time.Now().UnixMilli())
	envID, _ := core.GenerateEnvelopeIdAt(now)
	bareFrom, _ := core.ParseSessionId("alice")

	params := broker.IngestFederatedMessageParams{
		OriginNode:      originNode,
		EnvelopeID:      envID,
		BareFromSession: bareFrom,
		BareToSession:   botID,
		Body:            "idempotent payload",
	}

	first, err := nodeB.svc.IngestFederatedMessage(context.Background(), params)
	if err != nil {
		t.Fatalf("first IngestFederatedMessage: %v", err)
	}
	if first.Deduplicated {
		t.Fatalf("first ingest should not be deduplicated")
	}

	second, err := nodeB.svc.IngestFederatedMessage(context.Background(), params)
	if err != nil {
		t.Fatalf("second IngestFederatedMessage: %v", err)
	}
	if !second.Deduplicated || second.Message.ID != first.Message.ID {
		t.Fatalf("second ingest should deduplicate to message %s, got dedup=%v id=%s", first.Message.ID, second.Deduplicated, second.Message.ID)
	}

	waitUntil(t, 2*time.Second, "wake_command executes once", func() bool {
		return nodeB.wakeExec.count() == 1
	})
	time.Sleep(50 * time.Millisecond)
	if got := nodeB.wakeExec.count(); got != 1 {
		t.Fatalf("deduplicated replay must not re-trigger wake_command; got %d invocations", got)
	}
}

func TestCrashRestartRecoveryBboltAndFileStorage(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-restart-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	tmpDir := t.TempDir()
	bboltPathA := filepath.Join(tmpDir, "laptop-a.bbolt")
	natsDirA := filepath.Join(tmpDir, "nats-a")

	openTieredA := func() (storage.BrokerStore, func()) {
		bb, err := bbolt.Open(bboltPathA, nil)
		if err != nil {
			t.Fatalf("bbolt.Open: %v", err)
		}
		ts, err := tiered.New(tiered.Options{
			Active:           bb,
			Archive:          tiered.NewArchiveReader(filepath.Join(tmpDir, "archive-a")),
			IncludeInQueries: true,
		})
		if err != nil {
			_ = bb.Close()
			t.Fatalf("tiered.New: %v", err)
		}
		return ts, func() { _ = bb.Close() }
	}

	// Boot 1: laptop-a sends while laptop-b is offline, then crashes/restarts.
	storeA1, closeStoreA1 := openTieredA()
	nodeA1 := startTestNode(t, "laptop-a", config.FederationModePeer, portA, natsDirA, peersA, secrets, core.PolicyConfig{}, nil, storeA1)
	nodeA1.cleanupFns = append(nodeA1.cleanupFns, closeStoreA1)

	aliceID, aliceSec := registerSession(t, nodeA1.svc, "alice")
	sendRes, err := nodeA1.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "survives restart",
	}, nil)
	if err != nil {
		t.Fatalf("Send before restart: %v", err)
	}
	origMsgID := sendRes.Data.Message.ID.Int64()
	nodeA1.close(t)

	// Boot 2: reopen laptop-a on the SAME bbolt + JetStream FileStorage, and bring laptop-b online.
	storeA2, closeStoreA2 := openTieredA()
	nodeA2 := startTestNode(t, "laptop-a", config.FederationModePeer, portA, natsDirA, peersA, secrets, core.PolicyConfig{}, nil, storeA2)
	nodeA2.cleanupFns = append(nodeA2.cleanupFns, closeStoreA2)
	defer nodeA2.close(t)

	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	waitUntil(t, 15*time.Second, "bob receives message after laptop-a restart", func() bool {
		_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
			SessionID:      &bobID,
			SessionSecret:  &bobSec,
			TimeoutSeconds: int64Ptr(0),
		})
		return err == nil && len(wr.Data.Messages) == 1 &&
			wr.Data.Messages[0].Body != nil && *wr.Data.Messages[0].Body == "survives restart"
	})

	// Reverse delivery_receipt must update the persisted bbolt row on laptop-a.
	waitUntil(t, 15*time.Second, "restarted laptop-a updates bbolt row to delivered", func() bool {
		m, err := nodeA2.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStateDelivered
	})
}

func TestAntiSpoofingAndSubjectACLRejection(t *testing.T) {
	portRogue := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"ROGUE_SECRET": "test-rogue-token"}

	peersRogue := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("ROGUE_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"rogue": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portRogue),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRogue)),
			SecretEnv: strPtr("ROGUE_SECRET"),
		},
	}

	nodeRogue := startTestNode(t, "rogue", config.FederationModePeer, portRogue, filepath.Join(t.TempDir(), "nats-rogue"), peersRogue, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeRogue.close(t)
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)

	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	waitUntil(t, 5*time.Second, "laptop-b connected to rogue", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].Connected
	})

	nowMs := time.Now().UnixMilli()
	ts, _ := core.NewTimestampMs(nowMs)
	publishRaw := func(originInPayload, fromSession string, meta map[string]string) {
		envID, _ := core.GenerateEnvelopeIdAt(ts)
		payload, _ := json.Marshal(natsfed.MessagePayload{
			FromSession: fromSession,
			ToSession:   "bob",
			Body:        "forged payload",
			Metadata:    meta,
		})
		env := natsfed.Envelope{
			OriginNode:  originInPayload,
			TargetNode:  "laptop-b",
			EnvelopeID:  envID.String(),
			Kind:        natsfed.KindMessage,
			CreatedAtMs: nowMs,
			Payload:     payload,
		}
		raw, _ := json.Marshal(env)
		if _, err := nodeRogue.engine.JetStream().Publish(
			context.Background(),
			"ag.fed.rogue.laptop-b.message",
			raw,
			jetstream.WithMsgID("rogue:"+envID.String()),
		); err != nil {
			t.Fatalf("publish forged envelope: %v", err)
		}
	}

	// 1. Spoofed origin_node ("victim" != subject "rogue").
	publishRaw("victim", "alice", nil)
	// 2. Forged _broker sender.
	publishRaw("rogue", "_broker", nil)
	// 3. Reserved agentelegraph.* metadata key.
	publishRaw("rogue", "alice", map[string]string{"agentelegraph.kind": "unread_timeout_alert"})

	waitUntil(t, 5*time.Second, "laptop-b dead-letters all 3 forged envelopes", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].DeadLettered == 3
	})

	if nodeB.sink.countType(eventlog.TypeFederationPeerRejected) < 1 {
		t.Fatalf("expected federation.peer_rejected.v1 for spoofed origin_node")
	}
	if nodeB.sink.countType(eventlog.TypeFederationDeadLettered) != 3 {
		t.Fatalf("expected 3 federation.dead_lettered.v1 events, got %d", nodeB.sink.countType(eventlog.TypeFederationDeadLettered))
	}

	// Confirm zero messages reached bob.
	_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr.Data.Messages) != 0 {
		t.Fatalf("expected 0 messages for bob, got %d (err=%v)", len(wr.Data.Messages), err)
	}
}

func TestPolicyGrantsDenialTerminatesImmediately(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-policy-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	// laptop-b allows ONLY alice@laptop-a -> bot-b; mallory@laptop-a is denied.
	policyB := core.PolicyConfig{
		Enforce: true,
		Grants: []core.PolicyGrant{
			{From: []string{"alice@laptop-a"}, To: []string{"bot-b"}},
		},
	}
	botID, _ := core.ParseSessionId("bot-b")
	botSecret, _ := core.ParseSessionSecret("bot-b-secret")
	staticIDsB := map[core.SessionId]broker.ResolvedStaticIdentity{
		botID: {
			Secret:        botSecret,
			AllowTakeover: true,
			Wake: &broker.ResolvedWakeConfig{
				Command:         []string{"/bin/echo", "wake"},
				CooldownSeconds: 30,
				TimeoutSeconds:  60,
			},
		},
	}

	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeA.close(t)
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, policyB, staticIDsB, nil)
	defer nodeB.close(t)

	// Count MSG_TERMINATED advisories on laptop-a's FED_OUT to prove Msg.Term() fired once.
	var terminatedCount atomic.Int64
	sub, err := nodeA.engine.NATSConn().Subscribe("$JS.EVENT.ADVISORY.CONSUMER.MSG_TERMINATED.FED_OUT.>", func(_ *nats.Msg) {
		terminatedCount.Add(1)
	})
	if err != nil {
		t.Fatalf("subscribe MSG_TERMINATED: %v", err)
	}
	defer func() { _ = sub.Unsubscribe() }()

	malloryID, mallorySec := registerSession(t, nodeA.svc, "mallory")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &malloryID,
		SessionSecret: &mallorySec,
		ToSession:     strPtr("bot-b@laptop-b"),
		Body:          "unauthorized message",
	}, nil); err != nil {
		t.Fatalf("Send from mallory: %v", err)
	}

	waitUntil(t, 5*time.Second, "policy denial dead-lettered and Msg.Term() fired", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].DeadLettered == 1 && terminatedCount.Load() == 1
	})

	// Sleep briefly to prove ZERO retry loops occurred after Msg.Term().
	time.Sleep(150 * time.Millisecond)
	if got := nodeB.engine.Status().Peers[0].DeadLettered; got != 1 {
		t.Fatalf("expected single-attempt dead-letter (1), got %d", got)
	}
	if got := nodeB.wakeExec.count(); got != 0 {
		t.Fatalf("policy-denied message must never trigger wake_command; got %d", got)
	}
	if nodeB.sink.countType(eventlog.TypePolicyDenied) != 1 {
		t.Fatalf("expected 1 policy.denied.v1 event on laptop-b, got %d", nodeB.sink.countType(eventlog.TypePolicyDenied))
	}

	// Verify authorized sender alice@laptop-a still succeeds and triggers wake_command.
	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bot-b@laptop-b"),
		Body:          "authorized message",
	}, nil); err != nil {
		t.Fatalf("Send from alice: %v", err)
	}
	waitUntil(t, 5*time.Second, "authorized alice message triggers wake_command", func() bool {
		return nodeB.wakeExec.count() == 1
	})
}
