package server

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const bindBarrierWaitTimeout = 2 * time.Second

type internalRebindContextKey struct{}

func withInternalRebind(ctx context.Context, rebind bool) context.Context {
	return context.WithValue(ctx, internalRebindContextKey{}, rebind)
}

func isInternalRebind(ctx context.Context) bool {
	v, _ := ctx.Value(internalRebindContextKey{}).(bool)
	return v
}

// bindBarrier serializes concurrent sibling tool calls behind an in-flight
// register (or auto-registering wait) until boundSession and persistence complete.
type bindBarrier struct {
	mu       sync.Mutex
	inFlight int
	doneCh   chan struct{}
}

func (b *bindBarrier) beginRegister() func() {
	b.mu.Lock()
	if b.inFlight == 0 {
		b.doneCh = make(chan struct{})
	}
	b.inFlight++
	b.mu.Unlock()

	var once sync.Once
	return func() {
		once.Do(func() {
			b.mu.Lock()
			if b.inFlight > 0 {
				b.inFlight--
				if b.inFlight == 0 && b.doneCh != nil {
					close(b.doneCh)
					b.doneCh = nil
				}
			}
			b.mu.Unlock()
		})
	}
}

func (b *bindBarrier) waitIfInFlight(ctx context.Context) {
	b.mu.Lock()
	ch := b.doneCh
	b.mu.Unlock()
	if ch == nil {
		return
	}
	timer := time.NewTimer(bindBarrierWaitTimeout)
	defer timer.Stop()
	select {
	case <-ctx.Done():
	case <-timer.C:
	case <-ch:
	}
}

// mcpSessionCancellations tracks per-Mcp-Session-Id cancel functions for in-flight
// wait/send calls so DELETE /mcp immediately unblocks parked listeners.
type mcpSessionCancellations struct {
	mu     sync.Mutex
	nextID uint64
	active map[string]map[uint64]context.CancelFunc
}

func newMCPSessionCancellations() *mcpSessionCancellations {
	return &mcpSessionCancellations{
		active: make(map[string]map[uint64]context.CancelFunc),
	}
}

func (c *mcpSessionCancellations) register(mcpSessionID string, parent context.Context) (context.Context, func()) {
	ctx, cancel := context.WithCancel(parent)
	c.mu.Lock()
	c.nextID++
	id := c.nextID
	if c.active[mcpSessionID] == nil {
		c.active[mcpSessionID] = make(map[uint64]context.CancelFunc)
	}
	c.active[mcpSessionID][id] = cancel
	c.mu.Unlock()

	var once sync.Once
	cleanup := func() {
		once.Do(func() {
			cancel()
			c.mu.Lock()
			if m := c.active[mcpSessionID]; m != nil {
				delete(m, id)
				if len(m) == 0 {
					delete(c.active, mcpSessionID)
				}
			}
			c.mu.Unlock()
		})
	}
	return ctx, cleanup
}

func (c *mcpSessionCancellations) cancelSession(mcpSessionID string) {
	c.mu.Lock()
	m := c.active[mcpSessionID]
	delete(c.active, mcpSessionID)
	c.mu.Unlock()
	for _, cancel := range m {
		cancel()
	}
}

// brokerMCPHandler holds per-Mcp-Session-Id state and dispatches the 6 compact MCP tools.
type brokerMCPHandler struct {
	broker        *broker.BrokerService
	mcpSessionID  string
	notifier      channels.MCPNotifier
	cancellations *mcpSessionCancellations
	logger        *slog.Logger

	boundMu      sync.RWMutex
	boundSession *broker.SessionBinding
	barrier      bindBarrier
}

