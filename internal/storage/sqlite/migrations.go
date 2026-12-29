package sqlite

import (
	"database/sql"
	"errors"
	"fmt"
	"io/fs"
	"slices"
	"strconv"
	"strings"
	"time"

	agentelegraph "github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// LatestSchemaVersion is the highest SQLite schema migration version supported by this build.
const LatestSchemaVersion int64 = 17

type migrationSpec struct {
	version int64
	name    string
	sql     string
}

func loadEmbeddedMigrations() ([]migrationSpec, error) {
	entries, err := fs.ReadDir(agentelegraph.MigrationsFS, "migrations")
	if err != nil {
		return nil, storage.NewIoError("migrations", err)
	}
	specs := make([]migrationSpec, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".sql") {
			continue
		}
		prefix, _, ok := strings.Cut(entry.Name(), "_")
		if !ok {
			return nil, storage.NewIoError(entry.Name(), fmt.Errorf("invalid migration filename %q", entry.Name()))
		}
		version, err := strconv.ParseInt(prefix, 10, 64)
		if err != nil || version <= 0 {
			return nil, storage.NewIoError(entry.Name(), fmt.Errorf("invalid migration version in %q", entry.Name()))
		}
		data, err := fs.ReadFile(agentelegraph.MigrationsFS, "migrations/"+entry.Name())
		if err != nil {
			return nil, storage.NewIoError(entry.Name(), err)
		}
		specs = append(specs, migrationSpec{
			version: version,
			name:    entry.Name(),
			sql:     string(data),
		})
	}
	slices.SortFunc(specs, func(a, b migrationSpec) int {
		if a.version < b.version {
			return -1
		}
		if a.version > b.version {
			return 1
		}
		return 0
	})
	return specs, nil
}

func (s *SqliteStore) migrate() error {
	migrations, err := loadEmbeddedMigrations()
	if err != nil {
		return err
	}
	latestKnown := LatestSchemaVersion
	for _, m := range migrations {
		if m.version > latestKnown {
			latestKnown = m.version
		}
	}

	// Fail closed before starting any DDL if PRAGMA user_version is newer than supported.
	var userVersion int64
	if err := s.db.QueryRow("PRAGMA user_version").Scan(&userVersion); err != nil {
		return storage.NewSqliteError(err)
	}
	if userVersion > latestKnown {
		return storage.NewSchemaVersionTooNewError(userVersion, latestKnown)
	}

	tx, err := s.beginImmediate()
	if err != nil {
		return storage.NewSqliteError(err)
	}
	defer func() {
		_ = tx.Rollback()
	}()

	if _, err := tx.Exec(`CREATE TABLE IF NOT EXISTS schema_migrations (
		version INTEGER PRIMARY KEY,
		applied_at_ms INTEGER NOT NULL
	);`); err != nil {
		return storage.NewSqliteError(err)
	}

	applied, maxApplied, err := loadAppliedMigrations(tx)
	if err != nil {
		return err
	}
	if maxApplied > latestKnown {
		return storage.NewSchemaVersionTooNewError(maxApplied, latestKnown)
	}

	nowMs := time.Now().UnixMilli()
	for _, m := range migrations {
		if _, done := applied[m.version]; done {
			continue
		}
		prevSeq, hasSeq, err := readSqliteSequence(tx, "messages")
		if err != nil {
			return err
		}
		if _, err := tx.Exec(m.sql); err != nil {
			return storage.NewSqliteError(fmt.Errorf("migration %04d (%s): %w", m.version, m.name, err))
		}
		if hasSeq {
			if err := preserveSqliteSequence(tx, "messages", prevSeq); err != nil {
				return err
			}
		}
		if _, err := tx.Exec(
			"INSERT OR IGNORE INTO schema_migrations (version, applied_at_ms) VALUES (?, ?)",
			m.version,
			nowMs,
		); err != nil {
			return storage.NewSqliteError(err)
		}
	}

	if _, err := tx.Exec(fmt.Sprintf("PRAGMA user_version = %d", latestKnown)); err != nil {
		return storage.NewSqliteError(err)
	}

	if err := tx.Commit(); err != nil {
		return storage.NewSqliteError(err)
	}
	return nil
}

func loadAppliedMigrations(tx *sql.Tx) (map[int64]struct{}, int64, error) {
	rows, err := tx.Query("SELECT version FROM schema_migrations")
	if err != nil {
		return nil, 0, storage.NewSqliteError(err)
	}
	defer func() { _ = rows.Close() }()

	applied := map[int64]struct{}{}
	var maxVersion int64
	for rows.Next() {
		var v int64
		if err := rows.Scan(&v); err != nil {
			return nil, 0, storage.NewSqliteError(err)
		}
		applied[v] = struct{}{}
		if v > maxVersion {
			maxVersion = v
		}
	}
	if err := rows.Err(); err != nil {
		return nil, 0, storage.NewSqliteError(err)
	}
	return applied, maxVersion, nil
}

func readSqliteSequence(tx *sql.Tx, tableName string) (int64, bool, error) {
	var exists int64
	err := tx.QueryRow(
		"SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
	).Scan(&exists)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, storage.NewSqliteError(err)
	}

	var seq int64
	err = tx.QueryRow("SELECT seq FROM sqlite_sequence WHERE name = ?", tableName).Scan(&seq)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, storage.NewSqliteError(err)
	}
	return seq, true, nil
}

func preserveSqliteSequence(tx *sql.Tx, tableName string, minSeq int64) error {
	res, err := tx.Exec(
		"UPDATE sqlite_sequence SET seq = MAX(seq, ?) WHERE name = ?",
		minSeq,
		tableName,
	)
	if err != nil {
		return storage.NewSqliteError(err)
	}
	affected, err := res.RowsAffected()
	if err != nil {
		return storage.NewSqliteError(err)
	}
	if affected == 0 {
		if _, err := tx.Exec(
			"INSERT INTO sqlite_sequence (name, seq) VALUES (?, ?)",
			tableName,
			minSeq,
		); err != nil {
			return storage.NewSqliteError(err)
		}
	}
	return nil
}
