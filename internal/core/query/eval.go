package query

import (
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

// ValidateMessageBodyScope rejects message-body queries whose explicit from_session / to_session
// filters exclude caller from participating on either side.
func ValidateMessageBodyScope(q Query, caller core.SessionId) error {
	if !q.EffectiveIncludeBody() || q.Messages == nil {
		return nil
	}
	filter := q.Messages
	fromAllows := filter.FromSession == nil || core.GlobMatch(*filter.FromSession, caller.String())
	toAllows := filter.ToSession == nil || core.GlobMatch(*filter.ToSession, caller.String())
	if !fromAllows && !toAllows {
		return newQueryError(
			ErrCodeUnauthorizedMessageScope,
			"messages",
			"message-body query filters exclude caller session %q from both from_session and to_session",
			caller,
		)
	}
	return nil
}

// Evaluate executes a strictly read-only, non-destructive uniform Query against state.
func Evaluate(state core.BrokerState, q Query, ctx StorageQueryContext) (QueryResponse, error) {
	if err := q.Validate(); err != nil {
		return QueryResponse{}, err
	}
	switch q.EffectiveView() {
	case QueryViewSessions:
		return QueryResponse{
			View:     QueryViewSessions,
			Sessions: querySessions(state, q, ctx),
		}, nil
	case QueryViewMessages:
		rows, err := queryMessages(state, q, ctx)
		if err != nil {
			return QueryResponse{}, err
		}
		return QueryResponse{
			View:     QueryViewMessages,
			Messages: rows,
		}, nil
	case QueryViewThreads:
		return QueryResponse{
			View:    QueryViewThreads,
			Threads: queryThreads(state, q, ctx),
		}, nil
	case QueryViewSummary:
		return QueryResponse{
			View:    QueryViewSummary,
			Summary: querySummary(state, q, ctx),
		}, nil
	default:
		return QueryResponse{}, newQueryError(ErrCodeInvalidQueryFilter, "view", "unknown query view %q", q.View)
	}
}

// EvaluateCallerAwareness returns a strictly read-only, bounded snapshot of the caller's
// still-pending or queued_for_peer outbound messages alongside pending outbound and inbound counts.
func EvaluateCallerAwareness(state core.BrokerState, req CallerAwarenessRequest) RawCallerAwareness {
	pendingInboundCount := 0
	for _, msg := range state.Messages {
		if msg.Status.IsPending() && msg.ToSession == req.SessionID {
			pendingInboundCount++
		}
	}

	if req.MaxItems <= 0 {
		return RawCallerAwareness{
			PendingOutbound:      []RawPendingOutbound{},
			PendingOutboundTotal: 0,
			PendingInboundCount:  pendingInboundCount,
		}
	}

	hasMinAgeCutoff := req.MinAgeSeconds > 0
	var minAgeCutoff int64
	if hasMinAgeCutoff {
		minAgeCutoff = AgeCutoffMs(req.Now, req.MinAgeSeconds)
	}

	matching := make([]core.MessageRecord, 0)
	for _, msg := range state.Messages {
		if !msg.Status.IsPending() && !msg.Status.IsQueuedForPeer() {
			continue
		}
		if msg.FromSession != req.SessionID {
			continue
		}
		if hasMinAgeCutoff && msg.CreatedAt.Int64() > minAgeCutoff {
			continue
		}
		matching = append(matching, msg)
	}

	pendingOutboundTotal := len(matching)
	order := req.Order
	if order == "" {
		order = CallerAwarenessOldestFirst
	}
	switch order {
	case CallerAwarenessNewestFirst:
		slices.SortFunc(matching, func(a, b core.MessageRecord) int {
			if c := cmpInt64Desc(a.CreatedAt.Int64(), b.CreatedAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.ID.Int64(), b.ID.Int64())
		})
	default:
		slices.SortFunc(matching, func(a, b core.MessageRecord) int {
			if c := cmpInt64Asc(a.CreatedAt.Int64(), b.CreatedAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Asc(a.ID.Int64(), b.ID.Int64())
		})
	}
	if len(matching) > req.MaxItems {
		matching = matching[:req.MaxItems]
	}

	pendingOutbound := make([]RawPendingOutbound, 0, len(matching))
	for _, msg := range matching {
		recipient, hasRecipient := state.Sessions[msg.ToSession]
		deliveryState := msg.Status.State()
		var recipientStatus *core.RecipientStatus
		if !IsRemoteRecipientSession(msg.ToSession, deliveryState, hasRecipient) {
			var lastSeen *core.TimestampMs
			var exited *core.TimestampMs
			if hasRecipient {
				ls := recipient.LastSeenAt
				lastSeen = &ls
				exited = recipient.ExitedAt
			}
			st := alerts.ClassifyStoredRecipientStatus(lastSeen, exited, req.Now, req.SessionTTLSeconds)
			recipientStatus = &st
		}
		pendingOutbound = append(pendingOutbound, RawPendingOutbound{
			MessageID:        msg.ID,
			ToSession:        msg.ToSession,
			ThreadID:         cloneStringPtr(msg.ThreadID),
			DeliveryState:    deliveryState,
			CreatedAt:        msg.CreatedAt,
			AgeSeconds:       core.ElapsedMsSince(req.Now, msg.CreatedAt) / 1_000,
			RecipientStatus:  recipientStatus,
			UnreadAlertAt:    cloneTimestampPtr(msg.UnreadAlertAt),
			UnreadAlertSent:  cloneTimestampPtr(msg.UnreadAlertSentAt),
			UnreadSurfacedAt: cloneTimestampPtr(msg.UnreadSurfacedAt),
		})
	}

	return RawCallerAwareness{
		PendingOutbound:      pendingOutbound,
		PendingOutboundTotal: pendingOutboundTotal,
		PendingInboundCount:  pendingInboundCount,
	}
}

// MarkUnreadSurfaced immutably stamps UnreadSurfacedAt = now on matching still-pending or
// queued_for_peer outbound messages sent by fromSession that have not yet been surfaced.
func MarkUnreadSurfaced(state core.BrokerState, fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (core.BrokerState, int) {
	if len(messageIDs) == 0 {
		return state.Clone(), 0
	}
	targets := make(map[core.MessageId]struct{}, len(messageIDs))
	for _, id := range messageIDs {
		targets[id] = struct{}{}
	}
	next := state.Clone()
	marked := 0
	for id, msg := range next.Messages {
		if _, targeted := targets[id]; !targeted {
			continue
		}
		if msg.FromSession != fromSession || msg.UnreadSurfacedAt != nil {
			continue
		}
		if !msg.Status.IsPending() && !msg.Status.IsQueuedForPeer() {
			continue
		}
		ts := now
		updated := msg.Clone()
		updated.UnreadSurfacedAt = &ts
		next.Messages[id] = updated
		marked++
	}
	return next, marked
}

// ClaimResolvedOutboundUnreads atomically selects all previously surfaced outbound messages
// sent by fromSession (UnreadSurfacedAt != nil && UnreadResolvedNotifiedAt == nil) that have
// reached delivered or revoked, ordered by MessageId ASC, stamps UnreadResolvedNotifiedAt = now,
// and returns the new BrokerState and one-time ResolvedOutboundSummary slice.
func ClaimResolvedOutboundUnreads(state core.BrokerState, fromSession core.SessionId, now core.TimestampMs) (core.BrokerState, []ResolvedOutboundSummary) {
	candidates := make([]core.MessageRecord, 0)
	for _, msg := range state.Messages {
		if msg.FromSession != fromSession || msg.UnreadSurfacedAt == nil || msg.UnreadResolvedNotifiedAt != nil {
			continue
		}
		if msg.Status.IsDelivered() || msg.Status.IsRevoked() {
			candidates = append(candidates, msg)
		}
	}
	if len(candidates) == 0 {
		return state.Clone(), []ResolvedOutboundSummary{}
	}
	slices.SortFunc(candidates, func(a, b core.MessageRecord) int {
		return cmpInt64Asc(a.ID.Int64(), b.ID.Int64())
	})

	next := state.Clone()
	resolved := make([]ResolvedOutboundSummary, 0, len(candidates))
	for _, msg := range candidates {
		var summary ResolvedOutboundSummary
		if msg.Status.IsDelivered() {
			waited := core.ElapsedMsSince(*msg.Status.DeliveredAt(), msg.CreatedAt) / 1_000
			summary = ResolvedOutboundSummary{
				MessageID:     msg.ID,
				ToSession:     msg.ToSession,
				ThreadID:      cloneStringPtr(msg.ThreadID),
				State:         ResolvedOutboundDelivered,
				WaitedSeconds: &waited,
			}
		} else {
			summary = ResolvedOutboundSummary{
				MessageID:     msg.ID,
				ToSession:     msg.ToSession,
				ThreadID:      cloneStringPtr(msg.ThreadID),
				State:         ResolvedOutboundRevoked,
				WaitedSeconds: nil,
			}
		}
		resolved = append(resolved, summary)
		ts := now
		updated := next.Messages[msg.ID].Clone()
		updated.UnreadResolvedNotifiedAt = &ts
		next.Messages[msg.ID] = updated
	}
	return next, resolved
}

func querySessions(state core.BrokerState, q Query, ctx StorageQueryContext) []SessionQueryRow {
	var selector SessionSelector
	if q.Sessions != nil {
		selector = *q.Sessions
	}
	effectiveTTL := ctx.DefaultTTLSeconds
	if selector.TTLSeconds != nil {
		effectiveTTL = *selector.TTLSeconds
	}

	unreadCounts := map[core.SessionId]int{}
	for _, msg := range state.Messages {
		if msg.Status.IsPending() {
			unreadCounts[msg.ToSession]++
		}
	}

	rows := make([]SessionQueryRow, 0, len(state.Sessions))
	for _, session := range state.Sessions {
		s := session
		status := alerts.ClassifyLiveSessionStatus(&s, ctx.hasActiveListener(s.SessionID), ctx.Now, effectiveTTL)
		if !matchesSessionSelector(s, status, selector, ctx) {
			continue
		}
		rows = append(rows, SessionQueryRow{
			SessionID:             s.SessionID,
			Vendor:                s.Vendor,
			Workspace:             s.Workspace,
			Description:           cloneStringPtr(s.Description),
			ConversationID:        cloneStringPtr(s.ConversationID),
			Metadata:              cloneNonEmptyMap(s.Metadata),
			SupportsClaudeChannel: s.SupportsClaudeChannel,
			Mode:                  s.Mode,
			Status:                status,
			RegisteredAt:          s.RegisteredAt,
			LastSeenAt:            s.LastSeenAt,
			UnreadCount:           unreadCounts[s.SessionID],
		})
	}

	switch q.EffectiveSort() {
	case QuerySortSessionIDAsc, QuerySortIDAsc:
		slices.SortFunc(rows, func(a, b SessionQueryRow) int {
			return strings.Compare(a.SessionID.String(), b.SessionID.String())
		})
	case QuerySortLastSeenDesc:
		slices.SortFunc(rows, func(a, b SessionQueryRow) int {
			if c := cmpInt64Desc(a.LastSeenAt.Int64(), b.LastSeenAt.Int64()); c != 0 {
				return c
			}
			return strings.Compare(a.SessionID.String(), b.SessionID.String())
		})
	case QuerySortCreatedAsc, QuerySortAgeDesc:
		slices.SortFunc(rows, func(a, b SessionQueryRow) int {
			if c := cmpInt64Asc(a.RegisteredAt.Int64(), b.RegisteredAt.Int64()); c != 0 {
				return c
			}
			return strings.Compare(a.SessionID.String(), b.SessionID.String())
		})
	case QuerySortCreatedDesc:
		slices.SortFunc(rows, func(a, b SessionQueryRow) int {
			if c := cmpInt64Desc(a.RegisteredAt.Int64(), b.RegisteredAt.Int64()); c != 0 {
				return c
			}
			return strings.Compare(a.SessionID.String(), b.SessionID.String())
		})
	}

	limit := q.EffectiveLimit()
	if len(rows) > limit {
		rows = rows[:limit]
	}
	return rows
}

func queryMessages(state core.BrokerState, q Query, ctx StorageQueryContext) ([]MessageQueryRow, error) {
	includeBody := q.EffectiveIncludeBody()
	if includeBody && ctx.CallerSession == nil {
		return nil, newQueryError(ErrCodeSessionNotBound, "caller_session", "message-body query requires a bound caller session")
	}

	var filter MessageFilter
	if q.Messages != nil {
		filter = *q.Messages
	}
	ttlSeconds := effectiveMessageTTLSeconds(q, ctx)

	type sortableMsg struct {
		activityAt core.TimestampMs
		row        MessageQueryRow
	}
	rows := make([]sortableMsg, 0)
	for _, msg := range state.Messages {
		senderStatus, recipientStatus := classifyMessagePartyStatuses(state, msg, ctx, ttlSeconds)
		if !matchesMessageFilter(msg, senderStatus, recipientStatus, filter, ctx, includeBody) {
			continue
		}
		activityAt := MessageActivityAt(msg.CreatedAt, msg.Status, msg.AckUpdatedAtMs)
		row := MessageQueryRowFromRecord(msg, ctx.Now, senderStatus, recipientStatus, includeBody)
		rows = append(rows, sortableMsg{activityAt: activityAt, row: row})
	}

	switch q.EffectiveSort() {
	case QuerySortIDAsc:
		slices.SortFunc(rows, func(a, b sortableMsg) int {
			return cmpInt64Asc(a.row.ID.Int64(), b.row.ID.Int64())
		})
	case QuerySortCreatedDesc:
		slices.SortFunc(rows, func(a, b sortableMsg) int {
			if c := cmpInt64Desc(a.row.CreatedAt.Int64(), b.row.CreatedAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.row.ID.Int64(), b.row.ID.Int64())
		})
	case QuerySortCreatedAsc, QuerySortAgeDesc:
		slices.SortFunc(rows, func(a, b sortableMsg) int {
			if c := cmpInt64Asc(a.row.CreatedAt.Int64(), b.row.CreatedAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Asc(a.row.ID.Int64(), b.row.ID.Int64())
		})
	case QuerySortSessionIDAsc:
		slices.SortFunc(rows, func(a, b sortableMsg) int {
			if c := strings.Compare(a.row.FromSession.String(), b.row.FromSession.String()); c != 0 {
				return c
			}
			if c := strings.Compare(a.row.ToSession.String(), b.row.ToSession.String()); c != 0 {
				return c
			}
			if c := cmpInt64Desc(a.row.CreatedAt.Int64(), b.row.CreatedAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.row.ID.Int64(), b.row.ID.Int64())
		})
	case QuerySortLastSeenDesc:
		slices.SortFunc(rows, func(a, b sortableMsg) int {
			if c := cmpInt64Desc(a.activityAt.Int64(), b.activityAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.row.ID.Int64(), b.row.ID.Int64())
		})
	}

	limit := q.EffectiveLimit()
	if len(rows) > limit {
		rows = rows[:limit]
	}
	out := make([]MessageQueryRow, len(rows))
	for i, r := range rows {
		out[i] = r.row
	}
	return out, nil
}

type threadGroupKey struct {
	hasThread bool
	threadID  string
	peerA     string
	peerB     string
}

type threadGroupAcc struct {
	participants       map[core.SessionId]struct{}
	messageCount       int
	queuedForPeerCount int
	pendingCount       int
	deliveredCount     int
	revokedCount       int
	ackExpiredCount    int
	firstActivityAt    core.TimestampMs
	lastActivityAt     core.TimestampMs
	latestActivityAt   core.TimestampMs
	latestMessageID    core.MessageId
	latestFromSession  core.SessionId
	latestToSession    core.SessionId
	latestState        core.DeliveryState
	latestAckState     core.AckState
}

func queryThreads(state core.BrokerState, q Query, ctx StorageQueryContext) []ThreadSummaryRow {
	var filter MessageFilter
	if q.Messages != nil {
		filter = *q.Messages
	}
	ttlSeconds := effectiveMessageTTLSeconds(q, ctx)

	groups := map[threadGroupKey]*threadGroupAcc{}
	for _, msg := range state.Messages {
		senderStatus, recipientStatus := classifyMessagePartyStatuses(state, msg, ctx, ttlSeconds)
		if !matchesMessageFilter(msg, senderStatus, recipientStatus, filter, ctx, false) {
			continue
		}

		var key threadGroupKey
		if msg.ThreadID != nil {
			key = threadGroupKey{hasThread: true, threadID: *msg.ThreadID}
		} else {
			a, b := msg.FromSession.String(), msg.ToSession.String()
			if a > b {
				a, b = b, a
			}
			key = threadGroupKey{peerA: a, peerB: b}
		}

		activityAt := MessageActivityAt(msg.CreatedAt, msg.Status, msg.AckUpdatedAtMs)
		st := msg.Status.State()
		ackExpired := boolToInt(msg.IsAckExpired(ctx.Now))
		queuedForPeer := boolToInt(st == core.DeliveryStateQueuedForPeer)
		pending := boolToInt(st == core.DeliveryStatePending)
		delivered := boolToInt(st == core.DeliveryStateDelivered)
		revoked := boolToInt(st == core.DeliveryStateRevoked)

		acc, exists := groups[key]
		if !exists {
			groups[key] = &threadGroupAcc{
				participants: map[core.SessionId]struct{}{
					msg.FromSession: {},
					msg.ToSession:   {},
				},
				messageCount:       1,
				queuedForPeerCount: queuedForPeer,
				pendingCount:       pending,
				deliveredCount:     delivered,
				revokedCount:       revoked,
				ackExpiredCount:    ackExpired,
				firstActivityAt:    msg.CreatedAt,
				lastActivityAt:     activityAt,
				latestActivityAt:   activityAt,
				latestMessageID:    msg.ID,
				latestFromSession:  msg.FromSession,
				latestToSession:    msg.ToSession,
				latestState:        st,
				latestAckState:     msg.AckState,
			}
			continue
		}

		acc.participants[msg.FromSession] = struct{}{}
		acc.participants[msg.ToSession] = struct{}{}
		acc.messageCount++
		acc.queuedForPeerCount += queuedForPeer
		acc.pendingCount += pending
		acc.deliveredCount += delivered
		acc.revokedCount += revoked
		acc.ackExpiredCount += ackExpired
		if msg.CreatedAt.Int64() < acc.firstActivityAt.Int64() {
			acc.firstActivityAt = msg.CreatedAt
		}
		if activityAt.Int64() > acc.lastActivityAt.Int64() {
			acc.lastActivityAt = activityAt
		}
		if activityAt.Int64() > acc.latestActivityAt.Int64() ||
			(activityAt.Int64() == acc.latestActivityAt.Int64() && msg.ID.Int64() > acc.latestMessageID.Int64()) {
			acc.latestActivityAt = activityAt
			acc.latestMessageID = msg.ID
			acc.latestFromSession = msg.FromSession
			acc.latestToSession = msg.ToSession
			acc.latestState = st
			acc.latestAckState = msg.AckState
		}
	}

	type sortableThread struct {
		peerA string
		peerB string
		row   ThreadSummaryRow
	}
	rows := make([]sortableThread, 0, len(groups))
	for key, acc := range groups {
		participants := make([]core.SessionId, 0, len(acc.participants))
		for p := range acc.participants {
			participants = append(participants, p)
		}
		slices.SortFunc(participants, func(a, b core.SessionId) int {
			return strings.Compare(a.String(), b.String())
		})
		var thr *string
		if key.hasThread {
			t := key.threadID
			thr = &t
		}
		rows = append(rows, sortableThread{
			peerA: key.peerA,
			peerB: key.peerB,
			row: ThreadSummaryRow{
				ThreadID:           thr,
				Participants:       participants,
				MessageCount:       acc.messageCount,
				QueuedForPeerCount: acc.queuedForPeerCount,
				PendingCount:       acc.pendingCount,
				DeliveredCount:     acc.deliveredCount,
				RevokedCount:       acc.revokedCount,
				AckExpiredCount:    acc.ackExpiredCount,
				LatestMessageID:    acc.latestMessageID,
				LatestFromSession:  acc.latestFromSession,
				LatestToSession:    acc.latestToSession,
				LatestState:        acc.latestState,
				LatestAckState:     acc.latestAckState,
				FirstActivityAt:    acc.firstActivityAt,
				LastActivityAt:     acc.lastActivityAt,
				IdleSeconds:        core.ElapsedMsSince(ctx.Now, acc.lastActivityAt) / 1_000,
			},
		})
	}

	switch q.EffectiveSort() {
	case QuerySortIDAsc:
		slices.SortFunc(rows, func(a, b sortableThread) int {
			return cmpInt64Asc(a.row.LatestMessageID.Int64(), b.row.LatestMessageID.Int64())
		})
	case QuerySortLastSeenDesc:
		slices.SortFunc(rows, func(a, b sortableThread) int {
			if c := cmpInt64Desc(a.row.LastActivityAt.Int64(), b.row.LastActivityAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.row.LatestMessageID.Int64(), b.row.LatestMessageID.Int64())
		})
	case QuerySortCreatedDesc:
		slices.SortFunc(rows, func(a, b sortableThread) int {
			if c := cmpInt64Desc(a.row.FirstActivityAt.Int64(), b.row.FirstActivityAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Desc(a.row.LatestMessageID.Int64(), b.row.LatestMessageID.Int64())
		})
	case QuerySortCreatedAsc, QuerySortAgeDesc:
		slices.SortFunc(rows, func(a, b sortableThread) int {
			if c := cmpInt64Asc(a.row.FirstActivityAt.Int64(), b.row.FirstActivityAt.Int64()); c != 0 {
				return c
			}
			return cmpInt64Asc(a.row.LatestMessageID.Int64(), b.row.LatestMessageID.Int64())
		})
	case QuerySortSessionIDAsc:
		slices.SortFunc(rows, func(a, b sortableThread) int {
			primaryA := a.peerA
			if a.row.ThreadID != nil {
				primaryA = *a.row.ThreadID
			}
			primaryB := b.peerA
			if b.row.ThreadID != nil {
				primaryB = *b.row.ThreadID
			}
			if c := strings.Compare(primaryA, primaryB); c != 0 {
				return c
			}
			if c := strings.Compare(a.peerB, b.peerB); c != 0 {
				return c
			}
			return cmpInt64Asc(a.row.LatestMessageID.Int64(), b.row.LatestMessageID.Int64())
		})
	}

	limit := q.EffectiveLimit()
	if len(rows) > limit {
		rows = rows[:limit]
	}
	out := make([]ThreadSummaryRow, len(rows))
	for i, r := range rows {
		out[i] = r.row
	}
	return out
}

func querySummary(state core.BrokerState, q Query, ctx StorageQueryContext) []SummaryBucket {
	counts := map[string]int{}
	groupBy := q.EffectiveGroupBy()

	switch groupBy {
	case SummaryGroupCountsByVendor:
		var selector SessionSelector
		if q.Sessions != nil {
			selector = *q.Sessions
		}
		effectiveTTL := ctx.DefaultTTLSeconds
		if selector.TTLSeconds != nil {
			effectiveTTL = *selector.TTLSeconds
		}
		for _, session := range state.Sessions {
			s := session
			status := alerts.ClassifyLiveSessionStatus(&s, ctx.hasActiveListener(s.SessionID), ctx.Now, effectiveTTL)
			if matchesSessionSelector(s, status, selector, ctx) {
				counts[s.Vendor.String()]++
			}
		}
	case SummaryGroupUnreadBySender, SummaryGroupUnreadByRecipient, SummaryGroupCountsByState:
		var filter MessageFilter
		if q.Messages != nil {
			filter = *q.Messages
		}
		ttlSeconds := effectiveMessageTTLSeconds(q, ctx)
		unreadOnly := groupBy == SummaryGroupUnreadBySender || groupBy == SummaryGroupUnreadByRecipient
		for _, msg := range state.Messages {
			if unreadOnly && !msg.Status.IsPending() && !msg.Status.IsQueuedForPeer() {
				continue
			}
			senderStatus, recipientStatus := classifyMessagePartyStatuses(state, msg, ctx, ttlSeconds)
			if !matchesMessageFilter(msg, senderStatus, recipientStatus, filter, ctx, false) {
				continue
			}
			var key string
			switch groupBy {
			case SummaryGroupUnreadBySender:
				key = msg.FromSession.String()
			case SummaryGroupUnreadByRecipient:
				key = msg.ToSession.String()
			case SummaryGroupCountsByState:
				key = string(msg.Status.State())
			}
			counts[key]++
		}
	}

	buckets := make([]SummaryBucket, 0, len(counts))
	for k, c := range counts {
		buckets = append(buckets, SummaryBucket{Key: k, Count: c})
	}

	switch q.EffectiveSort() {
	case QuerySortCreatedDesc, QuerySortLastSeenDesc:
		slices.SortFunc(buckets, func(a, b SummaryBucket) int {
			if c := cmpIntDesc(a.Count, b.Count); c != 0 {
				return c
			}
			return strings.Compare(a.Key, b.Key)
		})
	case QuerySortCreatedAsc, QuerySortAgeDesc:
		slices.SortFunc(buckets, func(a, b SummaryBucket) int {
			if c := cmpIntAsc(a.Count, b.Count); c != 0 {
				return c
			}
			return strings.Compare(a.Key, b.Key)
		})
	case QuerySortSessionIDAsc, QuerySortIDAsc:
		slices.SortFunc(buckets, func(a, b SummaryBucket) int {
			return strings.Compare(a.Key, b.Key)
		})
	}

	limit := q.EffectiveLimit()
	if len(buckets) > limit {
		buckets = buckets[:limit]
	}
	return buckets
}

func classifyMessagePartyStatuses(state core.BrokerState, msg core.MessageRecord, ctx StorageQueryContext, ttlSeconds uint64) (*core.RecipientStatus, *core.RecipientStatus) {
	var senderStatus *core.RecipientStatus
	senderRec, hasSender := state.Sessions[msg.FromSession]
	if !IsRemoteSenderSession(msg.FromSession, msg.OriginNode != nil, hasSender) {
		var sPtr *core.SessionRecord
		if hasSender {
			s := senderRec
			sPtr = &s
		}
		st := alerts.ClassifyLiveSessionStatus(sPtr, ctx.hasActiveListener(msg.FromSession), ctx.Now, ttlSeconds)
		senderStatus = &st
	}

	var recipientStatus *core.RecipientStatus
	recipientRec, hasRecipient := state.Sessions[msg.ToSession]
	if !IsRemoteRecipientSession(msg.ToSession, msg.Status.State(), hasRecipient) {
		var rPtr *core.SessionRecord
		if hasRecipient {
			r := recipientRec
			rPtr = &r
		}
		st := alerts.ClassifyLiveSessionStatus(rPtr, ctx.hasActiveListener(msg.ToSession), ctx.Now, ttlSeconds)
		recipientStatus = &st
	}

	return senderStatus, recipientStatus
}

func effectiveMessageTTLSeconds(q Query, ctx StorageQueryContext) uint64 {
	if q.Sessions != nil && q.Sessions.TTLSeconds != nil {
		return *q.Sessions.TTLSeconds
	}
	return ctx.DefaultTTLSeconds
}

func matchesSessionSelector(session core.SessionRecord, status core.RecipientStatus, selector SessionSelector, ctx StorageQueryContext) bool {
	return selector.matchesFields(
		session.SessionID,
		session.ConversationID,
		session.Vendor,
		session.Workspace,
		session.Mode,
		status,
		session.LastSeenAt,
		&ctx.Now,
		ctx.CallerSession,
		ctx.DefaultExcludeSelf,
	)
}

func matchesMessageFilter(
	msg core.MessageRecord,
	senderStatus *core.RecipientStatus,
	recipientStatus *core.RecipientStatus,
	filter MessageFilter,
	ctx StorageQueryContext,
	callerScopedBody bool,
) bool {
	if len(filter.State) > 0 && !slices.Contains(filter.State, msg.Status.State()) {
		return false
	}
	if filter.FromSession != nil && !core.GlobMatch(*filter.FromSession, msg.FromSession.String()) {
		return false
	}
	if filter.ToSession != nil && !core.GlobMatch(*filter.ToSession, msg.ToSession.String()) {
		return false
	}

	if callerScopedBody && ctx.CallerSession != nil {
		caller := *ctx.CallerSession
		if filter.Peer != nil {
			matchesAsSender := msg.FromSession == caller && core.GlobMatch(*filter.Peer, msg.ToSession.String())
			matchesAsRecipient := msg.ToSession == caller && core.GlobMatch(*filter.Peer, msg.FromSession.String())
			if !matchesAsSender && !matchesAsRecipient {
				return false
			}
		} else if msg.FromSession != caller && msg.ToSession != caller {
			return false
		}
	} else if filter.Peer != nil &&
		!core.GlobMatch(*filter.Peer, msg.FromSession.String()) &&
		!core.GlobMatch(*filter.Peer, msg.ToSession.String()) {
		return false
	}

	if filter.ThreadID != nil {
		if msg.ThreadID == nil || !core.GlobMatch(*filter.ThreadID, *msg.ThreadID) {
			return false
		}
	}
	if filter.SinceID != nil && msg.ID.Int64() <= filter.SinceID.Int64() {
		return false
	}
	if filter.CreatedAfterMs != nil && msg.CreatedAt.Int64() < filter.CreatedAfterMs.Int64() {
		return false
	}
	if filter.CreatedBeforeMs != nil && msg.CreatedAt.Int64() > filter.CreatedBeforeMs.Int64() {
		return false
	}
	if filter.DeliveredAfterMs != nil {
		deliveredAt := msg.Status.DeliveredAt()
		if deliveredAt == nil || deliveredAt.Int64() < filter.DeliveredAfterMs.Int64() {
			return false
		}
	}
	if filter.DeliveredBeforeMs != nil {
		deliveredAt := msg.Status.DeliveredAt()
		if deliveredAt == nil || deliveredAt.Int64() > filter.DeliveredBeforeMs.Int64() {
			return false
		}
	}
	if filter.MinAgeSeconds != nil && *filter.MinAgeSeconds > 0 && msg.CreatedAt.Int64() > AgeCutoffMs(ctx.Now, *filter.MinAgeSeconds) {
		return false
	}
	if filter.MaxAgeSeconds != nil && msg.CreatedAt.Int64() < MaxAgeCutoffMs(ctx.Now, *filter.MaxAgeSeconds) {
		return false
	}
	if len(filter.SenderStatus) > 0 {
		if senderStatus == nil || !slices.Contains(filter.SenderStatus, *senderStatus) {
			return false
		}
	}
	if len(filter.RecipientStatus) > 0 {
		if recipientStatus == nil || !slices.Contains(filter.RecipientStatus, *recipientStatus) {
			return false
		}
	}
	if len(filter.AckState) > 0 && !slices.Contains(filter.AckState, msg.AckState) {
		return false
	}
	if filter.AckExpired != nil && msg.IsAckExpired(ctx.Now) != *filter.AckExpired {
		return false
	}
	return true
}

func boolToInt(b bool) int {
	if b {
		return 1
	}
	return 0
}

func cmpIntAsc(a, b int) int {
	if a < b {
		return -1
	}
	if a > b {
		return 1
	}
	return 0
}

func cmpIntDesc(a, b int) int {
	return cmpIntAsc(b, a)
}

func cmpInt64Asc(a, b int64) int {
	if a < b {
		return -1
	}
	if a > b {
		return 1
	}
	return 0
}

func cmpInt64Desc(a, b int64) int {
	return cmpInt64Asc(b, a)
}

func cmpUint64Desc(a, b uint64) int {
	if a > b {
		return -1
	}
	if a < b {
		return 1
	}
	return 0
}
