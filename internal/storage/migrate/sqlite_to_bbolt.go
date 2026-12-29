// Package migrate provides one-time read-only extraction from legacy SQLite broker
// databases (schema versions 0001-0017) into atomic, verified bbolt active stores.
package migrate

import (
	"crypto/sha256"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"time"

	bolt "go.etcd.io/bbolt"
	_ "modernc.org/sqlite"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

// LatestSchemaVersion is the highest legacy SQLite schema version supported by the importer.
const LatestSchemaVersion int64 = 17

const (
	sqliteDriverName           = "sqlite"
	defaultSqliteBusyTimeoutMs = 5000
	defaultBboltVerifyTimeout  = 5 * time.Second
	supportedMinSchemaVersion  = 0
	supportedMaxSchemaVersion  = LatestSchemaVersion
)

// ErrDestinationExists is returned when the target bbolt file already exists and Force is false.
var ErrDestinationExists = errors.New("destination bbolt database already exists; pass --force to overwrite")

// Options configures a one-time SQLite-to-bbolt migration.
type Options struct {
	// SourcePath is the path to the source broker.sqlite3 file (opened read-only).
	SourcePath string
	// DestinationPath is the path to the destination broker.bbolt file.
	DestinationPath string
	// Force allows overwriting an existing destination bbolt file.
	Force bool

	// beforeRenameHook is an optional test-only hook invoked after verification and fsync
	// immediately before the atomic rename into DestinationPath.
	beforeRenameHook func(tmpPath string) error
}

// Summary reports the verified counts and metadata of a completed migration.
type Summary struct {
	SourcePath        string `json:"source_path"`
	DestinationPath   string `json:"destination_path"`
	SchemaVersion     int64  `json:"schema_version"`
	Sessions          int    `json:"sessions"`
	SessionSecrets    int    `json:"session_secrets"`
	Messages          int    `json:"messages"`
	FederatedMessages int    `json:"federated_messages"`
	McpSessions       int    `json:"mcp_sessions"`
	MaxMessageID      int64  `json:"max_message_id"`
	NextMessageID     int64  `json:"next_message_id"`
}

// AutoMigrateResult describes the outcome of AutoMigrateIfNeeded.
type AutoMigrateResult struct {
	Migrated bool
	Reason   string
	Summary  *Summary
}

type extractedData struct {
	schemaVersion     int64
	state             core.BrokerState
	mcpSessions       []storage.StoredMcpSession
	maxMessageID      int64
	federatedMessages int
}

// MigrateSqliteToBbolt reads a legacy broker.sqlite3 database read-only (migrations 0001-0017),
// writes all state into a 0o600 temporary bbolt file in the destination directory, verifies
// post-write parity by reopening the temporary file, fsyncs it, and atomically renames it to
// DestinationPath while leaving SourcePath untouched.
func MigrateSqliteToBbolt(opts Options) (Summary, error) {
	srcPath, err := expandHomePath(opts.SourcePath)
	if err != nil {
		return Summary{}, err
	}
	dstPath, err := expandHomePath(opts.DestinationPath)
	if err != nil {
		return Summary{}, err
	}
	if strings.TrimSpace(srcPath) == "" {
		return Summary{}, storage.NewIoError(srcPath, errors.New("source sqlite path must not be empty"))
	}
	if strings.TrimSpace(dstPath) == "" {
		return Summary{}, storage.NewIoError(dstPath, errors.New("destination bbolt path must not be empty"))
	}
	if filepath.Clean(srcPath) == filepath.Clean(dstPath) {
		return Summary{}, storage.NewIoError(dstPath, errors.New("source sqlite path and destination bbolt path must differ"))
	}

	srcInfo, err := os.Stat(srcPath)
	if err != nil {
		return Summary{}, storage.NewIoError(srcPath, err)
	}
	if srcInfo.IsDir() {
		return Summary{}, storage.NewIoError(srcPath, errors.New("source sqlite path is a directory"))
	}

	if dstInfo, statErr := os.Stat(dstPath); statErr == nil {
		if dstInfo.IsDir() {
			return Summary{}, storage.NewIoError(dstPath, errors.New("destination bbolt path is a directory"))
		}
		if !opts.Force {
			return Summary{}, fmt.Errorf("%w: %s", ErrDestinationExists, dstPath)
		}
	} else if !errors.Is(statErr, os.ErrNotExist) {
		return Summary{}, storage.NewIoError(dstPath, statErr)
	}

	extracted, err := extractFromSqliteReadOnly(srcPath)
	if err != nil {
		return Summary{}, err
	}

	dstDir := filepath.Dir(dstPath)
	if dstDir != "" && dstDir != "." {
		if err := ensureOwnerOnlyDir(dstDir); err != nil {
			return Summary{}, storage.NewIoError(dstDir, err)
		}
	}

	tmpPath := dstPath + ".tmp"
	if err := os.Remove(tmpPath); err != nil && !errors.Is(err, os.ErrNotExist) {
		return Summary{}, storage.NewIoError(tmpPath, err)
	}
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			_ = os.Remove(tmpPath)
		}
	}()

	if err := writeBboltTemp(tmpPath, extracted); err != nil {
		return Summary{}, err
	}

	if err := verifyBboltParity(tmpPath, extracted); err != nil {
		return Summary{}, err
	}

	if err := restrictFilePermissions(tmpPath); err != nil {
		return Summary{}, err
	}
	if err := fsyncFile(tmpPath); err != nil {
		return Summary{}, storage.NewIoError(tmpPath, err)
	}

	if opts.beforeRenameHook != nil {
		if err := opts.beforeRenameHook(tmpPath); err != nil {
			return Summary{}, err
		}
	}

	if err := os.Rename(tmpPath, dstPath); err != nil {
		return Summary{}, storage.NewIoError(dstPath, err)
	}
	cleanupTmp = false

	_ = fsyncDir(dstDir)

	return Summary{
		SourcePath:        srcPath,
		DestinationPath:   dstPath,
		SchemaVersion:     extracted.schemaVersion,
		Sessions:          len(extracted.state.Sessions),
		SessionSecrets:    len(extracted.state.SessionSecrets),
		Messages:          len(extracted.state.Messages),
		FederatedMessages: extracted.federatedMessages,
		McpSessions:       len(extracted.mcpSessions),
		MaxMessageID:      extracted.maxMessageID,
		NextMessageID:     extracted.state.NextMessageID,
	}, nil
}

