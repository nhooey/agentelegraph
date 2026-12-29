// Package query implements pure, non-destructive uniform Query evaluation,
// caller awareness, activity snapshots, and flattened CommandEnvelope serialization.
package query

import (
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// DefaultQueryLimit is the default maximum number of rows returned when Query.Limit is omitted.
	DefaultQueryLimit = 100

	// MaxQueryLimit is the hard upper bound on rows returned by a single query.
	MaxQueryLimit = 1_000

	// MaxQueryPatternBytes is the maximum byte length of a single exact or glob filter pattern.
	MaxQueryPatternBytes = 1_024

	// MaxQueryFacetItems is the maximum number of items allowed in a single array facet.
	MaxQueryFacetItems = 128
)

// QueryErrorCode classifies typed query validation and evaluation errors.
type QueryErrorCode string

const (
	ErrCodeInvalidQueryLimit        QueryErrorCode = "invalid_query_limit"
	ErrCodeInvalidQueryGroupBy      QueryErrorCode = "invalid_query_group_by"
	ErrCodeInvalidQueryFilter       QueryErrorCode = "invalid_query_filter"
	ErrCodeInvalidQuerySort         QueryErrorCode = "invalid_query_sort"
	ErrCodeInvalidQueryTimeBounds   QueryErrorCode = "invalid_query_time_bounds"
	ErrCodeInvalidQueryAgeBounds    QueryErrorCode = "invalid_query_age_bounds"
	ErrCodeSessionNotBound          QueryErrorCode = "session_not_bound"
	ErrCodeUnauthorizedMessageScope QueryErrorCode = "unauthorized_message_scope"
)

// QueryError is a typed value error returned by pure query validation and evaluation.
type QueryError struct {
	Code    QueryErrorCode
	Field   string
	Message string
}

func (e *QueryError) Error() string {
	return e.Message
}

// HasQueryErrorCode reports whether err wraps a QueryError with the given code.
func HasQueryErrorCode(err error, code QueryErrorCode) bool {
	var qe *QueryError
	if !errors.As(err, &qe) {
		return false
	}
	return qe.Code == code
}

func newQueryError(code QueryErrorCode, field, format string, args ...any) *QueryError {
	return &QueryError{
		Code:    code,
		Field:   field,
		Message: fmt.Sprintf(format, args...),
	}
}

func validateQueryPattern(field, value string) error {
	if strings.ContainsRune(value, '\x00') {
		return newQueryError(ErrCodeInvalidQueryFilter, field, "invalid query filter %s: must not contain NUL bytes", field)
	}
	if len(value) > MaxQueryPatternBytes {
		return newQueryError(
			ErrCodeInvalidQueryFilter,
			field,
			"invalid query filter %s: length (%d bytes) exceeds maximum allowed (%d bytes)",
			field,
			len(value),
			MaxQueryPatternBytes,
		)
	}
	return nil
}

func validateQueryFacetLen(field string, length int) error {
	if length > MaxQueryFacetItems {
		return newQueryError(
			ErrCodeInvalidQueryFilter,
			field,
			"invalid query filter %s: contains %d items, exceeding maximum allowed (%d)",
			field,
			length,
			MaxQueryFacetItems,
		)
	}
	return nil
}

// IsWithinSeconds reports whether timestamp is at most windowSeconds behind now (inclusive).
func IsWithinSeconds(timestamp, now core.TimestampMs, windowSeconds uint64) bool {
	return core.ElapsedMsSince(now, timestamp) <= saturatingMulUint64(windowSeconds, 1_000)
}

func saturatingMulUint64(a, b uint64) uint64 {
	if a == 0 || b == 0 {
		return 0
	}
	const maxU64 = ^uint64(0)
	if a > maxU64/b {
		return maxU64
	}
	return a * b
}

// IsRemoteRecipientSession reports whether toSession on a message row denotes a remote
// session@node target with no local session record.
func IsRemoteRecipientSession(toSession core.SessionId, deliveryState core.DeliveryState, hasLocalSession bool) bool {
	return !hasLocalSession && (deliveryState == core.DeliveryStateQueuedForPeer || strings.Contains(toSession.String(), "@"))
}

