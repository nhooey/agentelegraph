package muxe2e

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/nhooey/agentelegraph/internal/setup"
)

// ExpectedMCPTools lists the 6 expected tool names in alphabetical order.
var ExpectedMCPTools = []string{"ack", "query", "register", "revoke", "send", "wait"}

// MCPToolDefinition represents one entry from MCP `tools/list`.
type MCPToolDefinition struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	InputSchema struct {
		Type string `json:"type"`
	} `json:"inputSchema"`
}

// ToolValidation holds the result of validating `tools/list` schemas.
type ToolValidation struct {
	OK      bool
	Present []string
	Missing []string
	Error   string
}

// ProbeOutcome holds the result of probing an MCP Streamable HTTP endpoint.
type ProbeOutcome struct {
	OK           bool     `json:"ok"`
	ServerName   string   `json:"server_name"`
	Tools        []string `json:"tools"`
	MissingTools []string `json:"missing_tools"`
	Error        string   `json:"error,omitempty"`
}

// ValidateToolDefinitions verifies all 6 canonical tools exist with non-empty descriptions and object schemas.
func ValidateToolDefinitions(tools []MCPToolDefinition) ToolValidation {
	byName := make(map[string]MCPToolDefinition, len(tools))
	present := make([]string, 0, len(tools))
	for _, t := range tools {
		if _, dup := byName[t.Name]; !dup {
			present = append(present, t.Name)
		}
		byName[t.Name] = t
	}
	sort.Strings(present)

	var missing []string
	for _, name := range ExpectedMCPTools {
		if _, ok := byName[name]; !ok {
			missing = append(missing, name)
		}
	}
	if len(missing) > 0 {
		return ToolValidation{
			OK:      false,
			Present: present,
			Missing: missing,
			Error:   fmt.Sprintf("missing expected MCP tools: %s", strings.Join(missing, ", ")),
		}
	}

	var invalid []string
	for _, name := range ExpectedMCPTools {
		tool := byName[name]
		if tool.InputSchema.Type != "object" || strings.TrimSpace(tool.Description) == "" {
			invalid = append(invalid, name)
		}
	}
	if len(invalid) > 0 {
		return ToolValidation{
			OK:      false,
			Present: present,
			Error:   fmt.Sprintf("tools with invalid schema or empty description: %s", strings.Join(invalid, ", ")),
		}
	}
	return ToolValidation{OK: true, Present: present}
}

// --- Thin MCP JSON-RPC client (Direct HTTP & Stdio Proxy) ---

type mcpRPCClient interface {
	ListTools(ctx context.Context) ([]MCPToolDefinition, error)
	CallTool(ctx context.Context, name string, args map[string]any, timeout time.Duration) (map[string]any, error)
	Close()
}

type directHTTPMCPClient struct {
	mcpURL     string
	clientName string
	sessionID  string
	nextID     atomic.Uint64
	httpClient *http.Client
	mu         sync.Mutex
}

func connectDirectHTTPMCP(ctx context.Context, mcpURL, clientName string, timeout time.Duration) (*directHTTPMCPClient, string, error) {
	c := &directHTTPMCPClient{
		mcpURL:     mcpURL,
		clientName: clientName,
		httpClient: &http.Client{
			Transport: &http.Transport{Proxy: nil},
		},
	}
	res, err := c.rpc(ctx, "initialize", map[string]any{
		"protocolVersion": "2025-03-26",
		"capabilities":    map[string]any{},
		"clientInfo":      map[string]any{"name": clientName, "version": "0.1.0"},
	}, timeout)
	if err != nil {
		return nil, "", err
	}
	serverName := ""
	if info, ok := res["serverInfo"].(map[string]any); ok {
		serverName, _ = info["name"].(string)
	}
	_ = c.notify(ctx, "notifications/initialized", timeout)
	return c, serverName, nil
}

