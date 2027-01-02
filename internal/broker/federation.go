package broker

import (
	"context"
	"fmt"
	"log/slog"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// FederationStatus is the read-only local telemetry payload returned by GET /federation/status.
type FederationStatus struct {
	Enabled bool                   `json:"enabled"`
	Mode    config.FederationMode  `json:"mode"`
	NodeID  string                 `json:"node_id,omitempty"`
	NATS    FederationNATSStatus   `json:"nats"`
	Peers   []FederationPeerStatus `json:"peers"`
}

// FederationNATSStatus reports embedded NATS JetStream runtime telemetry.
type FederationNATSStatus struct {
	Running          bool   `json:"running"`
	JetStreamDomain  string `json:"jetstream_domain,omitempty"`
	LeafPort         int    `json:"leaf_port,omitempty"`
	LeafConnections  int    `json:"leaf_connections"`
	FedOutMessages   uint64 `json:"fed_out_messages"`
	FedRelayMessages uint64 `json:"fed_relay_messages"`
	AGEventsEnabled  bool   `json:"ag_events_enabled"`
}

// FederationPeerStatus reports per-peer Leaf Node connectivity and counters.
type FederationPeerStatus struct {
	NodeID       string  `json:"node_id"`
	LeafURL      string  `json:"leaf_url"`
	Via          *string `json:"via,omitempty"`
	TrustedRelay bool    `json:"trusted_relay"`
	Connected    bool    `json:"connected"`
	Enqueued     uint64  `json:"enqueued"`
	Ingested     uint64  `json:"ingested"`
	DeadLettered uint64  `json:"dead_lettered"`
	PeerRejected uint64  `json:"peer_rejected"`
}

// OutboundFederatedMessage holds the validated fields for an outbound federated message envelope.
type OutboundFederatedMessage struct {
	OriginNode        core.NodeId
	TargetNode        core.NodeId
	EnvelopeID        core.EnvelopeId
	OriginMessageID   core.MessageId
	FromSession       core.SessionId
	ToSession         core.SessionId
	ThreadID          *string
	Body              string
	Metadata          map[string]string
	RequireAck        bool
	AckTimeoutSeconds *uint64
	CreatedAt         core.TimestampMs
}

// FederationTransport is the effect boundary between BrokerService and the embedded NATS
// JetStream Leaf Node federation engine (`internal/natsfed`).
type FederationTransport interface {
	LocalNode() core.NodeId
	Mode() config.FederationMode
	CanRouteTo(target core.NodeId) (via *core.NodeId, ok bool)
	PublishMessage(ctx context.Context, msg OutboundFederatedMessage) error
	PublishDeliveryReceipt(ctx context.Context, target core.NodeId, originalEnvelopeID core.EnvelopeId, deliveredAt core.TimestampMs) error
	PublishAck(
		ctx context.Context,
		target core.NodeId,
		originalEnvelopeID core.EnvelopeId,
		status core.AckStatus,
		note *string,
		updatedAt core.TimestampMs,
		deliveredAt *core.TimestampMs,
	) error
	PublishRevoke(ctx context.Context, target core.NodeId, originalEnvelopeID core.EnvelopeId, revokedAt core.TimestampMs) error
	CancelLocalOutbound(ctx context.Context, envelopeID core.EnvelopeId) (bool, error)
	Status() FederationStatus
}

// idempotentMessagePublisher is optionally implemented by FederationTransport backends
// that can atomically deduplicate outbound outbox publishes and report whether a new
// outbox entry was enqueued.
type idempotentMessagePublisher interface {
	PublishMessageIdempotent(ctx context.Context, msg OutboundFederatedMessage) (bool, error)
}

// IngestFederatedMessageParams carries a validated inbound federated message to BrokerService.
type IngestFederatedMessageParams struct {
	OriginNode        core.NodeId
	OriginMessageID   *core.MessageId
	EnvelopeID        core.EnvelopeId
	BareFromSession   core.SessionId
	BareToSession     core.SessionId
	ThreadID          *string
	Body              string
	Metadata          map[string]string
	RequireAck        bool
	AckTimeoutSeconds *uint64
}

// IngestFederatedMessageResult reports the outcome of BrokerService.IngestFederatedMessage.
type IngestFederatedMessageResult struct {
	Message      core.MessageRecord
	Deduplicated bool
}

// SetFederation attaches or replaces the active FederationTransport on BrokerService.
func (s *BrokerService) SetFederation(fed FederationTransport) {
	s.fedMu.Lock()
	s.federation = fed
	s.fedMu.Unlock()
}

// Federation returns the currently attached FederationTransport, or nil when disabled.
func (s *BrokerService) Federation() FederationTransport {
	s.fedMu.RLock()
	fed := s.federation
	s.fedMu.RUnlock()
	return fed
}

func (s *BrokerService) federationEnabled() bool {
	fed := s.Federation()
	return fed != nil && fed.Mode() != config.FederationModeDisabled
}

func (s *BrokerService) localNodeID() *core.NodeId {
	if fed := s.Federation(); fed != nil && !fed.LocalNode().IsZero() {
		n := fed.LocalNode()
		return &n
	}
	return s.localNode
}

// FederationStatus returns a read-only telemetry snapshot for GET /federation/status.
func (s *BrokerService) FederationStatus() FederationStatus {
	if fed := s.Federation(); fed != nil {
		return fed.Status()
	}
	nodeID := ""
	if s.localNode != nil {
		nodeID = s.localNode.String()
	}
	return FederationStatus{
		Enabled: false,
		Mode:    config.FederationModeDisabled,
		NodeID:  nodeID,
		Peers:   []FederationPeerStatus{},
	}
}

// PromoteFederatedOutboundToPending transitions an outbound federated mirror row from
// queued_for_peer -> pending once a peer or relay has durably accepted the envelope.
func (s *BrokerService) PromoteFederatedOutboundToPending(
	originNode core.NodeId,
	envelopeID core.EnvelopeId,
) (storage.FederatedStateOutcome, error) {
	s.storeMu.Lock()
	res, err := s.store.PromoteFederatedOutboundToPending(originNode, envelopeID)
	s.storeMu.Unlock()
	return res, wrapError(err)
}

// IngestFederatedMessage enforces destination-side anti-spoofing and policy.grants fail-closed
// before touching storage or wake_command, commits idempotently by (origin_node, envelope_id),
// fans out local arrival wakeups, and emits federation.ingested.v1.
func (s *BrokerService) IngestFederatedMessage(
	ctx context.Context,
	params IngestFederatedMessageParams,
) (IngestFederatedMessageResult, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	if strings.Contains(params.BareFromSession.String(), "@") {
		return IngestFederatedMessageResult{}, wrapError(&core.DomainError{
			Code:        core.ErrCodeInvalidSessionID,
			FromSession: params.BareFromSession,
			Message:     "federated from_session must be a bare session_id without '@'",
		})
	}
	if params.BareFromSession.String() == core.BrokerSystemSessionID {
		return IngestFederatedMessageResult{}, wrapError(&core.DomainError{
			Code:        core.ErrCodeInvalidSessionID,
			FromSession: params.BareFromSession,
			Message:     fmt.Sprintf("federated from_session must not impersonate reserved session %q", core.BrokerSystemSessionID),
		})
	}
	if strings.Contains(params.BareToSession.String(), "@") {
		return IngestFederatedMessageResult{}, wrapError(&core.DomainError{
			Code:    core.ErrCodeInvalidSessionID,
			Message: "federated to_session must be a bare local session_id without '@'",
		})
	}
	if params.BareToSession.String() == core.BrokerSystemSessionID {
		return IngestFederatedMessageResult{}, wrapError(&core.DomainError{
			Code:    core.ErrCodeInvalidSessionID,
			Message: fmt.Sprintf("federated to_session must not target reserved session %q", core.BrokerSystemSessionID),
		})
	}
	if err := alerts.ValidateUserSubmission(params.BareFromSession, params.Metadata); err != nil {
		return IngestFederatedMessageResult{}, wrapError(err)
	}
	if _, err := core.ParseMessageBody(params.Body); err != nil {
		return IngestFederatedMessageResult{}, wrapError(err)
	}
	requireAck, ackTimeout, err := core.ResolveAckLease(
		params.RequireAck,
		params.AckTimeoutSeconds,
		s.messagesConfig.DefaultAckTimeoutSeconds,
	)
	if err != nil {
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	qualifiedFrom, err := core.QualifiedSessionId(params.BareFromSession, params.OriginNode)
	if err != nil {
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	// Authoritative destination policy.grants enforcement BEFORE touching storage or wake_command.
	if err := core.EvaluateFederatedDirectSend(
		s.policy,
		s.identityRoles,
		params.BareFromSession,
		params.OriginNode,
		params.BareToSession,
	); err != nil {
		env, bErr := s.eventBuilder.PolicyDenied(eventlog.PolicyDeniedData{
			Action:      "send",
			FromSession: qualifiedFrom.String(),
			TargetKind:  "session",
			ReasonCode:  "policy_denied",
			DeniedCount: 1,
		})
		s.emitEnvelope(ctx, env, bErr)
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	now, err := s.clock.NowMs()
	if err != nil {
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	s.storeMu.Lock()
	if err := s.seedDormantStaticIdentityLocked(params.BareToSession, now); err != nil {
		s.storeMu.Unlock()
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	stored, err := s.store.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:        params.OriginNode,
		OriginMessageID:   params.OriginMessageID,
		EnvelopeID:        params.EnvelopeID,
		FromSession:       qualifiedFrom,
		ToSession:         params.BareToSession,
		ThreadID:          core.NormalizeOptionalText(params.ThreadID),
		Body:              params.Body,
		Metadata:          params.Metadata,
		RequireAck:        requireAck,
		AckTimeoutSeconds: ackTimeout,
		Now:               now,
	})
	if err != nil {
		s.storeMu.Unlock()
		return IngestFederatedMessageResult{}, wrapError(err)
	}

	recipientLastSeenAt := now
	recipientExited := false
	if rec, getErr := s.store.GetSession(params.BareToSession); getErr == nil && rec != nil {
		recipientLastSeenAt = rec.LastSeenAt
		recipientExited = rec.ExitedAt != nil
	}
	s.storeMu.Unlock()

	msg := stored.Message
	targetNode := eventlog.DefaultNodeID
	if local := s.localNodeID(); local != nil {
		targetNode = local.String()
	}

	ingEnv, ingErr := s.eventBuilder.FederationIngested(eventlog.FederationIngestedInput{
		OriginNode:      params.OriginNode.String(),
		TargetNode:      targetNode,
		FromSession:     msg.FromSession.String(),
		ToSession:       msg.ToSession.String(),
		RemoteMessageID: params.EnvelopeID.String(),
		LocalMessageID:  msg.ID.Int64(),
		ThreadID:        cloneStrPtr(msg.ThreadID),
		Deduplicated:    stored.Deduplicated,
		Body:            msg.Body,
	})
	s.emitEnvelope(ctx, ingEnv, ingErr)

	s.notifyLocalArrival(ctx, msg, LocalArrivalContext{
		Deduplicated:           stored.Deduplicated,
		HadMatchingWaiter:      false,
		RecipientLastSeenAt:    recipientLastSeenAt,
		RecipientExitedOrStale: recipientExited,
		EffectiveTTLSeconds:    s.sessionsConfig.TTLSeconds,
		Now:                    now,
	})

	return IngestFederatedMessageResult{
		Message:      msg,
		Deduplicated: stored.Deduplicated,
	}, nil
}

// ApplyFederatedDeliveryReceipt applies a reverse delivery receipt to the origin mirror row.
func (s *BrokerService) ApplyFederatedDeliveryReceipt(
	ctx context.Context,
	input storage.ApplyFederatedDeliveryReceiptInput,
) (storage.FederatedStateOutcome, error) {
	s.storeMu.Lock()
	res, err := s.store.ApplyFederatedDeliveryReceipt(input)
	s.storeMu.Unlock()
	if err != nil {
		return storage.FederatedStateOutcome{}, wrapError(err)
	}
	if res.Status == storage.FederatedStateApplied && res.Message != nil {
		s.emitDeliveredEvent(ctx, *res.Message)
	}
	return res, nil
}

// ApplyFederatedAck applies a reverse ack update to the origin mirror row.
func (s *BrokerService) ApplyFederatedAck(
	ctx context.Context,
	input storage.ApplyFederatedAckInput,
) (storage.FederatedStateOutcome, error) {
	s.storeMu.Lock()
	res, err := s.store.ApplyFederatedAck(input)
	s.storeMu.Unlock()
	if err != nil {
		return storage.FederatedStateOutcome{}, wrapError(err)
	}
	if res.Status == storage.FederatedStateApplied && res.Message != nil {
		prevAckState := res.PreviousAckState
		if prevAckState == "" {
			prevAckState = core.AckStateUnacked
		}
		ackEnv, ackErr := s.eventBuilder.AckUpdated(eventlog.AckUpdatedInput{
			MessageID:        res.Message.ID.Int64(),
			FromSession:      res.Message.FromSession.String(),
			ToSession:        res.Message.ToSession.String(),
			ThreadID:         cloneStrPtr(res.Message.ThreadID),
			PreviousAckState: string(prevAckState),
			AckState:         string(res.Message.AckState),
			Note:             cloneStrPtr(res.Message.AckNote),
		})
		s.emitEnvelope(ctx, ackEnv, ackErr)
	}
	return res, nil
}

// ApplyFederatedRevoke applies a remote revoke tombstone to a locally ingested message.
func (s *BrokerService) ApplyFederatedRevoke(
	ctx context.Context,
	input storage.ApplyFederatedRevokeInput,
) (storage.FederatedStateOutcome, error) {
	s.storeMu.Lock()
	res, err := s.store.ApplyFederatedRevoke(input)
	s.storeMu.Unlock()
	if err != nil {
		return storage.FederatedStateOutcome{}, wrapError(err)
	}
	if res.Status == storage.FederatedStateApplied && res.Message != nil {
		revEnv, revErr := s.eventBuilder.MessageRevoked(eventlog.MessageRevokedData{
			MessageID:     res.Message.ID.Int64(),
			FromSession:   res.Message.FromSession.String(),
			ToSession:     res.Message.ToSession.String(),
			ThreadID:      cloneStrPtr(res.Message.ThreadID),
			PreviousState: string(core.DeliveryStatePending),
		})
		s.emitEnvelope(ctx, revEnv, revErr)
	}
	return res, nil
}

// EmitFederationRelayed dispatches a federation.relayed.v1 CloudEvent.
func (s *BrokerService) EmitFederationRelayed(ctx context.Context, in eventlog.FederationRelayedInput) {
	env, err := s.eventBuilder.FederationRelayed(in)
	s.emitEnvelope(ctx, env, err)
}

// EmitFederationDeadLettered dispatches a federation.dead_lettered.v1 CloudEvent.
func (s *BrokerService) EmitFederationDeadLettered(ctx context.Context, in eventlog.FederationDeadLetteredInput) {
	env, err := s.eventBuilder.FederationDeadLettered(in)
	s.emitEnvelope(ctx, env, err)
}

// EmitFederationPeerRejected dispatches a federation.peer_rejected.v1 CloudEvent.
func (s *BrokerService) EmitFederationPeerRejected(ctx context.Context, in eventlog.FederationPeerRejectedData) {
	env, err := s.eventBuilder.FederationPeerRejected(in)
	s.emitEnvelope(ctx, env, err)
}

func (s *BrokerService) seedDormantStaticIdentityLocked(toSession core.SessionId, now core.TimestampMs) error {
	rec, err := s.store.GetSession(toSession)
	if err != nil || rec != nil {
		return err
	}
	identity, ok := s.staticIdentities[toSession]
	if !ok || identity.Wake == nil {
		return nil
	}
	dormantWS := "/"
	if identity.Wake.WorkingDir != nil {
		ws := strings.TrimSpace(*identity.Wake.WorkingDir)
		if ws != "" && !strings.HasPrefix(ws, "/nix/store") {
			dormantWS = ws
		}
	}
	staticVendor, _ := core.ParseClientVendor("static")
	seedPolicy := identity.DormantSeedPolicy()
	sec := identity.Secret
	if _, regErr := s.store.Register(core.RegisterInput{
		SessionID:             toSession,
		Vendor:                staticVendor,
		Workspace:             dormantWS,
		Description:           cloneStrPtr(identity.Description),
		Metadata:              map[string]string{},
		SupportsClaudeChannel: false,
		Mode:                  core.RegisterModeOnDemand,
		ProvidedSecret:        &sec,
		GeneratedSecret:       sec,
		HasActiveListener:     false,
		SessionTTLSeconds:     s.sessionsConfig.TTLSeconds,
		StaticIdentity:        &seedPolicy,
		Now:                   now,
	}); regErr != nil {
		return regErr
	}
	_, exitErr := s.store.MarkSessionExited(toSession, now)
	return exitErr
}

func (s *BrokerService) sendFederatedMessage(
	ctx context.Context,
	fromSession core.SessionId,
	remoteSession core.SessionId,
	targetNode core.NodeId,
	threadID *string,
	idempotencyKey *core.IdempotencyKey,
	body string,
	metadata map[string]string,
	requireAck bool,
	ackTimeoutSeconds *uint64,
	unreadAlertAt *core.TimestampMs,
	waitReplyDuration *time.Duration,
	now core.TimestampMs,
	mcpSessionID *string,
	preserveReplyBody bool,
) (query.CommandEnvelope[SendMessageResponse], error) {
	fed := s.Federation()
	if fed == nil || fed.Mode() == config.FederationModeDisabled {
		return query.CommandEnvelope[SendMessageResponse]{}, &BrokerError{
			Kind:    ErrKindFederationDisabled,
			Message: fmt.Sprintf("federation is disabled on this node; cannot send to remote target %q", remoteSession.String()+"@"+targetNode.String()),
		}
	}
	viaNode, routable := fed.CanRouteTo(targetNode)
	if !routable {
		return query.CommandEnvelope[SendMessageResponse]{}, &BrokerError{
			Kind:    ErrKindUnknownTargetSession,
			Message: fmt.Sprintf("unknown federation peer node %q", targetNode),
		}
	}

	if err := core.EvaluateOutboundFederatedSend(s.policy, s.identityRoles, fromSession, remoteSession, targetNode); err != nil {
		env, bErr := s.eventBuilder.PolicyDenied(eventlog.PolicyDeniedData{
			Action:      "send",
			FromSession: fromSession.String(),
			TargetKind:  "session",
			ReasonCode:  "policy_denied",
			DeniedCount: 1,
		})
		s.emitEnvelope(ctx, env, bErr)
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	qualifiedTo, err := core.QualifiedSessionId(remoteSession, targetNode)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	envID, err := core.GenerateEnvelopeIdAt(now)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	originNode := fed.LocalNode()
	s.storeMu.Lock()
	stored, err := s.store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:        originNode,
		EnvelopeID:        envID,
		FromSession:       fromSession,
		ToSession:         qualifiedTo,
		ThreadID:          core.NormalizeOptionalText(threadID),
		IdempotencyKey:    idempotencyKey,
		Body:              body,
		Metadata:          metadata,
		RequireAck:        requireAck,
		AckTimeoutSeconds: ackTimeoutSeconds,
		UnreadAlertAt:     unreadAlertAt,
		Now:               now,
	})
	s.storeMu.Unlock()
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}

	msg := stored.Message
	deduplicated := stored.Deduplicated
	effectiveEnvID := envID
	if msg.EnvelopeID != nil {
		effectiveEnvID = *msg.EnvelopeID
	}

	// Register scoped reply waiter BEFORE publishing to FED_OUT so an immediate reply routes directly.
	var replyWaiter *ReplyWaiterGuard
	if waitReplyDuration != nil {
		replyWaiter = s.hub.RegisterReplyWaiterWithOwner(msg.FromSession, msg.ToSession, msg.ThreadID, mcpSessionID)
	}

	if !deduplicated || msg.Status.IsQueuedForPeer() {
		outbound := OutboundFederatedMessage{
			OriginNode:        originNode,
			TargetNode:        targetNode,
			EnvelopeID:        effectiveEnvID,
			OriginMessageID:   msg.ID,
			FromSession:       fromSession,
			ToSession:         remoteSession,
			ThreadID:          cloneStrPtr(msg.ThreadID),
			Body:              msg.Body,
			Metadata:          msg.Metadata,
			RequireAck:        msg.RequireAck,
			AckTimeoutSeconds: cloneUint64Ptr(msg.AckTimeoutSeconds),
			CreatedAt:         msg.CreatedAt,
		}
		var enqueued bool
		var pubErr error
		if idemFed, ok := fed.(idempotentMessagePublisher); ok {
			enqueued, pubErr = idemFed.PublishMessageIdempotent(ctx, outbound)
		} else {
			pubErr = fed.PublishMessage(ctx, outbound)
			enqueued = pubErr == nil
		}
		if pubErr != nil {
			if replyWaiter != nil {
				replyWaiter.Close()
			}
			return query.CommandEnvelope[SendMessageResponse]{}, wrapError(pubErr)
		}

		if enqueued {
			var viaStr *string
			if viaNode != nil {
				v := viaNode.String()
				viaStr = &v
			}
			enqEnv, enqErr := s.eventBuilder.FederationEnqueued(eventlog.FederationEnqueuedInput{
				OriginNode:      originNode.String(),
				TargetNode:      targetNode.String(),
				ViaNode:         viaStr,
				FromSession:     msg.FromSession.String(),
				ToSession:       msg.ToSession.String(),
				RemoteMessageID: effectiveEnvID.String(),
				ThreadID:        cloneStrPtr(msg.ThreadID),
				Body:            msg.Body,
			})
			s.emitEnvelope(ctx, enqEnv, enqErr)
		}
	}

	sentEnv, sentErr := s.eventBuilder.MessageSent(eventlog.MessageSentInput{
		MessageID:         msg.ID.Int64(),
		FromSession:       msg.FromSession.String(),
		ToSession:         msg.ToSession.String(),
		ThreadID:          cloneStrPtr(msg.ThreadID),
		RequireAck:        msg.RequireAck,
		AckTimeoutSeconds: cloneUint64Ptr(msg.AckTimeoutSeconds),
		Deduplicated:      deduplicated,
		Body:              msg.Body,
	})
	s.emitEnvelope(ctx, sentEnv, sentErr)

	echoRendered, err := s.echoRenderedFor(&msg.FromSession)
	if err != nil {
		if replyWaiter != nil {
			replyWaiter.Close()
		}
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	var outboundRendered *string
	if echoRendered {
		base := display.FormatOutboundConfirmationWithState(
			s.display.OutboundPrefix,
			msg.ToSession.String(),
			msg.ThreadID,
			msg.ID.Int64(),
			msg.Status.State(),
			s.display,
			display.MarkdownTarget(),
		)
		outboundRendered = &base
	}

	replyOutcome, err := s.awaitScopedReply(ctx, msg, waitReplyDuration, replyWaiter)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	cancelled := replyOutcome.kind == replyOutcomeCancelled || ctx.Err() != nil || s.IsShuttingDown()
	replyItem, replyTimedOut, rendered, err := s.formatReplyOutcome(replyOutcome, echoRendered, outboundRendered, preserveReplyBody)
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, err
	}

	awarenessNow, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[SendMessageResponse]{}, wrapError(err)
	}
	var awareness *query.CallerAwareness
	if !cancelled {
		activeListeners := s.ActiveListeners()
		s.storeMu.Lock()
		if refreshed, getErr := s.store.GetMessage(msg.FromSession, msg.ID); getErr == nil {
			msg = refreshed
		}
		var mut awarenessMutationEvents
		awareness, mut, err = s.takeCallerAwarenessLocked(msg.FromSession, awarenessNow, activeListeners, true)
		s.storeMu.Unlock()
		if err != nil {
			return query.CommandEnvelope[SendMessageResponse]{}, err
		}
		s.emitAwarenessEvents(ctx, msg.FromSession, mut)
	}

	rendered = s.attachAwarenessFooter(rendered, awareness)
	summary := SentMessageSummaryFromRecord(msg)
	pushedViaClaude := false

	return query.NewCommandEnvelopeWithAwareness(
		SendMessageResponse{
			Message:                &summary,
			PushedViaClaudeChannel: &pushedViaClaude,
			DryRun:                 false,
			Deduplicated:           deduplicated,
			Reply:                  replyItem,
			ReplyTimedOut:          replyTimedOut,
			EchoRendered:           echoRendered,
			Rendered:               rendered,
		},
		awareness,
	), nil
}

func (s *BrokerService) maybePublishFederatedDeliveryReceipt(ctx context.Context, msg core.MessageRecord) {
	fed := s.Federation()
	if fed == nil || fed.Mode() == config.FederationModeDisabled {
		return
	}
	if msg.OriginNode == nil || msg.EnvelopeID == nil || *msg.OriginNode == fed.LocalNode() {
		return
	}
	deliveredAt := msg.CreatedAt
	if at := msg.Status.DeliveredAt(); at != nil {
		deliveredAt = *at
	}
	if err := fed.PublishDeliveryReceipt(ctx, *msg.OriginNode, *msg.EnvelopeID, deliveredAt); err != nil {
		slog.Warn("failed to publish federated delivery_receipt", "origin_node", msg.OriginNode.String(), "envelope_id", msg.EnvelopeID.String(), "error", err)
	}
}

func (s *BrokerService) maybePublishFederatedAck(ctx context.Context, msg core.MessageRecord, status core.AckStatus, updatedAt core.TimestampMs) {
	fed := s.Federation()
	if fed == nil || fed.Mode() == config.FederationModeDisabled {
		return
	}
	if msg.OriginNode == nil || msg.EnvelopeID == nil || *msg.OriginNode == fed.LocalNode() {
		return
	}
	if err := fed.PublishAck(ctx, *msg.OriginNode, *msg.EnvelopeID, status, msg.AckNote, updatedAt, msg.Status.DeliveredAt()); err != nil {
		slog.Warn("failed to publish federated ack", "origin_node", msg.OriginNode.String(), "envelope_id", msg.EnvelopeID.String(), "error", err)
	}
}
