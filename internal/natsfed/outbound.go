package natsfed

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/nats-io/nats-server/v2/server"
	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/core"
)

// PublishMessage implements broker.FederationTransport by publishing a typed message envelope
// to local JetStream stream FED_OUT (`ag.fed.<origin>.<target>.message`) with MsgID `<origin>:<envelope_id>`.
func (e *Engine) PublishMessage(ctx context.Context, msg broker.OutboundFederatedMessage) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	payloadBytes, err := json.Marshal(MessagePayload{
		FromSession:       msg.FromSession.String(),
		ToSession:         msg.ToSession.String(),
		ThreadID:          msg.ThreadID,
		Body:              msg.Body,
		Metadata:          msg.Metadata,
		RequireAck:        msg.RequireAck,
		AckTimeoutSeconds: msg.AckTimeoutSeconds,
	})
	if err != nil {
		return fmt.Errorf("marshal message payload: %w", err)
	}
	origMsgID := msg.OriginMessageID.Int64()
	env := Envelope{
		OriginNode:      msg.OriginNode.String(),
		TargetNode:      msg.TargetNode.String(),
		EnvelopeID:      msg.EnvelopeID.String(),
		Kind:            KindMessage,
		OriginMessageID: &origMsgID,
		CreatedAtMs:     msg.CreatedAt.Int64(),
		Payload:         payloadBytes,
	}
	pubAck, err := e.publishToFedOut(ctx, msg.OriginNode, msg.TargetNode, msg.EnvelopeID, KindMessage, env)
	if err != nil {
		return err
	}
	e.seqMu.Lock()
	e.envelopeToSeq[msg.EnvelopeID] = pubAck.Sequence
	e.seqToOutbound[pubAck.Sequence] = outboundRef{
		originNode: msg.OriginNode,
		envelopeID: msg.EnvelopeID,
		seq:        pubAck.Sequence,
	}
	e.seqMu.Unlock()

	if m := e.peerMetricsFor(msg.TargetNode); m != nil {
		m.enqueued.Add(1)
	}
	return nil
}

// PublishDeliveryReceipt implements broker.FederationTransport.
func (e *Engine) PublishDeliveryReceipt(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	deliveredAt core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(deliveredAt)
	if err != nil {
		return err
	}
	payloadBytes, err := json.Marshal(DeliveryReceiptPayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		DeliveredAtMs:      deliveredAt.Int64(),
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindDeliveryReceipt,
		CreatedAtMs: deliveredAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindDeliveryReceipt, env)
	return err
}

// PublishAck implements broker.FederationTransport.
func (e *Engine) PublishAck(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	status core.AckStatus,
	note *string,
	updatedAt core.TimestampMs,
	deliveredAt *core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(updatedAt)
	if err != nil {
		return err
	}
	var delMs *int64
	if deliveredAt != nil {
		v := deliveredAt.Int64()
		delMs = &v
	}
	payloadBytes, err := json.Marshal(AckPayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		Status:             string(status),
		Note:               note,
		UpdatedAtMs:        updatedAt.Int64(),
		DeliveredAtMs:      delMs,
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindAck,
		CreatedAtMs: updatedAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindAck, env)
	return err
}

// PublishRevoke implements broker.FederationTransport by publishing a post-handoff revoke
// tombstone envelope to FED_OUT (`ag.fed.<origin>.<target>.revoke`).
func (e *Engine) PublishRevoke(
	ctx context.Context,
	target core.NodeId,
	originalEnvelopeID core.EnvelopeId,
	revokedAt core.TimestampMs,
) error {
	if !e.natsActive || e.fedOut == nil {
		return errors.New("federation NATS engine is not active")
	}
	envID, err := core.GenerateEnvelopeIdAt(revokedAt)
	if err != nil {
		return err
	}
	payloadBytes, err := json.Marshal(RevokePayload{
		OriginalEnvelopeID: originalEnvelopeID.String(),
		RevokedAtMs:        revokedAt.Int64(),
	})
	if err != nil {
		return err
	}
	env := Envelope{
		OriginNode:  e.localNode.String(),
		TargetNode:  target.String(),
		EnvelopeID:  envID.String(),
		Kind:        KindRevoke,
		CreatedAtMs: revokedAt.Int64(),
		Payload:     payloadBytes,
	}
	_, err = e.publishToFedOut(ctx, e.localNode, target, envID, KindRevoke, env)
	return err
}