func (c *directHTTPMCPClient) notify(ctx context.Context, method string, timeout time.Duration) error {
	reqCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	body, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "method": method})
	req, err := http.NewRequestWithContext(reqCtx, http.MethodPost, c.mcpURL, bytes.NewReader(body))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	c.mu.Lock()
	sid := c.sessionID
	c.mu.Unlock()
	if sid != "" {
		req.Header.Set("Mcp-Session-Id", sid)
	}
	resp, err := c.httpClient.Do(req)
	if err != nil {
		return err
	}
	_ = resp.Body.Close()
	return nil
}

func (c *directHTTPMCPClient) rpc(ctx context.Context, method string, params map[string]any, timeout time.Duration) (map[string]any, error) {
	reqCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	id := c.nextID.Add(1)
	body, err := json.Marshal(map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"method":  method,
		"params":  params,
	})
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(reqCtx, http.MethodPost, c.mcpURL, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	c.mu.Lock()
	sid := c.sessionID
	c.mu.Unlock()
	if sid != "" {
		req.Header.Set("Mcp-Session-Id", sid)
	}

	resp, err := c.httpClient.Do(req)
	if err != nil {
		return nil, err
	}
	defer func() { _ = resp.Body.Close() }()

	if newSID := resp.Header.Get("Mcp-Session-Id"); newSID != "" {
		c.mu.Lock()
		c.sessionID = newSID
		c.mu.Unlock()
	}

	raw, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, err
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}

	jsonBytes := extractJSONFromHTTPOrSSE(resp.Header.Get("Content-Type"), raw)
	var envelope struct {
		Result map[string]any `json:"result"`
		Error  any            `json:"error"`
	}
	if err := json.Unmarshal(jsonBytes, &envelope); err != nil {
		return nil, fmt.Errorf("decode JSON-RPC response: %w", err)
	}
	if envelope.Error != nil {
		return nil, fmt.Errorf("JSON-RPC error: %v", envelope.Error)
	}
	return envelope.Result, nil
}

func extractJSONFromHTTPOrSSE(contentType string, raw []byte) []byte {
	if !strings.Contains(strings.ToLower(contentType), "text/event-stream") {
		return raw
	}
	var lastData []byte
	for line := range strings.SplitSeq(string(raw), "\n") {
		if data, ok := strings.CutPrefix(strings.TrimSpace(line), "data:"); ok {
			trimmed := strings.TrimSpace(data)
			if trimmed != "" {
				lastData = []byte(trimmed)
			}
		}
	}
	if len(lastData) > 0 {
		return lastData
	}
	return raw
}

func (c *directHTTPMCPClient) ListTools(ctx context.Context) ([]MCPToolDefinition, error) {
	res, err := c.rpc(ctx, "tools/list", map[string]any{}, 15*time.Second)
	if err != nil {
		return nil, err
	}
	return decodeToolsList(res)
}

func (c *directHTTPMCPClient) CallTool(ctx context.Context, name string, args map[string]any, timeout time.Duration) (map[string]any, error) {
	res, err := c.rpc(ctx, "tools/call", map[string]any{"name": name, "arguments": args}, timeout)
	if err != nil {
		// Reconnect once if session expired (e.g. after broker restart).
		if strings.Contains(err.Error(), "HTTP 404") || strings.Contains(err.Error(), "connection refused") {
			if fresh, _, rerr := connectDirectHTTPMCP(ctx, c.mcpURL, c.clientName, 15*time.Second); rerr == nil {
				c.mu.Lock()
				c.sessionID = fresh.sessionID
				c.mu.Unlock()
				res, err = c.rpc(ctx, "tools/call", map[string]any{"name": name, "arguments": args}, timeout)
			}
		}
		if err != nil {
			return nil, err
		}
	}
	return unwrapToolCallResult(res)
}

func (c *directHTTPMCPClient) Close() {
	if c.httpClient != nil {
		c.httpClient.CloseIdleConnections()
	}
}

type stdioProxyMCPClient struct {
	cmd     *exec.Cmd
	stdin   io.WriteCloser
	writeMu sync.Mutex
	pendMu  sync.Mutex
	pending map[uint64]chan map[string]any
	nextID  atomic.Uint64
}

