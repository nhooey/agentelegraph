package hooks

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/client"
)

const (
	// PreInvocationDedupeWindowMs bounds duplicate PreInvocation handling within the same turn
	// when transcript step inspection is unavailable.
	PreInvocationDedupeWindowMs int64 = 15_000

	displayQueueSubdir = "display"
)

type agyTranscriptTriggerKind string

const (
	agyTriggerUnknown       agyTranscriptTriggerKind = ""
	agyTriggerUserInput     agyTranscriptTriggerKind = "user_input"
	agyTriggerSystemMessage agyTranscriptTriggerKind = "system_message"
)

type agyTranscriptTrigger struct {
	Kind         agyTranscriptTriggerKind
	StepIndex    int64
	HasStepIndex bool
}

type agyTranscriptLine struct {
	StepIndex    *int64 `json:"step_index"`
	StepIndexAlt *int64 `json:"stepIndex"`
	Source       string `json:"source"`
	Type         string `json:"type"`
}

func (l agyTranscriptLine) stepIndex() (int64, bool) {
	if l.StepIndex != nil {
		return *l.StepIndex, true
	}
	if l.StepIndexAlt != nil {
		return *l.StepIndexAlt, true
	}
	return 0, false
}

// extractLatestAgyTranscriptTriggerFromBytes scans JSONL lines in reverse for the latest
// non-MODEL trigger step (USER_INPUT vs SYSTEM_MESSAGE).
func extractLatestAgyTranscriptTriggerFromBytes(data []byte, startedAtBOF bool) (agyTranscriptTrigger, bool) {
	slice := data
	if !startedAtBOF {
		firstNL := bytes.IndexByte(slice, '\n')
		if firstNL < 0 {
			return agyTranscriptTrigger{}, false
		}
		slice = slice[firstNL+1:]
	}
	lines := bytes.Split(slice, []byte("\n"))
	for i := len(lines) - 1; i >= 0; i-- {
		line := bytes.TrimSpace(lines[i])
		if len(line) == 0 {
			continue
		}
		var entry agyTranscriptLine
		if json.Unmarshal(line, &entry) != nil {
			continue
		}
		src := strings.ToUpper(strings.TrimSpace(entry.Source))
		typ := strings.ToUpper(strings.TrimSpace(entry.Type))
		if src == "MODEL" {
			continue
		}
		if typ == "SYSTEM_MESSAGE" || src == "SYSTEM" {
			idx, hasIdx := entry.stepIndex()
			return agyTranscriptTrigger{
				Kind:         agyTriggerSystemMessage,
				StepIndex:    idx,
				HasStepIndex: hasIdx,
			}, true
		}
		if typ == "USER_INPUT" || src == "USER_EXPLICIT" || src == "USER" {
			idx, hasIdx := entry.stepIndex()
			return agyTranscriptTrigger{
				Kind:         agyTriggerUserInput,
				StepIndex:    idx,
				HasStepIndex: hasIdx,
			}, true
		}
	}
	return agyTranscriptTrigger{}, false
}

// readLatestAgyTranscriptTrigger inspects the tail of an Antigravity transcript.jsonl file
// using bounded tail reads to classify the latest non-MODEL trigger step.
func readLatestAgyTranscriptTrigger(path string) (agyTranscriptTrigger, bool) {
	f, err := os.Open(path)
	if err != nil {
		return agyTranscriptTrigger{}, false
	}
	defer func() { _ = f.Close() }()

	info, err := f.Stat()
	if err != nil {
		return agyTranscriptTrigger{}, false
	}
	fileLen := info.Size()
	if fileLen == 0 {
		return agyTranscriptTrigger{}, false
	}

	for _, window := range transcriptTailWindows {
		offset := max(fileLen-window, 0)
		if _, err := f.Seek(offset, io.SeekStart); err != nil {
			return agyTranscriptTrigger{}, false
		}
		buf := make([]byte, min(window, fileLen-offset))
		n, err := io.ReadFull(f, buf)
		if err != nil && !errors.Is(err, io.ErrUnexpectedEOF) && !errors.Is(err, io.EOF) {
			return agyTranscriptTrigger{}, false
		}
		if trigger, found := extractLatestAgyTranscriptTriggerFromBytes(buf[:n], offset == 0); found {
			return trigger, true
		}
		if offset == 0 {
			return agyTranscriptTrigger{}, false
		}
	}
	return agyTranscriptTrigger{}, false
}

// IsDuplicatePreInvocationAndRecord checks whether prompt was already handled within
// PreInvocationDedupeWindowMs and atomically records it if not.
func IsDuplicatePreInvocationAndRecord(stateDir, conversationID, prompt string, nowMs int64) bool {
	return isDuplicatePreInvocationAndRecordWithAppData(stateDir, conversationID, prompt, "", nowMs)
}

func isDuplicatePreInvocationAndRecordWithAppData(stateDir, conversationID, prompt, appDataDir string, nowMs int64) bool {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return false
	}
	hash := fmt.Sprintf("%016x", client.FNV1a64([]byte(strings.TrimSpace(prompt))))
	duplicate := false
	_, _ = client.UpdateLockedJSON(stateDir, conversationID, func(existing *client.AntigravityConversationState) *client.AntigravityConversationState {
		if existing != nil && existing.LastPromptHash != nil && *existing.LastPromptHash == hash && existing.LastPromptAtMs != nil {
			age := nowMs - *existing.LastPromptAtMs
			if age >= 0 && age <= PreInvocationDedupeWindowMs {
				duplicate = true
				return nil
			}
		}
		merged := client.MergeConversationState(existing, conversationID, client.ConversationStateUpdate{
			AppDataDir: appDataDir,
		}, nowMs)
		if merged == nil {
			return nil
		}
		merged.LastPromptHash = &hash
		ts := nowMs
		merged.LastPromptAtMs = &ts
		return merged
	})
	return duplicate
}

