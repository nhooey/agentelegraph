package storage_test

import (
	"path/filepath"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/sqlite"
	"github.com/nhooey/agentelegraph/internal/storage/storagetest"
)

func TestInMemoryStoreContract(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		return storage.NewInMemoryStore()
	})
}

func TestSqliteStoreContract(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		dbPath := filepath.Join(t.TempDir(), "broker.sqlite3")
		store, err := sqlite.Open(dbPath, 5_000, config.SqliteSynchronousFull)
		if err != nil {
			t.Fatalf("sqlite.Open: %v", err)
		}
		t.Cleanup(func() { _ = store.Close() })
		return store
	})
}

func TestBboltStoreContract(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		dbPath := filepath.Join(t.TempDir(), "nested", "broker.bbolt")
		store, err := bbolt.Open(dbPath, nil)
		if err != nil {
			t.Fatalf("bbolt.Open: %v", err)
		}
		t.Cleanup(func() { _ = store.Close() })
		return store
	})
}
