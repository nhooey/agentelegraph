package eventlog_test

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

type fixedReader struct {
	b byte
}

func (f fixedReader) Read(p []byte) (int, error) {
	for i := range p {
		p[i] = f.b
	}
	return len(p), nil
}

func strPtr(s string) *string { return &s }
func u64Ptr(v uint64) *uint64 { return &v }

func buildAllSampleEnvelopes(t *testing.T, b *eventlog.Builder) map[eventlog.EventType]eventlog.Envelope {
	t.Helper()
	const sampleBody = "hello peer agent: sensitive-payload-check"
	const sampleNote = "accepted and starting work"

	builders := map[eventlog.EventType]func() (eventlog.Envelope, error){
		eventlog.TypeSessionRegistered: func() (eventlog.Envelope, error) {
			return b.SessionRegistered(eventlog.SessionRegisteredData{
				SessionID:        "codex-1",
				Vendor:           "codex",
				Workspace:        "/workspace/repo",
				Mode:             "listen",
				SessionEpoch:     1,
				IsStaticIdentity: false,
				Refreshed:        false,
				Description:      strPtr("interactive worker"),
				ConversationID:   strPtr("conv-123"),
			})
		},
		eventlog.TypeSessionSuperseded: func() (eventlog.Envelope, error) {
			return b.SessionSuperseded(eventlog.SessionSupersededData{
				SessionID:     "codex-1",
				PreviousEpoch: 1,
				NewEpoch:      2,
				Reason:        "taken_over",
				Vendor:        "codex",
				Workspace:     "/workspace/repo",
				Mode:          "listen",
			})
		},
		eventlog.TypeSessionExited: func() (eventlog.Envelope, error) {
			return b.SessionExited(eventlog.SessionExitedData{
				SessionID:    "codex-1",
				SessionEpoch: 2,
				Reason:       "graceful",
			})
		},
		eventlog.TypeSessionPruned: func() (eventlog.Envelope, error) {
			return b.SessionPruned(eventlog.SessionPrunedData{
				SessionID:    "claude-1",
				SessionEpoch: 1,
				TTLSeconds:   3600,
				IdleMs:       3601000,
			})
		},
		eventlog.TypeMessageSent: func() (eventlog.Envelope, error) {
			return b.MessageSent(eventlog.MessageSentInput{
				MessageID:         42,
				FromSession:       "codex-1",
				ToSession:         "claude-1",
				ThreadID:          strPtr("thread-alpha"),
				RequireAck:        true,
				AckTimeoutSeconds: u64Ptr(60),
				Deduplicated:      false,
				Body:              sampleBody,
			})
		},
		eventlog.TypeMessageDelivered: func() (eventlog.Envelope, error) {
			return b.MessageDelivered(eventlog.MessageDeliveredData{
				MessageID:       42,
				FromSession:     "codex-1",
				ToSession:       "claude-1",
				ThreadID:        strPtr("thread-alpha"),
				DeliveryAttempt: 1,
				RequireAck:      true,
			})
		},
		eventlog.TypeMessageRedelivered: func() (eventlog.Envelope, error) {
			return b.MessageRedelivered(eventlog.MessageRedeliveredData{
				MessageID:       42,
				FromSession:     "codex-1",
				ToSession:       "claude-1",
				ThreadID:        strPtr("thread-alpha"),
				DeliveryAttempt: 2,
				Reason:          "ack_timeout",
			})
		},
		eventlog.TypeMessageRevoked: func() (eventlog.Envelope, error) {
			return b.MessageRevoked(eventlog.MessageRevokedData{
				MessageID:     43,
				FromSession:   "codex-1",
				ToSession:     "claude-1",
				ThreadID:      strPtr("thread-alpha"),
				PreviousState: "pending",
			})
		},
		eventlog.TypeAckUpdated: func() (eventlog.Envelope, error) {
			return b.AckUpdated(eventlog.AckUpdatedInput{
				MessageID:        42,
				FromSession:      "codex-1",
				ToSession:        "claude-1",
				ThreadID:         strPtr("thread-alpha"),
				PreviousAckState: "unacked",
				AckState:         "accepted",
				Note:             strPtr(sampleNote),
			})
		},
		eventlog.TypeAlertUnreadTimeout: func() (eventlog.Envelope, error) {
			return b.AlertUnreadTimeout(eventlog.AlertUnreadTimeoutData{
				MessageID:          44,
				FromSession:        "codex-1",
				ToSession:          "claude-1",
				ThreadID:           strPtr("thread-alpha"),
				NotifyAfterSeconds: 300,
				AgeMs:              305000,
			})
		},
		eventlog.TypeAlertAckExpiry: func() (eventlog.Envelope, error) {
			return b.AlertAckExpiry(eventlog.AlertAckExpiryData{
				MessageID:          42,
				FromSession:        "codex-1",
				ToSession:          "claude-1",
				ThreadID:           strPtr("thread-alpha"),
				AckState:           "accepted",
				AckTimeoutSeconds:  60,
				DeliveryAttempt:    1,
				RedeliveryEligible: true,
			})
		},
		eventlog.TypeAwarenessOutboundSurfaced: func() (eventlog.Envelope, error) {
			return b.AwarenessOutboundSurfaced(eventlog.AwarenessOutboundSurfacedData{
				CallerSession:      "codex-1",
				PendingCount:       2,
				SurfacedMessageIDs: []int64{44, 45},
				OldestAgeMs:        120000,
			})
		},
		eventlog.TypeAwarenessOutboundResolved: func() (eventlog.Envelope, error) {
			return b.AwarenessOutboundResolved(eventlog.AwarenessOutboundResolvedData{
				CallerSession: "codex-1",
				MessageID:     44,
				ToSession:     "claude-1",
				Resolution:    "delivered",
			})
		},
		eventlog.TypePolicyDenied: func() (eventlog.Envelope, error) {
			return b.PolicyDenied(eventlog.PolicyDeniedData{
				Action:      "send",
				FromSession: "untrusted-bot",
				TargetKind:  "session",
				ReasonCode:  "policy_denied",
				DeniedCount: 1,
			})
		},
		eventlog.TypeFederationEnqueued: func() (eventlog.Envelope, error) {
			return b.FederationEnqueued(eventlog.FederationEnqueuedInput{
				OriginNode:      "node-a",
				TargetNode:      "node-b",
				ViaNode:         strPtr("relay-1"),
				FromSession:     "codex-1@node-a",
				ToSession:       "claude-1@node-b",
				RemoteMessageID: "rem-001",
				ThreadID:        strPtr("fed-thread"),
				Body:            sampleBody,
			})
		},
		eventlog.TypeFederationRelayed: func() (eventlog.Envelope, error) {
			return b.FederationRelayed(eventlog.FederationRelayedInput{
				OriginNode:      "node-a",
				RelayNode:       "relay-1",
				TargetNode:      "node-b",
				FromSession:     "codex-1@node-a",
				ToSession:       "claude-1@node-b",
				RemoteMessageID: "rem-001",
				ThreadID:        strPtr("fed-thread"),
				Attempt:         1,
				Body:            sampleBody,
			})
		},
		eventlog.TypeFederationIngested: func() (eventlog.Envelope, error) {
			return b.FederationIngested(eventlog.FederationIngestedInput{
				OriginNode:      "node-a",
				TargetNode:      "node-b",
				FromSession:     "codex-1@node-a",
				ToSession:       "claude-1@node-b",
				RemoteMessageID: "rem-001",
				LocalMessageID:  99,
				ThreadID:        strPtr("fed-thread"),
				Deduplicated:    false,
				Body:            sampleBody,
			})
		},
		eventlog.TypeFederationDeadLettered: func() (eventlog.Envelope, error) {
			return b.FederationDeadLettered(eventlog.FederationDeadLetteredInput{
				OriginNode:      "node-a",
				TargetNode:      "node-b",
				FromSession:     "codex-1@node-a",
				ToSession:       "claude-1@node-b",
				RemoteMessageID: "rem-002",
				ThreadID:        strPtr("fed-thread"),
				Attempts:        5,
				ReasonCode:      "max_attempts_exceeded",
				Body:            sampleBody,
			})
		},
		eventlog.TypeFederationPeerRejected: func() (eventlog.Envelope, error) {
			return b.FederationPeerRejected(eventlog.FederationPeerRejectedData{
				PeerNode:   "rogue-node",
				Direction:  "inbound",
				ReasonCode: "authentication_failed",
			})
		},
	}

	if len(builders) != 19 {
		t.Fatalf("expected 19 sample builders, got %d", len(builders))
	}

	out := make(map[eventlog.EventType]eventlog.Envelope, len(builders))
	for _, spec := range eventlog.AllEventSpecs() {
		fn, ok := builders[spec.ShortName]
		if !ok {
			t.Fatalf("missing sample builder for %q", spec.ShortName)
		}
		env, err := fn()
		if err != nil {
			t.Fatalf("build sample %q: %v", spec.ShortName, err)
		}
		out[spec.ShortName] = env
	}
	return out
}

