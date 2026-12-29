// Package sqlite provides the pure-Go WAL-mode SQLite implementation of storage.BrokerStore
// using modernc.org/sqlite (CGO_ENABLED=0) and embedded tracked migrations 0001-0017.
package sqlite

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"

	_ "modernc.org/sqlite"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	defaultInMemoryBusyTimeoutMs uint64 = 5_000
	sqliteDriverName                    = "sqlite"
)

// SqliteStore is a WAL-mode pure-Go SQLite implementation of storage.BrokerStore.
type SqliteStore struct {
	mu                sync.Mutex
	db                *sql.DB
	protectedSessions map[core.SessionId]struct{}
}

var _ storage.BrokerStore = (*SqliteStore)(nil)

// OpenInMemory opens an ephemeral in-memory SQLite database with PRAGMA synchronous = FULL
// and applies all embedded migrations 0001-0017.
func OpenInMemory() (*SqliteStore, error) {
	return OpenInMemoryWithSynchronous(config.SqliteSynchronousFull)
}

// OpenInMemoryWithSynchronous opens an ephemeral in-memory SQLite database with the requested
// PRAGMA synchronous mode and applies all embedded migrations 0001-0017.
func OpenInMemoryWithSynchronous(synchronous config.SqliteSynchronous) (*SqliteStore, error) {
	return Open(":memory:", defaultInMemoryBusyTimeoutMs, synchronous)
}

// Open opens or creates a SQLite database at path (or ":memory:"), configures WAL mode,
// busy_timeout, foreign_keys, synchronous, and _txlock=immediate, enforces 0o700 parent
// directory and 0o600 database/sidecar permissions for file-backed databases, and applies
// embedded migrations 0001-0017 idempotently.
func Open(path string, busyTimeoutMs uint64, synchronous config.SqliteSynchronous) (*SqliteStore, error) {
	isMemory := path == ":memory:"
	if !isMemory {
		parent := filepath.Dir(path)
		if parent != "" && parent != "." {
			if err := ensureOwnerOnlyDir(parent); err != nil {
				return nil, storage.NewIoError(parent, err)
			}
		}
	}

	syncPragma := synchronousPragmaValue(synchronous)
	dsn := buildSqliteDSN(path, isMemory, busyTimeoutMs, syncPragma)

	db, err := sql.Open(sqliteDriverName, dsn)
	if err != nil {
		return nil, storage.NewSqliteError(err)
	}
	// Serialize all operations through a single connection so SQLite writes never race
	// and :memory: databases remain pinned to one connection.
	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)

	if err := db.Ping(); err != nil {
		_ = db.Close()
		return nil, storage.NewSqliteError(err)
	}

	if !isMemory {
		if err := restrictSingleFilePermissions(path); err != nil {
			_ = db.Close()
			return nil, err
		}
	}

	store := &SqliteStore{
		db:                db,
		protectedSessions: map[core.SessionId]struct{}{},
	}
	if err := store.migrate(); err != nil {
		_ = db.Close()
		return nil, err
	}
	if !isMemory {
		if err := restrictDBFilePermissions(path); err != nil {
			_ = db.Close()
			return nil, err
		}
	}
	return store, nil
}

// Close closes the underlying SQLite database connection.
func (s *SqliteStore) Close() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.db == nil {
		return nil
	}
	return s.db.Close()
}

// DB exposes the underlying *sql.DB handle for diagnostics and EXPLAIN QUERY PLAN verification.
func (s *SqliteStore) DB() *sql.DB {
	return s.db
}

// WithProtectedSessions configures session IDs (such as permanent static identities) that
// PruneExpired must never delete.
func (s *SqliteStore) WithProtectedSessions(sessions map[core.SessionId]struct{}) *SqliteStore {
	s.mu.Lock()
	defer s.mu.Unlock()
	for id := range sessions {
		s.protectedSessions[id] = struct{}{}
	}
	return s
}

// ProtectedSessions returns a copy of the session IDs protected from PruneExpired.
func (s *SqliteStore) ProtectedSessions() map[core.SessionId]struct{} {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := make(map[core.SessionId]struct{}, len(s.protectedSessions))
	for id := range s.protectedSessions {
		out[id] = struct{}{}
	}
	return out
}

// HealthCheck verifies SQLite connectivity with SELECT 1.
func (s *SqliteStore) HealthCheck() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	var val int64
	if err := s.db.QueryRow("SELECT 1").Scan(&val); err != nil {
		return storage.NewSqliteError(err)
	}
	if val != 1 {
		return storage.NewSqliteError(errors.New("unexpected health check result"))
	}
	return nil
}

func (s *SqliteStore) beginImmediate() (*sql.Tx, error) {
	return s.db.BeginTx(context.Background(), nil)
}

func synchronousPragmaValue(syncMode config.SqliteSynchronous) string {
	switch syncMode {
	case config.SqliteSynchronousNormal:
		return "NORMAL"
	default:
		return "FULL"
	}
}

func buildSqliteDSN(path string, isMemory bool, busyTimeoutMs uint64, syncPragma string) string {
	params := make([]string, 0, 5)
	if !isMemory {
		params = append(params, "_pragma=journal_mode(WAL)")
	}
	params = append(params,
		fmt.Sprintf("_pragma=busy_timeout(%d)", busyTimeoutMs),
		"_pragma=foreign_keys(ON)",
		fmt.Sprintf("_pragma=synchronous(%s)", syncPragma),
		"_txlock=immediate",
	)
	queryStr := strings.Join(params, "&")
	if isMemory {
		return "file::memory:?" + queryStr
	}
	return "file:" + escapeSqliteURIPath(path) + "?" + queryStr
}

func escapeSqliteURIPath(path string) string {
	replacer := strings.NewReplacer(
		"%", "%25",
		"?", "%3f",
		"#", "%23",
	)
	return replacer.Replace(filepath.ToSlash(path))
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

func restrictSingleFilePermissions(path string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	if err := os.Chmod(path, 0o600); err != nil {
		return storage.NewIoError(path, err)
	}
	return nil
}

func restrictDBFilePermissions(dbPath string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	if err := restrictSingleFilePermissions(dbPath); err != nil {
		return err
	}
	for _, suffix := range []string{"-wal", "-shm"} {
		sidecar := dbPath + suffix
		f, err := os.OpenFile(sidecar, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if err == nil {
			_ = f.Close()
		} else if !errors.Is(err, os.ErrExist) {
			return storage.NewIoError(sidecar, err)
		}
		if err := restrictSingleFilePermissions(sidecar); err != nil {
			return err
		}
	}
	return nil
}
