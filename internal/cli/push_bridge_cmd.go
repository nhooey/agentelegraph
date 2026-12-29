package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/proxy"
)

const (
	pushBridgeOutboxDir       = "outbox"
	agentAPIExecutable        = "agentapi"
	defaultPushBridgePollMs   = 1000
	defaultAgentAPITimeoutMs  = 10000
	pushBridgeMaxBackoffDelay = 30 * time.Second
)

var outboxSequence atomic.Uint64

func newPushBridgeCmd() *cobra.Command {
	var (
		harnessName    string
		brokerArgs     BrokerURLArgs
		stateDir       string
		pollIntervalMs uint64
		agentapiMs     uint64
		once           bool
	)
	cmd := &cobra.Command{
		Use:   "push-bridge",
		Short: "Run an opt-in sidecar bridge forwarding inbound broker messages to a desktop harness",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			normalizedHarness := strings.ToLower(strings.TrimSpace(harnessName))
			if normalizedHarness != "antigravity-app" {
				return fmt.Errorf("unsupported push-bridge harness %q (supported: antigravity-app)", harnessName)
			}

			effective, err := config.LoadFromEnvironment(brokerArgs.ConfigPathPtr(), brokerArgs.ToFlagOverrides())
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			baseURL := "http://" + net.JoinHostPort(effective.Config.Server.Host, strconv.Itoa(int(effective.Config.Server.Port)))
			mcpURL := baseURL + effective.Config.Server.MCPPath

			resolvedStateDir := strings.TrimSpace(stateDir)
			if resolvedStateDir == "" {
				resolvedStateDir = hooks.DefaultAntigravityStateDir()
			}

			cfg := pushBridgeConfig{
				harness:           "antigravity-app",
				baseURL:           baseURL,
				mcpURL:            mcpURL,
				stateDir:          resolvedStateDir,
				bridgeHostRuntime: detectAntigravityHostRuntimeFromEnv(),
				bridgeAppDataDir:  client.ReadNonEmptyEnv(hooks.EnvAntigravityAppDataDir),
				display:           broker.DisplayFormatFromConfig(effective.Config.Display),
				pollInterval:      time.Duration(pollIntervalMs) * time.Millisecond,
				agentAPITimeout:   time.Duration(agentapiMs) * time.Millisecond,
				once:              once,
			}

			parentCtx := cmd.Context()
			if parentCtx == nil {
				parentCtx = context.Background()
			}
			ctx, stop := signal.NotifyContext(parentCtx, syscall.SIGINT, syscall.SIGTERM)
			defer stop()

			return runPushBridgeWithRunner(ctx, cfg, systemAgentAPIRunner{}, cmd.ErrOrStderr())
		},
	}
	cmd.Flags().StringVar(&harnessName, "harness", "antigravity-app", "Target harness adapter for the push bridge")
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&stateDir, "state-dir", "", "Override directory containing Antigravity conversation state cache files")
	cmd.Flags().Uint64Var(&pollIntervalMs, "poll-interval-ms", defaultPushBridgePollMs, "Poll interval in milliseconds between broker inbox checks")
	cmd.Flags().Uint64Var(&agentapiMs, "agentapi-timeout-ms", defaultAgentAPITimeoutMs, "Bounded timeout in milliseconds for each agentapi send-message invocation")
	cmd.Flags().BoolVar(&once, "once", false, "Run a single discovery and delivery cycle and then exit")
	return cmd
}

type pushBridgeConfig struct {
	harness           string
	baseURL           string
	mcpURL            string
	stateDir          string
	bridgeHostRuntime string
	bridgeAppDataDir  string
	display           display.DisplayFormat
	pollInterval      time.Duration
	agentAPITimeout   time.Duration
	once              bool
}

type agentAPIRunner interface {
	ResolveExecutable() (string, bool)
	VerifyConversation(ctx context.Context, executable, conversationID string, timeout time.Duration) (bool, error)
	SendMessage(ctx context.Context, executable, conversationID, message string, timeout time.Duration) error
}

