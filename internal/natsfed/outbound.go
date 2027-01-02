package natsfed

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/nats-io/nats-server/v2/server"
	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/core"
)

const fedOutPublishTimeout = 2 * time.Second

// PublishMessage implements broker.FederationTransport by publishing a typed message envelope
// to local JetStream stream FED_OUT (`ag.fed.<origin>.<target>.message`) with MsgID `<origin>:<envelope_id>`.
func (e *Engine) PublishMessage(ctx context.Context, msg broker.OutboundFederatedMessage) error {
	_, err := e.PublishMessageIdempotent(ctx, msg)
	return err
}

// PublishMessageIdempotent publishes msg to FED_OUT if it is not already buffered or
// deduplicated by JetStream, returning true when a new outbox entry was enqueued.
func (e *Engine) PublishMessageIdempotent(ctx context.Context, msg broker.OutboundFederatedMessage) (bool, error) {
	if !e.natsActive || e.fedOut == nil {
		return false, errors.New("federation NATS engine is not active")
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
		return false, fmt.Errorf("marshal message payload: %w", err)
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

	// Hold seqMu across publishToFedOut and tracking insertion so fast peer ack
	// advisories cannot observe pubAck.Sequence before seqToOutbound is populated.
	// Bound the publish context so a caller's long wait_reply_seconds deadline
	// cannot stall seqMu indefinitely.
	e.seqMu.Lock()
	if _, exists := e.envelopeToSeq[msg.EnvelopeID]; exists {
		e.seqMu.Unlock()
		return false, nil
	}
	pubCtx, cancelPub := context.WithTimeout(ctx, fedOutPublishTimeout)
	pubAck, err := e.publishToFedOut(pubCtx, msg.OriginNode, msg.TargetNode, msg.EnvelopeID, KindMessage, env)
	cancelPub()
	if err != nil {
		e.seqMu.Unlock()
		return false, err
	}
	if !pubAck.Duplicate {
		e.envelopeToSeq[msg.EnvelopeID] = pubAck.Sequence
		e.seqToOutbound[pubAck.Sequence] = outboundRef{
			originNode: msg.OriginNode,
			envelopeID: msg.EnvelopeID,
			seq:        pubAck.Sequence,
		}
	}
	e.seqMu.Unlock()

	if pubAck.Duplicate {
		return false, nil
	}
	if m := e.peerMetricsFor(msg.TargetNode); m != nil {
		m.enqueued.Add(1)
	}
	return true, nil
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

func (e *Engine) startStreamAdvisoryWatcher(
	ctx context.Context,
	streamName string,
	onAck func(seq uint64),
	onTerm func(seq uint64),
) {
	if e.nc == nil {
		return
	}
	ackedCh := make(chan *nats.Msg, 128)
	ackedSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSMetricConsumerAckPre, streamName), ackedCh)
	if err != nil {
		e.logger.Warn("failed to subscribe to JetStream ack metrics", "stream", streamName, "error", err)
		return
	}

	termCh := make(chan *nats.Msg, 64)
	termSub, err := e.nc.ChanSubscribe(fmt.Sprintf("%s.%s.>", server.JSAdvisoryConsumerMsgTerminatedPre, streamName), termCh)
	if err != nil {
		_ = ackedSub.Unsubscribe()
		e.logger.Warn("failed to subscribe to JetStream terminated advisories", "stream", streamName, "error", err)
		return
	}
	_ = e.nc.Flush()

	e.wg.Add(1)
	go func() {
		defer e.wg.Done()
		defer func() { _ = ackedSub.Unsubscribe() }()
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
				if onAck != nil {
					onAck(adv.StreamSeq)
				}
			case m := <-termCh:
				var adv jsAdvisory
				if json.Unmarshal(m.Data, &adv) != nil || adv.StreamSeq == 0 {
					continue
				}
				if onTerm != nil {
					onTerm(adv.StreamSeq)
				}
			}
		}
	}()
}

func (e *Engine) startFedOutAdvisoryWatcher(ctx context.Context) {
	e.startStreamAdvisoryWatcher(
		ctx,
		StreamFedOut,
		func(seq uint64) {
			if ref, ok := e.takeOutboundRef(seq); ok {
				if svc := e.brokerService(); svc != nil {
					if _, err := svc.PromoteFederatedOutboundToPending(ref.originNode, ref.envelopeID); err != nil {
						e.logger.Warn("failed to promote federated outbound message to pending", "envelope_id", ref.envelopeID.String(), "error", err)
					}
				}
			}
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, seq)
			}
		},
		func(seq uint64) {
			_, _ = e.takeOutboundRef(seq)
			if e.fedOut != nil {
				_ = e.fedOut.DeleteMsg(ctx, seq)
			}
		},
	)
}

func (e *Engine) startFedRelayAdvisoryWatcher(ctx context.Context) {
	if e.fedRelay == nil {
		return
	}
	reclaim := func(seq uint64) {
		_ = e.fedRelay.DeleteMsg(ctx, seq)
	}
	e.startStreamAdvisoryWatcher(ctx, StreamFedRelay, reclaim, reclaim)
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