// AutoMigrateIfNeeded runs a guarded one-shot SQLite-to-bbolt migration when
// cfg.AutoMigrateSqlite is enabled, the bbolt database does not yet exist, and
// the configured SQLite database exists.
func AutoMigrateIfNeeded(cfg config.StorageConfig) (AutoMigrateResult, error) {
	if !cfg.AutoMigrateSqlite {
		return AutoMigrateResult{
			Migrated: false,
			Reason:   "auto_migrate_sqlite disabled",
		}, nil
	}

	dstPath, err := expandHomePath(cfg.BboltPath)
	if err != nil {
		return AutoMigrateResult{}, err
	}
	srcPath, err := expandHomePath(cfg.DBPath)
	if err != nil {
		return AutoMigrateResult{}, err
	}

	if _, err := os.Stat(dstPath); err == nil {
		return AutoMigrateResult{
			Migrated: false,
			Reason:   "destination bbolt database already exists",
		}, nil
	} else if !errors.Is(err, os.ErrNotExist) {
		return AutoMigrateResult{}, storage.NewIoError(dstPath, err)
	}

	if _, err := os.Stat(srcPath); err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return AutoMigrateResult{
				Migrated: false,
				Reason:   "source sqlite database not found",
			}, nil
		}
		return AutoMigrateResult{}, storage.NewIoError(srcPath, err)
	}

	summary, err := MigrateSqliteToBbolt(Options{
		SourcePath:      srcPath,
		DestinationPath: dstPath,
		Force:           false,
	})
	if err != nil {
		return AutoMigrateResult{}, err
	}
	return AutoMigrateResult{
		Migrated: true,
		Reason:   "migrated sqlite database to bbolt",
		Summary:  &summary,
	}, nil
}

func buildReadOnlySqliteDSN(path string) string {
	replacer := strings.NewReplacer(
		"%", "%25",
		"?", "%3f",
		"#", "%23",
	)
	escaped := replacer.Replace(filepath.ToSlash(path))
	return fmt.Sprintf("file:%s?mode=ro&_pragma=busy_timeout(%d)", escaped, defaultSqliteBusyTimeoutMs)
}

func extractFromSqliteReadOnly(srcPath string) (extractedData, error) {
	dsn := buildReadOnlySqliteDSN(srcPath)
	db, err := sql.Open(sqliteDriverName, dsn)
	if err != nil {
		return extractedData{}, storage.NewSqliteError(err)
	}
	defer func() { _ = db.Close() }()

	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)

	if err := db.Ping(); err != nil {
		return extractedData{}, storage.NewSqliteError(err)
	}

	schemaVersion, err := validateSqliteSchema(db)
	if err != nil {
		return extractedData{}, err
	}

	state := core.NewBrokerState()

	sessionCols, err := tableColumns(db, "sessions")
	if err != nil {
		return extractedData{}, err
	}
	if err := extractSessions(db, sessionCols, &state); err != nil {
		return extractedData{}, err
	}

	messageCols, err := tableColumns(db, "messages")
	if err != nil {
		return extractedData{}, err
	}
	maxMsgID, fedCount, err := extractMessages(db, messageCols, &state)
	if err != nil {
		return extractedData{}, err
	}

	mcpSessions, err := extractMcpSessions(db)
	if err != nil {
		return extractedData{}, err
	}

	seqVal, err := readSqliteMessagesSequence(db)
	if err != nil {
		return extractedData{}, err
	}

	nextID := int64(1)
	if maxMsgID+1 > nextID {
		nextID = maxMsgID + 1
	}
	if seqVal+1 > nextID {
		nextID = seqVal + 1
	}
	state.NextMessageID = nextID

	return extractedData{
		schemaVersion:     schemaVersion,
		state:             state,
		mcpSessions:       mcpSessions,
		maxMessageID:      maxMsgID,
		federatedMessages: fedCount,
	}, nil
}