// CancelLocalOutbound implements broker.FederationTransport by removing a pre-handoff message
// from local FED_OUT via JetStream stream.DeleteMsg.
func (e *Engine) CancelLocalOutbound(ctx context.Context, envelopeID core.EnvelopeId) (bool, error) {
	if !e.natsActive || e.fedOut == nil {
		return false, nil
	}
	e.seqMu.Lock()
	seq, ok := e.envelopeToSeq[envelopeID]
	if ok {
		delete(e.envelopeToSeq, envelopeID)
		delete(e.seqToOutbound, seq)
	}
	e.seqMu.Unlock()
	if !ok {
		return false, nil
	}
	if err := e.fedOut.DeleteMsg(ctx, seq); err != nil {
		if errors.Is(err, jetstream.ErrMsgNotFound) {
			return false, nil
		}
		return false, fmt.Errorf("delete FED_OUT seq %d for envelope %s: %w", seq, envelopeID, err)
	}
	return true, nil
}

func (e *Engine) publishToFedOut(
	ctx context.Context,
	origin core.NodeId,
	target core.NodeId,
	envelopeID core.EnvelopeId,
	kind EnvelopeKind,
	env Envelope,
) (*jetstream.PubAck, error) {
	data, err := json.Marshal(env)
	if err != nil {
		return nil, fmt.Errorf("marshal federation envelope: %w", err)
	}
	subj := Subject(origin, target, kind)
	pubAck, err := e.js.Publish(ctx, subj, data, jetstream.WithMsgID(MsgID(origin, envelopeID)))
	if err != nil {
		return nil, fmt.Errorf("publish %s envelope to %s: %w", kind, subj, err)
	}
	return pubAck, nil
}

type jsAdvisory struct {
	StreamSeq uint64 `json:"stream_seq"`
}

func (e *Engine) watchFedOutAdvisories(ctx context.Context) {
	if e.nc == nil {
		return
	}
	ackedCh := make(chan *nats.Msg, 128)
	ackedSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSMetricConsumerAckPre, StreamFedOut), ackedCh)
	if err != nil {
		e.logger.Warn("failed to subscribe to FED_OUT ack metrics", "error", err)
		return
	}
	defer func() { _ = ackedSub.Unsubscribe() }()

	termCh := make(chan *nats.Msg, 64)
	termSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSAdvisoryConsumerMsgTerminatedPre, StreamFedOut), termCh)
	if err != nil {
		e.logger.Warn("failed to subscribe to FED_OUT terminated advisories", "error", err)
		return
	}
	defer func() { _ = termSub.Unsubscribe() }()

	for {
		select {
		case <-ctx.Done():
			return
		case m := <-ackedCh:
			var adv jsAdvisory
			if json.Unmarshal(m.Data, &adv) != nil || adv.StreamSeq == 0 {
				continue
			}
			ref, ok := e.takeOutboundRef(adv.StreamSeq)
			if ok {
				if svc := e.brokerService(); svc != nil {
					if _, err := svc.PromoteFederatedOutboundToPending(ref.originNode, ref.envelopeID); err != nil {
						e.logger.Warn("failed to promote federated outbound message to pending", "envelope_id", ref.envelopeID.String(), "error", err)
					}
				}
			}
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, adv.StreamSeq)
			}
		case m := <-termCh:
			var adv jsAdvisory
			if json.Unmarshal(m.Data, &adv) != nil || adv.StreamSeq == 0 {
				continue
			}
			_, _ = e.takeOutboundRef(adv.StreamSeq)
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, adv.StreamSeq)
			}
		}
	}
}

func (e *Engine) takeOutboundRef(seq uint64) (outboundRef, bool) {
	e.seqMu.Lock()
	defer e.seqMu.Unlock()
	ref, ok := e.seqToOutbound[seq]
	if ok {
		delete(e.seqToOutbound, seq)
		delete(e.envelopeToSeq, ref.envelopeID)
	}
	return ref, ok
}