// IsRemoteSenderSession reports whether fromSession on a federated message row denotes a remote
// session@node sender with no local session record.
func IsRemoteSenderSession(fromSession core.SessionId, hasOriginNode, hasLocalSession bool) bool {
	return !hasLocalSession && hasOriginNode && strings.Contains(fromSession.String(), "@")
}

// MessageActivityAt computes a message's latest activity timestamp across creation, delivery,
// revocation, and ack updates.
func MessageActivityAt(createdAt core.TimestampMs, status core.DeliveryStatus, ackUpdatedAtMs *core.TimestampMs) core.TimestampMs {
	latest := createdAt
	if at := status.DeliveredAt(); at != nil && at.Int64() > latest.Int64() {
		latest = *at
	}
	if at := status.RevokedAt(); at != nil && at.Int64() > latest.Int64() {
		latest = *at
	}
	if ackUpdatedAtMs != nil && ackUpdatedAtMs.Int64() > latest.Int64() {
		latest = *ackUpdatedAtMs
	}
	return latest
}

// QueryView selects the target projection for a uniform Query.
type QueryView string

const (
	QueryViewSessions QueryView = "sessions"
	QueryViewMessages QueryView = "messages"
	QueryViewThreads  QueryView = "threads"
	QueryViewSummary  QueryView = "summary"
)

// ParseQueryView parses a canonical query view label.
func ParseQueryView(raw string) (QueryView, bool) {
	switch QueryView(strings.TrimSpace(raw)) {
	case QueryViewSessions, QueryViewMessages, QueryViewThreads, QueryViewSummary:
		return QueryView(strings.TrimSpace(raw)), true
	default:
		return "", false
	}
}

// SummaryGroupBy selects the grouping dimension for QueryViewSummary.
type SummaryGroupBy string

const (
	SummaryGroupUnreadBySender    SummaryGroupBy = "unread_by_sender"
	SummaryGroupUnreadByRecipient SummaryGroupBy = "unread_by_recipient"
	SummaryGroupCountsByState     SummaryGroupBy = "counts_by_state"
	SummaryGroupCountsByVendor    SummaryGroupBy = "counts_by_vendor"
)

// ParseSummaryGroupBy parses a canonical summary grouping label.
func ParseSummaryGroupBy(raw string) (SummaryGroupBy, bool) {
	switch SummaryGroupBy(strings.TrimSpace(raw)) {
	case SummaryGroupUnreadBySender, SummaryGroupUnreadByRecipient, SummaryGroupCountsByState, SummaryGroupCountsByVendor:
		return SummaryGroupBy(strings.TrimSpace(raw)), true
	default:
		return "", false
	}
}

// QuerySort selects deterministic ordering for query results.
type QuerySort string

const (
	QuerySortIDAsc        QuerySort = "id_asc"
	QuerySortCreatedAsc   QuerySort = "created_asc"
	QuerySortCreatedDesc  QuerySort = "created_desc"
	QuerySortAgeDesc      QuerySort = "age_desc"
	QuerySortSessionIDAsc QuerySort = "session_id_asc"
	QuerySortLastSeenDesc QuerySort = "last_seen_desc"
)

// ParseQuerySort parses a canonical query sort order label.
func ParseQuerySort(raw string) (QuerySort, bool) {
	switch QuerySort(strings.TrimSpace(raw)) {
	case QuerySortIDAsc, QuerySortCreatedAsc, QuerySortCreatedDesc, QuerySortAgeDesc, QuerySortSessionIDAsc, QuerySortLastSeenDesc:
		return QuerySort(strings.TrimSpace(raw)), true
	default:
		return "", false
	}
}

// SessionSelector is a typed faceted selector for querying sessions and targeting send recipients.
type SessionSelector struct {
	SessionID             *string                `json:"session_id,omitempty"`
	ConversationID        *string                `json:"conversation_id,omitempty"`
	Vendor                []core.ClientVendor    `json:"vendor,omitempty"`
	Workspace             *string                `json:"workspace,omitempty"`
	Mode                  []core.RegisterMode    `json:"mode,omitempty"`
	Status                []core.RecipientStatus `json:"status,omitempty"`
	ExcludeSelf           *bool                  `json:"exclude_self,omitempty"`
	ExcludeSessions       []string               `json:"exclude_sessions,omitempty"`
	TTLSeconds            *uint64                `json:"ttl_seconds,omitempty"`
	LastSeenWithinSeconds *uint64                `json:"last_seen_within_seconds,omitempty"`
}

