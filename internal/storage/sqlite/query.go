package sqlite

import (
	"database/sql"
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	sqlPendingInboundCount = `SELECT COUNT(*)
FROM messages
WHERE delivery_state = 'pending'
  AND to_session = ?`
)

func buildOutboundCountQuery(req query.CallerAwarenessRequest, state core.DeliveryState) (string, []any) {
	if req.MinAgeSeconds > 0 {
		return `SELECT COUNT(*)
FROM messages
WHERE delivery_state = ?
  AND from_session = ?
  AND created_at_ms <= ?`, []any{
			string(state),
			req.SessionID.String(),
			query.AgeCutoffMs(req.Now, req.MinAgeSeconds),
		}
	}
	return `SELECT COUNT(*)
FROM messages
WHERE delivery_state = ?
  AND from_session = ?`, []any{
		string(state),
		req.SessionID.String(),
	}
}

func buildOutboundRowsQuery(req query.CallerAwarenessRequest, state core.DeliveryState) (string, []any) {
	dir := "ASC"
	if req.Order == query.CallerAwarenessNewestFirst {
		dir = "DESC"
	}
	var sb strings.Builder
	sb.WriteString(`SELECT
		m.id,
		m.to_session,
		m.thread_id,
		m.delivery_state,
		m.created_at_ms,
		m.unread_alert_at_ms,
		m.unread_alert_sent_at_ms,
		m.unread_surfaced_at_ms,
		r.last_seen_at_ms,
		r.exited_at_ms
	FROM messages m
	LEFT JOIN sessions r ON r.session_id = m.to_session
	WHERE m.delivery_state = ?
	  AND m.from_session = ?`)
	args := []any{string(state), req.SessionID.String()}
	if req.MinAgeSeconds > 0 {
		sb.WriteString(" AND m.created_at_ms <= ?")
		args = append(args, query.AgeCutoffMs(req.Now, req.MinAgeSeconds))
	}
	sb.WriteString(" ORDER BY m.created_at_ms ")
	sb.WriteString(dir)
	sb.WriteString(", m.id ")
	sb.WriteString(dir)
	sb.WriteString(" LIMIT ?")
	args = append(args, int64(req.MaxItems))
	return sb.String(), args
}

func (s *SqliteStore) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var pendingInboundCount int64
	if err := s.db.QueryRow(sqlPendingInboundCount, req.SessionID.String()).Scan(&pendingInboundCount); err != nil {
		return query.RawCallerAwareness{}, storage.NewSqliteError(err)
	}

	if req.MaxItems <= 0 {
		return query.RawCallerAwareness{
			PendingOutbound:      []query.RawPendingOutbound{},
			PendingOutboundTotal: 0,
			PendingInboundCount:  int(max(pendingInboundCount, 0)),
		}, nil
	}

	pendingCountSQL, pendingCountArgs := buildOutboundCountQuery(req, core.DeliveryStatePending)
	var pendingTotal int64
	if err := s.db.QueryRow(pendingCountSQL, pendingCountArgs...).Scan(&pendingTotal); err != nil {
		return query.RawCallerAwareness{}, storage.NewSqliteError(err)
	}

	queuedCountSQL, queuedCountArgs := buildOutboundCountQuery(req, core.DeliveryStateQueuedForPeer)
	var queuedTotal int64
	if err := s.db.QueryRow(queuedCountSQL, queuedCountArgs...).Scan(&queuedTotal); err != nil {
		return query.RawCallerAwareness{}, storage.NewSqliteError(err)
	}

	items := make([]query.RawPendingOutbound, 0)
	if pendingTotal > 0 {
		fetched, err := s.fetchOutboundAwarenessRowsLocked(req, core.DeliveryStatePending)
		if err != nil {
			return query.RawCallerAwareness{}, err
		}
		items = append(items, fetched...)
	}
	if queuedTotal > 0 {
		fetched, err := s.fetchOutboundAwarenessRowsLocked(req, core.DeliveryStateQueuedForPeer)
		if err != nil {
			return query.RawCallerAwareness{}, err
		}
		items = append(items, fetched...)
	}

	if pendingTotal > 0 && queuedTotal > 0 {
		if req.Order == query.CallerAwarenessNewestFirst {
			slices.SortFunc(items, func(a, b query.RawPendingOutbound) int {
				if a.CreatedAt.Int64() > b.CreatedAt.Int64() {
					return -1
				}
				if a.CreatedAt.Int64() < b.CreatedAt.Int64() {
					return 1
				}
				if a.MessageID.Int64() > b.MessageID.Int64() {
					return -1
				}
				if a.MessageID.Int64() < b.MessageID.Int64() {
					return 1
				}
				return 0
			})
		} else {
			slices.SortFunc(items, func(a, b query.RawPendingOutbound) int {
				if a.CreatedAt.Int64() < b.CreatedAt.Int64() {
					return -1
				}
				if a.CreatedAt.Int64() > b.CreatedAt.Int64() {
					return 1
				}
				if a.MessageID.Int64() < b.MessageID.Int64() {
					return -1
				}
				if a.MessageID.Int64() > b.MessageID.Int64() {
					return 1
				}
				return 0
			})
		}
		if len(items) > req.MaxItems {
			items = items[:req.MaxItems]
		}
	}

	return query.RawCallerAwareness{
		PendingOutbound:      items,
		PendingOutboundTotal: int(max(pendingTotal+queuedTotal, 0)),
		PendingInboundCount:  int(max(pendingInboundCount, 0)),
	}, nil
}