// isDuplicatePreInvocationUserStepAndRecord checks whether userStepIndex was already handled
// and atomically records it alongside the prompt hash if not.
func isDuplicatePreInvocationUserStepAndRecord(stateDir, conversationID string, userStepIndex int64, prompt, appDataDir string, nowMs int64) bool {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return false
	}
	hash := fmt.Sprintf("%016x", client.FNV1a64([]byte(strings.TrimSpace(prompt))))
	duplicate := false
	_, _ = client.UpdateLockedJSON(stateDir, conversationID, func(existing *client.AntigravityConversationState) *client.AntigravityConversationState {
		if existing != nil && existing.LastHandledUserStepIndex != nil && *existing.LastHandledUserStepIndex >= userStepIndex {
			duplicate = true
			return nil
		}
		merged := client.MergeConversationState(existing, conversationID, client.ConversationStateUpdate{
			AppDataDir: appDataDir,
		}, nowMs)
		if merged == nil {
			return nil
		}
		idx := userStepIndex
		merged.LastHandledUserStepIndex = &idx
		merged.LastPromptHash = &hash
		ts := nowMs
		merged.LastPromptAtMs = &ts
		return merged
	})
	return duplicate
}

// ClearPreInvocationPromptDedupe clears LastPromptHash and LastPromptAtMs while preserving
// all other cached AntigravityConversationState fields (including AppDataDir and LastHandledUserStepIndex).
func ClearPreInvocationPromptDedupe(stateDir, conversationID string, nowMs int64) {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return
	}
	_, _ = client.UpdateLockedJSON(stateDir, conversationID, func(existing *client.AntigravityConversationState) *client.AntigravityConversationState {
		if existing == nil || (existing.LastPromptHash == nil && existing.LastPromptAtMs == nil) {
			return nil
		}
		merged := client.MergeConversationState(existing, conversationID, client.ConversationStateUpdate{}, nowMs)
		if merged == nil {
			return nil
		}
		merged.LastPromptHash = nil
		merged.LastPromptAtMs = nil
		return merged
	})
}

// DisplayQueueDir resolves <stateDir>/display/<sanitized_conversation_id>.
func DisplayQueueDir(stateDir, conversationID string) (string, bool) {
	cleanConv, ok := client.NonEmptyTrimmed(conversationID)
	if !ok || stateDir == "" {
		return "", false
	}
	stem, ok := client.SanitizeFilenameComponent(cleanConv)
	if !ok {
		return "", false
	}
	return filepath.Join(stateDir, displayQueueSubdir, stem), true
}

// EnqueueDisplayCard atomically appends a formatted Markdown card into the 0o600 per-conversation queue.
func EnqueueDisplayCard(stateDir, conversationID, markdown string, nowMs int64) (bool, error) {
	trimmed := strings.TrimSpace(markdown)
	if trimmed == "" {
		return false, nil
	}
	queueDir, ok := DisplayQueueDir(stateDir, conversationID)
	if !ok {
		return false, nil
	}
	for _, d := range []string{stateDir, filepath.Join(stateDir, displayQueueSubdir), queueDir} {
		if err := client.EnsureOwnerOnlyDir(d); err != nil {
			return false, err
		}
	}
	ts := max(nowMs, 0)
	filename := fmt.Sprintf("%016d-%s.md", ts, strings.ReplaceAll(uuid.NewString(), "-", ""))
	if err := client.WriteOwnerOnlyAtomic(filepath.Join(queueDir, filename), []byte(trimmed)); err != nil {
		return false, err
	}
	return true, nil
}

// DrainDisplayCards atomically claims, reads, and deletes all pending Markdown cards in chronological order.
func DrainDisplayCards(stateDir, conversationID string) (string, bool) {
	queueDir, ok := DisplayQueueDir(stateDir, conversationID)
	if !ok {
		return "", false
	}
	entries, err := os.ReadDir(queueDir)
	if err != nil {
		return "", false
	}
	var cardPaths []string
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || strings.HasPrefix(name, ".") || !strings.HasSuffix(name, ".md") {
			continue
		}
		cardPaths = append(cardPaths, filepath.Join(queueDir, name))
	}
	sort.Strings(cardPaths)

	var cards []string
	for _, path := range cardPaths {
		stem := strings.TrimSuffix(filepath.Base(path), ".md")
		claimPath := filepath.Join(queueDir, fmt.Sprintf(".%s.%s.claiming", stem, strings.ReplaceAll(uuid.NewString(), "-", "")))
		if os.Rename(path, claimPath) != nil {
			continue
		}
		raw, readErr := os.ReadFile(claimPath)
		_ = os.Remove(claimPath)
		if readErr == nil {
			if trimmed := strings.TrimSpace(string(raw)); trimmed != "" {
				cards = append(cards, trimmed)
			}
		}
	}
	if len(cards) == 0 {
		return "", false
	}
	return strings.Join(cards, "\n\n"), true
}