// Validate rejects NUL bytes, oversized glob patterns, and oversized facet arrays.
func (s SessionSelector) Validate() error {
	patterns := []struct {
		field string
		val   *string
	}{
		{"sessions.session_id", s.SessionID},
		{"sessions.conversation_id", s.ConversationID},
		{"sessions.workspace", s.Workspace},
	}
	for _, p := range patterns {
		if p.val != nil {
			if err := validateQueryPattern(p.field, *p.val); err != nil {
				return err
			}
		}
	}
	facets := []struct {
		field string
		len   int
	}{
		{"sessions.vendor", len(s.Vendor)},
		{"sessions.mode", len(s.Mode)},
		{"sessions.status", len(s.Status)},
		{"sessions.exclude_sessions", len(s.ExcludeSessions)},
	}
	for _, f := range facets {
		if err := validateQueryFacetLen(f.field, f.len); err != nil {
			return err
		}
	}
	for _, v := range s.Vendor {
		if err := validateQueryPattern("sessions.vendor", v.String()); err != nil {
			return err
		}
	}
	for _, ex := range s.ExcludeSessions {
		if err := validateQueryPattern("sessions.exclude_sessions", ex); err != nil {
			return err
		}
	}
	return nil
}

// IncludesStale reports whether this selector explicitly asks to include stale sessions.
func (s SessionSelector) IncludesStale() bool {
	for _, st := range s.Status {
		if st == core.RecipientStatusStale {
			return true
		}
	}
	return false
}

// EffectiveExcludeSelf resolves exclude_self against the call-site default.
func (s SessionSelector) EffectiveExcludeSelf(defaultExcludeSelf bool) bool {
	if s.ExcludeSelf != nil {
		return *s.ExcludeSelf
	}
	return defaultExcludeSelf
}

func (s SessionSelector) matchesFields(
	sessionID core.SessionId,
	conversationID *string,
	vendor core.ClientVendor,
	workspace string,
	mode core.RegisterMode,
	status core.RecipientStatus,
	lastSeenAt core.TimestampMs,
	now *core.TimestampMs,
	callerSession *core.SessionId,
	defaultExcludeSelf bool,
) bool {
	if s.EffectiveExcludeSelf(defaultExcludeSelf) && callerSession != nil && *callerSession == sessionID {
		return false
	}
	for _, excluded := range s.ExcludeSessions {
		if strings.TrimSpace(excluded) == sessionID.String() {
			return false
		}
	}
	if s.SessionID != nil && !core.GlobMatch(*s.SessionID, sessionID.String()) {
		return false
	}
	if s.ConversationID != nil {
		if conversationID == nil || !core.GlobMatch(*s.ConversationID, *conversationID) {
			return false
		}
	}
	if len(s.Vendor) > 0 {
		matched := false
		for _, candidate := range s.Vendor {
			if candidate.String() == vendor.String() {
				matched = true
				break
			}
		}
		if !matched {
			return false
		}
	}
	if s.Workspace != nil && !core.GlobMatch(*s.Workspace, workspace) {
		return false
	}
	if len(s.Mode) > 0 {
		matched := false
		for _, m := range s.Mode {
			if m == mode {
				matched = true
				break
			}
		}
		if !matched {
			return false
		}
	}
	if len(s.Status) == 0 {
		if status == core.RecipientStatusStale {
			return false
		}
	} else {
		matched := false
		for _, st := range s.Status {
			if st == status {
				matched = true
				break
			}
		}
		if !matched {
			return false
		}
	}
	if s.LastSeenWithinSeconds != nil && now != nil {
		if !IsWithinSeconds(lastSeenAt, *now, *s.LastSeenWithinSeconds) {
			return false
		}
	}
	return true
}

