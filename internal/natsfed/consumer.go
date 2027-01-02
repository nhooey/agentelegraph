package natsfed

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	consumerBindTimeout         = 2 * time.Second
	consumerFetchTimeout        = 500 * time.Millisecond
	consumerRetryInitialBackoff = 20 * time.Millisecond
	consumerRetryMaxBackoff     = 100 * time.Millisecond
)

func (e *Engine) runRemoteConsumer(
	ctx context.Context,
	sourcePeer resolvedPeer,
	streamName string,
	consumerName string,
	filterSubject string,
) {
	remoteJS, err := jetstream.NewWithDomain(e.nc, sourcePeer.NodeID.String())
	if err != nil {
		e.logger.Warn("failed to construct remote JetStream domain client", "peer", sourcePeer.NodeID.String(), "error", err)
		return
	}

	var bound bool
	setConnected := func(up bool) {
		if up == bound {
			return
		}
		bound = up
		if m := e.metrics[sourcePeer.NodeID]; m != nil {
			if up {
				m.connectedConsumers.Add(1)
			} else {
				m.connectedConsumers.Add(-1)
			}
		}
	}
	defer setConnected(false)

	backoff := consumerRetryInitialBackoff
	for {
		if ctx.Err() != nil {
			return
		}

		bindCtx, cancelBind := context.WithTimeout(ctx, consumerBindTimeout)
		cfg := jetstream.ConsumerConfig{
			Durable:         consumerName,
			FilterSubject:   filterSubject,
			AckPolicy:       jetstream.AckExplicitPolicy,
			DeliverPolicy:   jetstream.DeliverAllPolicy,
			AckWait:         10 * time.Second,
			SampleFrequency: "100%",
		}
		cons, err := remoteJS.CreateOrUpdateConsumer(bindCtx, streamName, cfg)
		cancelBind()
		if err != nil {
			setConnected(false)
			select {
			case <-ctx.Done():
				return
			case <-time.After(backoff):
			}
			backoff = min(backoff*2, consumerRetryMaxBackoff)
			continue
		}

		backoff = consumerRetryInitialBackoff
		setConnected(true)

		e.consumeLoop(ctx, sourcePeer, cons)

		setConnected(false)
		select {
		case <-ctx.Done():
			return
		case <-time.After(backoff):
		}
	}
}

func (e *Engine) consumeLoop(ctx context.Context, sourcePeer resolvedPeer, cons jetstream.Consumer) {
	for {
		if ctx.Err() != nil {
			return
		}
		batch, err := cons.Fetch(16, jetstream.FetchMaxWait(consumerFetchTimeout))
		if err != nil {
			return
		}
		var fetchErr error
		for msg := range batch.Messages() {
			e.handleInboundMsg(ctx, sourcePeer, msg)
		}
		fetchErr = batch.Error()
		if fetchErr != nil && !errors.Is(fetchErr, context.DeadlineExceeded) && !errors.Is(fetchErr, nats.ErrTimeout) {
			return
		}
	}
}

