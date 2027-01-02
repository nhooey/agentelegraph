package pushbridge

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync/atomic"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
)

// OutboxDirName is the subdirectory under stateDir storing durable pending bridge deliveries.
const OutboxDirName = "outbox"

var outboxSequence atomic.Uint64

// OutboxEntry is a durable pending delivery queued for `agentapi send-message`.
type OutboxEntry struct {
	SessionID      string `json:"session_id"`
	ConversationID string `json:"conversation_id"`
	Payload        string `json:"payload"`
	CreatedAtMs    int64  `json:"created_at_ms"`
	Sequence       uint64 `json:"sequence"`
}

// StoredOutboxEntry pairs an on-disk outbox file path with its decoded OutboxEntry.
type StoredOutboxEntry struct {
	Path  string
	Entry OutboxEntry
}

// EncodeConversationOutboxDir percent-encodes unsafe characters in conversationID for directory naming.
func EncodeConversationOutboxDir(conversationID string) string {
	if conversationID == "" {
		return "_empty"
	}
	var b strings.Builder
	b.Grow(len(conversationID))
	for i := 0; i < len(conversationID); i++ {
		c := conversationID[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_' {
			b.WriteByte(c)
		} else {
			fmt.Fprintf(&b, "%%%02X", c)
		}
	}
	return b.String()
}

func ensureWritableOwnerOnlyDir(dir string) error {
	info, err := os.Stat(dir)
	if err != nil {
		if !errors.Is(err, os.ErrNotExist) {
			return err
		}
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return err
		}
		return os.Chmod(dir, 0o700)
	}
	if !info.IsDir() {
		return fmt.Errorf("outbox path %s is not a directory", dir)
	}
	perm := info.Mode().Perm()
	if perm&0o077 != 0 {
		if err := os.Chmod(dir, perm&0o700); err != nil {
			return err
		}
	}
	if perm&0o200 == 0 {
		return fmt.Errorf("outbox directory %s is not writable (mode %04o)", dir, perm)
	}
	return nil
}

// PrepareOutboxConversationDir ensures `<stateDir>/outbox/<encodedConversationID>` exists
// and is a writable owner-only directory.
func PrepareOutboxConversationDir(stateDir, conversationID string) (string, error) {
	outboxRoot := filepath.Join(stateDir, OutboxDirName)
	if err := ensureWritableOwnerOnlyDir(outboxRoot); err != nil {
		return "", err
	}
	convDir := filepath.Join(outboxRoot, EncodeConversationOutboxDir(conversationID))
	if err := ensureWritableOwnerOnlyDir(convDir); err != nil {
		return "", err
	}
	return convDir, nil
}

// PersistOutboxEntry atomically writes a pending delivery into `<stateDir>/outbox/` with 0o600 permissions.
func PersistOutboxEntry(stateDir, sessionID, conversationID, payload string) (string, error) {
	convDir, err := PrepareOutboxConversationDir(stateDir, conversationID)
	if err != nil {
		return "", err
	}
	createdAt := time.Now().UnixMilli()
	seq := outboxSequence.Add(1)
	path := filepath.Join(convDir, fmt.Sprintf("%020d-%010d.json", createdAt, seq))
	raw, err := json.Marshal(OutboxEntry{
		SessionID:      sessionID,
		ConversationID: conversationID,
		Payload:        payload,
		CreatedAtMs:    createdAt,
		Sequence:       seq,
	})
	if err != nil {
		return "", err
	}
	if err := client.WriteOwnerOnlyAtomic(path, raw); err != nil {
		return "", err
	}
	return path, nil
}

// LoadPendingOutboxEntries loads all durable pending outbox entries under `<stateDir>/outbox/`,
// sorted chronologically per conversation ID. A missing outbox directory returns an empty map and nil error.
func LoadPendingOutboxEntries(stateDir string) (map[string][]StoredOutboxEntry, error) {
	grouped := make(map[string][]StoredOutboxEntry)
	outboxRoot := filepath.Join(stateDir, OutboxDirName)
	convDirs, err := os.ReadDir(outboxRoot)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return grouped, nil
		}
		return nil, fmt.Errorf("read outbox root %s: %w", outboxRoot, err)
	}
	for _, dirEntry := range convDirs {
		if !dirEntry.IsDir() {
			continue
		}
		dirPath := filepath.Join(outboxRoot, dirEntry.Name())
		files, err := os.ReadDir(dirPath)
		if err != nil {
			return nil, fmt.Errorf("read outbox directory %s: %w", dirPath, err)
		}
		for _, f := range files {
			if f.IsDir() || filepath.Ext(f.Name()) != ".json" {
				continue
			}
			p := filepath.Join(dirPath, f.Name())
			raw, err := os.ReadFile(p)
			if err != nil {
				return nil, fmt.Errorf("read outbox entry %s: %w", p, err)
			}
			var entry OutboxEntry
			if err := json.Unmarshal(raw, &entry); err != nil {
				return nil, fmt.Errorf("decode outbox entry %s: %w", p, err)
			}
			grouped[entry.ConversationID] = append(grouped[entry.ConversationID], StoredOutboxEntry{
				Path:  p,
				Entry: entry,
			})
		}
	}
	for k := range grouped {
		sort.Slice(grouped[k], func(i, j int) bool {
			a, b := grouped[k][i], grouped[k][j]
			if a.Entry.CreatedAtMs != b.Entry.CreatedAtMs {
				return a.Entry.CreatedAtMs < b.Entry.CreatedAtMs
			}
			if a.Entry.Sequence != b.Entry.Sequence {
				return a.Entry.Sequence < b.Entry.Sequence
			}
			return a.Path < b.Path
		})
	}
	return grouped, nil
}

// RemoveOutboxEntry deletes a delivered outbox file and best-effort prunes its parent directory when empty.
func RemoveOutboxEntry(path string) error {
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	_ = os.Remove(filepath.Dir(path))
	return nil
}