// Matches evaluates whether peer with live status matches every non-time facet in this selector.
func (s SessionSelector) Matches(peer core.PeerSummary, status core.RecipientStatus, callerSession *core.SessionId, defaultExcludeSelf bool) bool {
	return s.matchesFields(peer.SessionID, peer.ConversationID, peer.Vendor, peer.Workspace, peer.Mode, status, peer.LastSeenAt, nil, callerSession, defaultExcludeSelf)
}

// MatchesAt evaluates whether peer with live status at now matches every facet including last_seen_within_seconds.
func (s SessionSelector) MatchesAt(peer core.PeerSummary, status core.RecipientStatus, now core.TimestampMs, callerSession *core.SessionId, defaultExcludeSelf bool) bool {
	return s.matchesFields(peer.SessionID, peer.ConversationID, peer.Vendor, peer.Workspace, peer.Mode, status, peer.LastSeenAt, &now, callerSession, defaultExcludeSelf)
}

// MatchesRow evaluates whether a pre-classified SessionQueryRow matches every facet in this selector.
func (s SessionSelector) MatchesRow(row SessionQueryRow, now *core.TimestampMs, callerSession *core.SessionId, defaultExcludeSelf bool) bool {
	return s.matchesFields(row.SessionID, row.ConversationID, row.Vendor, row.Workspace, row.Mode, row.Status, row.LastSeenAt, now, callerSession, defaultExcludeSelf)
}

// MessageFilter is a typed faceted filter for messages, threads, and message summaries.
type MessageFilter struct {
	FromSession       *string                `json:"from_session,omitempty"`
	ToSession         *string                `json:"to_session,omitempty"`
	Peer              *string                `json:"peer,omitempty"`
	ThreadID          *string                `json:"thread_id,omitempty"`
	SinceID           *core.MessageId        `json:"since_id,omitempty"`
	State             []core.DeliveryState   `json:"state,omitempty"`
	CreatedAfterMs    *core.TimestampMs      `json:"created_after_ms,omitempty"`
	CreatedBeforeMs   *core.TimestampMs      `json:"created_before_ms,omitempty"`
	DeliveredAfterMs  *core.TimestampMs      `json:"delivered_after_ms,omitempty"`
	DeliveredBeforeMs *core.TimestampMs      `json:"delivered_before_ms,omitempty"`
	MinAgeSeconds     *uint64                `json:"min_age_seconds,omitempty"`
	MaxAgeSeconds     *uint64                `json:"max_age_seconds,omitempty"`
	SenderStatus      []core.RecipientStatus `json:"sender_status,omitempty"`
	RecipientStatus   []core.RecipientStatus `json:"recipient_status,omitempty"`
	AckState          []core.AckState        `json:"ack_state,omitempty"`
	AckExpired        *bool                  `json:"ack_expired,omitempty"`
}

// Validate rejects contradictory bounds, NUL bytes, oversized patterns, and oversized facet arrays.
func (f MessageFilter) Validate() error {
	patterns := []struct {
		field string
		val   *string
	}{
		{"messages.from_session", f.FromSession},
		{"messages.to_session", f.ToSession},
		{"messages.peer", f.Peer},
		{"messages.thread_id", f.ThreadID},
	}
	for _, p := range patterns {
		if p.val != nil {
			if err := validateQueryPattern(p.field, *p.val); err != nil {
				return err
			}
		}
	}
	facets := []struct {
		field string
		len   int
	}{
		{"messages.state", len(f.State)},
		{"messages.sender_status", len(f.SenderStatus)},
		{"messages.recipient_status", len(f.RecipientStatus)},
		{"messages.ack_state", len(f.AckState)},
	}
	for _, fc := range facets {
		if err := validateQueryFacetLen(fc.field, fc.len); err != nil {
			return err
		}
	}
	if f.SinceID != nil {
		if _, err := core.NewMessageId(f.SinceID.Int64()); err != nil {
			return err
		}
	}
	if f.CreatedAfterMs != nil && f.CreatedBeforeMs != nil && f.CreatedAfterMs.Int64() > f.CreatedBeforeMs.Int64() {
		return newQueryError(
			ErrCodeInvalidQueryTimeBounds,
			"created",
			"invalid created time bounds: after_ms (%d) > before_ms (%d)",
			f.CreatedAfterMs.Int64(),
			f.CreatedBeforeMs.Int64(),
		)
	}
	if f.DeliveredAfterMs != nil && f.DeliveredBeforeMs != nil && f.DeliveredAfterMs.Int64() > f.DeliveredBeforeMs.Int64() {
		return newQueryError(
			ErrCodeInvalidQueryTimeBounds,
			"delivered",
			"invalid delivered time bounds: after_ms (%d) > before_ms (%d)",
			f.DeliveredAfterMs.Int64(),
			f.DeliveredBeforeMs.Int64(),
		)
	}
	if f.MinAgeSeconds != nil && f.MaxAgeSeconds != nil && *f.MinAgeSeconds > *f.MaxAgeSeconds {
		return newQueryError(
			ErrCodeInvalidQueryAgeBounds,
			"age",
			"invalid age bounds: min_age_seconds (%d) > max_age_seconds (%d)",
			*f.MinAgeSeconds,
			*f.MaxAgeSeconds,
		)
	}
	return nil
}

