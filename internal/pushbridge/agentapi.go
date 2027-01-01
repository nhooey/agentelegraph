package pushbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os/exec"
	"strings"
	"time"
)

// AgentAPIExecutable is the default executable name resolved on PATH for desktop delivery.
const AgentAPIExecutable = "agentapi"

// AgentAPIRunner abstracts discovery, ownership verification, and message injection against agentapi.
type AgentAPIRunner interface {
	ResolveExecutable() (string, bool)
	VerifyConversation(ctx context.Context, executable, conversationID string, timeout time.Duration) (bool, error)
	SendMessage(ctx context.Context, executable, conversationID, message string, timeout time.Duration) error
}

// SystemAgentAPIRunner invokes the real `agentapi` CLI binary via os/exec.
type SystemAgentAPIRunner struct{}

// ResolveExecutable locates `agentapi` on PATH.
func (SystemAgentAPIRunner) ResolveExecutable() (string, bool) {
	p, err := exec.LookPath(AgentAPIExecutable)
	if err != nil {
		return "", false
	}
	return p, true
}

// VerifyConversation checks whether conversationID belongs to the Antigravity desktop App.
func (SystemAgentAPIRunner) VerifyConversation(ctx context.Context, executable, conversationID string, timeout time.Duration) (bool, error) {
	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	cmd := exec.CommandContext(runCtx, executable, "get-conversation-metadata", "--", conversationID)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	if errors.Is(runCtx.Err(), context.DeadlineExceeded) {
		return false, fmt.Errorf("%s get-conversation-metadata timed out after %dms", executable, timeout.Milliseconds())
	}
	return ParseAgentAPIConversationOwnership(err == nil, stdout.String(), stderr.String())
}

// SendMessage injects message into conversationID via `agentapi send-message`.
func (SystemAgentAPIRunner) SendMessage(ctx context.Context, executable, conversationID, message string, timeout time.Duration) error {
	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	cmd := exec.CommandContext(runCtx, executable, "send-message", "--", conversationID, message)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	err := cmd.Run()
	if errors.Is(runCtx.Err(), context.DeadlineExceeded) {
		return fmt.Errorf("%s send-message timed out after %dms", executable, timeout.Milliseconds())
	}
	if err != nil {
		return fmt.Errorf("%s send-message failed: %w: %s", executable, err, strings.TrimSpace(stderr.String()))
	}
	return nil
}

func isNotFoundErrorText(text string) bool {
	lower := strings.ToLower(text)
	return strings.Contains(lower, "not_found") ||
		strings.Contains(lower, "notfound") ||
		strings.Contains(lower, "trajectory not found")
}

// ParseAgentAPIConversationOwnership interprets `agentapi get-conversation-metadata` output
// to decide whether the conversation is owned by Antigravity.app (non-CLI project).
func ParseAgentAPIConversationOwnership(exitSuccess bool, stdout, stderr string) (bool, error) {
	var parsed map[string]any
	if json.Unmarshal([]byte(stdout), &parsed) == nil && parsed != nil {
		if errMsg, ok := parsed["error"].(string); ok && strings.TrimSpace(errMsg) != "" {
			if isNotFoundErrorText(errMsg) {
				return false, nil
			}
			return false, errors.New(strings.TrimSpace(errMsg))
		}
		if exitSuccess {
			resp, _ := parsed["response"].(map[string]any)
			convMeta, _ := resp["conversationMetadata"].(map[string]any)
			if convMeta == nil {
				return false, nil
			}
			meta, _ := convMeta["metadata"].(map[string]any)
			projectID, _ := meta["projectId"].(string)
			return projectID != "default-cli-project", nil
		}
	}
	if exitSuccess {
		return false, nil
	}
	if isNotFoundErrorText(stdout) || isNotFoundErrorText(stderr) {
		return false, nil
	}
	detail := strings.TrimSpace(stderr)
	if detail == "" {
		detail = strings.TrimSpace(stdout)
	}
	return false, errors.New(detail)
}