func (s *SqliteStore) fetchOutboundAwarenessRowsLocked(req query.CallerAwarenessRequest, state core.DeliveryState) ([]query.RawPendingOutbound, error) {
	rowsSQL, args := buildOutboundRowsQuery(req, state)
	rows, err := s.db.Query(rowsSQL, args...)
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	items := make([]query.RawPendingOutbound, 0)
	for rows.Next() {
		var (
			rawID           int64
			rawTo           string
			threadID        sql.NullString
			rawState        string
			createdAtMs     int64
			unreadAlertAt   sql.NullInt64
			unreadAlertSent sql.NullInt64
			unreadSurfaced  sql.NullInt64
			recLastSeen     sql.NullInt64
			recExited       sql.NullInt64
		)
		if err := rows.Scan(
			&rawID,
			&rawTo,
			&threadID,
			&rawState,
			&createdAtMs,
			&unreadAlertAt,
			&unreadAlertSent,
			&unreadSurfaced,
			&recLastSeen,
			&recExited,
		); err != nil {
			return nil, storage.NewSqliteError(err)
		}
		msgID, err := core.NewMessageId(rawID)
		if err != nil {
			return nil, storage.NewDomainError(err)
		}
		toSession, err := core.ParseSessionId(rawTo)
		if err != nil {
			return nil, storage.NewDomainError(err)
		}
		deliveryState, err := core.ParseDeliveryState(rawState)
		if err != nil {
			return nil, storage.NewDomainError(err)
		}
		createdAt, err := core.NewTimestampMs(createdAtMs)
		if err != nil {
			return nil, storage.NewDomainError(err)
		}
		alertAt, err := decodeNullTimestamp(unreadAlertAt)
		if err != nil {
			return nil, err
		}
		alertSent, err := decodeNullTimestamp(unreadAlertSent)
		if err != nil {
			return nil, err
		}
		surfaced, err := decodeNullTimestamp(unreadSurfaced)
		if err != nil {
			return nil, err
		}
		lastSeen, err := decodeNullTimestamp(recLastSeen)
		if err != nil {
			return nil, err
		}
		exited, err := decodeNullTimestamp(recExited)
		if err != nil {
			return nil, err
		}

		var recipientStatus *core.RecipientStatus
		if !query.IsRemoteRecipientSession(toSession, deliveryState, recLastSeen.Valid) {
			st := alerts.ClassifyStoredRecipientStatus(lastSeen, exited, req.Now, req.SessionTTLSeconds)
			recipientStatus = &st
		}
		items = append(items, query.RawPendingOutbound{
			MessageID:        msgID,
			ToSession:        toSession,
			ThreadID:         nullStringPtr(threadID),
			DeliveryState:    deliveryState,
			CreatedAt:        createdAt,
			AgeSeconds:       core.ElapsedMsSince(req.Now, createdAt) / 1_000,
			RecipientStatus:  recipientStatus,
			UnreadAlertAt:    alertAt,
			UnreadAlertSent:  alertSent,
			UnreadSurfacedAt: surfaced,
		})
	}
	if err := rows.Err(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return items, nil
}

// Query executes a strictly read-only uniform query against SQLite, pushing selective
// indexed predicates down into SQL and projecting through the canonical pure query engine
// for exact parity with InMemoryStore.
func (s *SqliteStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	if err := q.Validate(); err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	snapshot, err := s.loadQuerySnapshotLocked(q)
	if err != nil {
		return query.QueryResponse{}, err
	}
	resp, err := query.Evaluate(snapshot, q, ctx)
	if err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}
	return resp, nil
}