// Query is a uniform typed read query spanning sessions, messages, threads, and summary aggregations.
type Query struct {
	View           QueryView        `json:"view"`
	Sessions       *SessionSelector `json:"sessions,omitempty"`
	Messages       *MessageFilter   `json:"messages,omitempty"`
	GroupBy        *SummaryGroupBy  `json:"group_by,omitempty"`
	Sort           *QuerySort       `json:"sort,omitempty"`
	Limit          *int             `json:"limit,omitempty"`
	IncludeBody    *bool            `json:"include_body,omitempty"`
	IncludeArchive *bool            `json:"include_archive,omitempty"`
}

// SessionsQuery builds a QueryViewSessions query with the supplied selector.
func SessionsQuery(selector SessionSelector) Query {
	s := selector
	return Query{View: QueryViewSessions, Sessions: &s}
}

// MessagesQuery builds a QueryViewMessages query with the supplied filter.
func MessagesQuery(filter MessageFilter) Query {
	f := filter
	return Query{View: QueryViewMessages, Messages: &f}
}

// ThreadsQuery builds a QueryViewThreads query with the supplied filter.
func ThreadsQuery(filter MessageFilter) Query {
	f := filter
	return Query{View: QueryViewThreads, Messages: &f}
}

// SummaryQuery builds a QueryViewSummary query grouped by groupBy.
func SummaryQuery(groupBy SummaryGroupBy) Query {
	g := groupBy
	return Query{View: QueryViewSummary, GroupBy: &g}
}

// EffectiveView returns View or QueryViewSessions when empty.
func (q Query) EffectiveView() QueryView {
	if q.View == "" {
		return QueryViewSessions
	}
	return q.View
}

// Validate validates query bounds, limit constraints, and view-specific options.
func (q Query) Validate() error {
	view := q.EffectiveView()
	if q.Limit != nil && (*q.Limit <= 0 || *q.Limit > MaxQueryLimit) {
		return newQueryError(
			ErrCodeInvalidQueryLimit,
			"limit",
			"invalid query limit %d: must be in 1..=%d",
			*q.Limit,
			MaxQueryLimit,
		)
	}
	if q.GroupBy != nil && view != QueryViewSummary {
		return newQueryError(
			ErrCodeInvalidQueryGroupBy,
			"group_by",
			"group_by is only supported for summary view (got %q)",
			view,
		)
	}
	if q.Sessions != nil {
		if err := q.Sessions.Validate(); err != nil {
			return err
		}
	}
	if q.Messages != nil {
		if err := q.Messages.Validate(); err != nil {
			return err
		}
		if q.Messages.SinceID != nil && view == QueryViewMessages && q.Sort != nil && *q.Sort != QuerySortIDAsc {
			return newQueryError(
				ErrCodeInvalidQuerySort,
				"sort",
				"invalid query sort %q: `since_id` pagination only supports `id_asc` sort order",
				*q.Sort,
			)
		}
	}
	return nil
}

// EffectiveLimit returns Limit or DefaultQueryLimit.
func (q Query) EffectiveLimit() int {
	if q.Limit != nil {
		return *q.Limit
	}
	return DefaultQueryLimit
}

