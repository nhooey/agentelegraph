package sqlite

import (
	"database/sql"
	"errors"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func decodeMcpSessionEpoch(raw int64) uint64 {
	if raw < int64(core.DefaultSessionEpoch) {
		return core.DefaultSessionEpoch
	}
	return uint64(raw)
}

func (s *SqliteStore) LoadMcpSession(mcpSessionID string) (*storage.StoredMcpSession, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var (
		id             string
		initParamsJSON string
		boundID        sql.NullString
		sessionEpoch   int64
		updatedAtMs    int64
	)
	err := s.db.QueryRow(
		`SELECT mcp_session_id, initialize_params_json, bound_session_id, session_epoch, updated_at_ms
		 FROM mcp_sessions
		 WHERE mcp_session_id = ?`,
		mcpSessionID,
	).Scan(&id, &initParamsJSON, &boundID, &sessionEpoch, &updatedAtMs)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}

	var boundPtr *core.SessionId
	if boundID.Valid {
		parsed, err := core.ParseSessionId(boundID.String)
		if err != nil {
			return nil, storage.NewDomainError(err)
		}
		boundPtr = &parsed
	}
	updatedAt, err := core.NewTimestampMs(updatedAtMs)
	if err != nil {
		return nil, storage.NewDomainError(err)
	}
	return &storage.StoredMcpSession{
		McpSessionID:         id,
		InitializeParamsJSON: initParamsJSON,
		BoundSessionID:       boundPtr,
		SessionEpoch:         decodeMcpSessionEpoch(sessionEpoch),
		UpdatedAtMs:          updatedAt,
	}, nil
}

func (s *SqliteStore) SaveMcpSession(session storage.StoredMcpSession) error {
	s.mu.Lock()
	defer s.mu.Unlock()

	var boundArg any
	if session.BoundSessionID != nil {
		boundArg = session.BoundSessionID.String()
	}
	if _, err := s.db.Exec(
		`INSERT INTO mcp_sessions (
			mcp_session_id,
			initialize_params_json,
			bound_session_id,
			session_epoch,
			updated_at_ms
		 )
		 VALUES (?, ?, ?, ?, ?)
		 ON CONFLICT(mcp_session_id) DO UPDATE SET
			initialize_params_json = excluded.initialize_params_json,
			bound_session_id = COALESCE(excluded.bound_session_id, mcp_sessions.bound_session_id),
			session_epoch = CASE
				WHEN excluded.bound_session_id IS NOT NULL THEN excluded.session_epoch
				ELSE mcp_sessions.session_epoch
			END,
			updated_at_ms = excluded.updated_at_ms`,
		session.McpSessionID,
		session.InitializeParamsJSON,
		boundArg,
		encodeSessionEpoch(session.SessionEpoch),
		session.UpdatedAtMs.Int64(),
	); err != nil {
		return storage.NewSqliteError(err)
	}

	_, err := s.pruneDetachedMcpSessionsLocked(
		session.UpdatedAtMs,
		storage.DefaultDetachedMcpSessionTTLSeconds,
		storage.DefaultMaxDetachedMcpSessions,
	)
	return err
}

func (s *SqliteStore) BindMcpSession(
	mcpSessionID string,
	boundSessionID core.SessionId,
	sessionEpoch uint64,
	updatedAtMs core.TimestampMs,
) error {
	s.mu.Lock()
	defer s.mu.Unlock()

	if _, err := s.db.Exec(
		`UPDATE mcp_sessions
		 SET bound_session_id = ?, session_epoch = ?, updated_at_ms = ?
		 WHERE mcp_session_id = ?`,
		boundSessionID.String(),
		encodeSessionEpoch(sessionEpoch),
		updatedAtMs.Int64(),
		mcpSessionID,
	); err != nil {
		return storage.NewSqliteError(err)
	}
	return nil
}

func (s *SqliteStore) DeleteMcpSession(mcpSessionID string) error {
	s.mu.Lock()
	defer s.mu.Unlock()

	if _, err := s.db.Exec(
		"DELETE FROM mcp_sessions WHERE mcp_session_id = ?",
		mcpSessionID,
	); err != nil {
		return storage.NewSqliteError(err)
	}
	return nil
}

func (s *SqliteStore) CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var count int64
	if err := s.db.QueryRow(
		"SELECT COUNT(*) FROM mcp_sessions WHERE bound_session_id = ? AND session_epoch = ?",
		sessionID.String(),
		encodeSessionEpoch(sessionEpoch),
	).Scan(&count); err != nil {
		return 0, storage.NewSqliteError(err)
	}
	return int(max(count, 0)), nil
}

func (s *SqliteStore) PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.pruneDetachedMcpSessionsLocked(now, ttlSeconds, maxDetached)
}

func (s *SqliteStore) pruneDetachedMcpSessionsLocked(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	cutoff := now.SaturatingSubSecs(ttlSeconds).Int64()
	if maxDetached < 0 {
		maxDetached = 0
	}

	tx, err := s.beginImmediate()
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	resExpired, err := tx.Exec(
		`DELETE FROM mcp_sessions
		 WHERE updated_at_ms < ?
		   AND (
		       bound_session_id IS NULL
		       OR NOT EXISTS (
		           SELECT 1 FROM sessions s
		           WHERE s.session_id = mcp_sessions.bound_session_id
		             AND s.session_epoch = mcp_sessions.session_epoch
		             AND s.exited_at_ms IS NULL
		       )
		   )`,
		cutoff,
	)
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	expired, err := resExpired.RowsAffected()
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}

	resCapped, err := tx.Exec(
		`DELETE FROM mcp_sessions
		 WHERE mcp_session_id IN (
		     SELECT m.mcp_session_id
		     FROM mcp_sessions m
		     WHERE (
		         m.bound_session_id IS NULL
		         OR NOT EXISTS (
		             SELECT 1 FROM sessions s
		             WHERE s.session_id = m.bound_session_id
		               AND s.session_epoch = m.session_epoch
		               AND s.exited_at_ms IS NULL
		         )
		     )
		     ORDER BY m.updated_at_ms DESC, m.mcp_session_id DESC
		     LIMIT -1 OFFSET ?
		 )`,
		int64(maxDetached),
	)
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	capped, err := resCapped.RowsAffected()
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}

	if err := tx.Commit(); err != nil {
		return 0, storage.NewSqliteError(err)
	}
	return int(expired + capped), nil
}