func connectStdioProxyMCP(ctx context.Context, brokerBin, mcpURL, clientName string) (*stdioProxyMCPClient, error) {
	proxyArgs := setup.ProxyArgsForBrokerURL(mcpURL)
	cmd := exec.Command(brokerBin, proxyArgs...)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return nil, err
	}
	cmd.Stderr = nil
	if err := cmd.Start(); err != nil {
		return nil, fmt.Errorf("spawn %s mcp-proxy: %w", brokerBin, err)
	}

	c := &stdioProxyMCPClient{
		cmd:     cmd,
		stdin:   stdin,
		pending: make(map[uint64]chan map[string]any),
	}

	go func() {
		scanner := bufio.NewScanner(stdout)
		scanner.Buffer(make([]byte, 0, 64*1024), 4*1024*1024)
		for scanner.Scan() {
			trimmed := strings.TrimSpace(scanner.Text())
			if trimmed == "" {
				continue
			}
			var env map[string]any
			if err := json.Unmarshal([]byte(trimmed), &env); err != nil {
				continue
			}
			if idFloat, ok := env["id"].(float64); ok {
				id := uint64(idFloat)
				c.pendMu.Lock()
				ch, exists := c.pending[id]
				delete(c.pending, id)
				c.pendMu.Unlock()
				if exists {
					ch <- env
				}
			}
		}
		c.pendMu.Lock()
		for id, ch := range c.pending {
			close(ch)
			delete(c.pending, id)
		}
		c.pendMu.Unlock()
	}()

	if _, err := c.rpc(ctx, "initialize", map[string]any{
		"protocolVersion": "2025-03-26",
		"capabilities":    map[string]any{},
		"clientInfo":      map[string]any{"name": clientName, "version": "0.1.0"},
	}, 15*time.Second); err != nil {
		c.Close()
		return nil, err
	}
	_ = c.writeFrame(map[string]any{"jsonrpc": "2.0", "method": "notifications/initialized"})
	return c, nil
}

func (c *stdioProxyMCPClient) writeFrame(frame map[string]any) error {
	raw, err := json.Marshal(frame)
	if err != nil {
		return err
	}
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	_, err = c.stdin.Write(append(raw, '\n'))
	return err
}

func (c *stdioProxyMCPClient) rpc(ctx context.Context, method string, params map[string]any, timeout time.Duration) (map[string]any, error) {
	id := c.nextID.Add(1)
	ch := make(chan map[string]any, 1)
	c.pendMu.Lock()
	c.pending[id] = ch
	c.pendMu.Unlock()

	if err := c.writeFrame(map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"method":  method,
		"params":  params,
	}); err != nil {
		c.pendMu.Lock()
		delete(c.pending, id)
		c.pendMu.Unlock()
		return nil, err
	}

	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case env, ok := <-ch:
		if !ok {
			return nil, fmt.Errorf("mcp-proxy closed before responding")
		}
		if rpcErr := env["error"]; rpcErr != nil {
			return nil, fmt.Errorf("JSON-RPC error: %v", rpcErr)
		}
		res, _ := env["result"].(map[string]any)
		return res, nil
	case <-timer.C:
		c.pendMu.Lock()
		delete(c.pending, id)
		c.pendMu.Unlock()
		return nil, fmt.Errorf("mcp-proxy request %q timed out", method)
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (c *stdioProxyMCPClient) ListTools(ctx context.Context) ([]MCPToolDefinition, error) {
	res, err := c.rpc(ctx, "tools/list", map[string]any{}, 15*time.Second)
	if err != nil {
		return nil, err
	}
	return decodeToolsList(res)
}

func (c *stdioProxyMCPClient) CallTool(ctx context.Context, name string, args map[string]any, timeout time.Duration) (map[string]any, error) {
	res, err := c.rpc(ctx, "tools/call", map[string]any{"name": name, "arguments": args}, timeout)
	if err != nil {
		return nil, err
	}
	return unwrapToolCallResult(res)
}

func (c *stdioProxyMCPClient) Close() {
	_ = c.stdin.Close()
	if c.cmd.Process != nil {
		done := make(chan struct{})
		go func() {
			_ = c.cmd.Wait()
			close(done)
		}()
		select {
		case <-done:
		case <-time.After(2 * time.Second):
			_ = c.cmd.Process.Kill()
		}
	}
}

