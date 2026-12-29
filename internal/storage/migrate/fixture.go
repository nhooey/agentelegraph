package migrate

import (
	"context"
	"database/sql"
	"fmt"
	"io/fs"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	agentelegraph "github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/storage"
)

type embeddedMigration struct {
	version int64
	name    string
	sql     string
}

func loadEmbeddedMigrations() ([]embeddedMigration, error) {
	entries, err := fs.ReadDir(agentelegraph.MigrationsFS, "migrations")
	if err != nil {
		return nil, storage.NewIoError("migrations", err)
	}
	specs := make([]embeddedMigration, 0, len(entries))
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
		specs = append(specs, embeddedMigration{
			version: version,
			name:    entry.Name(),
			sql:     string(data),
		})
	}
	slices.SortFunc(specs, func(a, b embeddedMigration) int {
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

// SeedLegacySqliteDB creates a legacy SQLite broker database at path, applies embedded
// migrations 0001-0017 inside a transaction, invokes seed (if non-nil) to populate rows,
// and closes the database cleanly. Intended for migration and daemon upgrade tests so
// modernc.org/sqlite remains confined to package migrate.
func SeedLegacySqliteDB(path string, seed func(db *sql.DB) error) (retErr error) {
	parent := filepath.Dir(path)
	if parent != "" && parent != "." {
		if err := ensureOwnerOnlyDir(parent); err != nil {
			return storage.NewIoError(parent, err)
		}
	}

	migrations, err := loadEmbeddedMigrations()
	if err != nil {
		return err
	}

	db, err := sql.Open(sqliteDriverName, path)
	if err != nil {
		return storage.NewSqliteError(err)
	}
	defer func() {
		if closeErr := db.Close(); closeErr != nil && retErr == nil {
			retErr = storage.NewSqliteError(closeErr)
		}
	}()

	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)

	if _, err := db.Exec("PRAGMA foreign_keys = ON"); err != nil {
		return storage.NewSqliteError(err)
	}

	tx, err := db.BeginTx(context.Background(), nil)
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

	nowMs := time.Now().UnixMilli()
	latest := LatestSchemaVersion
	for _, m := range migrations {
		if m.version > latest {
			latest = m.version
		}
		if _, err := tx.Exec(m.sql); err != nil {
			return storage.NewSqliteError(fmt.Errorf("migration %04d (%s): %w", m.version, m.name, err))
		}
		if _, err := tx.Exec(
			"INSERT OR IGNORE INTO schema_migrations (version, applied_at_ms) VALUES (?, ?)",
			m.version,
			nowMs,
		); err != nil {
			return storage.NewSqliteError(err)
		}
	}

	if _, err := tx.Exec(fmt.Sprintf("PRAGMA user_version = %d", latest)); err != nil {
		return storage.NewSqliteError(err)
	}
	if err := tx.Commit(); err != nil {
		return storage.NewSqliteError(err)
	}

	if seed != nil {
		if err := seed(db); err != nil {
			return err
		}
	}

	if err := restrictFilePermissions(path); err != nil {
		return err
	}
	return nil
}