// EffectiveGroupBy returns GroupBy or SummaryGroupCountsByState.
func (q Query) EffectiveGroupBy() SummaryGroupBy {
	if q.GroupBy != nil {
		return *q.GroupBy
	}
	return SummaryGroupCountsByState
}

// EffectiveSort resolves the effective sort order for q.EffectiveView().
func (q Query) EffectiveSort() QuerySort {
	if q.Sort != nil {
		return *q.Sort
	}
	switch q.EffectiveView() {
	case QueryViewSessions:
		return QuerySortSessionIDAsc
	case QueryViewMessages:
		if q.Messages != nil && q.Messages.SinceID != nil {
			return QuerySortIDAsc
		}
		return QuerySortCreatedDesc
	case QueryViewThreads:
		return QuerySortLastSeenDesc
	case QueryViewSummary:
		return QuerySortCreatedDesc
	default:
		return QuerySortSessionIDAsc
	}
}

// EffectiveIncludeBody returns true only when view is messages and IncludeBody is nil or true.
func (q Query) EffectiveIncludeBody() bool {
	if q.EffectiveView() != QueryViewMessages {
		return false
	}
	if q.IncludeBody == nil {
		return true
	}
	return *q.IncludeBody
}

// SessionQueryRow is a session row returned by QueryViewSessions enriched with live RecipientStatus.
type SessionQueryRow struct {
	SessionID             core.SessionId       `json:"session_id"`
	Vendor                core.ClientVendor    `json:"vendor"`
	Workspace             string               `json:"workspace"`
	Description           *string              `json:"description,omitempty"`
	ConversationID        *string              `json:"conversation_id,omitempty"`
	Metadata              map[string]string    `json:"metadata,omitempty"`
	SupportsClaudeChannel bool                 `json:"supports_claude_channel"`
	Mode                  core.RegisterMode    `json:"mode"`
	Status                core.RecipientStatus `json:"status"`
	RegisteredAt          core.TimestampMs     `json:"registered_at"`
	LastSeenAt            core.TimestampMs     `json:"last_seen_at"`
	UnreadCount           int                  `json:"unread_count"`
}

// SessionQueryRowFromPeer projects a PeerSummary and live RecipientStatus into a SessionQueryRow.
func SessionQueryRowFromPeer(peer core.PeerSummary, status core.RecipientStatus) SessionQueryRow {
	return SessionQueryRow{
		SessionID:             peer.SessionID,
		Vendor:                peer.Vendor,
		Workspace:             peer.Workspace,
		Description:           cloneStringPtr(peer.Description),
		ConversationID:        cloneStringPtr(peer.ConversationID),
		Metadata:              cloneNonEmptyMap(peer.Metadata),
		SupportsClaudeChannel: peer.SupportsClaudeChannel,
		Mode:                  peer.Mode,
		Status:                status,
		RegisteredAt:          peer.RegisteredAt,
		LastSeenAt:            peer.LastSeenAt,
		UnreadCount:           peer.UnreadCount,
	}
}

// MessageQueryRow is a message row returned by QueryViewMessages.
type MessageQueryRow struct {
	ID                       core.MessageId        `json:"id"`
	FromSession              core.SessionId        `json:"from_session"`
	ToSession                core.SessionId        `json:"to_session"`
	ThreadID                 *string               `json:"thread_id,omitempty"`
	IdempotencyKey           *core.IdempotencyKey  `json:"idempotency_key,omitempty"`
	Body                     *string               `json:"body,omitempty"`
	Metadata                 map[string]string     `json:"metadata,omitempty"`
	State                    core.DeliveryState    `json:"state"`
	CreatedAt                core.TimestampMs      `json:"created_at"`
	DeliveredAt              *core.TimestampMs     `json:"delivered_at,omitempty"`
	RevokedAt                *core.TimestampMs     `json:"revoked_at,omitempty"`
	AgeSeconds               uint64                `json:"age_seconds"`
	SenderStatus             *core.RecipientStatus `json:"sender_status,omitempty"`
	RecipientStatus          *core.RecipientStatus `json:"recipient_status,omitempty"`
	AckState                 core.AckState         `json:"ack_state"`
	AckUpdatedAtMs           *core.TimestampMs     `json:"ack_updated_at_ms,omitempty"`
	AckNote                  *string               `json:"ack_note,omitempty"`
	RequireAck               bool                  `json:"require_ack"`
	AckTimeoutSeconds        *uint64               `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs          *core.TimestampMs     `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts         uint32                `json:"delivery_attempts"`
	AckExpired               bool                  `json:"ack_expired"`
	UnreadAlertAt            *core.TimestampMs     `json:"unread_alert_at,omitempty"`
	UnreadAlertSentAt        *core.TimestampMs     `json:"unread_alert_sent_at,omitempty"`
	AckExpiryAlertSentAt     *core.TimestampMs     `json:"ack_expiry_alert_sent_at,omitempty"`
	UnreadSurfacedAt         *core.TimestampMs     `json:"unread_surfaced_at,omitempty"`
	UnreadResolvedNotifiedAt *core.TimestampMs     `json:"unread_resolved_notified_at,omitempty"`
}