func decodeToolsList(res map[string]any) ([]MCPToolDefinition, error) {
	raw, err := json.Marshal(res)
	if err != nil {
		return nil, err
	}
	var parsed struct {
		Tools []MCPToolDefinition `json:"tools"`
	}
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return nil, fmt.Errorf("tools/list decode: %w", err)
	}
	return parsed.Tools, nil
}

func unwrapToolCallResult(res map[string]any) (map[string]any, error) {
	if isErr, _ := res["isError"].(bool); isErr {
		if sc, ok := res["structuredContent"].(map[string]any); ok {
			return nil, fmt.Errorf("tool error: %v", sc)
		}
		return nil, fmt.Errorf("tool call returned isError=true")
	}
	if sc, ok := res["structuredContent"].(map[string]any); ok {
		return sc, nil
	}
	if content, ok := res["content"].([]any); ok {
		for _, item := range content {
			m, ok := item.(map[string]any)
			if !ok {
				continue
			}
			if text, ok := m["text"].(string); ok {
				var parsed map[string]any
				if json.Unmarshal([]byte(text), &parsed) == nil {
					return parsed, nil
				}
			}
		}
	}
	return res, nil
}

// ProbeMCPEndpoint verifies MCP initialize, serverInfo.name == "agentelegraph", and all 6 tools.
func ProbeMCPEndpoint(ctx context.Context, mcpURL string, timeout time.Duration) ProbeOutcome {
	expectedAll := make([]string, len(ExpectedMCPTools))
	copy(expectedAll, ExpectedMCPTools)

	c, serverName, err := connectDirectHTTPMCP(ctx, mcpURL, "agentelegraph-mux-e2e-probe", timeout)
	if err != nil {
		return ProbeOutcome{OK: false, MissingTools: expectedAll, Error: err.Error()}
	}
	defer c.Close()

	tools, err := c.ListTools(ctx)
	if err != nil {
		return ProbeOutcome{OK: false, ServerName: serverName, MissingTools: expectedAll, Error: err.Error()}
	}
	val := ValidateToolDefinitions(tools)
	ok := val.OK && serverName == "agentelegraph"
	errMsg := val.Error
	if val.OK && serverName != "agentelegraph" {
		errMsg = fmt.Sprintf("unexpected serverInfo.name=%q", serverName)
	}
	return ProbeOutcome{
		OK:           ok,
		ServerName:   serverName,
		Tools:        val.Present,
		MissingTools: val.Missing,
		Error:        errMsg,
	}
}

// --- Interactive Mock Peer CLI (`_mock-peer`) ---

// MockPeerArgs holds CLI flags for the hidden `_mock-peer` subcommand.
type MockPeerArgs struct {
	RunID     string
	Role      string
	SessionID string
	Vendor    string
	Workspace string
	MCPURL    string
	Transport TransportArg
	BrokerBin string
	StateFile string
	Resume    bool
}

// PeerCommandKind identifies one parsed REPL command for `_mock-peer`.
type PeerCommandKind string

const (
	PeerCmdNoop     PeerCommandKind = "noop"
	PeerCmdQuit     PeerCommandKind = "quit"
	PeerCmdPing     PeerCommandKind = "ping"
	PeerCmdList     PeerCommandKind = "list"
	PeerCmdWait     PeerCommandKind = "wait"
	PeerCmdBgWait   PeerCommandKind = "bg-wait"
	PeerCmdSend     PeerCommandKind = "send"
	PeerCmdSendSync PeerCommandKind = "send-sync"
	PeerCmdRevoke   PeerCommandKind = "revoke"
	PeerCmdError    PeerCommandKind = "error"
)

// PeerCommand is one parsed REPL command.
type PeerCommand struct {
	Kind             PeerCommandKind
	Target           string
	Body             string
	TimeoutArg       string
	Tag              string
	WaitReplySeconds uint64
	RevokeArg        string
	ErrorMsg         string
}