func validateSqliteSchema(db *sql.DB) (int64, error) {
	var userVersion int64
	if err := db.QueryRow("PRAGMA user_version").Scan(&userVersion); err != nil {
		return 0, storage.NewSqliteError(err)
	}
	if userVersion > supportedMaxSchemaVersion {
		return 0, storage.NewSchemaVersionTooNewError(userVersion, supportedMaxSchemaVersion)
	}
	if userVersion < supportedMinSchemaVersion {
		return 0, storage.NewSqliteError(fmt.Errorf("invalid sqlite user_version %d", userVersion))
	}

	effectiveVersion := userVersion
	hasMigrationsTable, err := tableExists(db, "schema_migrations")
	if err != nil {
		return 0, err
	}
	if hasMigrationsTable {
		var maxApplied sql.NullInt64
		if err := db.QueryRow("SELECT MAX(version) FROM schema_migrations").Scan(&maxApplied); err != nil {
			return 0, storage.NewSqliteError(err)
		}
		if maxApplied.Valid {
			if maxApplied.Int64 > supportedMaxSchemaVersion {
				return 0, storage.NewSchemaVersionTooNewError(maxApplied.Int64, supportedMaxSchemaVersion)
			}
			if maxApplied.Int64 > effectiveVersion {
				effectiveVersion = maxApplied.Int64
			}
		}
	}

	for _, reqTable := range []string{"sessions", "messages"} {
		exists, err := tableExists(db, reqTable)
		if err != nil {
			return 0, err
		}
		if !exists {
			return 0, storage.NewSqliteError(fmt.Errorf("incompatible sqlite database: required table %q is missing", reqTable))
		}
	}

	return effectiveVersion, nil
}

func tableExists(db *sql.DB, tableName string) (bool, error) {
	var found int
	err := db.QueryRow(
		"SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
		tableName,
	).Scan(&found)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, storage.NewSqliteError(err)
	}
	return found == 1, nil
}

