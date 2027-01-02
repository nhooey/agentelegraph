package storage_test

import (
	"path/filepath"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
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

func TestStoresIsolateCallerMutations(t *testing.T) {
	stores := []struct {
		name  string
		build func(t *testing.T) storage.BrokerStore
	}{
		{
			name:  "in_memory",
			build: func(_ *testing.T) storage.BrokerStore { return storage.NewInMemoryStore() },
		},
		{
			name: "bbolt",
			build: func(t *testing.T) storage.BrokerStore {
				t.Helper()
				s, err := bbolt.Open(filepath.Join(t.TempDir(), "alias.bbolt"), nil)
				if err != nil {
					t.Fatalf("bbolt.Open: %v", err)
				}
				t.Cleanup(func() { _ = s.Close() })
				return s
			},
		},
	}

	alice, _ := core.ParseSessionId("alice")
	bob, _ := core.ParseSessionId("bob")
	vendor, _ := core.ParseClientVendor("claude")
	secA, _ := core.ParseSessionSecret("sec-alice")
	secB, _ := core.ParseSessionSecret("sec-bob")
	now, _ := core.NewTimestampMs(10_000)

	for _, tc := range stores {
		t.Run(tc.name, func(t *testing.T) {
			store := tc.build(t)

			regMeta := map[string]string{"role": "sender"}
			reg, err := store.Register(core.RegisterInput{
				SessionID:       alice,
				Vendor:          vendor,
				Workspace:       "/repo/app",
				Metadata:        regMeta,
				Mode:            core.RegisterModeListen,
				GeneratedSecret: secA,
				Now:             now,
			})
			if err != nil {
				t.Fatalf("Register alice: %v", err)
			}
			// Mutate both caller input map and returned record map.
			regMeta["role"] = "tampered-input"
			reg.Session.Metadata["role"] = "tampered-output"

			if _, err := store.Register(core.RegisterInput{
				SessionID:       bob,
				Vendor:          vendor,
				Workspace:       "/repo/app",
				Mode:            core.RegisterModeListen,
				GeneratedSecret: secB,
				Now:             now,
			}); err != nil {
				t.Fatalf("Register bob: %v", err)
			}

			gotSess, err := store.GetSession(alice)
			if err != nil || gotSess == nil || gotSess.Metadata["role"] != "sender" {
				t.Fatalf("session metadata was aliased: %+v err=%v", gotSess, err)
			}

			thread := "thread-1"
			msgMeta := map[string]string{"k": "v"}
			sent, err := store.SendMessage(core.SendMessageInput{
				FromSession: alice,
				ToSession:   bob,
				ThreadID:    &thread,
				Body:        "hello",
				Metadata:    msgMeta,
				Now:         now,
			})
			if err != nil {
				t.Fatalf("SendMessage: %v", err)
			}
			// Mutate input and output pointers/maps.
			thread = "tampered-input-thread"
			msgMeta["k"] = "tampered-input"
			*sent.Message.ThreadID = "tampered-output-thread"
			sent.Message.Metadata["k"] = "tampered-output"

			gotMsg, err := store.GetMessage(bob, sent.Message.ID)
			if err != nil {
				t.Fatalf("GetMessage: %v", err)
			}
			if gotMsg.ThreadID == nil || *gotMsg.ThreadID != "thread-1" || gotMsg.Metadata["k"] != "v" {
				t.Fatalf("message fields were aliased: thread=%v meta=%+v", gotMsg.ThreadID, gotMsg.Metadata)
			}
		})
	}
}
