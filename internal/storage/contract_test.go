package storage_test

import (
	"testing"

	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/storagetest"
)

func TestInMemoryStoreContract(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		return storage.NewInMemoryStore()
	})
}