type systemAgentAPIRunner struct{}

func (systemAgentAPIRunner) ResolveExecutable() (string, bool) {
	p, err := exec.LookPath(agentAPIExecutable)
	if err != nil {
		return "", false
	}
	return p, true
}

func (systemAgentAPIRunner) VerifyConversation(ctx context.Context, executable, conversationID string, timeout time.Duration) (bool, error) {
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
	return parseAgentAPIConversationOwnership(err == nil, stdout.String(), stderr.String())
}

func (systemAgentAPIRunner) SendMessage(ctx context.Context, executable, conversationID, message string, timeout time.Duration) error {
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

func parseAgentAPIConversationOwnership(exitSuccess bool, stdout, stderr string) (bool, error) {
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

func detectAntigravityHostRuntimeFromEnv() string {
	appData := strings.ToLower(client.ReadNonEmptyEnv(hooks.EnvAntigravityAppDataDir))
	if strings.Contains(appData, "antigravity-cli") {
		return "cli"
	}
	if client.ReadNonEmptyEnv(hooks.EnvAntigravityLSVersion) != "" && client.ReadNonEmptyEnv("ANTIGRAVITY_IDE_VERSION") == "" && strings.Contains(appData, "cli") {
		return "cli"
	}
	return ""
}

type outboxEntry struct {
	SessionID      string `json:"session_id"`
	ConversationID string `json:"conversation_id"`
	Payload        string `json:"payload"`
	CreatedAtMs    int64  `json:"created_at_ms"`
	Sequence       uint64 `json:"sequence"`
}

type storedOutboxEntry struct {
	path  string
	entry outboxEntry
}

func encodeConversationOutboxDir(conversationID string) string {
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

func persistOutboxEntry(stateDir, sessionID, conversationID, payload string) (string, error) {
	outboxRoot := filepath.Join(stateDir, pushBridgeOutboxDir)
	if err := client.EnsureOwnerOnlyDir(outboxRoot); err != nil {
		return "", err
	}
	convDir := filepath.Join(outboxRoot, encodeConversationOutboxDir(conversationID))
	if err := client.EnsureOwnerOnlyDir(convDir); err != nil {
		return "", err
	}
	createdAt := time.Now().UnixMilli()
	seq := outboxSequence.Add(1)
	path := filepath.Join(convDir, fmt.Sprintf("%020d-%010d.json", createdAt, seq))
	raw, err := json.Marshal(outboxEntry{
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

func loadPendingOutboxEntries(stateDir string) map[string][]storedOutboxEntry {
	grouped := make(map[string][]storedOutboxEntry)
	outboxRoot := filepath.Join(stateDir, pushBridgeOutboxDir)
	convDirs, err := os.ReadDir(outboxRoot)
	if err != nil {
		return grouped
	}
	for _, dirEntry := range convDirs {
		if !dirEntry.IsDir() {
			continue
		}
		dirPath := filepath.Join(outboxRoot, dirEntry.Name())
		files, err := os.ReadDir(dirPath)
		if err != nil {
			continue
		}
		for _, f := range files {
			if f.IsDir() || filepath.Ext(f.Name()) != ".json" {
				continue
			}
			p := filepath.Join(dirPath, f.Name())
			raw, err := os.ReadFile(p)
			if err != nil {
				continue
			}
			var entry outboxEntry
			if json.Unmarshal(raw, &entry) != nil {
				continue
			}
			grouped[entry.ConversationID] = append(grouped[entry.ConversationID], storedOutboxEntry{
				path:  p,
				entry: entry,
			})
		}
	}
	for k := range grouped {
		sort.Slice(grouped[k], func(i, j int) bool {
			a, b := grouped[k][i], grouped[k][j]
			if a.entry.CreatedAtMs != b.entry.CreatedAtMs {
				return a.entry.CreatedAtMs < b.entry.CreatedAtMs
			}
			if a.entry.Sequence != b.entry.Sequence {
				return a.entry.Sequence < b.entry.Sequence
			}
			return a.path < b.path
		})
	}
	return grouped
}

func removeOutboxEntry(path string) {
	_ = os.Remove(path)
	_ = os.Remove(filepath.Dir(path))
}

type conversationTarget struct {
	conversationID string
	sessionSecret  string
	hostRuntime    string
	appDataDir     string
	updatedAtMs    int64
}

type bridgeTarget struct {
	sessionID      core.SessionId
	conversationID string
	sessionSecret  string
	updatedAtMs    int64
}

func loadAntigravitySessionMappings(stateDir string) map[string]conversationTarget {
	mappings := make(map[string]conversationTarget)
	entries, err := os.ReadDir(stateDir)
	if err != nil {
		return mappings
	}
	for _, entry := range entries {
		if entry.IsDir() || filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(stateDir, entry.Name()))
		if err != nil {
			continue
		}
		var state hooks.AntigravityConversationState
		if json.Unmarshal(raw, &state) != nil {
			continue
		}
		sid, ok1 := client.NonEmptyTrimmedPtr(state.SessionID)
		sec, ok2 := client.NonEmptyTrimmedPtr(state.SessionSecret)
		if !ok1 || !ok2 || strings.TrimSpace(state.ConversationID) == "" {
			continue
		}
		hostRT, _ := client.NonEmptyTrimmedPtr(state.HostRuntime)
		appDir, _ := client.NonEmptyTrimmedPtr(state.AppDataDir)
		if prev, exists := mappings[sid]; !exists || state.UpdatedAtMs >= prev.updatedAtMs {
			mappings[sid] = conversationTarget{
				conversationID: state.ConversationID,
				sessionSecret:  sec,
				hostRuntime:    hostRT,
				appDataDir:     appDir,
				updatedAtMs:    state.UpdatedAtMs,
			}
		}
	}
	return mappings
}

type wireSessionRow struct {
	SessionID   string `json:"session_id"`
	Vendor      string `json:"vendor"`
	Mode        string `json:"mode"`
	Status      string `json:"status"`
	UnreadCount int    `json:"unread_count"`
}

func isSessionEligibleForDrain(row wireSessionRow) bool {
	return row.Vendor == "antigravity" &&
		row.UnreadCount > 0 &&
		row.Mode == string(core.RegisterModeListen) &&
		row.Status != string(core.RecipientStatusListening)
}

func matchAntigravityTargets(
	sessions []wireSessionRow,
	mappings map[string]conversationTarget,
	bridgeAppDataDir string,
) []bridgeTarget {
	cleanBridgeDir, hasBridgeDir := client.NonEmptyTrimmed(bridgeAppDataDir)
	var out []bridgeTarget
	for _, row := range sessions {
		if !isSessionEligibleForDrain(row) {
			continue
		}
		target, ok := mappings[row.SessionID]
		if !ok {
			continue
		}
		if target.hostRuntime == "cli" || target.hostRuntime == "ide" {
			continue
		}
		if hasBridgeDir && target.appDataDir != "" && cleanBridgeDir != target.appDataDir {
			continue
		}
		parsedSID, err := core.ParseSessionId(row.SessionID)
		if err != nil {
			continue
		}
		out = append(out, bridgeTarget{
			sessionID:      parsedSID,
			conversationID: target.conversationID,
			sessionSecret:  target.sessionSecret,
			updatedAtMs:    target.updatedAtMs,
		})
	}
	return out
}

func formatBridgePayload(waitResult map[string]any, fmtCfg display.DisplayFormat) (string, bool) {
	if rendered, ok := waitResult["rendered"].(string); ok {
		if trimmed := strings.TrimSpace(rendered); trimmed != "" {
			return trimmed, true
		}
	}
	msgs, ok := waitResult["messages"].([]any)
	if !ok || len(msgs) == 0 {
		return "", false
	}

	cards := make([]string, 0, len(msgs))
	for _, raw := range msgs {
		item, ok := raw.(map[string]any)
		if !ok {
			continue
		}
		meta := map[string]string{}
		if rawMeta, ok := item["metadata"].(map[string]any); ok {
			for k, v := range rawMeta {
				if s, ok := v.(string); ok {
					meta[k] = s
				}
			}
		}
		var threadPtr *string
		if t, ok := item["thread_id"].(string); ok && strings.TrimSpace(t) != "" {
			trimmed := strings.TrimSpace(t)
			threadPtr = &trimmed
		}
		body, _ := item["body"].(string)
		from, _ := item["from_session"].(string)
		if from == "" {
			from = "unknown"
		}
		var id int64
		if f, ok := item["id"].(float64); ok {
			id = int64(f)
		}

		if from == core.BrokerSystemSessionID && alerts.IsBrokerAlertMetadata(meta) {
			card := display.BuildBrokerAlertCardParts(id, threadPtr, body, meta, fmtCfg)
			cards = append(cards, display.RenderCard(card, display.CardRenderContext{
				Fmt:    fmtCfg,
				Target: display.PlainTarget(),
			}))
			continue
		}

		headerParts := []string{
			fmtCfg.SessionEmoji + fmtCfg.FieldConnector + from,
		}
		if threadPtr != nil {
			t := *threadPtr
			if fmtCfg.QuoteThread {
				t = fmt.Sprintf("%q", t)
			}
			headerParts = append(headerParts, fmtCfg.ThreadEmoji+fmtCfg.FieldConnector+t)
		}
		idStr := "?"
		if id > 0 {
			idStr = strconv.FormatInt(id, 10)
		}
		headerParts = append(headerParts, fmtCfg.SequenceEmoji+fmtCfg.FieldConnector+idStr)
		header := fmtCfg.InboundPrefix + " " + strings.Join(headerParts, fmtCfg.GroupSeparator)
		if body == "" {
			cards = append(cards, header)
		} else {
			cards = append(cards, header+"\n"+body)
		}
	}
	if len(cards) == 0 {
		return "", false
	}
	joined := strings.Join(cards, "\n\n")
	var awareness *query.CallerAwareness
	if rawAw, ok := waitResult["caller_awareness"]; ok && rawAw != nil {
		if b, err := json.Marshal(rawAw); err == nil {
			var parsed query.CallerAwareness
			if json.Unmarshal(b, &parsed) == nil {
				awareness = &parsed
			}
		}
	}
	return display.AppendAwarenessFooter(joined, awareness, fmtCfg), true
}

type pushBridgeCycleReport struct {
	delivered int
	failed    int
}

type pushBridgeBackoff struct {
	base    time.Duration
	max     time.Duration
	current time.Duration
}

func newPushBridgeBackoff(base, maxDelay time.Duration) *pushBridgeBackoff {
	if maxDelay < base {
		maxDelay = base
	}
	return &pushBridgeBackoff{base: base, max: maxDelay, current: base}
}

func (b *pushBridgeBackoff) nextDelay(hadFailure bool) time.Duration {
	if !hadFailure {
		b.current = b.base
		return b.base
	}
	d := b.current
	b.current = min(b.current*2, b.max)
	return d
}

// pushBridgeMCPClient is a minimal Streamable HTTP MCP client for calling wait(timeout_seconds: 0).
type pushBridgeMCPClient struct {
	mcpURL       string
	mcpSessionID string
	httpClient   *http.Client
	nextID       atomic.Uint64
}

func connectPushBridgeMCPClient(ctx context.Context, mcpURL string, timeout time.Duration) (*pushBridgeMCPClient, error) {
	dialer := &net.Dialer{Timeout: min(timeout, client.DefaultConnectTimeout)}
	hc := &http.Client{
		Timeout: timeout,
		Transport: &http.Transport{
			Proxy:       nil,
			DialContext: dialer.DialContext,
		},
	}
	c := &pushBridgeMCPClient{
		mcpURL:     mcpURL,
		httpClient: hc,
	}
	c.nextID.Store(1)

	initPayload := map[string]any{
		"jsonrpc": "2.0",
		"id":      c.nextID.Add(1) - 1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": proxy.DefaultProtocolVersion,
			"capabilities":    map[string]any{},
			"clientInfo": map[string]any{
				"name":    "agentelegraph-push-bridge",
				"version": Version,
			},
		},
	}
	sid, _, err := c.postJSONRPC(ctx, initPayload)
	if err != nil {
		return nil, err
	}
	c.mcpSessionID = sid

	notif := map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	}
	_, _, _ = c.postJSONRPC(ctx, notif)
	return c, nil
}

func (c *pushBridgeMCPClient) postJSONRPC(ctx context.Context, payload map[string]any) (string, map[string]any, error) {
	raw, err := json.Marshal(payload)
	if err != nil {
		return "", nil, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, c.mcpURL, bytes.NewReader(raw))
	if err != nil {
		return "", nil, err
	}
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Content-Type", "application/json")
	if c.mcpSessionID != "" {
		req.Header.Set(protocol.HeaderMCPSessionID, c.mcpSessionID)
	}
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return "", nil, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", nil, fmt.Errorf("MCP HTTP %d", resp.StatusCode)
	}
	sid := strings.TrimSpace(resp.Header.Get(protocol.HeaderMCPSessionID))
	bodyBytes, err := io.ReadAll(resp.Body)
	if err != nil {
		return sid, nil, err
	}
	trimmed := strings.TrimSpace(string(bodyBytes))
	if trimmed == "" {
		return sid, nil, nil
	}
	// Handle either application/json or simple text/event-stream data lines.
	if strings.Contains(strings.ToLower(resp.Header.Get("Content-Type")), "text/event-stream") {
		for _, line := range strings.Split(trimmed, "\n") {
			line = strings.TrimSpace(line)
			if data, ok := strings.CutPrefix(line, "data:"); ok {
				var env map[string]any
				if json.Unmarshal([]byte(strings.TrimSpace(data)), &env) == nil {
					if _, hasRes := env["result"]; hasRes {
						return sid, env, nil
					}
					if _, hasErr := env["error"]; hasErr {
						return sid, env, nil
					}
				}
			}
		}
		return sid, nil, fmt.Errorf("SSE response contained no JSON-RPC frame")
	}
	var env map[string]any
	if err := json.Unmarshal([]byte(trimmed), &env); err != nil {
		return sid, nil, err
	}
	return sid, env, nil
}

func (c *pushBridgeMCPClient) callTool(ctx context.Context, name string, args map[string]any) (map[string]any, error) {
	payload := map[string]any{
		"jsonrpc": "2.0",
		"id":      c.nextID.Add(1) - 1,
		"method":  "tools/call",
		"params": map[string]any{
			"name":      name,
			"arguments": args,
		},
	}
	_, env, err := c.postJSONRPC(ctx, payload)
	if err != nil {
		return nil, err
	}
	if env == nil {
		return nil, fmt.Errorf("empty MCP response")
	}
	if errObj, exists := env["error"]; exists && errObj != nil {
		return nil, fmt.Errorf("MCP JSON-RPC error: %v", errObj)
	}
	res, ok := env["result"].(map[string]any)
	if !ok {
		return nil, fmt.Errorf("missing result in MCP response")
	}
	return proxy.UnwrapToolCallResult(res)
}

func (c *pushBridgeMCPClient) deleteSession() {
	defer c.httpClient.CloseIdleConnections()
	if c.mcpSessionID == "" {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 500*time.Millisecond)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodDelete, c.mcpURL, nil)
	if err != nil {
		return
	}
	req.Header.Set(protocol.HeaderMCPSessionID, c.mcpSessionID)
	resp, err := c.httpClient.Do(req)
	if err == nil {
		_ = resp.Body.Close()
	}
}

func newLoopbackHTTPClient(timeout time.Duration) *http.Client {
	return &http.Client{
		Transport: &http.Transport{
			Proxy: nil,
			DialContext: (&net.Dialer{
				Timeout: min(timeout, client.DefaultConnectTimeout),
			}).DialContext,
		},
	}
}

func runPushBridgeWithRunner(
	ctx context.Context,
	cfg pushBridgeConfig,
	runner agentAPIRunner,
	stderr io.Writer,
) error {
	if cfg.harness == "antigravity-app" && (cfg.bridgeHostRuntime == "cli" || cfg.bridgeHostRuntime == "ide") {
		_, _ = fmt.Fprintf(stderr, "agentelegraph push-bridge (%s): detected non-App Antigravity runtime (%s); exiting cleanly\n", cfg.harness, cfg.bridgeHostRuntime)
		return nil
	}

	executable, found := runner.ResolveExecutable()
	if !found {
		_, _ = fmt.Fprintf(stderr, "agentelegraph push-bridge (%s): `%s` executable not found on PATH; exiting cleanly\n", cfg.harness, agentAPIExecutable)
		return nil
	}

	queryHTTP := newLoopbackHTTPClient(client.DefaultClientTimeout)
	defer queryHTTP.CloseIdleConnections()

	mcpClients := make(map[string]*pushBridgeMCPClient)
	ownershipCache := make(map[string]bool)
	defer func() {
		for _, c := range mcpClients {
			c.deleteSession()
		}
	}()

	backoff := newPushBridgeBackoff(cfg.pollInterval, pushBridgeMaxBackoffDelay)

	for {
		if ctx.Err() != nil {
			return nil
		}
		report := runPushBridgeCycle(ctx, cfg, queryHTTP, mcpClients, ownershipCache, runner, executable)
		if cfg.once {
			if report.failed > 0 {
				return &ExitError{Code: 1, Err: fmt.Errorf("push-bridge cycle completed with %d failure(s)", report.failed)}
			}
			return nil
		}

		delay := backoff.nextDelay(report.failed > 0)
		timer := time.NewTimer(delay)
		select {
		case <-ctx.Done():
			timer.Stop()
			return nil
		case <-timer.C:
		}
	}
}

func queryBrokerSessions(ctx context.Context, baseURL string, timeout time.Duration, sessionID string) ([]wireSessionRow, error) {
	hc := newLoopbackHTTPClient(timeout)
	defer hc.CloseIdleConnections()
	return queryBrokerSessionsWithClient(ctx, hc, baseURL, timeout, sessionID)
}

func queryBrokerSessionsWithClient(ctx context.Context, hc *http.Client, baseURL string, timeout time.Duration, sessionID string) ([]wireSessionRow, error) {
	q := query.Query{View: query.QueryViewSessions}
	if strings.TrimSpace(sessionID) != "" {
		sid := strings.TrimSpace(sessionID)
		q.Sessions = &query.SessionSelector{SessionID: &sid}
	}
	payload, err := json.Marshal(q)
	if err != nil {
		return nil, err
	}
	reqCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	req, err := http.NewRequestWithContext(reqCtx, http.MethodPost, strings.TrimRight(baseURL, "/")+"/query", bytes.NewReader(payload))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err := hc.Do(req)
	if err != nil {
		return nil, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("POST /query HTTP %d", resp.StatusCode)
	}
	var wire struct {
		View  string           `json:"view"`
		Items []wireSessionRow `json:"items"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&wire); err != nil {
		return nil, err
	}
	if wire.View != string(query.QueryViewSessions) {
		return nil, nil
	}
	return wire.Items, nil
}

func runPushBridgeCycle(
	ctx context.Context,
	cfg pushBridgeConfig,
	queryHTTP *http.Client,
	mcpClients map[string]*pushBridgeMCPClient,
	ownershipCache map[string]bool,
	runner agentAPIRunner,
	executable string,
) pushBridgeCycleReport {
	var report pushBridgeCycleReport

	blockedConvs := make(map[string]bool)
	if cfg.stateDir != "" {
		pending := loadPendingOutboxEntries(cfg.stateDir)
		for convID, entries := range pending {
			for _, stored := range entries {
				if err := runner.SendMessage(ctx, executable, stored.entry.ConversationID, stored.entry.Payload, cfg.agentAPITimeout); err != nil {
					report.failed++
					blockedConvs[convID] = true
					break
				}
				removeOutboxEntry(stored.path)
				report.delivered++
			}
		}
	}

	sessions, err := queryBrokerSessionsWithClient(ctx, queryHTTP, cfg.baseURL, client.DefaultClientTimeout, "")
	if err != nil {
		report.failed++
		return report
	}
	if cfg.stateDir == "" {
		return report
	}

	mappings := loadAntigravitySessionMappings(cfg.stateDir)

	// Evict stale MCP clients.
	activeSet := make(map[string]bool, len(sessions))
	for _, s := range sessions {
		activeSet[s.SessionID] = true
	}
	for sid, c := range mcpClients {
		if !activeSet[sid] {
			c.deleteSession()
			delete(mcpClients, sid)
		} else if _, ok := mappings[sid]; !ok {
			c.deleteSession()
			delete(mcpClients, sid)
		}
	}

	targets := matchAntigravityTargets(sessions, mappings, cfg.bridgeAppDataDir)
	for _, target := range targets {
		if blockedConvs[target.conversationID] {
			continue
		}

		cacheKey := fmt.Sprintf("%s:%d", target.conversationID, target.updatedAtMs)
		owned, cached := ownershipCache[cacheKey]
		if !cached {
			isOwned, err := runner.VerifyConversation(ctx, executable, target.conversationID, cfg.agentAPITimeout)
			if err != nil {
				report.failed++
				continue
			}
			ownershipCache[cacheKey] = isOwned
			owned = isOwned
		}
		if !owned {
			continue
		}

		// Re-check liveness before draining so a newly parked wait listener is never raced.
		sidStr := target.sessionID.String()
		recheckSessions, err := queryBrokerSessionsWithClient(ctx, queryHTTP, cfg.baseURL, client.DefaultClientTimeout, sidStr)
		if err != nil {
			report.failed++
			continue
		}
		stillEligible := false
		for _, row := range recheckSessions {
			if row.SessionID == sidStr && isSessionEligibleForDrain(row) {
				stillEligible = true
				break
			}
		}
		if !stillEligible {
			continue
		}

		mcpClient, ok := mcpClients[sidStr]
		if !ok {
			c, err := connectPushBridgeMCPClient(ctx, cfg.mcpURL, client.DefaultClientTimeout)
			if err != nil {
				report.failed++
				continue
			}
			mcpClients[sidStr] = c
			mcpClient = c
		}

		waitRes, err := mcpClient.callTool(ctx, "wait", map[string]any{
			"session_id":      sidStr,
			"session_secret":  target.sessionSecret,
			"timeout_seconds": 0,
		})
		if err != nil {
			mcpClient.deleteSession()
			delete(mcpClients, sidStr)
			report.failed++
			continue
		}

		payload, ok := formatBridgePayload(waitRes, cfg.display)
		if !ok {
			continue
		}

		outboxPath, _ := persistOutboxEntry(cfg.stateDir, sidStr, target.conversationID, payload)
		if err := runner.SendMessage(ctx, executable, target.conversationID, payload, cfg.agentAPITimeout); err != nil {
			report.failed++
			continue
		}
		if outboxPath != "" {
			removeOutboxEntry(outboxPath)
		}
		report.delivered++
	}

	return report
}