func TestEmbeddedSchemaCatalogCompilesAndValidatesAll19Events(t *testing.T) {
	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog failed: %v", err)
	}
	if got := len(eventlog.AllEventSpecs()); got != 19 {
		t.Fatalf("expected 19 registered event specs, got %d", got)
	}

	fixedTime := time.Date(2026, 4, 1, 12, 34, 56, 789012345, time.UTC)

	for _, includeBody := range []bool{false, true} {
		modeName := "include_body=false"
		if includeBody {
			modeName = "include_body=true"
		}
		t.Run(modeName, func(t *testing.T) {
			builder := eventlog.NewBuilder(eventlog.BuilderOptions{
				NodeID:      "laptop-1",
				IncludeBody: includeBody,
				Now:         func() time.Time { return fixedTime },
				Rand:        fixedReader{b: 0xab},
			})
			samples := buildAllSampleEnvelopes(t, builder)

			for _, spec := range eventlog.AllEventSpecs() {
				env := samples[spec.ShortName]
				if err := catalog.ValidateEnvelope(env); err != nil {
					t.Errorf("ValidateEnvelope(%s, %s) failed: %v", spec.ShortName, modeName, err)
				}
				ndjson, err := env.MarshalNDJSON()
				if err != nil {
					t.Fatalf("MarshalNDJSON(%s): %v", spec.ShortName, err)
				}
				if bytes.ContainsAny(ndjson, "\r\n") {
					t.Errorf("NDJSON line for %s contains newline", spec.ShortName)
				}

				var dataMap map[string]any
				if err := json.Unmarshal(env.Data, &dataMap); err != nil {
					t.Fatalf("unmarshal data for %s: %v", spec.ShortName, err)
				}
				if spec.CarriesBody {
					_, hasBody := dataMap["body"]
					if includeBody && !hasBody {
						t.Errorf("%s with include_body=true missing body field", spec.ShortName)
					}
					if !includeBody && hasBody {
						t.Errorf("%s with include_body=false leaked raw body field", spec.ShortName)
					}
					if !includeBody && bytes.Contains(ndjson, []byte("sensitive-payload-check")) {
						t.Errorf("%s with include_body=false leaked raw body bytes in NDJSON", spec.ShortName)
					}
					if _, ok := dataMap["body_bytes"]; !ok {
						t.Errorf("%s missing body_bytes", spec.ShortName)
					}
					if _, ok := dataMap["body_sha256"]; !ok {
						t.Errorf("%s missing body_sha256", spec.ShortName)
					}
				}
				if spec.ShortName == eventlog.TypeAckUpdated {
					_, hasNote := dataMap["note"]
					if includeBody && !hasNote {
						t.Errorf("ack.updated.v1 with include_body=true missing note field")
					}
					if !includeBody && hasNote {
						t.Errorf("ack.updated.v1 with include_body=false leaked raw note field")
					}
				}
			}
		})
	}
}