// ParsePeerCommand parses a single line of `_mock-peer` stdin.
func ParsePeerCommand(rawLine string) PeerCommand {
	stripped := strings.TrimSpace(rawLine)
	if stripped == "" {
		return PeerCommand{Kind: PeerCmdNoop}
	}
	fields := strings.Fields(stripped)
	verb := strings.ToLower(fields[0])
	switch verb {
	case "quit", "exit":
		return PeerCommand{Kind: PeerCmdQuit}
	case "ping":
		return PeerCommand{Kind: PeerCmdPing}
	case "list":
		return PeerCommand{Kind: PeerCmdList}
	case "wait":
		timeoutArg := "15"
		tag := ""
		if len(fields) >= 2 {
			timeoutArg = fields[1]
		}
		if len(fields) >= 3 {
			tag = fields[2]
		}
		return PeerCommand{Kind: PeerCmdWait, TimeoutArg: timeoutArg, Tag: tag}
	case "bg-wait":
		timeoutArg := "30"
		tag := ""
		if len(fields) >= 2 {
			timeoutArg = fields[1]
		}
		if len(fields) >= 3 {
			tag = fields[2]
		}
		return PeerCommand{Kind: PeerCmdBgWait, TimeoutArg: timeoutArg, Tag: tag}
	case "send":
		rest := strings.TrimSpace(stripped[len(fields[0]):])
		target, body, ok := strings.Cut(rest, " ")
		target = strings.TrimSpace(target)
		body = strings.TrimSpace(body)
		if !ok || target == "" || body == "" {
			return PeerCommand{Kind: PeerCmdError, ErrorMsg: "usage: send <to_session> <body>"}
		}
		return PeerCommand{Kind: PeerCmdSend, Target: target, Body: body}
	case "send-sync":
		rest := strings.TrimSpace(stripped[len(fields[0]):])
		target, afterTarget, ok1 := strings.Cut(rest, " ")
		afterTarget = strings.TrimSpace(afterTarget)
		waitRaw, body, ok2 := strings.Cut(afterTarget, " ")
		target = strings.TrimSpace(target)
		waitRaw = strings.TrimSpace(waitRaw)
		body = strings.TrimSpace(body)
		if !ok1 || !ok2 || target == "" || body == "" {
			return PeerCommand{Kind: PeerCmdError, ErrorMsg: "usage: send-sync <to_session> <wait_reply_seconds> <body>"}
		}
		secs, err := strconv.ParseUint(waitRaw, 10, 64)
		if err != nil || secs == 0 {
			return PeerCommand{Kind: PeerCmdError, ErrorMsg: fmt.Sprintf("invalid wait_reply_seconds for send-sync: %s", waitRaw)}
		}
		return PeerCommand{Kind: PeerCmdSendSync, Target: target, WaitReplySeconds: secs, Body: body}
	case "revoke":
		if len(fields) < 2 {
			return PeerCommand{Kind: PeerCmdError, ErrorMsg: "usage: revoke <message_id|last>"}
		}
		return PeerCommand{Kind: PeerCmdRevoke, RevokeArg: fields[1]}
	default:
		return PeerCommand{Kind: PeerCmdError, ErrorMsg: fmt.Sprintf("unknown command: %s", verb)}
	}
}

type mockPeerStateFile struct {
	SessionID     string `json:"session_id"`
	SessionSecret string `json:"session_secret"`
}

