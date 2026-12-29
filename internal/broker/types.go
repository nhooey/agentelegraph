package broker

import (
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

const (
	// MaxRegisterRecentMessages is the upper bound on include_recent_messages during register.
	MaxRegisterRecentMessages = 20

	// DefaultMinRecipients is the default minimum recipients for to_filter sends.
	DefaultMinRecipients = 1

	// DefaultMaxRecipients is the default maximum recipients for to_filter sends.
	DefaultMaxRecipients = 50

	// MaxAllowedRecipients is the hard upper bound on recipients for to_filter sends.
	MaxAllowedRecipients = 200
)

// SessionBinding represents an authenticated connection's bound (SessionID, SessionEpoch) pair.
type SessionBinding struct {
	SessionID    core.SessionId
	SessionEpoch uint64
}

// HealthMetrics is a snapshot of live broker health counters reported by /healthz.
type HealthMetrics struct {
	ActiveSessions      int    `json:"active_sessions"`
	PendingMessages     int    `json:"pending_messages"`
	ChannelSubscribers  int    `json:"channel_subscribers"`
	MCPToolsListedCount uint64 `json:"mcp_tools_listed_count"`
}

// RegisterParams holds input parameters for BrokerService.Register.
type RegisterParams struct {
	SessionID             *string            `json:"session_id,omitempty"`
	Vendor                string             `json:"vendor"`
	Workspace             string             `json:"workspace"`
	Description           *string            `json:"description,omitempty"`
	ConversationID        *string            `json:"conversation_id,omitempty"`
	Metadata              map[string]string  `json:"metadata,omitempty"`
	SupportsClaudeChannel *bool              `json:"supports_claude_channel,omitempty"`
	SessionSecret         *string            `json:"session_secret,omitempty"`
	Mode                  *core.RegisterMode `json:"mode,omitempty"`
	IncludeRecentMessages *int               `json:"include_recent_messages,omitempty"`
}

// RegisterResponse holds the structured response of BrokerService.Register.
type RegisterResponse struct {
	Session             core.SessionRecord   `json:"session"`
	SessionSecret       string               `json:"session_secret"`
	Created             bool                 `json:"created"`
	Mode                core.RegisterMode    `json:"mode"`
	EchoRendered        bool                 `json:"echo_rendered"`
	Rendered            *string              `json:"rendered,omitempty"`
	EchoInboundRendered bool                 `json:"echo_inbound_rendered"`
	UnreadCount         int                  `json:"unread_count"`
	ActivePeers         []core.PeerSummary   `json:"active_peers"`
	DurationMs          *uint64              `json:"duration_ms,omitempty"`
	RecentMessages      []core.MessageRecord `json:"recent_messages,omitempty"`
}

// SendMessageParams holds input parameters for BrokerService.Send.
type SendMessageParams struct {
	FromSession                *string                `json:"from_session,omitempty"`
	SessionSecret              *string                `json:"session_secret,omitempty"`
	ToSession                  *string                `json:"to_session,omitempty"`
	ToFilter                   *query.SessionSelector `json:"to_filter,omitempty"`
	MinRecipients              *int                   `json:"min_recipients,omitempty"`
	MaxRecipients              *int                   `json:"max_recipients,omitempty"`
	DryRun                     bool                   `json:"dry_run,omitempty"`
	ThreadID                   *string                `json:"thread_id,omitempty"`
	IdempotencyKey             *string                `json:"idempotency_key,omitempty"`
	Body                       string                 `json:"body"`
	Metadata                   map[string]string      `json:"metadata,omitempty"`
	RequireAck                 *bool                  `json:"require_ack,omitempty"`
	AckTimeoutSeconds          *uint64                `json:"ack_timeout_seconds,omitempty"`
	NotifyIfUnreadAfterSeconds *uint64                `json:"notify_if_unread_after_seconds,omitempty"`
	WaitReplySeconds           *uint64                `json:"wait_reply_seconds,omitempty"`
}

// SentMessageSummary is the compact summary of a sent message returned in SendMessageResponse.
type SentMessageSummary struct {
	ID                core.MessageId     `json:"id"`
	FromSession       core.SessionId     `json:"from_session"`
	ToSession         core.SessionId     `json:"to_session"`
	ThreadID          *string            `json:"thread_id,omitempty"`
	State             core.DeliveryState `json:"state"`
	CreatedAt         core.TimestampMs   `json:"created_at"`
	DeliveredAt       *core.TimestampMs  `json:"delivered_at,omitempty"`
	RequireAck        bool               `json:"require_ack"`
	AckState          core.AckState      `json:"ack_state"`
	AckTimeoutSeconds *uint64            `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs   *core.TimestampMs  `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts  uint32             `json:"delivery_attempts"`
	UnreadAlertAt     *core.TimestampMs  `json:"unread_alert_at,omitempty"`
}

// SentMessageSummaryFromRecord projects a MessageRecord into a SentMessageSummary.
func SentMessageSummaryFromRecord(msg core.MessageRecord) SentMessageSummary {
	return SentMessageSummary{
		ID:                msg.ID,
		FromSession:       msg.FromSession,
		ToSession:         msg.ToSession,
		ThreadID:          cloneStrPtr(msg.ThreadID),
		State:             msg.Status.State(),
		CreatedAt:         msg.CreatedAt,
		DeliveredAt:       msg.Status.DeliveredAt(),
		RequireAck:        msg.RequireAck,
		AckState:          msg.AckState,
		AckTimeoutSeconds: cloneUint64Ptr(msg.AckTimeoutSeconds),
		AckDeadlineAtMs:   cloneTsPtr(msg.AckDeadlineAtMs),
		DeliveryAttempts:  msg.DeliveryAttempts,
		UnreadAlertAt:     cloneTsPtr(msg.UnreadAlertAt),
	}
}

// RecipientDelivery holds per-recipient delivery metadata for a to_filter broadcast send.
type RecipientDelivery struct {
	Message                SentMessageSummary   `json:"message"`
	PushedViaClaudeChannel bool                 `json:"pushed_via_claude_channel"`
	RecipientStatus        core.RecipientStatus `json:"recipient_status"`
	RecipientLastSeenAt    core.TimestampMs     `json:"recipient_last_seen_at"`
	RecipientWarning       *string              `json:"recipient_warning,omitempty"`
}

// WaitMessageItem is a delivered message returned in WaitForMessageResponse or synchronous reply.
type WaitMessageItem struct {
	ID                core.MessageId     `json:"id"`
	FromSession       core.SessionId     `json:"from_session"`
	ToSession         core.SessionId     `json:"to_session"`
	ThreadID          *string            `json:"thread_id,omitempty"`
	Body              *string            `json:"body,omitempty"`
	Metadata          map[string]string  `json:"metadata,omitempty"`
	State             core.DeliveryState `json:"state"`
	CreatedAt         core.TimestampMs   `json:"created_at"`
	DeliveredAt       *core.TimestampMs  `json:"delivered_at,omitempty"`
	RequireAck        bool               `json:"require_ack"`
	AckState          core.AckState      `json:"ack_state"`
	AckTimeoutSeconds *uint64            `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs   *core.TimestampMs  `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts  uint32             `json:"delivery_attempts"`
}

// WaitMessageItemWithBody constructs a WaitMessageItem carrying the full message body.
func WaitMessageItemWithBody(msg core.MessageRecord) WaitMessageItem {
	body := msg.Body
	return waitMessageItem(msg, &body)
}

// WaitMessageItemMetadataOnly constructs a WaitMessageItem omitting body when rendered covers it.
func WaitMessageItemMetadataOnly(msg core.MessageRecord) WaitMessageItem {
	return waitMessageItem(msg, nil)
}

func waitMessageItem(msg core.MessageRecord, body *string) WaitMessageItem {
	var meta map[string]string
	if len(msg.Metadata) > 0 {
		meta = make(map[string]string, len(msg.Metadata))
		for k, v := range msg.Metadata {
			meta[k] = v
		}
	}
	return WaitMessageItem{
		ID:                msg.ID,
		FromSession:       msg.FromSession,
		ToSession:         msg.ToSession,
		ThreadID:          cloneStrPtr(msg.ThreadID),
		Body:              body,
		Metadata:          meta,
		State:             msg.Status.State(),
		CreatedAt:         msg.CreatedAt,
		DeliveredAt:       msg.Status.DeliveredAt(),
		RequireAck:        msg.RequireAck,
		AckState:          msg.AckState,
		AckTimeoutSeconds: cloneUint64Ptr(msg.AckTimeoutSeconds),
		AckDeadlineAtMs:   cloneTsPtr(msg.AckDeadlineAtMs),
		DeliveryAttempts:  msg.DeliveryAttempts,
	}
}

// SendMessageResponse holds the structured response of BrokerService.Send.
type SendMessageResponse struct {
	Message                *SentMessageSummary   `json:"message,omitempty"`
	PushedViaClaudeChannel *bool                 `json:"pushed_via_claude_channel,omitempty"`
	RecipientStatus        *core.RecipientStatus `json:"recipient_status,omitempty"`
	RecipientLastSeenAt    *core.TimestampMs     `json:"recipient_last_seen_at,omitempty"`
	RecipientWarning       *string               `json:"recipient_warning,omitempty"`
	Deliveries             []RecipientDelivery   `json:"deliveries,omitempty"`
	MatchedSessions        []core.SessionId      `json:"matched_sessions,omitempty"`
	RecipientsCount        *int                  `json:"recipients_count,omitempty"`
	DryRun                 bool                  `json:"dry_run"`
	Deduplicated           bool                  `json:"deduplicated"`
	Reply                  *WaitMessageItem      `json:"reply,omitempty"`
	ReplyTimedOut          bool                  `json:"reply_timed_out"`
	EchoRendered           bool                  `json:"echo_rendered"`
	Rendered               *string               `json:"rendered,omitempty"`
}

// WaitForMessageParams holds input parameters for BrokerService.Wait.
type WaitForMessageParams struct {
	SessionID      *string            `json:"session_id,omitempty"`
	SessionSecret  *string            `json:"session_secret,omitempty"`
	TimeoutSeconds *int64             `json:"timeout_seconds,omitempty"`
	Vendor         *string            `json:"vendor,omitempty"`
	Workspace      *string            `json:"workspace,omitempty"`
	Description    *string            `json:"description,omitempty"`
	Mode           *core.RegisterMode `json:"mode,omitempty"`
}

// WaitForMessageResponse holds the structured response of BrokerService.Wait.
type WaitForMessageResponse struct {
	Messages         []WaitMessageItem `json:"messages"`
	TimedOut         bool              `json:"timed_out"`
	Cancelled        bool              `json:"cancelled"`
	BrokerRestarting bool              `json:"broker_restarting"`
	EchoRendered     bool              `json:"echo_rendered"`
	Rendered         *string           `json:"rendered,omitempty"`
	SessionSecret    *string           `json:"session_secret,omitempty"`
}

// WaitOutcomeKind classifies the mutually exclusive outcome of a wait operation.
type WaitOutcomeKind string

const (
	WaitOutcomeDelivered        WaitOutcomeKind = "delivered"
	WaitOutcomeTimedOut         WaitOutcomeKind = "timed_out"
	WaitOutcomeCancelled        WaitOutcomeKind = "cancelled"
	WaitOutcomeBrokerRestarting WaitOutcomeKind = "broker_restarting"
)

// WaitOutcome makes illegal flag combinations unrepresentable before building WaitForMessageResponse.
type WaitOutcome struct {
	Kind     WaitOutcomeKind
	Messages []core.MessageRecord
}

// IntoResponse converts WaitOutcome into WaitForMessageResponse.
func (o WaitOutcome) IntoResponse(
	fmtCfg display.DisplayFormat,
	echoRendered bool,
	preserveBody bool,
	sessionSecret *string,
	now core.TimestampMs,
) WaitForMessageResponse {
	switch o.Kind {
	case WaitOutcomeDelivered:
		items := make([]WaitMessageItem, len(o.Messages))
		if echoRendered {
			cards := make([]string, len(o.Messages))
			for i, msg := range o.Messages {
				cards[i] = display.FormatInboundMessageWithStyle(msg, now, fmtCfg, display.MarkdownTarget(), nil)
				if preserveBody {
					items[i] = WaitMessageItemWithBody(msg)
				} else {
					items[i] = WaitMessageItemMetadataOnly(msg)
				}
			}
			rendered := strings.Join(cards, "\n\n")
			return WaitForMessageResponse{
				Messages:      items,
				EchoRendered:  echoRendered,
				Rendered:      &rendered,
				SessionSecret: cloneStrPtr(sessionSecret),
			}
		}
		for i, msg := range o.Messages {
			items[i] = WaitMessageItemWithBody(msg)
		}
		return WaitForMessageResponse{
			Messages:      items,
			EchoRendered:  echoRendered,
			SessionSecret: cloneStrPtr(sessionSecret),
		}

	case WaitOutcomeTimedOut:
		return WaitForMessageResponse{
			Messages:      []WaitMessageItem{},
			TimedOut:      true,
			EchoRendered:  echoRendered,
			SessionSecret: cloneStrPtr(sessionSecret),
		}

	case WaitOutcomeCancelled:
		return WaitForMessageResponse{
			Messages:      []WaitMessageItem{},
			Cancelled:     true,
			EchoRendered:  echoRendered,
			SessionSecret: cloneStrPtr(sessionSecret),
		}

	case WaitOutcomeBrokerRestarting:
		return WaitForMessageResponse{
			Messages:         []WaitMessageItem{},
			Cancelled:        true,
			BrokerRestarting: true,
			EchoRendered:     echoRendered,
			SessionSecret:    cloneStrPtr(sessionSecret),
		}

	default:
		return WaitForMessageResponse{
			Messages:      []WaitMessageItem{},
			EchoRendered:  echoRendered,
			SessionSecret: cloneStrPtr(sessionSecret),
		}
	}
}

// RevokeMessageParams holds input parameters for BrokerService.Revoke.
type RevokeMessageParams struct {
	FromSession   *string `json:"from_session,omitempty"`
	SessionSecret *string `json:"session_secret,omitempty"`
	MessageID     int64   `json:"message_id"`
}

// RevokeMessageResponse holds the structured response of BrokerService.Revoke.
type RevokeMessageResponse struct {
	Message            core.MessageRecord `json:"message"`
	RemoteRevokeQueued bool               `json:"remote_revoke_queued"`
	EchoRendered       bool               `json:"echo_rendered"`
	Rendered           *string            `json:"rendered,omitempty"`
}

// AckMessageParams holds input parameters for BrokerService.Ack.
type AckMessageParams struct {
	SessionID     *string        `json:"session_id,omitempty"`
	SessionSecret *string        `json:"session_secret,omitempty"`
	MessageID     int64          `json:"message_id"`
	Status        core.AckStatus `json:"status"`
	Note          *string        `json:"note,omitempty"`
}

// AckMessageResponse holds the structured response of BrokerService.Ack.
type AckMessageResponse struct {
	Message core.MessageRecord `json:"message"`
}

// MessageStatusResponse holds the structured response of BrokerService.GetMessage.
type MessageStatusResponse struct {
	Message core.MessageRecord `json:"message"`
}

func cloneUint64Ptr(p *uint64) *uint64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneTsPtr(p *core.TimestampMs) *core.TimestampMs {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}