func TestSchemasRejectUnknownFieldsAndSecretProperties(t *testing.T) {
	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog failed: %v", err)
	}
	builder := eventlog.NewBuilder(eventlog.BuilderOptions{
		NodeID:      "node-a",
		IncludeBody: false,
		Now:         func() time.Time { return time.Date(2026, 4, 1, 0, 0, 0, 0, time.UTC) },
		Rand:        fixedReader{b: 0x01},
	})
	samples := buildAllSampleEnvelopes(t, builder)

	forbiddenProperties := []string{
		"unknown_extra_field",
		"session_secret",
		"admin_token",
		"peer_token",
		"bearer_token",
		"nats_creds",
		"tailscale_auth_key",
		"auth_key",
		"secret_env",
		"secret_file",
	}

	for _, spec := range eventlog.AllEventSpecs() {
		baseEnv := samples[spec.ShortName]
		for _, prop := range forbiddenProperties {
			var payload map[string]any
			if err := json.Unmarshal(baseEnv.Data, &payload); err != nil {
				t.Fatalf("unmarshal base payload %s: %v", spec.ShortName, err)
			}
			payload[prop] = "CANARY-SECRET-VALUE"
			mutated, err := json.Marshal(payload)
			if err != nil {
				t.Fatalf("marshal mutated payload %s: %v", spec.ShortName, err)
			}
			if err := catalog.ValidateData(spec.ShortName, mutated); err == nil {
				t.Errorf("schema %s unexpectedly accepted forbidden property %q", spec.ShortName, prop)
			}
		}
	}

	// Verify policy.denied.v1 also rejects any ACL disclosure properties.
	policyDisclosureFields := []string{"matched_grant", "roles", "target_session", "rule_id"}
	policyBase := samples[eventlog.TypePolicyDenied]
	for _, field := range policyDisclosureFields {
		var payload map[string]any
		if err := json.Unmarshal(policyBase.Data, &payload); err != nil {
			t.Fatalf("unmarshal policy.denied.v1: %v", err)
		}
		payload[field] = "disclosed-value"
		mutated, _ := json.Marshal(payload)
		if err := catalog.ValidateData(eventlog.TypePolicyDenied, mutated); err == nil {
			t.Errorf("policy.denied.v1 unexpectedly accepted disclosing field %q", field)
		}
	}
}