func (e *Engine) handleInboundMsg(ctx context.Context, sourcePeer resolvedPeer, msg jetstream.Msg) {
	var rawEnv Envelope
	if err := json.Unmarshal(msg.Data(), &rawEnv); err != nil {
		e.terminateRejected(ctx, sourcePeer, msg, nil, "invalid_json", fmt.Sprintf("unmarshal federation envelope: %v", err))
		return
	}

	validated, err := ValidateEnvelopeAgainstSubject(msg.Subject(), rawEnv)
	if err != nil {
		reason, _ := IsPermanentRejection(err)
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
		return
	}

	if err := ValidateOriginAuthority(e.localNode, sourcePeer, validated.OriginNode); err != nil {
		reason, _ := IsPermanentRejection(err)
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
		return
	}

	if validated.TargetNode == e.localNode {
		if err := e.handleLocalDestinationEnvelope(ctx, validated); err != nil {
			if reason, permanent := IsPermanentRejection(err); permanent {
				e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, reason, err.Error())
				return
			}
			// Transient error: Nak with short delay for retry.
			_ = msg.NakWithDelay(100 * time.Millisecond)
			return
		}
		if m := e.metrics[sourcePeer.NodeID]; m != nil {
			m.ingested.Add(1)
		}
		_ = msg.Ack()
		return
	}

	// Relay custody path: only active when federation.mode == relay.
	if e.mode != config.FederationModeRelay || e.fedRelay == nil {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "unroutable_target", "target_node does not match local node and relay mode is disabled")
		return
	}
	if validated.TargetNode == sourcePeer.NodeID {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "relay_self_loop", "relay refused self-loop envelope targeting submitting peer")
		return
	}
	if _, ok := e.peers[validated.TargetNode]; !ok {
		e.terminateRejected(ctx, sourcePeer, msg, &rawEnv, "unknown_target_node", "target_node is not a configured downstream peer")
		return
	}

	// Buffer in durable FileStorage stream FED_RELAY without writing into local messages.
	if _, err := e.js.Publish(
		ctx,
		msg.Subject(),
		msg.Data(),
		jetstream.WithMsgID(MsgID(validated.OriginNode, validated.EnvelopeID)),
	); err != nil {
		_ = msg.NakWithDelay(100 * time.Millisecond)
		return
	}

	if svc := e.brokerService(); svc != nil && validated.Kind == KindMessage {
		var mp MessagePayload
		if json.Unmarshal(validated.Payload, &mp) == nil {
			svc.EmitFederationRelayed(ctx, eventlog.FederationRelayedInput{
				OriginNode:      validated.OriginNode.String(),
				RelayNode:       e.localNode.String(),
				TargetNode:      validated.TargetNode.String(),
				FromSession:     mp.FromSession,
				ToSession:       mp.ToSession,
				RemoteMessageID: validated.EnvelopeID.String(),
				ThreadID:        mp.ThreadID,
				Attempt:         1,
				Body:            mp.Body,
			})
		}
	}

	if m := e.metrics[sourcePeer.NodeID]; m != nil {
		m.ingested.Add(1)
	}
	_ = msg.Ack()
}

func (e *Engine) handleLocalDestinationEnvelope(ctx context.Context, env ValidatedEnvelope) error {
	svc := e.brokerService()
	if svc == nil {
		return errors.New("broker service not attached")
	}

	switch env.Kind {
	case KindMessage:
		var mp MessagePayload
		if err := json.Unmarshal(env.Payload, &mp); err != nil {
			return permanentReject("invalid_payload", "unmarshal message payload: %v", err)
		}
		bareFrom, err := core.ParseSessionId(mp.FromSession)
		if err != nil {
			return permanentReject("forbidden_session", "invalid from_session: %v", err)
		}
		bareTo, err := core.ParseSessionId(mp.ToSession)
		if err != nil {
			return permanentReject("forbidden_session", "invalid to_session: %v", err)
		}
		_, err = svc.IngestFederatedMessage(ctx, broker.IngestFederatedMessageParams{
			OriginNode:        env.OriginNode,
			OriginMessageID:   env.OriginMessageID,
			EnvelopeID:        env.EnvelopeID,
			BareFromSession:   bareFrom,
			BareToSession:     bareTo,
			ThreadID:          mp.ThreadID,
			Body:              mp.Body,
			Metadata:          mp.Metadata,
			RequireAck:        mp.RequireAck,
			AckTimeoutSeconds: mp.AckTimeoutSeconds,
		})
		return err

	case KindDeliveryReceipt:
		var rp DeliveryReceiptPayload
		if err := json.Unmarshal(env.Payload, &rp); err != nil {
			return permanentReject("invalid_payload", "unmarshal delivery_receipt payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(rp.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		deliveredAt, err := core.NewTimestampMs(rp.DeliveredAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid delivered_at_ms: %v", err)
		}
		_, err = svc.ApplyFederatedDeliveryReceipt(ctx, storage.ApplyFederatedDeliveryReceiptInput{
			OriginNode:  e.localNode,
			EnvelopeID:  origEnvID,
			RemoteNode:  env.OriginNode,
			DeliveredAt: deliveredAt,
		})
		if core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
			return permanentReject("spoofed_origin_node", "%v", err)
		}
		return err

	case KindAck:
		var ap AckPayload
		if err := json.Unmarshal(env.Payload, &ap); err != nil {
			return permanentReject("invalid_payload", "unmarshal ack payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(ap.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		ackStatus, err := core.ParseAckStatus(ap.Status)
		if err != nil {
			return permanentReject("invalid_payload", "invalid ack status: %v", err)
		}
		updatedAt, err := core.NewTimestampMs(ap.UpdatedAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid updated_at_ms: %v", err)
		}
		var deliveredAt *core.TimestampMs
		if ap.DeliveredAtMs != nil {
			ts, tsErr := core.NewTimestampMs(*ap.DeliveredAtMs)
			if tsErr != nil {
				return permanentReject("invalid_payload", "invalid delivered_at_ms: %v", tsErr)
			}
			deliveredAt = &ts
		}
		_, err = svc.ApplyFederatedAck(ctx, storage.ApplyFederatedAckInput{
			OriginNode:  e.localNode,
			EnvelopeID:  origEnvID,
			RemoteNode:  env.OriginNode,
			AckStatus:   ackStatus,
			AckNote:     ap.Note,
			UpdatedAt:   updatedAt,
			DeliveredAt: deliveredAt,
		})
		if core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
			return permanentReject("spoofed_origin_node", "%v", err)
		}
		return err

	case KindRevoke:
		var rp RevokePayload
		if err := json.Unmarshal(env.Payload, &rp); err != nil {
			return permanentReject("invalid_payload", "unmarshal revoke payload: %v", err)
		}
		origEnvID, err := core.ParseEnvelopeId(rp.OriginalEnvelopeID)
		if err != nil {
			return permanentReject("invalid_payload", "invalid original_envelope_id: %v", err)
		}
		revokedAt, err := core.NewTimestampMs(rp.RevokedAtMs)
		if err != nil {
			return permanentReject("invalid_payload", "invalid revoked_at_ms: %v", err)
		}
		_, err = svc.ApplyFederatedRevoke(ctx, storage.ApplyFederatedRevokeInput{
			OriginNode: env.OriginNode,
			EnvelopeID: origEnvID,
			RevokedAt:  revokedAt,
		})
		return err

	default:
		return permanentReject("invalid_kind", "unsupported envelope kind %q", env.Kind)
	}
}