func newBrokerMCPServer(
	svc *broker.BrokerService,
	mcpSessionID string,
	version string,
	notifier channels.MCPNotifier,
	cancellations *mcpSessionCancellations,
	persistOnInit bool,
	logger *slog.Logger,
) (*mcp.Server, *brokerMCPHandler) {
	if logger == nil {
		logger = slog.Default()
	}
	h := &brokerMCPHandler{
		broker:        svc,
		mcpSessionID:  mcpSessionID,
		notifier:      notifier,
		cancellations: cancellations,
		logger:        logger,
	}

	expCaps := make(map[string]any)
	for k, v := range channels.AdvertisedMCPCapabilities() {
		expCaps[k] = v
	}

	srv := mcp.NewServer(
		&mcp.Implementation{
			Name:    "agentelegraph",
			Version: version,
		},
		&mcp.ServerOptions{
			Instructions: "Local peer MCP broker: register, query, send, revoke, wait, ack (or Claude Channels).",
			Logger:       logger,
			Capabilities: &mcp.ServerCapabilities{
				Tools:        &mcp.ToolCapabilities{ListChanged: false},
				Experimental: expCaps,
			},
		},
	)

	var persistOnce sync.Once
	srv.AddReceivingMiddleware(func(next mcp.MethodHandler) mcp.MethodHandler {
		return func(ctx context.Context, method string, req mcp.Request) (mcp.Result, error) {
			res, err := next(ctx, method, req)
			if err != nil {
				return res, err
			}
			switch method {
			case "tools/list":
				svc.RecordMCPToolsListed()
			case "initialize":
				// Persist the MCP session row synchronously before go-sdk writes and flushes
				// the initialize HTTP response carrying Mcp-Session-Id so fast follow-up
				// register/BindMCPSession calls can never race with SaveMCPSession.
				if persistOnInit && mcpSessionID != "" {
					persistOnce.Do(func() {
						initJSON, mErr := json.Marshal(req.GetParams())
						if mErr != nil {
							logger.Warn("failed to marshal MCP initialize params for persistence", "mcp_session_id", mcpSessionID, "error", mErr)
							return
						}
						now, cErr := svc.Clock().NowMs()
						if cErr != nil {
							logger.Warn("failed to read clock when persisting MCP session", "mcp_session_id", mcpSessionID, "error", cErr)
							return
						}
						if sErr := svc.SaveMCPSession(storage.StoredMcpSession{
							McpSessionID:         mcpSessionID,
							InitializeParamsJSON: string(initJSON),
							BoundSessionID:       nil,
							SessionEpoch:         core.DefaultSessionEpoch,
							UpdatedAtMs:          now,
						}); sErr != nil {
							logger.Warn("failed to persist MCP session state", "mcp_session_id", mcpSessionID, "error", sErr)
						}
					})
				}
			}
			return res, err
		}
	})

	handlers := map[string]mcp.ToolHandler{
		"register": h.handleRegister,
		"query":    h.handleQuery,
		"send":     h.handleSend,
		"revoke":   h.handleRevoke,
		"wait":     h.handleWait,
		"ack":      h.handleAck,
	}

	for _, tool := range protocol.ToolDefinitions(svc.DisplayFormat()) {
		srv.AddTool(tool, handlers[tool.Name])
	}

	return srv, h
}

func (h *brokerMCPHandler) currentBoundSession() *broker.SessionBinding {
	h.boundMu.RLock()
	defer h.boundMu.RUnlock()
	if h.boundSession == nil {
		return nil
	}
	cp := *h.boundSession
	return &cp
}

func (h *brokerMCPHandler) setBoundSession(sessionID core.SessionId, sessionEpoch uint64) {
	h.boundMu.Lock()
	h.boundSession = &broker.SessionBinding{
		SessionID:    sessionID,
		SessionEpoch: sessionEpoch,
	}
	h.boundMu.Unlock()
}

func (h *brokerMCPHandler) persistBoundSession(sessionID core.SessionId, sessionEpoch uint64) {
	if h.mcpSessionID != "" {
		if err := h.broker.BindMCPSession(h.mcpSessionID, sessionID, sessionEpoch); err != nil {
			h.logger.Warn(
				"failed to persist bound session for MCP transport session",
				"mcp_session_id", h.mcpSessionID,
				"session_id", sessionID.String(),
				"session_epoch", sessionEpoch,
				"error", err,
			)
		}
	}
	h.setBoundSession(sessionID, sessionEpoch)
}

func (h *brokerMCPHandler) resolveBoundSession(reregisterClaude bool) *broker.SessionBinding {
	bound := h.currentBoundSession()
	if bound == nil && h.mcpSessionID != "" {
		if stored, err := h.broker.LoadMCPSession(h.mcpSessionID); err == nil && stored != nil && stored.BoundSessionID != nil {
			h.setBoundSession(*stored.BoundSessionID, stored.SessionEpoch)
			bound = &broker.SessionBinding{
				SessionID:    *stored.BoundSessionID,
				SessionEpoch: stored.SessionEpoch,
			}
		}
	}
	if reregisterClaude && bound != nil && h.mcpSessionID != "" && h.notifier != nil {
		if !h.broker.PushChannels().HasSubscriberForMCPSession(bound.SessionID, h.mcpSessionID) {
			if _, err := h.broker.ReregisterClaudeChannelIfSupported(bound.SessionID, bound.SessionEpoch, h.mcpSessionID, h.notifier); err != nil {
				h.logger.Warn(
					"failed to re-register Claude MCP push channel on session restore",
					"mcp_session_id", h.mcpSessionID,
					"session_id", bound.SessionID.String(),
					"error", err,
				)
			}
		}
	}
	return bound
}

