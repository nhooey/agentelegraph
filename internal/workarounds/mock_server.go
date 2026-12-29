package workarounds

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// CancelSignals snapshots MCP cancellation and disconnect signals recorded by the mock server.
type CancelSignals struct {
	CancelNotificationSeen bool
	DeleteMCPSeen          bool
	StreamClosedByClient   bool
}

// Any reports whether any cancel/disconnect signal was observed.
func (c CancelSignals) Any() bool {
	return c.CancelNotificationSeen || c.DeleteMCPSeen || c.StreamClosedByClient
}

// MockMCPState holds thread-safe telemetry for the local mock Streamable HTTP MCP server.
type MockMCPState struct {
	mode             ProbeKind
	sessionID        string
	toolsListDelayMs uint64

	releaseOnce sync.Once
	releaseCh   chan struct{}

	sseMu   sync.Mutex
	sseSubs map[chan string]struct{}

	InitializeSeen         atomic.Bool
	SSEConnected           atomic.Bool
	PushEmitted            atomic.Bool
	PostPushRequestSeen    atomic.Bool
	ToolsListRequested     atomic.Bool
	ParkedToolCalled       atomic.Bool
	PingToolCalled         atomic.Bool
	CancelNotificationSeen atomic.Bool
	DeleteMCPSeen          atomic.Bool
	StreamClosedByClient   atomic.Bool

	mu                     sync.Mutex
	initializeCapabilities map[string]any
	lastPingToken          string
}

func newMockMCPState(mode ProbeKind, toolsListDelayMs uint64) *MockMCPState {
	return &MockMCPState{
		mode:             mode,
		sessionID:        fmt.Sprintf("canary-%s-%d", mode, os.Getpid()),
		toolsListDelayMs: toolsListDelayMs,
		releaseCh:        make(chan struct{}),
		sseSubs:          make(map[chan string]struct{}),
	}
}

func (s *MockMCPState) release() {
	s.releaseOnce.Do(func() {
		close(s.releaseCh)
	})
}

// CancelSignals returns a snapshot of recorded cancel/disconnect signals.
func (s *MockMCPState) CancelSignals() CancelSignals {
	return CancelSignals{
		CancelNotificationSeen: s.CancelNotificationSeen.Load(),
		DeleteMCPSeen:          s.DeleteMCPSeen.Load(),
		StreamClosedByClient:   s.StreamClosedByClient.Load(),
	}
}

// InitializeCapabilities returns the client capabilities map from MCP initialize, if any.
func (s *MockMCPState) InitializeCapabilities() map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.initializeCapabilities
}

// LastPingToken returns the last token passed to canary_ping, if any.
func (s *MockMCPState) LastPingToken() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.lastPingToken
}

// EmitPushNotification broadcasts a JSON payload to all active GET /mcp SSE subscribers.
func (s *MockMCPState) EmitPushNotification(payload any) int {
	encoded, err := json.Marshal(payload)
	if err != nil {
		return 0
	}
	s.PushEmitted.Store(true)
	s.sseMu.Lock()
	defer s.sseMu.Unlock()
	delivered := 0
	msg := string(encoded)
	for ch := range s.sseSubs {
		select {
		case ch <- msg:
			delivered++
		default:
		}
	}
	return delivered
}

func (s *MockMCPState) subscribeSSE() chan string {
	ch := make(chan string, 16)
	s.sseMu.Lock()
	s.sseSubs[ch] = struct{}{}
	s.sseMu.Unlock()
	return ch
}

func (s *MockMCPState) unsubscribeSSE(ch chan string) {
	s.sseMu.Lock()
	delete(s.sseSubs, ch)
	s.sseMu.Unlock()
}