func tableColumns(db *sql.DB, tableName string) (map[string]struct{}, error) {
	rows, err := db.Query("PRAGMA table_info(" + tableName + ")")
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	cols := map[string]struct{}{}
	for rows.Next() {
		var (
			cid       int
			name      string
			colType   string
			notNull   int
			dfltValue sql.NullString
			pk        int
		)
		if err := rows.Scan(&cid, &name, &colType, &notNull, &dfltValue, &pk); err != nil {
			return nil, storage.NewSqliteError(err)
		}
		cols[name] = struct{}{}
	}
	if err := rows.Err(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return cols, nil
}

func colOrDefault(cols map[string]struct{}, name, fallbackExpr string) string {
	if _, ok := cols[name]; ok {
		return name
	}
	return fallbackExpr + " AS " + name
}

func requireColumns(table string, cols map[string]struct{}, required []string) error {
	for _, name := range required {
		if _, ok := cols[name]; !ok {
			return storage.NewSqliteError(fmt.Errorf("incompatible sqlite schema: table %q missing required column %q", table, name))
		}
	}
	return nil
}

func extractSessions(db *sql.DB, cols map[string]struct{}, state *core.BrokerState) error {
	if err := requireColumns("sessions", cols, []string{
		"session_id",
		"vendor",
		"workspace",
		"description",
		"supports_claude_channel",
		"registered_at_ms",
		"last_seen_at_ms",
	}); err != nil {
		return err
	}

	query := fmt.Sprintf(
		`SELECT
			session_id,
			vendor,
			workspace,
			description,
			supports_claude_channel,
			%s,
			registered_at_ms,
			last_seen_at_ms,
			%s,
			%s,
			%s,
			%s,
			%s
		 FROM sessions
		 ORDER BY session_id ASC`,
		colOrDefault(cols, "mode", "'listen'"),
		colOrDefault(cols, "conversation_id", "NULL"),
		colOrDefault(cols, "metadata_json", "'{}'"),
		colOrDefault(cols, "exited_at_ms", "NULL"),
		colOrDefault(cols, "session_epoch", "1"),
		colOrDefault(cols, "session_secret", "NULL"),
	)

	rows, err := db.Query(query)
	if err != nil {
		return storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	for rows.Next() {
		var (
			rawSessionID    string
			rawVendor       string
			workspace       string
			description     sql.NullString
			supportsChannel int64
			rawMode         string
			registeredAtMs  int64
			lastSeenAtMs    int64
			conversationID  sql.NullString
			metadataJSON    sql.NullString
			exitedAtMs      sql.NullInt64
			rawEpoch        int64
			rawSecret       sql.NullString
		)
		if err := rows.Scan(
			&rawSessionID,
			&rawVendor,
			&workspace,
			&description,
			&supportsChannel,
			&rawMode,
			&registeredAtMs,
			&lastSeenAtMs,
			&conversationID,
			&metadataJSON,
			&exitedAtMs,
			&rawEpoch,
			&rawSecret,
		); err != nil {
			return storage.NewSqliteError(err)
		}

		sid, err := core.ParseSessionId(rawSessionID)
		if err != nil {
			return storage.NewDomainError(err)
		}
		vendor, err := core.ParseClientVendor(rawVendor)
		if err != nil {
			return storage.NewDomainError(err)
		}
		mode, err := core.ParseRegisterMode(rawMode)
		if err != nil {
			return storage.NewDomainError(err)
		}
		regAt, err := core.NewTimestampMs(registeredAtMs)
		if err != nil {
			return storage.NewDomainError(err)
		}
		lastSeenAt, err := core.NewTimestampMs(lastSeenAtMs)
		if err != nil {
			return storage.NewDomainError(err)
		}
		exitedAt, err := decodeNullTimestamp(exitedAtMs)
		if err != nil {
			return err
		}
		metadata := map[string]string{}
		if metadataJSON.Valid && strings.TrimSpace(metadataJSON.String) != "" {
			if err := json.Unmarshal([]byte(metadataJSON.String), &metadata); err != nil {
				return storage.NewSerializationError(err)
			}
		}
		var epoch uint64
		if rawEpoch > 0 {
			epoch = uint64(rawEpoch)
		}

		state.Sessions[sid] = core.SessionRecord{
			SessionID:             sid,
			Vendor:                vendor,
			Workspace:             workspace,
			Description:           nullStringPtr(description),
			ConversationID:        nullStringPtr(conversationID),
			Metadata:              metadata,
			SupportsClaudeChannel: supportsChannel != 0,
			Mode:                  mode,
			RegisteredAt:          regAt,
			LastSeenAt:            lastSeenAt,
			ExitedAt:              exitedAt,
			SessionEpoch:          epoch,
		}

		if rawSecret.Valid && rawSecret.String != "" {
			secret, err := core.ParseSessionSecret(rawSecret.String)
			if err != nil {
				return storage.NewDomainError(err)
			}
			state.SessionSecrets[sid] = secret
		}
	}
	if err := rows.Err(); err != nil {
		return storage.NewSqliteError(err)
	}
	return nil
}

func extractMessages(db *sql.DB, cols map[string]struct{}, state *core.BrokerState) (int64, int, error) {
	if err := requireColumns("messages", cols, []string{
		"id",
		"from_session",
		"to_session",
		"thread_id",
		"body",
		"metadata_json",
		"delivery_state",
		"created_at_ms",
		"delivered_at_ms",
	}); err != nil {
		return 0, 0, err
	}

	query := fmt.Sprintf(
		`SELECT
			id,
			from_session,
			to_session,
			thread_id,
			%s,
			body,
			metadata_json,
			delivery_state,
			created_at_ms,
			delivered_at_ms,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s,
			%s
		 FROM messages
		 ORDER BY id ASC`,
		colOrDefault(cols, "idempotency_key", "NULL"),
		colOrDefault(cols, "revoked_at_ms", "NULL"),
		colOrDefault(cols, "ack_state", "'unacked'"),
		colOrDefault(cols, "ack_updated_at_ms", "NULL"),
		colOrDefault(cols, "ack_note", "NULL"),
		colOrDefault(cols, "require_ack", "0"),
		colOrDefault(cols, "ack_timeout_seconds", "NULL"),
		colOrDefault(cols, "ack_deadline_at_ms", "NULL"),
		colOrDefault(cols, "delivery_attempts", "0"),
		colOrDefault(cols, "unread_alert_at_ms", "NULL"),
		colOrDefault(cols, "unread_alert_sent_at_ms", "NULL"),
		colOrDefault(cols, "ack_expiry_alert_sent_at_ms", "NULL"),
		colOrDefault(cols, "unread_surfaced_at_ms", "NULL"),
		colOrDefault(cols, "unread_resolved_notified_at_ms", "NULL"),
		colOrDefault(cols, "origin_node", "NULL"),
		colOrDefault(cols, "origin_message_id", "NULL"),
		colOrDefault(cols, "envelope_id", "NULL"),
	)

	rows, err := db.Query(query)
	if err != nil {
		return 0, 0, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	var maxMsgID int64
	federatedCount := 0

	for rows.Next() {
		var (
			rawID                    int64
			rawFrom                  string
			rawTo                    string
			threadID                 sql.NullString
			idempotencyKey           sql.NullString
			body                     string
			metadataJSON             sql.NullString
			rawDeliveryState         string
			createdAtMs              int64
			deliveredAtMs            sql.NullInt64
			revokedAtMs              sql.NullInt64
			rawAckState              string
			ackUpdatedAtMs           sql.NullInt64
			ackNote                  sql.NullString
			requireAck               int64
			ackTimeoutSeconds        sql.NullInt64
			ackDeadlineAtMs          sql.NullInt64
			deliveryAttemptsRaw      int64
			unreadAlertAtMs          sql.NullInt64
			unreadAlertSentAtMs      sql.NullInt64
			ackExpiryAlertSentAtMs   sql.NullInt64
			unreadSurfacedAtMs       sql.NullInt64
			unreadResolvedNotifiedMs sql.NullInt64
			originNodeRaw            sql.NullString
			originMessageIDRaw       sql.NullInt64
			envelopeIDRaw            sql.NullString
		)
		if err := rows.Scan(
			&rawID,
			&rawFrom,
			&rawTo,
			&threadID,
			&idempotencyKey,
			&body,
			&metadataJSON,
			&rawDeliveryState,
			&createdAtMs,
			&deliveredAtMs,
			&revokedAtMs,
			&rawAckState,
			&ackUpdatedAtMs,
			&ackNote,
			&requireAck,
			&ackTimeoutSeconds,
			&ackDeadlineAtMs,
			&deliveryAttemptsRaw,
			&unreadAlertAtMs,
			&unreadAlertSentAtMs,
			&ackExpiryAlertSentAtMs,
			&unreadSurfacedAtMs,
			&unreadResolvedNotifiedMs,
			&originNodeRaw,
			&originMessageIDRaw,
			&envelopeIDRaw,
		); err != nil {
			return 0, 0, storage.NewSqliteError(err)
		}

		id, err := core.NewMessageId(rawID)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		fromSession, err := core.ParseSessionId(rawFrom)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		toSession, err := core.ParseSessionId(rawTo)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		var idemKey *core.IdempotencyKey
		if idempotencyKey.Valid {
			parsed, err := core.ParseIdempotencyKey(idempotencyKey.String)
			if err != nil {
				return 0, 0, storage.NewDomainError(err)
			}
			idemKey = &parsed
		}
		metadata := map[string]string{}
		if metadataJSON.Valid && strings.TrimSpace(metadataJSON.String) != "" {
			if err := json.Unmarshal([]byte(metadataJSON.String), &metadata); err != nil {
				return 0, 0, storage.NewSerializationError(err)
			}
		}
		deliveryState, err := core.ParseDeliveryState(rawDeliveryState)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		deliveredAt, err := decodeNullTimestamp(deliveredAtMs)
		if err != nil {
			return 0, 0, err
		}
		revokedAt, err := decodeNullTimestamp(revokedAtMs)
		if err != nil {
			return 0, 0, err
		}
		status, err := core.DeliveryStatusFromParts(deliveryState, deliveredAt, revokedAt)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		createdAt, err := core.NewTimestampMs(createdAtMs)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		ackState, err := core.ParseAckState(rawAckState)
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		ackUpdatedAt, err := decodeNullTimestamp(ackUpdatedAtMs)
		if err != nil {
			return 0, 0, err
		}
		validatedAckNote, err := core.ValidateAckNote(nullStringPtr(ackNote))
		if err != nil {
			return 0, 0, storage.NewDomainError(err)
		}
		var ackTimeout *uint64
		if ackTimeoutSeconds.Valid {
			if ackTimeoutSeconds.Int64 < 0 {
				return 0, 0, storage.NewDomainError(&core.DomainError{
					Code:    core.ErrCodeInvalidAckTimeout,
					Message: fmt.Sprintf("stored ack_timeout_seconds must be non-negative (got %d)", ackTimeoutSeconds.Int64),
				})
			}
			v := uint64(ackTimeoutSeconds.Int64)
			ackTimeout, err = core.ValidateAckTimeoutSeconds(&v)
			if err != nil {
				return 0, 0, storage.NewDomainError(err)
			}
		}
		ackDeadline, err := decodeNullTimestamp(ackDeadlineAtMs)
		if err != nil {
			return 0, 0, err
		}
		if deliveryAttemptsRaw < 0 {
			return 0, 0, storage.NewDomainError(&core.DomainError{
				Code:    core.ErrCodeInvalidDeliveryState,
				Message: fmt.Sprintf("negative delivery_attempts (%d)", deliveryAttemptsRaw),
			})
		}
		var deliveryAttempts uint32
		if deliveryAttemptsRaw > math.MaxUint32 {
			deliveryAttempts = math.MaxUint32
		} else {
			deliveryAttempts = uint32(deliveryAttemptsRaw)
		}

		unreadAlertAt, err := decodeNullTimestamp(unreadAlertAtMs)
		if err != nil {
			return 0, 0, err
		}
		unreadAlertSentAt, err := decodeNullTimestamp(unreadAlertSentAtMs)
		if err != nil {
			return 0, 0, err
		}
		ackExpiryAlertSentAt, err := decodeNullTimestamp(ackExpiryAlertSentAtMs)
		if err != nil {
			return 0, 0, err
		}
		unreadSurfacedAt, err := decodeNullTimestamp(unreadSurfacedAtMs)
		if err != nil {
			return 0, 0, err
		}
		unreadResolvedAt, err := decodeNullTimestamp(unreadResolvedNotifiedMs)
		if err != nil {
			return 0, 0, err
		}

		var originNode *core.NodeId
		if originNodeRaw.Valid {
			n, err := core.ParseNodeId(originNodeRaw.String)
			if err != nil {
				return 0, 0, storage.NewDomainError(err)
			}
			originNode = &n
		}
		var originMsgID *core.MessageId
		if originMessageIDRaw.Valid {
			m, err := core.NewMessageId(originMessageIDRaw.Int64)
			if err != nil {
				return 0, 0, storage.NewDomainError(err)
			}
			originMsgID = &m
		}
		var envelopeID *core.EnvelopeId
		if envelopeIDRaw.Valid {
			e, err := core.ParseEnvelopeId(envelopeIDRaw.String)
			if err != nil {
				return 0, 0, storage.NewDomainError(err)
			}
			envelopeID = &e
		}
		if originNode != nil && envelopeID != nil {
			federatedCount++
		}

		state.Messages[id] = core.MessageRecord{
			ID:                       id,
			FromSession:              fromSession,
			ToSession:                toSession,
			ThreadID:                 nullStringPtr(threadID),
			IdempotencyKey:           idemKey,
			Body:                     body,
			Metadata:                 metadata,
			Status:                   status,
			CreatedAt:                createdAt,
			AckState:                 ackState,
			AckUpdatedAtMs:           ackUpdatedAt,
			AckNote:                  validatedAckNote,
			RequireAck:               requireAck != 0,
			AckTimeoutSeconds:        ackTimeout,
			AckDeadlineAtMs:          ackDeadline,
			DeliveryAttempts:         deliveryAttempts,
			AckExpired:               false,
			UnreadAlertAt:            unreadAlertAt,
			UnreadAlertSentAt:        unreadAlertSentAt,
			AckExpiryAlertSentAt:     ackExpiryAlertSentAt,
			UnreadSurfacedAt:         unreadSurfacedAt,
			UnreadResolvedNotifiedAt: unreadResolvedAt,
			OriginNode:               originNode,
			OriginMessageID:          originMsgID,
			EnvelopeID:               envelopeID,
		}
		if id.Int64() > maxMsgID {
			maxMsgID = id.Int64()
		}
	}
	if err := rows.Err(); err != nil {
		return 0, 0, storage.NewSqliteError(err)
	}
	return maxMsgID, federatedCount, nil
}

func extractMcpSessions(db *sql.DB) ([]storage.StoredMcpSession, error) {
	exists, err := tableExists(db, "mcp_sessions")
	if err != nil {
		return nil, err
	}
	if !exists {
		return nil, nil
	}

	cols, err := tableColumns(db, "mcp_sessions")
	if err != nil {
		return nil, err
	}
	if err := requireColumns("mcp_sessions", cols, []string{
		"mcp_session_id",
		"initialize_params_json",
		"bound_session_id",
		"updated_at_ms",
	}); err != nil {
		return nil, err
	}

	query := fmt.Sprintf(
		`SELECT
			mcp_session_id,
			initialize_params_json,
			bound_session_id,
			%s,
			updated_at_ms
		 FROM mcp_sessions
		 ORDER BY mcp_session_id ASC`,
		colOrDefault(cols, "session_epoch", "1"),
	)

	rows, err := db.Query(query)
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	out := []storage.StoredMcpSession{}
	for rows.Next() {
		var (
			id             string
			initParamsJSON string
			boundID        sql.NullString
			rawEpoch       int64
			updatedAtMs    int64
		)
		if err := rows.Scan(&id, &initParamsJSON, &boundID, &rawEpoch, &updatedAtMs); err != nil {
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
		epoch := core.DefaultSessionEpoch
		if rawEpoch >= int64(core.DefaultSessionEpoch) {
			epoch = uint64(rawEpoch)
		}
		out = append(out, storage.StoredMcpSession{
			McpSessionID:         id,
			InitializeParamsJSON: initParamsJSON,
			BoundSessionID:       boundPtr,
			SessionEpoch:         epoch,
			UpdatedAtMs:          updatedAt,
		})
	}
	if err := rows.Err(); err != nil {
		return nil, storage.NewSqliteError(err)
	}
	return out, nil
}

func readSqliteMessagesSequence(db *sql.DB) (int64, error) {
	exists, err := tableExists(db, "sqlite_sequence")
	if err != nil {
		return 0, err
	}
	if !exists {
		return 0, nil
	}
	var seq int64
	err = db.QueryRow("SELECT seq FROM sqlite_sequence WHERE name = 'messages'").Scan(&seq)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	if err != nil {
		return 0, storage.NewSqliteError(err)
	}
	return seq, nil
}

func writeBboltTemp(tmpPath string, data extractedData) error {
	store, err := bbolt.Open(tmpPath, nil)
	if err != nil {
		return err
	}
	if err := store.ImportState(data.state, data.mcpSessions); err != nil {
		_ = store.Close()
		return err
	}
	return store.Close()
}

func verifyBboltParity(tmpPath string, expected extractedData) error {
	reopened, err := bbolt.Open(tmpPath, nil)
	if err != nil {
		return fmt.Errorf("reopen migrated bbolt for parity verification: %w", err)
	}
	defer func() { _ = reopened.Close() }()

	gotState := reopened.State()
	if len(gotState.Sessions) != len(expected.state.Sessions) {
		return fmt.Errorf("session count mismatch: expected %d, got %d", len(expected.state.Sessions), len(gotState.Sessions))
	}
	if len(gotState.SessionSecrets) != len(expected.state.SessionSecrets) {
		return fmt.Errorf("session_secret count mismatch: expected %d, got %d", len(expected.state.SessionSecrets), len(gotState.SessionSecrets))
	}
	if len(gotState.Messages) != len(expected.state.Messages) {
		return fmt.Errorf("message count mismatch: expected %d, got %d", len(expected.state.Messages), len(gotState.Messages))
	}
	if gotState.NextMessageID != expected.state.NextMessageID {
		return fmt.Errorf("next_message_id mismatch: expected %d, got %d", expected.state.NextMessageID, gotState.NextMessageID)
	}

	var gotMaxID int64
	for id := range gotState.Messages {
		if id.Int64() > gotMaxID {
			gotMaxID = id.Int64()
		}
	}
	if gotMaxID != expected.maxMessageID {
		return fmt.Errorf("max message_id mismatch: expected %d, got %d", expected.maxMessageID, gotMaxID)
	}

	for id, expSecret := range expected.state.SessionSecrets {
		gotSecret, ok := gotState.SessionSecrets[id]
		if !ok {
			return fmt.Errorf("missing session_secret for session %q after migration", id)
		}
		expHash := sha256.Sum256([]byte(expSecret.Expose()))
		gotHash := sha256.Sum256([]byte(gotSecret.Expose()))
		if expHash != gotHash || !expSecret.ConstantTimeEqual(gotSecret) {
			return fmt.Errorf("session_secret hash mismatch for session %q", id)
		}
		verified, err := reopened.VerifySessionSecret(id, expSecret)
		if err != nil {
			return fmt.Errorf("verify session_secret for %q: %w", id, err)
		}
		if !verified {
			return fmt.Errorf("VerifySessionSecret returned false for session %q", id)
		}
	}

	for _, expMcp := range expected.mcpSessions {
		gotMcp, err := reopened.LoadMcpSession(expMcp.McpSessionID)
		if err != nil {
			return fmt.Errorf("load mcp_session %q: %w", expMcp.McpSessionID, err)
		}
		if gotMcp == nil {
			return fmt.Errorf("missing mcp_session %q after migration", expMcp.McpSessionID)
		}
		if gotMcp.InitializeParamsJSON != expMcp.InitializeParamsJSON ||
			gotMcp.SessionEpoch != expMcp.SessionEpoch ||
			gotMcp.UpdatedAtMs != expMcp.UpdatedAtMs ||
			!sessionIDPtrEqual(gotMcp.BoundSessionID, expMcp.BoundSessionID) {
			return fmt.Errorf("mcp_session %q parity mismatch", expMcp.McpSessionID)
		}
	}

	if err := reopened.Close(); err != nil {
		return fmt.Errorf("close verified bbolt store: %w", err)
	}

	// Verify raw bbolt buckets including federation_index and exact bucket counts.
	rawDB, err := bolt.Open(tmpPath, 0o600, &bolt.Options{
		ReadOnly: true,
		Timeout:  defaultBboltVerifyTimeout,
	})
	if err != nil {
		return storage.NewIoError(tmpPath, err)
	}
	defer func() { _ = rawDB.Close() }()

	return rawDB.View(func(tx *bolt.Tx) error {
		checkBucketCount := func(name string, want int) error {
			b := tx.Bucket([]byte(name))
			if b == nil {
				return fmt.Errorf("missing bbolt bucket %q", name)
			}
			got := 0
			if err := b.ForEach(func(_, _ []byte) error {
				got++
				return nil
			}); err != nil {
				return err
			}
			if got != want {
				return fmt.Errorf("bbolt bucket %q key count mismatch: expected %d, got %d", name, want, got)
			}
			return nil
		}

		if err := checkBucketCount("sessions", len(expected.state.Sessions)); err != nil {
			return err
		}
		if err := checkBucketCount("session_secrets", len(expected.state.SessionSecrets)); err != nil {
			return err
		}
		if err := checkBucketCount("messages", len(expected.state.Messages)); err != nil {
			return err
		}
		if err := checkBucketCount("mcp_sessions", len(expected.mcpSessions)); err != nil {
			return err
		}
		if err := checkBucketCount("federation_index", expected.federatedMessages); err != nil {
			return err
		}

		fb := tx.Bucket([]byte("federation_index"))
		msgIDs := make([]core.MessageId, 0, len(expected.state.Messages))
		for id := range expected.state.Messages {
			msgIDs = append(msgIDs, id)
		}
		slices.SortFunc(msgIDs, func(a, b core.MessageId) int {
			if a.Int64() < b.Int64() {
				return -1
			}
			if a.Int64() > b.Int64() {
				return 1
			}
			return 0
		})
		for _, id := range msgIDs {
			msg := expected.state.Messages[id]
			if msg.OriginNode == nil || msg.EnvelopeID == nil {
				continue
			}
			key := encodeFederationKey(*msg.OriginNode, *msg.EnvelopeID)
			rawVal := fb.Get(key)
			if len(rawVal) != 8 {
				return fmt.Errorf("missing or invalid federation_index entry for (%s, %s)", *msg.OriginNode, *msg.EnvelopeID)
			}
			gotID := int64(binary.BigEndian.Uint64(rawVal))
			if gotID != msg.ID.Int64() {
				return fmt.Errorf("federation_index entry for (%s, %s) points to message %d, expected %d", *msg.OriginNode, *msg.EnvelopeID, gotID, msg.ID.Int64())
			}
		}

		return nil
	})
}

func encodeFederationKey(originNode core.NodeId, envelopeID core.EnvelopeId) []byte {
	origin := originNode.String()
	env := envelopeID.String()
	key := make([]byte, len(origin)+1+len(env))
	copy(key, origin)
	key[len(origin)] = 0
	copy(key[len(origin)+1:], env)
	return key
}

func decodeNullTimestamp(v sql.NullInt64) (*core.TimestampMs, error) {
	if !v.Valid {
		return nil, nil
	}
	ts, err := core.NewTimestampMs(v.Int64)
	if err != nil {
		return nil, storage.NewDomainError(err)
	}
	return &ts, nil
}

func nullStringPtr(ns sql.NullString) *string {
	if !ns.Valid {
		return nil
	}
	v := ns.String
	return &v
}

func sessionIDPtrEqual(a, b *core.SessionId) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}

func expandHomePath(p string) (string, error) {
	trimmed := strings.TrimSpace(p)
	if trimmed == "" {
		return "", nil
	}
	if trimmed == "~" || strings.HasPrefix(trimmed, "~/") {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", fmt.Errorf("resolve home directory for %q: %w", trimmed, err)
		}
		if trimmed == "~" {
			return home, nil
		}
		return filepath.Join(home, trimmed[2:]), nil
	}
	return filepath.Clean(trimmed), nil
}

func ensureOwnerOnlyDir(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	if runtime.GOOS == "windows" {
		return nil
	}
	return os.Chmod(dir, 0o700)
}

func restrictFilePermissions(path string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	if err := os.Chmod(path, 0o600); err != nil {
		return storage.NewIoError(path, err)
	}
	return nil
}

func fsyncFile(path string) error {
	f, err := os.OpenFile(path, os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	syncErr := f.Sync()
	closeErr := f.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}

func fsyncDir(dir string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	syncErr := f.Sync()
	closeErr := f.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}