func TestDeterministicUUIDv7AndEnvelopeAttributes(t *testing.T) {
	t1 := time.Date(2026, 4, 1, 10, 20, 30, 123456789, time.FixedZone("UTC+2", 2*3600))
	t2 := t1.Add(5 * time.Millisecond)

	b1 := eventlog.NewBuilder(eventlog.BuilderOptions{
		Now:  func() time.Time { return t1 },
		Rand: fixedReader{b: 0x55},
	})
	b2 := eventlog.NewBuilder(eventlog.BuilderOptions{
		Now:  func() time.Time { return t1 },
		Rand: fixedReader{b: 0x55},
	})
	b3 := eventlog.NewBuilder(eventlog.BuilderOptions{
		NodeID: "workstation-1",
		Now:    func() time.Time { return t2 },
		Rand:   fixedReader{b: 0x55},
	})

	e1, err := b1.SessionExited(eventlog.SessionExitedData{SessionID: "s1", SessionEpoch: 1, Reason: "graceful"})
	if err != nil {
		t.Fatalf("e1: %v", err)
	}
	e2, err := b2.SessionExited(eventlog.SessionExitedData{SessionID: "s1", SessionEpoch: 1, Reason: "graceful"})
	if err != nil {
		t.Fatalf("e2: %v", err)
	}
	e3, err := b3.SessionExited(eventlog.SessionExitedData{SessionID: "s1", SessionEpoch: 1, Reason: "graceful"})
	if err != nil {
		t.Fatalf("e3: %v", err)
	}

	if e1.ID != e2.ID {
		t.Fatalf("expected deterministic UUIDv7, got %q vs %q", e1.ID, e2.ID)
	}
	if e1.ID >= e3.ID {
		t.Fatalf("expected time-ordered UUIDv7 (%q < %q)", e1.ID, e3.ID)
	}
	if e1.Source != "urn:agentelegraph:node:local" {
		t.Fatalf("expected default local source URN, got %q", e1.Source)
	}
	if e3.Source != "urn:agentelegraph:node:workstation-1" {
		t.Fatalf("expected custom source URN, got %q", e3.Source)
	}
	if e1.Time != "2026-04-01T08:20:30.123456789Z" {
		t.Fatalf("expected UTC RFC 3339 nanosecond time, got %q", e1.Time)
	}

	parsed, err := uuid.Parse(e1.ID)
	if err != nil {
		t.Fatalf("uuid.Parse(%q): %v", e1.ID, err)
	}
	if parsed.Version() != 7 || parsed.Variant() != uuid.RFC4122 {
		t.Fatalf("unexpected UUID version/variant: v=%d var=%v", parsed.Version(), parsed.Variant())
	}
	var msBuf [8]byte
	copy(msBuf[2:8], parsed[0:6])
	gotMs := int64(binary.BigEndian.Uint64(msBuf[:]))
	if wantMs := t1.UTC().UnixMilli(); gotMs != wantMs {
		t.Fatalf("UUIDv7 embedded timestamp mismatch: got %d, want %d", gotMs, wantMs)
	}
}