func toolDefinitions(mode ProbeKind) []map[string]any {
	switch mode {
	case ProbeExitHang, ProbeStdioBackgroundHints:
		return []map[string]any{
			{
				"name":        CanaryParkTool,
				"description": "Canary background wait tool that parks indefinitely until cancelled or released.",
				"inputSchema": map[string]any{
					"type": "object",
					"properties": map[string]any{
						"label": map[string]any{"type": "string"},
					},
				},
			},
		}
	case ProbeTurn1MCPRace, ProbePreToolUseOverwrite, ProbeMCPPushChannelCapability:
		return []map[string]any{
			{
				"name":        CanaryPingTool,
				"description": "Canary ping tool used to verify turn-1 MCP tool availability, PreToolUse overwrite mutations, and push-channel session setup.",
				"inputSchema": map[string]any{
					"type": "object",
					"properties": map[string]any{
						"token": map[string]any{"type": "string"},
					},
				},
			},
		}
	default:
		return []map[string]any{}
	}
}

// IsPostPushWakeRequest reports whether an MCP POST payload received after a push
// notification represents genuine post-push activity rather than keepalive or setup traffic.
func IsPostPushWakeRequest(payload map[string]any) bool {
	method, _ := payload["method"].(string)
	switch method {
	case "initialize", "notifications/initialized", "notifications/cancelled", "ping", "tools/list":
		return false
	case "tools/call":
		params, _ := payload["params"].(map[string]any)
		toolName, _ := params["name"].(string)
		args, _ := params["arguments"].(map[string]any)
		token, _ := args["token"].(string)
		if toolName == CanaryPingTool && token == CanaryPushSetupToken {
			return false
		}
	}
	return true
}

// RunningMockServer hosts a local Streamable HTTP mock MCP server for canary probes.
type RunningMockServer struct {
	Port   int
	State  *MockMCPState
	server *http.Server
}

// StartMockServer binds an ephemeral loopback port and serves /healthz and /mcp.
func StartMockServer(mode ProbeKind, toolsListDelayMs uint64) (*RunningMockServer, error) {
	state := newMockMCPState(mode, toolsListDelayMs)
	mux := http.NewServeMux()
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, _ *http.Request) {
		writeJSONOK(w, "", map[string]any{
			"ok":         true,
			"mode":       string(state.mode),
			"session_id": state.sessionID,
		})
	})
	mux.HandleFunc("/mcp", func(w http.ResponseWriter, r *http.Request) {
		switch r.Method {
		case http.MethodGet:
			handleMockMCPGet(w, r, state)
		case http.MethodDelete:
			state.DeleteMCPSeen.Store(true)
			state.release()
			writeJSONOK(w, state.sessionID, map[string]any{"ok": true})
		case http.MethodPost:
			handleMockMCPPost(w, r, state)
		default:
			w.WriteHeader(http.StatusMethodNotAllowed)
		}
	})

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, fmt.Errorf("bind mock MCP server: %w", err)
	}
	tcpAddr, ok := ln.Addr().(*net.TCPAddr)
	if !ok {
		_ = ln.Close()
		return nil, fmt.Errorf("unexpected listener address type %T", ln.Addr())
	}

	srv := &http.Server{Handler: mux}
	go func() {
		_ = srv.Serve(ln)
	}()

	return &RunningMockServer{
		Port:   tcpAddr.Port,
		State:  state,
		server: srv,
	}, nil
}

// Stop releases any parked handlers and shuts down the mock HTTP server.
func (s *RunningMockServer) Stop() {
	s.State.release()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	_ = s.server.Shutdown(ctx)
}

func handleMockMCPGet(w http.ResponseWriter, r *http.Request, state *MockMCPState) {
	state.SSEConnected.Store(true)
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("mcp-session-id", state.sessionID)
	w.WriteHeader(http.StatusOK)

	flusher, _ := w.(http.Flusher)
	if flusher != nil {
		flusher.Flush()
	}

	ch := state.subscribeSSE()
	defer state.unsubscribeSSE(ch)

	ticker := time.NewTicker(15 * time.Second)
	defer ticker.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-state.releaseCh:
			return
		case payload := <-ch:
			_, _ = fmt.Fprintf(w, "data: %s\n\n", payload)
			if flusher != nil {
				flusher.Flush()
			}
		case <-ticker.C:
			_, _ = fmt.Fprint(w, ": keepalive\n\n")
			if flusher != nil {
				flusher.Flush()
			}
		}
	}
}

