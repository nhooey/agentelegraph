package storage_test

import (
	"path/filepath"
	"testing"

	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/storagetest"
)

func TestInMemoryStoreContract(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		return storage.NewInMemoryStore()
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
