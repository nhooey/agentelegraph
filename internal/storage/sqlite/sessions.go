package sqlite

import (
	"database/sql"
	"encoding/json"
	"errors"
	"math"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const pruneInChunkSize = 500

type queryRower interface {
	QueryRow(query string, args ...any) *sql.Row
}

type rawSessionRow struct {
	sessionID       string
	vendor          string
	workspace       string
	description     sql.NullString
	supportsChannel int64
	mode            string
	registeredAt    int64
	lastSeenAt      int64
	conversationID  sql.NullString
	metadataJSON    string
	exitedAt        sql.NullInt64
	sessionEpoch    int64
}

func decodeSessionEpoch(raw int64) uint64 {
	if raw < 0 {
		return 0
	}
	return uint64(raw)
}

func encodeSessionEpoch(epoch uint64) int64 {
	if epoch > math.MaxInt64 {
		return math.MaxInt64
	}
	return int64(epoch)
}

func decodeSessionRecord(raw rawSessionRow) (core.SessionRecord, error) {
	metadata := map[string]string{}
	if err := json.Unmarshal([]byte(raw.metadataJSON), &metadata); err != nil {
		return core.SessionRecord{}, storage.NewSerializationError(err)
	}
	sid, err := core.ParseSessionId(raw.sessionID)
	if err != nil {
		return core.SessionRecord{}, storage.NewDomainError(err)
	}
	vendor, err := core.ParseClientVendor(raw.vendor)
	if err != nil {
		return core.SessionRecord{}, storage.NewDomainError(err)
	}
	mode, err := core.ParseRegisterMode(raw.mode)
	if err != nil {
		return core.SessionRecord{}, storage.NewDomainError(err)
	}
	regAt, err := core.NewTimestampMs(raw.registeredAt)
	if err != nil {
		return core.SessionRecord{}, storage.NewDomainError(err)
	}
	lastSeenAt, err := core.NewTimestampMs(raw.lastSeenAt)
	if err != nil {
		return core.SessionRecord{}, storage.NewDomainError(err)
	}
	var exitedAt *core.TimestampMs
	if raw.exitedAt.Valid {
		ts, err := core.NewTimestampMs(raw.exitedAt.Int64)
		if err != nil {
			return core.SessionRecord{}, storage.NewDomainError(err)
		}
		exitedAt = &ts
	}
	return core.SessionRecord{
		SessionID:             sid,
		Vendor:                vendor,
		Workspace:             raw.workspace,
		Description:           nullStringPtr(raw.description),
		ConversationID:        nullStringPtr(raw.conversationID),
		Metadata:              metadata,
		SupportsClaudeChannel: raw.supportsChannel != 0,
		Mode:                  mode,
		RegisteredAt:          regAt,
		LastSeenAt:            lastSeenAt,
		ExitedAt:              exitedAt,
		SessionEpoch:          decodeSessionEpoch(raw.sessionEpoch),
	}, nil
}

func getSessionInQueryRower(q queryRower, sessionID core.SessionId) (*core.SessionRecord, error) {
	var raw rawSessionRow
	err := q.QueryRow(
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
		 FROM sessions
		 WHERE session_id = ?`,
		sessionID.String(),
	).Scan(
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
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	rec, err := decodeSessionRecord(raw)
	if err != nil {
		return nil, err
	}
	return &rec, nil
}

func (s *SqliteStore) ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	cutoff := now.SaturatingSubSecs(ttlSeconds).Int64()
	rows, err := s.db.Query(
		`SELECT
			s.session_id,
			s.vendor,
			s.workspace,
			s.description,
			s.supports_claude_channel,
			s.mode,
			s.registered_at_ms,
			s.last_seen_at_ms,
			s.conversation_id,
			s.metadata_json,
			(
				SELECT COUNT(*)
				FROM messages m
				WHERE m.to_session = s.session_id
				  AND m.delivery_state = 'pending'
			) AS unread_count
		 FROM sessions s
		 WHERE s.exited_at_ms IS NULL
		   AND s.last_seen_at_ms >= ?
		 ORDER BY s.session_id ASC`,
		cutoff,
	)
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	summaries := []core.PeerSummary{}
	for rows.Next() {
		var raw rawSessionRow
		var unreadCount int64
		raw.sessionEpoch = int64(core.DefaultSessionEpoch)
		if err := rows.Scan(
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
			&unreadCount,
		); err != nil {
			return nil, storage.NewSqliteError(err)
		}
		rec, err := decodeSessionRecord(raw)
		if err != nil {
			return nil, err
		}
		summaries = append(summaries, core.PeerSummary{
			SessionID:             rec.SessionID,
			Vendor:                rec.Vendor,
			Workspace:             rec.Workspace,
			Description:           rec.Description,
			ConversationID:        rec.ConversationID,
			Metadata:              rec.Metadata,
			SupportsClaudeChannel: rec.SupportsClaudeChannel,
			Mode:                  rec.Mode,
			RegisteredAt:          rec.RegisteredAt,
			LastSeenAt:            rec.LastSeenAt,
			UnreadCount:           int(max(unreadCount, 0)),
		})
	}
	if err := rows.Err(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return summaries, nil
}

func (s *SqliteStore) GetSession(sessionID core.SessionId) (*core.SessionRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return getSessionInQueryRower(s.db, sessionID)
}

func (s *SqliteStore) VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var stored sql.NullString
	err := s.db.QueryRow(
		"SELECT session_secret FROM sessions WHERE session_id = ?",
		sessionID.String(),
	).Scan(&stored)
	if errors.Is(err, sql.ErrNoRows) || !stored.Valid {
		return false, nil
	}
	if err != nil {
		return false, storage.NewSqliteError(err)
	}
	parsed, err := core.ParseSessionSecret(stored.String)
	if err != nil {
		return false, storage.NewDomainError(err)
	}
	return parsed.ConstantTimeEqual(secret), nil
}

func (s *SqliteStore) Register(input core.RegisterInput) (storage.StoredRegistration, error) {
	vendor, err := core.ParseClientVendor(input.Vendor.String())
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	workspace, err := core.ParseWorkspace(input.Workspace)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	description := core.NormalizeOptionalText(input.Description)
	incomingConvID, err := core.ValidateConversationId(input.ConversationID)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	incomingMetadata, err := core.ValidateSessionMetadata(input.Metadata)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	mode := input.Mode
	if mode == "" {
		mode = core.RegisterModeListen
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.StoredRegistration{}, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	var (
		regMs           int64
		lastSeenMs      int64
		exitedMs        sql.NullInt64
		rawSecret       sql.NullString
		existingConvID  sql.NullString
		rawMetadataJSON string
		rawEpoch        int64
	)
	err = tx.QueryRow(
		`SELECT registered_at_ms, last_seen_at_ms, exited_at_ms, session_secret, conversation_id, metadata_json, session_epoch
		 FROM sessions
		 WHERE session_id = ?`,
		input.SessionID.String(),
	).Scan(&regMs, &lastSeenMs, &exitedMs, &rawSecret, &existingConvID, &rawMetadataJSON, &rawEpoch)

	var existing core.ExistingSession
	var existingMeta map[string]string
	if err == nil {
		regAt, err := core.NewTimestampMs(regMs)
		if err != nil {
			return storage.StoredRegistration{}, storage.NewDomainError(err)
		}
		lastSeenAt, err := core.NewTimestampMs(lastSeenMs)
		if err != nil {
			return storage.StoredRegistration{}, storage.NewDomainError(err)
		}
		var exitedAt *core.TimestampMs
		if exitedMs.Valid {
			ts, err := core.NewTimestampMs(exitedMs.Int64)
			if err != nil {
				return storage.StoredRegistration{}, storage.NewDomainError(err)
			}
			exitedAt = &ts
		}
		var secretPtr *core.SessionSecret
		if rawSecret.Valid {
			parsed, err := core.ParseSessionSecret(rawSecret.String)
			if err != nil {
				return storage.StoredRegistration{}, storage.NewDomainError(err)
			}
			secretPtr = &parsed
		}
		existingMeta = map[string]string{}
		if err := json.Unmarshal([]byte(rawMetadataJSON), &existingMeta); err != nil {
			return storage.StoredRegistration{}, storage.NewSerializationError(err)
		}
		existing = core.ExistingSession{
			Present:      true,
			RegisteredAt: regAt,
			LastSeenAt:   lastSeenAt,
			ExitedAt:     exitedAt,
			Secret:       secretPtr,
			SessionEpoch: decodeSessionEpoch(rawEpoch),
		}
	} else if !errors.Is(err, sql.ErrNoRows) {
		return storage.StoredRegistration{}, storage.NewSqliteError(err)
	}

	resolution, err := core.ResolveRegistration(existing, input)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	convID, metadata, err := core.ResolveSessionAttributes(
		resolution.Created,
		nullStringPtr(existingConvID),
		existingMeta,
		incomingConvID,
		incomingMetadata,
	)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	metadataBytes, err := json.Marshal(metadata)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewSerializationError(err)
	}

	if _, err := tx.Exec(
		`INSERT INTO sessions (
			session_id,
			vendor,
			workspace,
			description,
			conversation_id,
			metadata_json,
			supports_claude_channel,
			mode,
			registered_at_ms,
			last_seen_at_ms,
			exited_at_ms,
			session_secret,
			session_epoch
		 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)
		 ON CONFLICT(session_id) DO UPDATE SET
			vendor = excluded.vendor,
			workspace = excluded.workspace,
			description = excluded.description,
			conversation_id = excluded.conversation_id,
			metadata_json = excluded.metadata_json,
			supports_claude_channel = excluded.supports_claude_channel,
			mode = excluded.mode,
			registered_at_ms = excluded.registered_at_ms,
			last_seen_at_ms = excluded.last_seen_at_ms,
			exited_at_ms = NULL,
			session_secret = excluded.session_secret,
			session_epoch = excluded.session_epoch`,
		input.SessionID.String(),
		vendor.String(),
		workspace.String(),
		strPtrArg(description),
		strPtrArg(convID),
		string(metadataBytes),
		boolToInt64(input.SupportsClaudeChannel),
		string(mode),
		resolution.RegisteredAt.Int64(),
		input.Now.Int64(),
		resolution.SessionSecret.Expose(),
		encodeSessionEpoch(resolution.SessionEpoch),
	); err != nil {
		return storage.StoredRegistration{}, storage.NewSqliteError(err)
	}

	if resolution.Created || resolution.SupersededExisting {
		if _, err := tx.Exec(
			"DELETE FROM mcp_sessions WHERE bound_session_id = ?",
			input.SessionID.String(),
		); err != nil {
			return storage.StoredRegistration{}, storage.NewSqliteError(err)
		}
	}

	if err := tx.Commit(); err != nil {
		return storage.StoredRegistration{}, storage.NewSqliteError(err)
	}

	if input.StaticIdentity != nil {
		s.protectedSessions[input.SessionID] = struct{}{}
	}

	return storage.StoredRegistration{
		Session: core.SessionRecord{
			SessionID:             input.SessionID,
			Vendor:                vendor,
			Workspace:             workspace.String(),
			Description:           description,
			ConversationID:        convID,
			Metadata:              metadata,
			SupportsClaudeChannel: input.SupportsClaudeChannel,
			Mode:                  mode,
			RegisteredAt:          resolution.RegisteredAt,
			LastSeenAt:            input.Now,
			ExitedAt:              nil,
			SessionEpoch:          resolution.SessionEpoch,
		},
		SessionSecret:      resolution.SessionSecret,
		Created:            resolution.Created,
		SupersededExisting: resolution.SupersededExisting,
	}, nil
}

func (s *SqliteStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	res, err := s.db.Exec(
		"UPDATE sessions SET exited_at_ms = ? WHERE session_id = ?",
		exitedAt.Int64(),
		sessionID.String(),
	)
	if err != nil {
		return false, storage.NewSqliteError(err)
	}
	affected, err := res.RowsAffected()
	if err != nil {
		return false, storage.NewSqliteError(err)
	}
	return affected > 0, nil
}

func (s *SqliteStore) PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	cutoff := now.SaturatingSubSecs(ttlSeconds).Int64()

	tx, err := s.beginImmediate()
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	defer func() { _ = tx.Rollback() }()

	rows, err := tx.Query(
		"SELECT session_id FROM sessions WHERE last_seen_at_ms < ? AND vendor != 'static'",
		cutoff,
	)
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	expiredIDs := []string{}
	for rows.Next() {
		var rawID string
		if err := rows.Scan(&rawID); err != nil {
			_ = rows.Close()
			return 0, storage.NewSqliteError(err)
		}
		sid, parseErr := core.ParseSessionId(rawID)
		if parseErr == nil {
			if _, protected := s.protectedSessions[sid]; protected {
				continue
			}
		}
		expiredIDs = append(expiredIDs, rawID)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return 0, storage.NewSqliteError(err)
	}
	_ = rows.Close()

	if len(expiredIDs) == 0 {
		if err := tx.Commit(); err != nil {
			return 0, storage.NewSqliteError(err)
		}
		return 0, nil
	}

	removed := 0
	for start := 0; start < len(expiredIDs); start += pruneInChunkSize {
		end := min(start+pruneInChunkSize, len(expiredIDs))
		chunk := expiredIDs[start:end]
		placeholders := makePlaceholders(len(chunk))
		args := make([]any, len(chunk))
		for i, id := range chunk {
			args[i] = id
		}

		if _, err := tx.Exec(
			"DELETE FROM messages WHERE to_session IN ("+placeholders+")",
			args...,
		); err != nil {
			return 0, storage.NewSqliteError(err)
		}

		res, err := tx.Exec(
			"DELETE FROM sessions WHERE session_id IN ("+placeholders+")",
			args...,
		)
		if err != nil {
			return 0, storage.NewSqliteError(err)
		}
		n, err := res.RowsAffected()
		if err != nil {
			return 0, storage.NewSqliteError(err)
		}
		removed += int(n)
	}

	if err := tx.Commit(); err != nil {
		return 0, storage.NewSqliteError(err)
	}
	return removed, nil
}

func touchSessionActivityTx(tx *sql.Tx, sessionID core.SessionId, now core.TimestampMs) error {
	if _, err := tx.Exec(
		`UPDATE sessions
		 SET last_seen_at_ms = MAX(last_seen_at_ms, ?),
		     exited_at_ms = NULL
		 WHERE session_id = ?
		   AND (last_seen_at_ms < ? OR exited_at_ms IS NOT NULL)`,
		now.Int64(),
		sessionID.String(),
		now.Int64(),
	); err != nil {
		return storage.NewSqliteError(err)
	}
	return nil
}

func nullStringPtr(ns sql.NullString) *string {
	if !ns.Valid {
		return nil
	}
	v := ns.String
	return &v
}

func strPtrArg(p *string) any {
	if p == nil {
		return nil
	}
	return *p
}

func boolToInt64(v bool) int64 {
	if v {
		return 1
	}
	return 0
}

func makePlaceholders(n int) string {
	if n <= 0 {
		return ""
	}
	return strings.Repeat("?,", n-1) + "?"
}