// MessageQueryRowFromRecord projects a MessageRecord at now with optional live sender/recipient
// statuses and body/metadata/idempotency/ack_note redaction when includeBody is false.
func MessageQueryRowFromRecord(
	msg core.MessageRecord,
	now core.TimestampMs,
	senderStatus *core.RecipientStatus,
	recipientStatus *core.RecipientStatus,
	includeBody bool,
) MessageQueryRow {
	var body *string
	var idem *core.IdempotencyKey
	var meta map[string]string
	var ackNote *string
	if includeBody {
		b := msg.Body
		body = &b
		if msg.IdempotencyKey != nil {
			k := *msg.IdempotencyKey
			idem = &k
		}
		meta = cloneNonEmptyMap(msg.Metadata)
		ackNote = cloneStringPtr(msg.AckNote)
	}
	return MessageQueryRow{
		ID:                       msg.ID,
		FromSession:              msg.FromSession,
		ToSession:                msg.ToSession,
		ThreadID:                 cloneStringPtr(msg.ThreadID),
		IdempotencyKey:           idem,
		Body:                     body,
		Metadata:                 meta,
		State:                    msg.Status.State(),
		CreatedAt:                msg.CreatedAt,
		DeliveredAt:              msg.Status.DeliveredAt(),
		RevokedAt:                msg.Status.RevokedAt(),
		AgeSeconds:               core.ElapsedMsSince(now, msg.CreatedAt) / 1_000,
		SenderStatus:             cloneRecipientStatusPtr(senderStatus),
		RecipientStatus:          cloneRecipientStatusPtr(recipientStatus),
		AckState:                 msg.AckState,
		AckUpdatedAtMs:           cloneTimestampPtr(msg.AckUpdatedAtMs),
		AckNote:                  ackNote,
		RequireAck:               msg.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(msg.AckTimeoutSeconds),
		AckDeadlineAtMs:          cloneTimestampPtr(msg.AckDeadlineAtMs),
		DeliveryAttempts:         msg.DeliveryAttempts,
		AckExpired:               msg.IsAckExpired(now),
		UnreadAlertAt:            cloneTimestampPtr(msg.UnreadAlertAt),
		UnreadAlertSentAt:        cloneTimestampPtr(msg.UnreadAlertSentAt),
		AckExpiryAlertSentAt:     cloneTimestampPtr(msg.AckExpiryAlertSentAt),
		UnreadSurfacedAt:         cloneTimestampPtr(msg.UnreadSurfacedAt),
		UnreadResolvedNotifiedAt: cloneTimestampPtr(msg.UnreadResolvedNotifiedAt),
	}
}

// ThreadSummaryRow is a metadata-only per-thread (or unthreaded peer-pair) aggregate.
type ThreadSummaryRow struct {
	ThreadID           *string            `json:"thread_id,omitempty"`
	Participants       []core.SessionId   `json:"participants"`
	MessageCount       int                `json:"message_count"`
	QueuedForPeerCount int                `json:"queued_for_peer_count"`
	PendingCount       int                `json:"pending_count"`
	DeliveredCount     int                `json:"delivered_count"`
	RevokedCount       int                `json:"revoked_count"`
	AckExpiredCount    int                `json:"ack_expired_count"`
	LatestMessageID    core.MessageId     `json:"latest_message_id"`
	LatestFromSession  core.SessionId     `json:"latest_from_session"`
	LatestToSession    core.SessionId     `json:"latest_to_session"`
	LatestState        core.DeliveryState `json:"latest_state"`
	LatestAckState     core.AckState      `json:"latest_ack_state"`
	FirstActivityAt    core.TimestampMs   `json:"first_activity_at"`
	LastActivityAt     core.TimestampMs   `json:"last_activity_at"`
	IdleSeconds        uint64             `json:"idle_seconds"`
}