func (s *SqliteStore) loadQuerySnapshotLocked(q query.Query) (core.BrokerState, error) {
	state := core.NewBrokerState()

	sessionRows, err := s.db.Query(
		`SELECT
			session_id,
			vendor,
			workspace,
			description,
			supports_claude_channel,
			mode,
			registered_at_ms,
			last_seen_at_ms,
			conversation_id,
			metadata_json,
			exited_at_ms,
			session_epoch
		 FROM sessions`,
	)
	if err != nil {
		return core.BrokerState{}, storage.NewSqliteError(err)
	}
	for sessionRows.Next() {
		var raw rawSessionRow
		if err := sessionRows.Scan(
			&raw.sessionID,
			&raw.vendor,
			&raw.workspace,
			&raw.description,
			&raw.supportsChannel,
			&raw.mode,
			&raw.registeredAt,
			&raw.lastSeenAt,
			&raw.conversationID,
			&raw.metadataJSON,
			&raw.exitedAt,
			&raw.sessionEpoch,
		); err != nil {
			_ = sessionRows.Close()
			return core.BrokerState{}, storage.NewSqliteError(err)
		}
		rec, err := decodeSessionRecord(raw)
		if err != nil {
			_ = sessionRows.Close()
			return core.BrokerState{}, err
		}
		state.Sessions[rec.SessionID] = rec
	}
	if err := sessionRows.Err(); err != nil {
		_ = sessionRows.Close()
		return core.BrokerState{}, storage.NewSqliteError(err)
	}
	_ = sessionRows.Close()

	// For summary(counts_by_vendor), no messages are needed.
	if q.EffectiveView() == query.QueryViewSummary && q.EffectiveGroupBy() == query.SummaryGroupCountsByVendor {
		return state, nil
	}

	msgSQL, msgArgs := buildFilteredMessagesSnapshotSQL(q)
	msgRows, err := s.db.Query(msgSQL, msgArgs...)
	if err != nil {
		return core.BrokerState{}, storage.NewSqliteError(err)
	}
	defer func() { _ = msgRows.Close() }()

	records, err := scanMessageRows(msgRows)
	if err != nil {
		return core.BrokerState{}, err
	}
	for _, rec := range records {
		state.Messages[rec.ID] = rec
		if rec.ID.Int64() >= state.NextMessageID {
			state.NextMessageID = rec.ID.Int64() + 1
		}
	}
	return state, nil
}

func buildFilteredMessagesSnapshotSQL(q query.Query) (string, []any) {
	if q.EffectiveView() == query.QueryViewSessions {
		return "SELECT " + msgCols + " FROM messages WHERE delivery_state = 'pending'", nil
	}

	where := make([]string, 0, 6)
	args := make([]any, 0, 8)
	if q.Messages != nil {
		f := q.Messages
		if f.SinceID != nil {
			where = append(where, "id > ?")
			args = append(args, f.SinceID.Int64())
		}
		if len(f.State) > 0 {
			where = append(where, "delivery_state IN ("+makePlaceholders(len(f.State))+")")
			for _, st := range f.State {
				args = append(args, string(st))
			}
		}
		if f.FromSession != nil && !hasGlobMeta(*f.FromSession) {
			where = append(where, "from_session = ?")
			args = append(args, *f.FromSession)
		}
		if f.ToSession != nil && !hasGlobMeta(*f.ToSession) {
			where = append(where, "to_session = ?")
			args = append(args, *f.ToSession)
		}
		if f.CreatedAfterMs != nil {
			where = append(where, "created_at_ms >= ?")
			args = append(args, f.CreatedAfterMs.Int64())
		}
		if f.CreatedBeforeMs != nil {
			where = append(where, "created_at_ms <= ?")
			args = append(args, f.CreatedBeforeMs.Int64())
		}
	}

	if len(where) == 0 {
		return "SELECT " + msgCols + " FROM messages", nil
	}
	return "SELECT " + msgCols + " FROM messages WHERE " + strings.Join(where, " AND "), args
}

func hasGlobMeta(pattern string) bool {
	return strings.ContainsAny(pattern, "*?[{\\")
}