func TestBodyProjectionAndEmptyBody(t *testing.T) {
	raw := "exact body content"
	sum := sha256.Sum256([]byte(raw))
	wantHex := hex.EncodeToString(sum[:])

	redacted := eventlog.ProjectBody(raw, false)
	if redacted.BodyBytes != len(raw) || redacted.BodySHA256 != wantHex || redacted.Body != nil {
		t.Fatalf("unexpected redacted projection: %+v", redacted)
	}

	included := eventlog.ProjectBody(raw, true)
	if included.BodyBytes != len(raw) || included.BodySHA256 != wantHex || included.Body == nil || *included.Body != raw {
		t.Fatalf("unexpected included projection: %+v", included)
	}

	emptyIncluded := eventlog.ProjectBody("", true)
	if emptyIncluded.BodyBytes != 0 || emptyIncluded.Body == nil || *emptyIncluded.Body != "" {
		t.Fatalf("empty body with include_body=true should still emit non-nil empty string: %+v", emptyIncluded)
	}
}

func TestNATSSubjectAndNoopDispatcher(t *testing.T) {
	subj, err := eventlog.NATSSubject("", eventlog.TypeMessageSent)
	if err != nil {
		t.Fatalf("NATSSubject: %v", err)
	}
	if subj != "ag.events.local.message.sent.v1" {
		t.Fatalf("unexpected NATS subject: %q", subj)
	}

	subj2, err := eventlog.NATSSubject("macbook-pro", eventlog.TypeFederationDeadLettered)
	if err != nil {
		t.Fatalf("NATSSubject: %v", err)
	}
	if subj2 != "ag.events.macbook-pro.federation.dead_lettered.v1" {
		t.Fatalf("unexpected NATS subject: %q", subj2)
	}

	if _, err := eventlog.NATSSubject("local", eventlog.EventType("bogus.event.v1")); err == nil {
		t.Fatalf("expected error for unknown event type")
	}

	var d eventlog.EventDispatcher = eventlog.NoopDispatcher{}
	if err := d.Dispatch(context.Background(), eventlog.Envelope{}); err != nil {
		t.Fatalf("NoopDispatcher.Dispatch: %v", err)
	}
	if err := d.Close(context.Background()); err != nil {
		t.Fatalf("NoopDispatcher.Close: %v", err)
	}

	// Ensure zero consumer-specific strings exist in schema URIs or CloudEvents types.
	for _, spec := range eventlog.AllEventSpecs() {
		if !strings.HasPrefix(spec.CloudEventsType, eventlog.TypePrefix) {
			t.Errorf("spec %s missing CloudEvents type prefix", spec.ShortName)
		}
		if !strings.HasPrefix(spec.DataSchemaURI, eventlog.DataSchemaBaseURI) {
			t.Errorf("spec %s missing dataschema URI prefix", spec.ShortName)
		}
	}
}