// SummaryBucket is an aggregated count bucket returned by QueryViewSummary.
type SummaryBucket struct {
	Key   string `json:"key"`
	Count int    `json:"count"`
}

// QueryResponse is a typed result payload discriminated by View.
type QueryResponse struct {
	View     QueryView
	Sessions []SessionQueryRow
	Messages []MessageQueryRow
	Threads  []ThreadSummaryRow
	Summary  []SummaryBucket
}

// Len returns the number of items in the active view slice.
func (r QueryResponse) Len() int {
	switch r.View {
	case QueryViewSessions:
		return len(r.Sessions)
	case QueryViewMessages:
		return len(r.Messages)
	case QueryViewThreads:
		return len(r.Threads)
	case QueryViewSummary:
		return len(r.Summary)
	default:
		return 0
	}
}

// IsEmpty reports whether the response has zero items.
func (r QueryResponse) IsEmpty() bool {
	return r.Len() == 0
}

// MarshalJSON encodes QueryResponse as {"view": "<view>", "items": [...]}.
func (r QueryResponse) MarshalJSON() ([]byte, error) {
	var items any
	switch r.View {
	case QueryViewSessions:
		if r.Sessions == nil {
			items = []SessionQueryRow{}
		} else {
			items = r.Sessions
		}
	case QueryViewMessages:
		if r.Messages == nil {
			items = []MessageQueryRow{}
		} else {
			items = r.Messages
		}
	case QueryViewThreads:
		if r.Threads == nil {
			items = []ThreadSummaryRow{}
		} else {
			items = r.Threads
		}
	case QueryViewSummary:
		if r.Summary == nil {
			items = []SummaryBucket{}
		} else {
			items = r.Summary
		}
	default:
		return nil, fmt.Errorf("unknown query response view %q", r.View)
	}
	return json.Marshal(struct {
		View  QueryView `json:"view"`
		Items any       `json:"items"`
	}{
		View:  r.View,
		Items: items,
	})
}

// UnmarshalJSON decodes {"view": "<view>", "items": [...]} into the matching typed slice.
func (r *QueryResponse) UnmarshalJSON(data []byte) error {
	var wire struct {
		View  QueryView       `json:"view"`
		Items json.RawMessage `json:"items"`
	}
	if err := json.Unmarshal(data, &wire); err != nil {
		return err
	}
	out := QueryResponse{View: wire.View}
	if len(wire.Items) > 0 && string(wire.Items) != "null" {
		switch wire.View {
		case QueryViewSessions:
			if err := json.Unmarshal(wire.Items, &out.Sessions); err != nil {
				return fmt.Errorf("decode sessions items: %w", err)
			}
		case QueryViewMessages:
			if err := json.Unmarshal(wire.Items, &out.Messages); err != nil {
				return fmt.Errorf("decode messages items: %w", err)
			}
		case QueryViewThreads:
			if err := json.Unmarshal(wire.Items, &out.Threads); err != nil {
				return fmt.Errorf("decode threads items: %w", err)
			}
		case QueryViewSummary:
			if err := json.Unmarshal(wire.Items, &out.Summary); err != nil {
				return fmt.Errorf("decode summary items: %w", err)
			}
		default:
			return fmt.Errorf("unknown query response view %q", wire.View)
		}
	}
	*r = out
	return nil
}

func cloneStringPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneTimestampPtr(p *core.TimestampMs) *core.TimestampMs {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneUint64Ptr(p *uint64) *uint64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneRecipientStatusPtr(p *core.RecipientStatus) *core.RecipientStatus {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneNonEmptyMap(m map[string]string) map[string]string {
	if len(m) == 0 {
		return nil
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}
