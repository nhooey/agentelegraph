// Package protocol defines wire-compatible HTTP REST DTOs, error envelopes,
// query parameter decoders, and the compact Draft 2020-12 MCP tool catalog.
package protocol

import (
	"errors"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

const (
	// HeaderSessionID carries the calling session ID for authenticated read endpoints
	// (`GET /messages/{id}` and `POST /query`).
	HeaderSessionID = "X-Agentelegraph-Session-Id"

	// HeaderSessionSecret carries the calling session secret for authenticated read endpoints
	// (`GET /messages/{id}`, `POST /query`, and `POST /waiters/cancel`).
	HeaderSessionSecret = "X-Agentelegraph-Session-Secret"

	// HeaderAdminToken carries the operator admin token for `POST /waiters/cancel` with `all: true`.
	HeaderAdminToken = "X-Agentelegraph-Admin-Token"

	// HeaderInternalRebind is sent by `agentelegraph mcp-proxy` on transparent reconnect
	// rebinding `query` / `register` JSON-RPC calls so the broker binds the session
	// without consuming `resolved_outbound` or stamping `unread_surfaced_at`.
	HeaderInternalRebind = "X-Agentelegraph-Internal-Rebind"

	// HeaderFederationNodeID carries the calling remote peer's NodeId on authenticated `/federation/*` requests.
	HeaderFederationNodeID = "X-Agentelegraph-Node-Id"

	// HeaderMCPSessionID is the Streamable HTTP MCP transport session header.
	HeaderMCPSessionID = "Mcp-Session-Id"
)

// Wire DTO aliases shared between the broker server and local HTTP clients.
type (
	RegisterSessionRequest  = broker.RegisterParams
	RegisterSessionResponse = broker.RegisterResponse
	SendMessageRequest      = broker.SendMessageParams
	SendMessageResponse     = broker.SendMessageResponse
	WaitForMessageRequest   = broker.WaitForMessageParams
	WaitForMessageResponse  = broker.WaitForMessageResponse
	RevokeMessageRequest    = broker.RevokeMessageParams
	RevokeMessageResponse   = broker.RevokeMessageResponse
	AckMessageRequest       = broker.AckMessageParams
	AckMessageResponse      = broker.AckMessageResponse
	MessageStatusResponse   = broker.MessageStatusResponse
)

// ApiErrorResponse is the byte-compatible JSON error envelope returned by HTTP management endpoints.
type ApiErrorResponse struct {
	Error string `json:"error"`
}

// NewApiErrorResponse constructs an ApiErrorResponse carrying message.
func NewApiErrorResponse(message string) ApiErrorResponse {
	return ApiErrorResponse{Error: message}
}

// HealthResponse is the response payload for `GET /healthz` (200 OK or 503 Service Unavailable).
type HealthResponse struct {
	Status              string  `json:"status"`
	Version             *string `json:"version,omitempty"`
	ActiveSessions      *int    `json:"active_sessions,omitempty"`
	PendingMessages     *int    `json:"pending_messages,omitempty"`
	ChannelSubscribers  *int    `json:"channel_subscribers,omitempty"`
	MCPToolsListedCount *uint64 `json:"mcp_tools_listed_count,omitempty"`
	Error               *string `json:"error,omitempty"`
}

// NewHealthResponseOK builds a healthy `/healthz` payload.
func NewHealthResponseOK(
	version string,
	activeSessions int,
	pendingMessages int,
	channelSubscribers int,
	mcpToolsListedCount uint64,
) HealthResponse {
	return HealthResponse{
		Status:              "ok",
		Version:             &version,
		ActiveSessions:      &activeSessions,
		PendingMessages:     &pendingMessages,
		ChannelSubscribers:  &channelSubscribers,
		MCPToolsListedCount: &mcpToolsListedCount,
	}
}

// NewHealthResponseDegraded builds a degraded `/healthz` payload.
func NewHealthResponseDegraded(errMsg string) HealthResponse {
	return HealthResponse{
		Status: "degraded",
		Error:  &errMsg,
	}
}

// IsOK reports whether the broker reports `"status": "ok"`.
func (h HealthResponse) IsOK() bool {
	return h.Status == "ok"
}

// UpdateMessageStatusRequest is the request payload for `POST /messages/{id}/status`.
type UpdateMessageStatusRequest struct {
	Status        core.AckStatus `json:"status"`
	Note          *string        `json:"note,omitempty"`
	SessionID     *string        `json:"session_id,omitempty"`
	SessionSecret *string        `json:"session_secret,omitempty"`
}

// CancelTargetKind distinguishes single-session and global waiter cancellation.
type CancelTargetKind string

const (
	CancelTargetSession CancelTargetKind = "session"
	CancelTargetAll     CancelTargetKind = "all"
)

// CancelTarget is the validated target for `POST /waiters/cancel`.
type CancelTarget struct {
	Kind      CancelTargetKind
	SessionID core.SessionId
}

// CancelTargetErrorKind classifies validation failures from CancelWaitersRequest.IntoTarget.
type CancelTargetErrorKind string

const (
	CancelErrConflictingTarget        CancelTargetErrorKind = "conflicting_target"
	CancelErrMissingTarget            CancelTargetErrorKind = "missing_target"
	CancelErrCleanExitRequiresSession CancelTargetErrorKind = "clean_exit_requires_session"
	CancelErrInvalidSessionID         CancelTargetErrorKind = "invalid_session_id"
)

// CancelTargetError is returned when CancelWaitersRequest fails validation.
type CancelTargetError struct {
	Kind    CancelTargetErrorKind
	Message string
	Cause   error
}

func (e *CancelTargetError) Error() string {
	if e.Cause != nil {
		return fmt.Sprintf("%s: %v", e.Message, e.Cause)
	}
	return e.Message
}

func (e *CancelTargetError) Unwrap() error {
	return e.Cause
}

// HasCancelTargetErrorKind reports whether err wraps a CancelTargetError with kind.
func HasCancelTargetErrorKind(err error, kind CancelTargetErrorKind) bool {
	var cte *CancelTargetError
	if !errors.As(err, &cte) {
		return false
	}
	return cte.Kind == kind
}

// CancelWaitersRequest is the request payload for `POST /waiters/cancel`.
type CancelWaitersRequest struct {
	SessionID     *string `json:"session_id,omitempty"`
	SessionSecret *string `json:"session_secret,omitempty"`
	All           *bool   `json:"all,omitempty"`
	CleanExit     bool    `json:"clean_exit,omitempty"`
}

// IntoTarget validates the wire request into a mutually exclusive CancelTarget.
func (r CancelWaitersRequest) IntoTarget() (CancelTarget, error) {
	if r.SessionID != nil && r.All != nil && *r.All {
		return CancelTarget{}, &CancelTargetError{
			Kind:    CancelErrConflictingTarget,
			Message: "cannot specify both session_id and all: true",
		}
	}
	if r.SessionID == nil && r.All != nil && !*r.All {
		return CancelTarget{}, &CancelTargetError{
			Kind:    CancelErrMissingTarget,
			Message: "specify session_id or all: true",
		}
	}
	if r.CleanExit && r.SessionID == nil {
		return CancelTarget{}, &CancelTargetError{
			Kind:    CancelErrCleanExitRequiresSession,
			Message: "clean_exit requires an explicit session_id",
		}
	}
	if r.SessionID != nil {
		sid, err := core.ParseSessionId(*r.SessionID)
		if err != nil {
			return CancelTarget{}, &CancelTargetError{
				Kind:    CancelErrInvalidSessionID,
				Message: "invalid session_id",
				Cause:   err,
			}
		}
		return CancelTarget{
			Kind:      CancelTargetSession,
			SessionID: sid,
		}, nil
	}
	return CancelTarget{Kind: CancelTargetAll}, nil
}

// CancelWaitersResponse is the response payload for `POST /waiters/cancel`.
type CancelWaitersResponse struct {
	Cancelled int `json:"cancelled"`
}

// QueryParams is the flat wire parameter object accepted by the MCP `query` tool.
type QueryParams struct {
	View                  *string  `json:"view,omitempty"`
	SessionID             *string  `json:"session_id,omitempty"`
	ConversationID        *string  `json:"conversation_id,omitempty"`
	Vendor                []string `json:"vendor,omitempty"`
	Workspace             *string  `json:"workspace,omitempty"`
	Mode                  []string `json:"mode,omitempty"`
	Status                []string `json:"status,omitempty"`
	ExcludeSelf           *bool    `json:"exclude_self,omitempty"`
	ExcludeSessions       []string `json:"exclude_sessions,omitempty"`
	TTLSeconds            *uint64  `json:"ttl_seconds,omitempty"`
	LastSeenWithinSeconds *uint64  `json:"last_seen_within_seconds,omitempty"`
	FromSession           *string  `json:"from_session,omitempty"`
	ToSession             *string  `json:"to_session,omitempty"`
	Peer                  *string  `json:"peer,omitempty"`
	ThreadID              *string  `json:"thread_id,omitempty"`
	SinceID               *int64   `json:"since_id,omitempty"`
	State                 []string `json:"state,omitempty"`
	SenderStatus          []string `json:"sender_status,omitempty"`
	RecipientStatus       []string `json:"recipient_status,omitempty"`
	AckState              []string `json:"ack_state,omitempty"`
	AckExpired            *bool    `json:"ack_expired,omitempty"`
	MinAgeSeconds         *uint64  `json:"min_age_seconds,omitempty"`
	MaxAgeSeconds         *uint64  `json:"max_age_seconds,omitempty"`
	CreatedAfterMs        *int64   `json:"created_after_ms,omitempty"`
	CreatedBeforeMs       *int64   `json:"created_before_ms,omitempty"`
	DeliveredAfterMs      *int64   `json:"delivered_after_ms,omitempty"`
	DeliveredBeforeMs     *int64   `json:"delivered_before_ms,omitempty"`
	GroupBy               *string  `json:"group_by,omitempty"`
	Sort                  *string  `json:"sort,omitempty"`
	Limit                 *int     `json:"limit,omitempty"`
	IncludeBody           *bool    `json:"include_body,omitempty"`
	IncludeArchive        *bool    `json:"include_archive,omitempty"`
	CallerSession         *string  `json:"caller_session,omitempty"`
	SessionSecret         *string  `json:"session_secret,omitempty"`
}

// QueryParamsErrorCode classifies typed QueryParams conversion errors.
type QueryParamsErrorCode string

const (
	QueryParamErrInvalidView    QueryParamsErrorCode = "invalid_view"
	QueryParamErrInvalidGroupBy QueryParamsErrorCode = "invalid_group_by"
	QueryParamErrInvalidSort    QueryParamsErrorCode = "invalid_sort"
	QueryParamErrDomain         QueryParamsErrorCode = "domain"
)

// QueryParamsError is returned when flat MCP QueryParams fail validation.
type QueryParamsError struct {
	Code    QueryParamsErrorCode
	Message string
	Cause   error
}

func (e *QueryParamsError) Error() string {
	return e.Message
}

func (e *QueryParamsError) Unwrap() error {
	return e.Cause
}

// HasQueryParamsErrorCode reports whether err wraps a QueryParamsError with code.
func HasQueryParamsErrorCode(err error, code QueryParamsErrorCode) bool {
	var qpe *QueryParamsError
	if !errors.As(err, &qpe) {
		return false
	}
	return qpe.Code == code
}

func trimOptionalString(s *string) *string {
	if s == nil {
		return nil
	}
	trimmed := strings.TrimSpace(*s)
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

// TryIntoQuery validates and converts flat MCP QueryParams into a typed query.Query.
func (p QueryParams) TryIntoQuery() (query.Query, error) {
	view := query.QueryViewSessions
	if v := trimOptionalString(p.View); v != nil {
		parsed, ok := query.ParseQueryView(*v)
		if !ok {
			return query.Query{}, &QueryParamsError{
				Code:    QueryParamErrInvalidView,
				Message: fmt.Sprintf("invalid query view %q (expected sessions, messages, threads, or summary)", *v),
			}
		}
		view = parsed
	}

	var groupBy *query.SummaryGroupBy
	if g := trimOptionalString(p.GroupBy); g != nil {
		parsed, ok := query.ParseSummaryGroupBy(*g)
		if !ok {
			return query.Query{}, &QueryParamsError{
				Code:    QueryParamErrInvalidGroupBy,
				Message: fmt.Sprintf("invalid group_by %q (expected unread_by_sender, unread_by_recipient, counts_by_state, or counts_by_vendor)", *g),
			}
		}
		groupBy = &parsed
	}

	var sortOrder *query.QuerySort
	if s := trimOptionalString(p.Sort); s != nil {
		parsed, ok := query.ParseQuerySort(*s)
		if !ok {
			return query.Query{}, &QueryParamsError{
				Code:    QueryParamErrInvalidSort,
				Message: fmt.Sprintf("invalid sort %q", *s),
			}
		}
		sortOrder = &parsed
	}

	vendors := make([]core.ClientVendor, 0, len(p.Vendor))
	for _, raw := range p.Vendor {
		v, err := core.ParseClientVendor(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		vendors = append(vendors, v)
	}

	modes := make([]core.RegisterMode, 0, len(p.Mode))
	for _, raw := range p.Mode {
		m, err := core.ParseRegisterMode(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		modes = append(modes, m)
	}

	statuses := make([]core.RecipientStatus, 0, len(p.Status))
	for _, raw := range p.Status {
		st, err := core.ParseRecipientStatus(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		statuses = append(statuses, st)
	}

	sessionID := trimOptionalString(p.SessionID)
	conversationID := trimOptionalString(p.ConversationID)
	workspace := trimOptionalString(p.Workspace)

	var sessionsSel *query.SessionSelector
	if sessionID != nil || conversationID != nil || len(vendors) > 0 || workspace != nil ||
		len(modes) > 0 || len(statuses) > 0 || p.ExcludeSelf != nil || len(p.ExcludeSessions) > 0 ||
		p.TTLSeconds != nil || p.LastSeenWithinSeconds != nil {
		sessionsSel = &query.SessionSelector{
			SessionID:             sessionID,
			ConversationID:        conversationID,
			Vendor:                vendors,
			Workspace:             workspace,
			Mode:                  modes,
			Status:                statuses,
			ExcludeSelf:           p.ExcludeSelf,
			ExcludeSessions:       p.ExcludeSessions,
			TTLSeconds:            p.TTLSeconds,
			LastSeenWithinSeconds: p.LastSeenWithinSeconds,
		}
	}

	states := make([]core.DeliveryState, 0, len(p.State))
	for _, raw := range p.State {
		st, err := core.ParseDeliveryState(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		states = append(states, st)
	}

	senderStatuses := make([]core.RecipientStatus, 0, len(p.SenderStatus))
	for _, raw := range p.SenderStatus {
		st, err := core.ParseRecipientStatus(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		senderStatuses = append(senderStatuses, st)
	}

	recipientStatuses := make([]core.RecipientStatus, 0, len(p.RecipientStatus))
	for _, raw := range p.RecipientStatus {
		st, err := core.ParseRecipientStatus(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		recipientStatuses = append(recipientStatuses, st)
	}

	ackStates := make([]core.AckState, 0, len(p.AckState))
	for _, raw := range p.AckState {
		st, err := core.ParseAckState(raw)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		ackStates = append(ackStates, st)
	}

	var sinceID *core.MessageId
	if p.SinceID != nil {
		id, err := core.NewMessageId(*p.SinceID)
		if err != nil {
			return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		sinceID = &id
	}

	parseOptionalTs := func(raw *int64) (*core.TimestampMs, error) {
		if raw == nil {
			return nil, nil
		}
		ts, err := core.NewTimestampMs(*raw)
		if err != nil {
			return nil, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
		}
		return &ts, nil
	}

	createdAfter, err := parseOptionalTs(p.CreatedAfterMs)
	if err != nil {
		return query.Query{}, err
	}
	createdBefore, err := parseOptionalTs(p.CreatedBeforeMs)
	if err != nil {
		return query.Query{}, err
	}
	deliveredAfter, err := parseOptionalTs(p.DeliveredAfterMs)
	if err != nil {
		return query.Query{}, err
	}
	deliveredBefore, err := parseOptionalTs(p.DeliveredBeforeMs)
	if err != nil {
		return query.Query{}, err
	}

	fromSession := trimOptionalString(p.FromSession)
	toSession := trimOptionalString(p.ToSession)
	peer := trimOptionalString(p.Peer)
	threadID := trimOptionalString(p.ThreadID)

	var messagesFilter *query.MessageFilter
	if fromSession != nil || toSession != nil || peer != nil || threadID != nil ||
		sinceID != nil || len(states) > 0 || createdAfter != nil || createdBefore != nil ||
		deliveredAfter != nil || deliveredBefore != nil || p.MinAgeSeconds != nil ||
		p.MaxAgeSeconds != nil || len(senderStatuses) > 0 || len(recipientStatuses) > 0 ||
		len(ackStates) > 0 || p.AckExpired != nil {
		messagesFilter = &query.MessageFilter{
			FromSession:       fromSession,
			ToSession:         toSession,
			Peer:              peer,
			ThreadID:          threadID,
			SinceID:           sinceID,
			State:             states,
			CreatedAfterMs:    createdAfter,
			CreatedBeforeMs:   createdBefore,
			DeliveredAfterMs:  deliveredAfter,
			DeliveredBeforeMs: deliveredBefore,
			MinAgeSeconds:     p.MinAgeSeconds,
			MaxAgeSeconds:     p.MaxAgeSeconds,
			SenderStatus:      senderStatuses,
			RecipientStatus:   recipientStatuses,
			AckState:          ackStates,
			AckExpired:        p.AckExpired,
		}
	}

	q := query.Query{
		View:           view,
		Sessions:       sessionsSel,
		Messages:       messagesFilter,
		GroupBy:        groupBy,
		Sort:           sortOrder,
		Limit:          p.Limit,
		IncludeBody:    p.IncludeBody,
		IncludeArchive: p.IncludeArchive,
	}
	if err := q.Validate(); err != nil {
		return query.Query{}, &QueryParamsError{Code: QueryParamErrDomain, Message: err.Error(), Cause: err}
	}
	return q, nil
}