func (e *Engine) terminateRejected(
	ctx context.Context,
	sourcePeer resolvedPeer,
	msg jetstream.Msg,
	rawEnv *Envelope,
	reasonCode string,
	detail string,
) {
	e.logger.Warn(
		"dead-lettering rejected federated envelope",
		"peer", sourcePeer.NodeID.String(),
		"subject", msg.Subject(),
		"reason_code", reasonCode,
		"detail", detail,
	)

	if svc := e.brokerService(); svc != nil {
		if reasonCode == "spoofed_origin_node" || reasonCode == "forged_subject" || reasonCode == "unroutable_target" || reasonCode == "relay_self_loop" {
			svc.EmitFederationPeerRejected(ctx, eventlog.FederationPeerRejectedData{
				PeerNode:   sourcePeer.NodeID.String(),
				Direction:  "inbound",
				ReasonCode: reasonCode,
			})
		}
		if rawEnv != nil && rawEnv.Kind == KindMessage {
			var mp MessagePayload
			if json.Unmarshal(rawEnv.Payload, &mp) == nil {
				origNode := rawEnv.OriginNode
				if origNode == "" {
					origNode = sourcePeer.NodeID.String()
				}
				targetNode := rawEnv.TargetNode
				if targetNode == "" {
					targetNode = e.localNode.String()
				}
				remID := rawEnv.EnvelopeID
				if remID == "" {
					remID = "unknown"
				}
				svc.EmitFederationDeadLettered(ctx, eventlog.FederationDeadLetteredInput{
					OriginNode:      origNode,
					TargetNode:      targetNode,
					FromSession:     mp.FromSession,
					ToSession:       mp.ToSession,
					RemoteMessageID: remID,
					ThreadID:        mp.ThreadID,
					Attempts:        1,
					ReasonCode:      reasonCode,
					Body:            mp.Body,
				})
			}
		}
	}

	if m := e.metrics[sourcePeer.NodeID]; m != nil {
		if reasonCode == "spoofed_origin_node" || reasonCode == "forged_subject" || reasonCode == "unroutable_target" || reasonCode == "relay_self_loop" {
			m.peerRejected.Add(1)
		}
		m.deadLettered.Add(1)
	}

	// Permanent rejection: Term() immediately with zero retry loops.
	_ = msg.TermWithReason(reasonCode)
}

func sanitizeConsumerToken(s string) string {
	return strings.ReplaceAll(s, "-", "_")
}