// RunInteractivePeer executes the hidden `_mock-peer` REPL inside a mux pane.
func RunInteractivePeer(args MockPeerArgs, stdin io.Reader, stdout io.Writer) int {
	emit := func(line string) {
		_, _ = fmt.Fprintln(stdout, line)
	}

	if pidPath := strings.TrimSpace(os.Getenv("AGENTELEGRAPH_E2E_PID_FILE")); pidPath != "" {
		_ = os.WriteFile(pidPath, []byte(fmt.Sprintf("%d\n", os.Getpid())), 0o600)
	}

	sessionID := args.SessionID
	cachedSecret := ""
	if args.Resume {
		if args.StateFile == "" {
			emit("[FATAL] --resume requires --state-file")
			return ExitFail
		}
		raw, err := os.ReadFile(args.StateFile)
		if err != nil {
			emit(fmt.Sprintf("[FATAL] resume load failed: %v", err))
			return ExitFail
		}
		var saved mockPeerStateFile
		if err := json.Unmarshal(raw, &saved); err != nil {
			emit(fmt.Sprintf("[FATAL] resume parse failed: %v", err))
			return ExitFail
		}
		sessionID = saved.SessionID
		cachedSecret = saved.SessionSecret
	} else if strings.TrimSpace(sessionID) == "" {
		emit("[FATAL] --session-id is required unless --resume is set")
		return ExitFail
	}

	emit(fmt.Sprintf("[BANNER] agentelegraph-e2e=%s role=%s session_id=%s mcp_url=%s transport=%s",
		args.RunID, args.Role, sessionID, args.MCPURL, args.Transport))

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	clientName := fmt.Sprintf("agentelegraph-e2e-%s-%s", args.RunID, args.Role)
	var transport mcpRPCClient
	var err error
	if args.Transport == TransportStdioProxy {
		brokerBin := args.BrokerBin
		if brokerBin == "" {
			brokerBin = "agentelegraph"
		}
		transport, err = connectStdioProxyMCP(ctx, brokerBin, args.MCPURL, clientName)
	} else {
		transport, _, err = connectDirectHTTPMCP(ctx, args.MCPURL, clientName, 15*time.Second)
	}
	if err != nil {
		emit(fmt.Sprintf("[FATAL] MCP initialize failed: %v", err))
		return ExitFail
	}
	defer transport.Close()

	tools, err := transport.ListTools(ctx)
	if err != nil {
		emit(fmt.Sprintf("[FATAL] tools/list failed: %v", err))
		return ExitFail
	}
	val := ValidateToolDefinitions(tools)
	if !val.OK {
		emit(fmt.Sprintf("[FATAL] tool schema verification failed: %s", val.Error))
		return ExitFail
	}
	emit("[TOOLS] " + strings.Join(val.Present, ","))

	regArgs := map[string]any{
		"session_id":  sessionID,
		"vendor":      args.Vendor,
		"workspace":   args.Workspace,
		"mode":        "listen",
		"description": fmt.Sprintf("agentelegraph-e2e %s %s", args.RunID, args.Role),
	}
	if cachedSecret != "" {
		regArgs["session_secret"] = cachedSecret
	}
	regRes, err := transport.CallTool(ctx, "register", regArgs, 15*time.Second)
	if err != nil {
		emit(fmt.Sprintf("[FATAL] register failed: %v", err))
		return ExitFail
	}
	sessionSecret, _ := regRes["session_secret"].(string)
	if sessionSecret == "" {
		emit("[FATAL] register did not return session_secret")
		return ExitFail
	}
	if args.StateFile != "" {
		if encoded, err := json.MarshalIndent(mockPeerStateFile{
			SessionID:     sessionID,
			SessionSecret: sessionSecret,
		}, "", "  "); err == nil {
			_ = os.WriteFile(args.StateFile, append(encoded, '\n'), 0o600)
		}
	}

	created, _ := regRes["created"].(bool)
	var peerIDs []string
	if peers, ok := regRes["active_peers"].([]any); ok {
		for _, p := range peers {
			if m, ok := p.(map[string]any); ok {
				if id, ok := m["session_id"].(string); ok {
					peerIDs = append(peerIDs, id)
				}
			}
		}
	}
	sort.Strings(peerIDs)
	if args.Resume {
		emit(fmt.Sprintf("[RESUMED] session_id=%s created=%v peers=%s", sessionID, created, strings.Join(peerIDs, ",")))
	} else {
		emit(fmt.Sprintf("[REGISTERED] session_id=%s created=%v peers=%s", sessionID, created, strings.Join(peerIDs, ",")))
	}
	emit("[READY] " + sessionID)

	var lastSentID int64
	hasLastSent := false
	emitWaitResult := func(prefix string, payload map[string]any) {
		if cancelled, _ := payload["cancelled"].(bool); cancelled {
			emit(fmt.Sprintf("[%s_CANCELLED] session_id=%s", prefix, sessionID))
			return
		}
		if restarting, _ := payload["broker_restarting"].(bool); restarting {
			emit(fmt.Sprintf("[%s_RESTARTING] session_id=%s", prefix, sessionID))
			return
		}
		msgs, _ := payload["messages"].([]any)
		if timedOut, _ := payload["timed_out"].(bool); timedOut && len(msgs) == 0 {
			emit(fmt.Sprintf("[%s_TIMEOUT] session_id=%s", prefix, sessionID))
			return
		}
		recvPrefix := "RECV"
		if prefix == "BG_WAIT" {
			recvPrefix = "BG_RECV"
		}
		missingBody := false
		for _, item := range msgs {
			m, _ := item.(map[string]any)
			idStr := "None"
			if idf, ok := m["id"].(float64); ok {
				idStr = strconv.FormatInt(int64(idf), 10)
			}
			from, _ := m["from_session"].(string)
			body, hasBody := m["body"].(string)
			if !hasBody {
				missingBody = true
			}
			emit(fmt.Sprintf("[%s] id=%s from=%s body=%s", recvPrefix, idStr, from, body))
		}
		if missingBody {
			if rendered, ok := payload["rendered"].(string); ok {
				for line := range strings.SplitSeq(rendered, "\n") {
					emit(line)
				}
			}
		}
	}

	lineCh := make(chan string)
	go func() {
		scanner := bufio.NewScanner(stdin)
		for scanner.Scan() {
			lineCh <- scanner.Text()
		}
		close(lineCh)
	}()

	for {
		_, _ = fmt.Fprint(stdout, "agentelegraph-peer> ")
		select {
		case <-ctx.Done():
			emit("[SIGNAL] shutting down")
			return ExitOK
		case rawLine, ok := <-lineCh:
			if !ok {
				emit("[EOF] " + sessionID)
				return ExitOK
			}
			cmd := ParsePeerCommand(rawLine)
			switch cmd.Kind {
			case PeerCmdNoop:
			case PeerCmdQuit:
				emit("[BYE] " + sessionID)
				return ExitOK
			case PeerCmdPing:
				emit("[PONG]")
			case PeerCmdError:
				emit("[ERR] " + cmd.ErrorMsg)
			case PeerCmdList:
				res, qerr := transport.CallTool(ctx, "query", map[string]any{}, 15*time.Second)
				if qerr != nil {
					emit(fmt.Sprintf("[ERR] query failed: %v", qerr))
					continue
				}
				var ids []string
				if items, ok := res["items"].([]any); ok {
					for _, it := range items {
						if m, ok := it.(map[string]any); ok {
							if id, ok := m["session_id"].(string); ok {
								ids = append(ids, id)
							}
						}
					}
				}
				sort.Strings(ids)
				emit(fmt.Sprintf("[SESSIONS] count=%d ids=%s", len(ids), strings.Join(ids, ",")))
			case PeerCmdSend:
				res, serr := transport.CallTool(ctx, "send", map[string]any{
					"from_session":   sessionID,
					"session_secret": sessionSecret,
					"to_session":     cmd.Target,
					"body":           cmd.Body,
				}, 15*time.Second)
				if serr != nil {
					emit(fmt.Sprintf("[ERR] send failed: %v", serr))
					continue
				}
				msgObj, _ := res["message"].(map[string]any)
				idStr := "None"
				if idf, ok := msgObj["id"].(float64); ok {
					lastSentID = int64(idf)
					hasLastSent = true
					idStr = strconv.FormatInt(lastSentID, 10)
				}
				stateStr, _ := msgObj["state"].(string)
				if stateStr == "" {
					stateStr = "unknown"
				}
				recipStatus, _ := res["recipient_status"].(string)
				if recipStatus == "" {
					recipStatus = "unknown"
				}
				emit(fmt.Sprintf("[SENT] id=%s to=%s state=%s status=%s", idStr, cmd.Target, stateStr, recipStatus))
			case PeerCmdSendSync:
				timeout := time.Duration(cmd.WaitReplySeconds+15) * time.Second
				res, serr := transport.CallTool(ctx, "send", map[string]any{
					"from_session":       sessionID,
					"session_secret":     sessionSecret,
					"to_session":         cmd.Target,
					"body":               cmd.Body,
					"wait_reply_seconds": cmd.WaitReplySeconds,
				}, timeout)
				if serr != nil {
					emit(fmt.Sprintf("[ERR] send-sync failed: %v", serr))
					continue
				}
				if timedOut, _ := res["reply_timed_out"].(bool); timedOut {
					emit(fmt.Sprintf("[SYNC_TIMEOUT] to=%s", cmd.Target))
					continue
				}
				if reply, ok := res["reply"].(map[string]any); ok {
					idStr := "None"
					if idf, ok := reply["id"].(float64); ok {
						idStr = strconv.FormatInt(int64(idf), 10)
					}
					from, _ := reply["from_session"].(string)
					body, hasBody := reply["body"].(string)
					emit(fmt.Sprintf("[SYNC_REPLY] id=%s from=%s body=%s", idStr, from, body))
					if !hasBody {
						if rendered, ok := res["rendered"].(string); ok {
							for line := range strings.SplitSeq(rendered, "\n") {
								emit(line)
							}
						}
					}
				} else {
					emit("[ERR] send-sync returned without reply or timeout")
				}
			case PeerCmdRevoke:
				var msgID int64
				if strings.EqualFold(cmd.RevokeArg, "last") && hasLastSent {
					msgID = lastSentID
				} else if parsed, perr := strconv.ParseInt(cmd.RevokeArg, 10, 64); perr == nil {
					msgID = parsed
				} else {
					emit(fmt.Sprintf("[ERR] invalid message id for revoke: %s", cmd.RevokeArg))
					continue
				}
				res, rerr := transport.CallTool(ctx, "revoke", map[string]any{
					"from_session":   sessionID,
					"session_secret": sessionSecret,
					"message_id":     msgID,
				}, 15*time.Second)
				if rerr != nil {
					emit(fmt.Sprintf("[ERR] revoke failed: %v", rerr))
					continue
				}
				msgObj, _ := res["message"].(map[string]any)
				stateStr, _ := msgObj["state"].(string)
				if stateStr == "" {
					stateStr = "unknown"
				}
				emit(fmt.Sprintf("[REVOKED] id=%d state=%s", msgID, stateStr))
			case PeerCmdWait, PeerCmdBgWait:
				waitSecs, werr := strconv.ParseInt(cmd.TimeoutArg, 10, 64)
				if werr != nil {
					emit(fmt.Sprintf("[ERR] invalid wait timeout: %s", cmd.TimeoutArg))
					continue
				}
				tagSuffix := ""
				if cmd.Tag != "" {
					tagSuffix = " tag=" + cmd.Tag
				}
				httpTimeout := time.Hour
				if waitSecs >= 0 {
					httpTimeout = time.Duration(waitSecs+15) * time.Second
				}
				if cmd.Kind == PeerCmdWait {
					emit(fmt.Sprintf("[WAIT_BEGIN] session_id=%s timeout=%d%s", sessionID, waitSecs, tagSuffix))
					res, callErr := transport.CallTool(ctx, "wait", map[string]any{
						"session_id":      sessionID,
						"session_secret":  sessionSecret,
						"timeout_seconds": waitSecs,
					}, httpTimeout)
					if callErr != nil {
						emit(fmt.Sprintf("[ERR] wait failed: %v", callErr))
					} else {
						emitWaitResult("WAIT", res)
					}
				} else {
					emit(fmt.Sprintf("[BG_WAIT_BEGIN] session_id=%s timeout=%d%s", sessionID, waitSecs, tagSuffix))
					go func() {
						res, callErr := transport.CallTool(ctx, "wait", map[string]any{
							"session_id":      sessionID,
							"session_secret":  sessionSecret,
							"timeout_seconds": waitSecs,
						}, httpTimeout)
						if callErr != nil {
							emit(fmt.Sprintf("[BG_ERR] wait failed: %v", callErr))
						} else {
							emitWaitResult("BG_WAIT", res)
						}
					}()
				}
			}
		}
	}
}