func handleMockMCPPost(w http.ResponseWriter, r *http.Request, state *MockMCPState) {
	raw, err := io.ReadAll(r.Body)
	if err != nil {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	var payload map[string]any
	if err := json.Unmarshal(raw, &payload); err != nil {
		w.WriteHeader(http.StatusBadRequest)
		return
	}

	method, _ := payload["method"].(string)
	reqID, hasID := payload["id"]

	if state.PushEmitted.Load() && IsPostPushWakeRequest(payload) {
		state.PostPushRequestSeen.Store(true)
	}

	switch method {
	case "initialize":
		state.InitializeSeen.Store(true)
		if params, ok := payload["params"].(map[string]any); ok {
			if caps, ok := params["capabilities"].(map[string]any); ok {
				state.mu.Lock()
				state.initializeCapabilities = caps
				state.mu.Unlock()
			}
		}
		serverCaps := map[string]any{"tools": map[string]any{}}
		if state.mode == ProbeMCPPushChannelCapability {
			serverCaps["experimental"] = map[string]any{"claude/channel": map[string]any{}}
		}
		writeJSONOK(w, state.sessionID, map[string]any{
			"jsonrpc": "2.0",
			"id":      reqID,
			"result": map[string]any{
				"protocolVersion": MCPProtocolVersion,
				"capabilities":    serverCaps,
				"serverInfo": map[string]any{
					"name":    "agy-workaround-canary",
					"version": "0.1.0",
				},
			},
		})
	case "notifications/initialized":
		w.Header().Set("mcp-session-id", state.sessionID)
		w.WriteHeader(http.StatusAccepted)
	case "notifications/cancelled":
		state.CancelNotificationSeen.Store(true)
		state.release()
		w.Header().Set("mcp-session-id", state.sessionID)
		w.WriteHeader(http.StatusAccepted)
	case "ping":
		writeJSONOK(w, state.sessionID, map[string]any{
			"jsonrpc": "2.0",
			"id":      reqID,
			"result":  map[string]any{},
		})
	case "tools/list":
		state.ToolsListRequested.Store(true)
		if state.toolsListDelayMs > 0 {
			timer := time.NewTimer(time.Duration(state.toolsListDelayMs) * time.Millisecond)
			select {
			case <-timer.C:
			case <-r.Context().Done():
				timer.Stop()
				return
			}
		}
		writeJSONOK(w, state.sessionID, map[string]any{
			"jsonrpc": "2.0",
			"id":      reqID,
			"result": map[string]any{
				"tools": toolDefinitions(state.mode),
			},
		})
	case "tools/call":
		params, _ := payload["params"].(map[string]any)
		toolName, _ := params["name"].(string)
		args, _ := params["arguments"].(map[string]any)
		token, _ := args["token"].(string)
		if token == "" {
			token = "ok"
		}
		switch toolName {
		case CanaryParkTool:
			state.ParkedToolCalled.Store(true)
			select {
			case <-state.releaseCh:
				writeJSONOK(w, state.sessionID, map[string]any{
					"jsonrpc": "2.0",
					"id":      reqID,
					"result": map[string]any{
						"content": []map[string]any{
							{"type": "text", "text": "CANARY_PARK_RELEASED"},
						},
					},
				})
			case <-r.Context().Done():
				state.StreamClosedByClient.Store(true)
			}
		case CanaryPingTool:
			state.mu.Lock()
			state.lastPingToken = token
			state.mu.Unlock()
			state.PingToolCalled.Store(true)
			writeJSONOK(w, state.sessionID, map[string]any{
				"jsonrpc": "2.0",
				"id":      reqID,
				"result": map[string]any{
					"content": []map[string]any{
						{"type": "text", "text": fmt.Sprintf("CANARY_PING_OK token=%s", token)},
					},
				},
			})
		default:
			writeJSONOK(w, state.sessionID, map[string]any{
				"jsonrpc": "2.0",
				"id":      reqID,
				"error": map[string]any{
					"code":    -32601,
					"message": fmt.Sprintf("unknown tool: %s", toolName),
				},
			})
		}
	default:
		if !hasID || reqID == nil {
			w.Header().Set("mcp-session-id", state.sessionID)
			w.WriteHeader(http.StatusAccepted)
			return
		}
		writeJSONOK(w, state.sessionID, map[string]any{
			"jsonrpc": "2.0",
			"id":      reqID,
			"error": map[string]any{
				"code":    -32601,
				"message": fmt.Sprintf("method not found: %s", method),
			},
		})
	}
}

func writeJSONOK(w http.ResponseWriter, sessionID string, body any) {
	if sessionID != "" {
		w.Header().Set("mcp-session-id", sessionID)
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(http.StatusOK)
	_ = json.NewEncoder(w).Encode(body)
}

func appendStdioEvent(logPath, event string) {
	if strings.TrimSpace(logPath) == "" {
		return
	}
	f, err := os.OpenFile(logPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		return
	}
	defer func() { _ = f.Close() }()
	_, _ = fmt.Fprintln(f, event)
}

// RunInternalStdioMockServer runs a newline-delimited JSON-RPC 2.0 stdio MCP server
// for the `stdio-background-hints` probe, recording lifecycle events to logPath.
func RunInternalStdioMockServer(in io.Reader, out io.Writer, logPath string) int {
	scanner := bufio.NewScanner(in)
	scanner.Buffer(make([]byte, 0, 64*1024), 4*1024*1024)
	var parkedReqID any
	hasParked := false

	for scanner.Scan() {
		trimmed := strings.TrimSpace(scanner.Text())
		if trimmed == "" {
			continue
		}
		var payload map[string]any
		if err := json.Unmarshal([]byte(trimmed), &payload); err != nil {
			continue
		}
		method, _ := payload["method"].(string)
		reqID, hasID := payload["id"]

		var response map[string]any
		switch method {
		case "initialize":
			appendStdioEvent(logPath, "initialize=1")
			response = map[string]any{
				"jsonrpc": "2.0",
				"id":      reqID,
				"result": map[string]any{
					"protocolVersion": MCPProtocolVersion,
					"capabilities":    map[string]any{"tools": map[string]any{}},
					"serverInfo": map[string]any{
						"name":    "agy-workaround-canary-stdio",
						"version": "0.1.0",
					},
				},
			}
		case "notifications/initialized":
		case "notifications/cancelled":
			appendStdioEvent(logPath, "cancel_notification_seen=1")
			if hasParked {
				response = map[string]any{
					"jsonrpc": "2.0",
					"id":      parkedReqID,
					"result": map[string]any{
						"content": []map[string]any{
							{"type": "text", "text": "CANARY_PARK_RELEASED"},
						},
					},
				}
				parkedReqID = nil
				hasParked = false
			}
		case "ping":
			response = map[string]any{
				"jsonrpc": "2.0",
				"id":      reqID,
				"result":  map[string]any{},
			}
		case "tools/list":
			appendStdioEvent(logPath, "tools_list=1")
			response = map[string]any{
				"jsonrpc": "2.0",
				"id":      reqID,
				"result": map[string]any{
					"tools": toolDefinitions(ProbeStdioBackgroundHints),
				},
			}
		case "tools/call":
			params, _ := payload["params"].(map[string]any)
			toolName, _ := params["name"].(string)
			if toolName == CanaryParkTool {
				appendStdioEvent(logPath, "parked_tool_called=1")
				parkedReqID = reqID
				hasParked = true
			} else {
				response = map[string]any{
					"jsonrpc": "2.0",
					"id":      reqID,
					"error": map[string]any{
						"code":    -32601,
						"message": fmt.Sprintf("unknown tool: %s", toolName),
					},
				}
			}
		default:
			if hasID && reqID != nil {
				response = map[string]any{
					"jsonrpc": "2.0",
					"id":      reqID,
					"error": map[string]any{
						"code":    -32601,
						"message": fmt.Sprintf("method not found: %s", method),
					},
				}
			}
		}

		if response != nil {
			if encoded, err := json.Marshal(response); err == nil {
				_, _ = fmt.Fprintln(out, string(encoded))
			}
		}
	}

	appendStdioEvent(logPath, "stdin_eof_seen=1")
	return 0
}