func (h *brokerMCPHandler) resolveBoundSessionAfterBarrier(ctx context.Context) *broker.SessionBinding {
	if bound := h.currentBoundSession(); bound != nil {
		return h.resolveBoundSession(true)
	}
	h.barrier.waitIfInFlight(ctx)
	return h.resolveBoundSession(true)
}

func decodeToolArgs(req *mcp.CallToolRequest, dst any) error {
	raw := req.Params.Arguments
	if len(raw) == 0 {
		raw = json.RawMessage("{}")
	}
	return json.Unmarshal(raw, dst)
}

func okJSONToolResult(v any) (*mcp.CallToolResult, error) {
	raw, err := json.Marshal(v)
	if err != nil {
		return nil, fmt.Errorf("encode tool result: %w", err)
	}
	return &mcp.CallToolResult{
		Content: []mcp.Content{
			&mcp.TextContent{Text: string(raw)},
		},
	}, nil
}

func errToolResult(msg string) (*mcp.CallToolResult, error) {
	return &mcp.CallToolResult{
		IsError: true,
		Content: []mcp.Content{
			&mcp.TextContent{Text: msg},
		},
	}, nil
}

func (h *brokerMCPHandler) handleRegister(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params broker.RegisterParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}
	if h.currentBoundSession() == nil {
		h.barrier.waitIfInFlight(ctx)
	}
	release := h.barrier.beginRegister()
	defer release()

	bound := h.resolveBoundSession(false)
	var mcpIDPtr *string
	if h.mcpSessionID != "" {
		id := h.mcpSessionID
		mcpIDPtr = &id
	}
	consumeAwareness := !isInternalRebind(ctx)
	resp, err := h.broker.RegisterWithAwarenessMode(ctx, params, bound, h.notifier, mcpIDPtr, consumeAwareness)
	if err != nil {
		return errToolResult(err.Error())
	}
	h.persistBoundSession(resp.Data.Session.SessionID, resp.Data.Session.SessionEpoch)
	release()
	return okJSONToolResult(resp)
}

func hasNonEmptyStr(s *string) bool {
	return s != nil && strings.TrimSpace(*s) != ""
}

func nonGlobValue(s *string) *string {
	if s == nil {
		return nil
	}
	trimmed := strings.TrimSpace(*s)
	if trimmed == "" || strings.ContainsAny(trimmed, "*?") {
		return nil
	}
	return &trimmed
}

func resolveQueryCallerCandidate(params protocol.QueryParams, bound *broker.SessionBinding) *string {
	if hasNonEmptyStr(params.CallerSession) {
		trimmed := strings.TrimSpace(*params.CallerSession)
		return &trimmed
	}
	if bound != nil {
		id := bound.SessionID.String()
		return &id
	}
	if v := nonGlobValue(params.SessionID); v != nil {
		return v
	}
	if v := nonGlobValue(params.FromSession); v != nil {
		return v
	}
	return nonGlobValue(params.ToSession)
}

func (h *brokerMCPHandler) handleQuery(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params protocol.QueryParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}
	q, err := params.TryIntoQuery()
	if err != nil {
		return errToolResult(err.Error())
	}
	bound := h.resolveBoundSessionAfterBarrier(ctx)

	var caller *core.SessionId
	if hasNonEmptyStr(params.CallerSession) || hasNonEmptyStr(params.SessionSecret) {
		cand := resolveQueryCallerCandidate(params, bound)
		authorized, authErr := h.broker.ResolveAuthorizedSession(bound, cand, params.SessionSecret)
		if authErr != nil {
			return errToolResult(authErr.Error())
		}
		caller = &authorized
	} else if bound != nil {
		authorized, authErr := h.broker.ResolveAuthorizedSession(bound, nil, nil)
		if authErr != nil {
			return errToolResult(authErr.Error())
		}
		caller = &authorized
	}

	consumeAwareness := !isInternalRebind(ctx)
	resp, err := h.broker.QueryWithAwarenessMode(ctx, q, caller, consumeAwareness)
	if err != nil {
		return errToolResult(err.Error())
	}
	return okJSONToolResult(resp)
}

func (h *brokerMCPHandler) handleSend(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params broker.SendMessageParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}
	sendCtx := ctx
	var cleanup func()
	if params.WaitReplySeconds != nil && h.mcpSessionID != "" && h.cancellations != nil {
		sendCtx, cleanup = h.cancellations.register(h.mcpSessionID, ctx)
		defer cleanup()
	}

	bound := h.resolveBoundSessionAfterBarrier(sendCtx)
	sid, epoch, err := h.broker.ResolveAuthorizedSessionWithEpoch(bound, params.FromSession, params.SessionSecret)
	if err != nil {
		return errToolResult(err.Error())
	}
	authorized := broker.SessionBinding{SessionID: sid, SessionEpoch: epoch}

	var mcpIDPtr *string
	if h.mcpSessionID != "" {
		id := h.mcpSessionID
		mcpIDPtr = &id
	}
	resp, err := h.broker.SendWithOwner(sendCtx, params, &authorized, mcpIDPtr)
	if err != nil {
		return errToolResult(err.Error())
	}
	if bound == nil || *bound != authorized {
		h.persistBoundSession(authorized.SessionID, authorized.SessionEpoch)
	}
	return okJSONToolResult(resp)
}

func (h *brokerMCPHandler) handleRevoke(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params broker.RevokeMessageParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}
	bound := h.resolveBoundSessionAfterBarrier(ctx)
	sid, epoch, err := h.broker.ResolveAuthorizedSessionWithEpoch(bound, params.FromSession, params.SessionSecret)
	if err != nil {
		return errToolResult(err.Error())
	}
	authorized := broker.SessionBinding{SessionID: sid, SessionEpoch: epoch}
	resp, err := h.broker.Revoke(ctx, params, &authorized)
	if err != nil {
		return errToolResult(err.Error())
	}
	if bound == nil || *bound != authorized {
		h.persistBoundSession(authorized.SessionID, authorized.SessionEpoch)
	}
	return okJSONToolResult(resp)
}

func (h *brokerMCPHandler) handleAck(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params broker.AckMessageParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}
	bound := h.resolveBoundSessionAfterBarrier(ctx)
	sid, epoch, err := h.broker.ResolveAuthorizedSessionWithEpoch(bound, params.SessionID, params.SessionSecret)
	if err != nil {
		return errToolResult(err.Error())
	}
	authorized := broker.SessionBinding{SessionID: sid, SessionEpoch: epoch}
	resp, err := h.broker.Ack(ctx, params, &authorized)
	if err != nil {
		return errToolResult(err.Error())
	}
	if bound == nil || *bound != authorized {
		h.persistBoundSession(authorized.SessionID, authorized.SessionEpoch)
	}
	return okJSONToolResult(resp)
}

func (h *brokerMCPHandler) handleWait(ctx context.Context, req *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
	var params broker.WaitForMessageParams
	if err := decodeToolArgs(req, &params); err != nil {
		return errToolResult(fmt.Sprintf("invalid arguments: %v", err))
	}

	waitCtx := ctx
	var cleanup func()
	if h.mcpSessionID != "" && h.cancellations != nil {
		waitCtx, cleanup = h.cancellations.register(h.mcpSessionID, ctx)
		defer cleanup()
	}

	if waitCtx.Err() != nil {
		return errToolResult("MCP session closed")
	}

	bound := h.resolveBoundSessionAfterBarrier(waitCtx)
	if waitCtx.Err() != nil {
		return errToolResult("MCP session closed")
	}

	var releaseBind func()
	if bound == nil {
		plan := broker.PlanWaitAuth(nil, params)
		if plan.Kind == broker.WaitAuthAutoRegister ||
			(plan.Kind == broker.WaitAuthAuthenticateOrRecover && plan.CanRecoverMissing) {
			releaseBind = h.barrier.beginRegister()
			defer func() {
				if releaseBind != nil {
					releaseBind()
				}
			}()
		}
	}

	var mcpIDPtr *string
	if h.mcpSessionID != "" {
		id := h.mcpSessionID
		mcpIDPtr = &id
	}

	_, resp, err := h.broker.WaitWithOnBind(
		waitCtx,
		params,
		bound,
		h.notifier,
		mcpIDPtr,
		func(sessionID core.SessionId, sessionEpoch uint64) {
			if bound == nil || bound.SessionID != sessionID || bound.SessionEpoch != sessionEpoch {
				h.persistBoundSession(sessionID, sessionEpoch)
			}
			if releaseBind != nil {
				releaseBind()
				releaseBind = nil
			}
		},
	)
	if err != nil {
		return errToolResult(err.Error())
	}
	return okJSONToolResult(resp)
}
