// Package client provides thin net/http clients for broker management REST endpoints
// and unified locked XDG 0o600 credential/state-store resolution shared across harnesses.
package client

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

const (
	// DefaultClientTimeout is the default request timeout for interactive broker management commands.
	DefaultClientTimeout = 3 * time.Second

	// DefaultConnectTimeout bounds TCP connect latency for loopback HTTP requests.
	DefaultConnectTimeout = 500 * time.Millisecond

	// DefaultRegisterTimeout bounds total loopback POST /sessions/register calls from hooks.
	DefaultRegisterTimeout = 2 * time.Second

	// DefaultLaunchHealthzTimeoutMs is the default /healthz preflight timeout for `launch --check-broker`.
	DefaultLaunchHealthzTimeoutMs uint64 = 300

	// DefaultStatusHealthzTimeoutMs is the default /healthz timeout for `status`.
	DefaultStatusHealthzTimeoutMs uint64 = 3000

	// ExitBrokerUnavailable is the process exit code returned when `--check-broker` detects
	// an unreachable or unhealthy broker (EX_UNAVAILABLE from <sysexits.h>).
	ExitBrokerUnavailable = 69
)

// BrokerResponse is the typed HTTP response envelope from a broker management endpoint.
type BrokerResponse[T any] struct {
	URL        string
	StatusCode int
	Data       *T
	APIError   *protocol.ApiErrorResponse
}

// IsSuccess reports whether the broker responded with an HTTP 2xx status code.
func (r BrokerResponse[T]) IsSuccess() bool {
	return r.StatusCode >= 200 && r.StatusCode < 300 && r.APIError == nil && r.Data != nil
}

// HealthzReply is the typed response from GET /healthz (200 OK or 503 Service Unavailable).
type HealthzReply struct {
	URL        string
	StatusCode int
	Body       protocol.HealthResponse
}

// IsHealthy reports whether the broker responded with HTTP 2xx and status "ok".
func (r HealthzReply) IsHealthy() bool {
	return r.StatusCode >= 200 && r.StatusCode < 300 && r.Body.IsOK()
}

// IntoHealthy validates that the reply represents a healthy broker, returning an Unhealthy error otherwise.
func (r HealthzReply) IntoHealthy() (HealthzReply, error) {
	if r.IsHealthy() {
		return r, nil
	}
	detail := "unhealthy"
	if r.Body.Error != nil && strings.TrimSpace(*r.Body.Error) != "" {
		detail = strings.TrimSpace(*r.Body.Error)
	} else if strings.TrimSpace(r.Body.Status) != "" {
		detail = strings.TrimSpace(r.Body.Status)
	}
	return HealthzReply{}, &BrokerClientError{
		Kind:       ClientErrUnhealthy,
		URL:        r.URL,
		StatusCode: r.StatusCode,
		Detail:     detail,
	}
}

// ClientErrorKind classifies typed BrokerClientError failures.
type ClientErrorKind string

const (
	ClientErrTimedOut       ClientErrorKind = "timed_out"
	ClientErrUnreachable    ClientErrorKind = "unreachable"
	ClientErrInvalidJSON    ClientErrorKind = "invalid_json"
	ClientErrUnhealthy      ClientErrorKind = "unhealthy"
	ClientErrStartupTimeout ClientErrorKind = "startup_timed_out"
)

// BrokerClientError is returned by BrokerClient on connectivity, timeout, JSON, or health failures.
type BrokerClientError struct {
	Kind       ClientErrorKind
	URL        string
	TimeoutMs  uint64
	StatusCode int
	Message    string
	Detail     string
	Cause      error
}

func (e *BrokerClientError) Error() string {
	switch e.Kind {
	case ClientErrTimedOut:
		return fmt.Sprintf("broker request timed out after %dms at %s", e.TimeoutMs, e.URL)
	case ClientErrUnreachable:
		return fmt.Sprintf("broker unreachable at %s: %s", e.URL, e.Message)
	case ClientErrInvalidJSON:
		return fmt.Sprintf("broker at %s returned invalid JSON (HTTP %d): %s", e.URL, e.StatusCode, e.Message)
	case ClientErrUnhealthy:
		return fmt.Sprintf("broker unhealthy at %s (HTTP %d): %s", e.URL, e.StatusCode, e.Detail)
	case ClientErrStartupTimeout:
		return fmt.Sprintf("broker did not become healthy at %s within %dms", e.URL, e.TimeoutMs)
	default:
		return fmt.Sprintf("broker client error at %s: %s", e.URL, e.Message)
	}
}

func (e *BrokerClientError) Unwrap() error {
	return e.Cause
}

// IsConnectivityError reports whether the broker could not be reached (connection error or timeout).
func (e *BrokerClientError) IsConnectivityError() bool {
	return e.Kind == ClientErrUnreachable || e.Kind == ClientErrTimedOut
}

// IsBrokerConnectivityError reports whether err is a BrokerClientError connectivity failure.
func IsBrokerConnectivityError(err error) bool {
	var bce *BrokerClientError
	return errors.As(err, &bce) && bce.IsConnectivityError()
}

// BrokerClient is a thin localhost net/http client over protocol HTTP DTOs.
// Loopback proxies are disabled (Proxy: nil) so HTTP_PROXY env vars cannot stall localhost calls.
type BrokerClient struct {
	baseURL string
	timeout time.Duration
	http    *http.Client
}

// FromAddrPort creates a BrokerClient targeting http://<addr> with the given per-request timeout.
func FromAddrPort(addr netip.AddrPort, timeout time.Duration) *BrokerClient {
	return FromBaseURL("http://"+addr.String(), timeout)
}

// FromHostPort creates a BrokerClient targeting http://<host:port> with the given per-request timeout.
func FromHostPort(host string, port uint16, timeout time.Duration) *BrokerClient {
	return FromBaseURL("http://"+net.JoinHostPort(host, fmt.Sprintf("%d", port)), timeout)
}

// FromBaseURL creates a BrokerClient targeting an explicit base URL (trailing "/" trimmed).
func FromBaseURL(baseURL string, timeout time.Duration) *BrokerClient {
	trimmed := strings.TrimRight(strings.TrimSpace(baseURL), "/")
	if timeout <= 0 {
		timeout = DefaultClientTimeout
	}
	connectTimeout := timeout
	if connectTimeout > DefaultConnectTimeout {
		connectTimeout = DefaultConnectTimeout
	}
	dialer := &net.Dialer{
		Timeout:   connectTimeout,
		KeepAlive: 30 * time.Second,
	}
	transport := &http.Transport{
		Proxy:                 nil, // Explicitly bypass proxies for loopback management calls.
		DialContext:           dialer.DialContext,
		MaxIdleConns:          8,
		IdleConnTimeout:       30 * time.Second,
		ExpectContinueTimeout: 1 * time.Second,
	}
	return &BrokerClient{
		baseURL: trimmed,
		timeout: timeout,
		http: &http.Client{
			Transport: transport,
		},
	}
}

// BaseURL returns the normalized base URL targeted by this client.
func (c *BrokerClient) BaseURL() string {
	return c.baseURL
}

// Healthz fetches GET /healthz.
func (c *BrokerClient) Healthz(ctx context.Context) (HealthzReply, error) {
	url := c.baseURL + "/healthz"
	reqCtx, cancel := withOptionalTimeout(ctx, c.timeout)
	defer cancel()

	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, url, nil)
	if err != nil {
		return HealthzReply{}, &BrokerClientError{Kind: ClientErrUnreachable, URL: url, Message: err.Error(), Cause: err}
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return HealthzReply{}, mapRequestError(url, c.timeout, err)
	}
	defer func() { _ = resp.Body.Close() }()

	raw, err := io.ReadAll(resp.Body)
	if err != nil {
		return HealthzReply{}, mapRequestError(url, c.timeout, err)
	}
	var body protocol.HealthResponse
	if err := json.Unmarshal(raw, &body); err != nil {
		return HealthzReply{}, &BrokerClientError{
			Kind:       ClientErrInvalidJSON,
			URL:        url,
			StatusCode: resp.StatusCode,
			Message:    err.Error(),
			Cause:      err,
		}
	}
	return HealthzReply{
		URL:        url,
		StatusCode: resp.StatusCode,
		Body:       body,
	}, nil
}

// ProbeHealthz fetches GET /healthz and validates that the broker is healthy.
func (c *BrokerClient) ProbeHealthz(ctx context.Context) (HealthzReply, error) {
	reply, err := c.Healthz(ctx)
	if err != nil {
		return HealthzReply{}, err
	}
	return reply.IntoHealthy()
}

// Query sends an unauthenticated POST /query for metadata views.
func (c *BrokerClient) Query(ctx context.Context, q query.Query) (BrokerResponse[query.CommandEnvelope[query.QueryResponse]], error) {
	return c.QueryWithAuth(ctx, q, "", "")
}

// QueryWithAuth sends POST /query with optional session authentication headers.
func (c *BrokerClient) QueryWithAuth(
	ctx context.Context,
	q query.Query,
	sessionID string,
	sessionSecret string,
) (BrokerResponse[query.CommandEnvelope[query.QueryResponse]], error) {
	url := c.baseURL + "/query"
	headers := sessionAuthHeaders(sessionID, sessionSecret)
	return doJSONRequest[query.CommandEnvelope[query.QueryResponse]](ctx, c.http, http.MethodPost, url, q, headers, c.timeout)
}

// RegisterSession sends POST /sessions/register with bounded connect and total timeouts.
func (c *BrokerClient) RegisterSession(
	ctx context.Context,
	params broker.RegisterParams,
) (BrokerResponse[query.CommandEnvelope[broker.RegisterResponse]], error) {
	url := c.baseURL + "/sessions/register"
	timeout := c.timeout
	if timeout > DefaultRegisterTimeout {
		timeout = DefaultRegisterTimeout
	}
	return doJSONRequest[query.CommandEnvelope[broker.RegisterResponse]](ctx, c.http, http.MethodPost, url, params, nil, timeout)
}

// GetMessage fetches GET /messages/{id} authenticated via session headers.
func (c *BrokerClient) GetMessage(
	ctx context.Context,
	sessionID string,
	sessionSecret string,
	messageID int64,
) (BrokerResponse[protocol.MessageStatusResponse], error) {
	url := fmt.Sprintf("%s/messages/%d", c.baseURL, messageID)
	headers := sessionAuthHeaders(sessionID, sessionSecret)
	return doJSONRequest[protocol.MessageStatusResponse](ctx, c.http, http.MethodGet, url, nil, headers, c.timeout)
}

// AckMessage sends POST /messages/{id}/status to update recipient acknowledgment progress.
func (c *BrokerClient) AckMessage(
	ctx context.Context,
	params broker.AckMessageParams,
) (BrokerResponse[query.CommandEnvelope[broker.AckMessageResponse]], error) {
	url := fmt.Sprintf("%s/messages/%d/status", c.baseURL, params.MessageID)
	payload := protocol.UpdateMessageStatusRequest{
		Status:        params.Status,
		Note:          params.Note,
		SessionID:     params.SessionID,
		SessionSecret: params.SessionSecret,
	}
	return doJSONRequest[query.CommandEnvelope[broker.AckMessageResponse]](ctx, c.http, http.MethodPost, url, payload, nil, c.timeout)
}

// SendMessage sends POST /messages/send.
func (c *BrokerClient) SendMessage(
	ctx context.Context,
	params broker.SendMessageParams,
) (BrokerResponse[query.CommandEnvelope[broker.SendMessageResponse]], error) {
	url := c.baseURL + "/messages/send"
	timeout := c.timeout
	if params.WaitReplySeconds != nil && *params.WaitReplySeconds > 0 {
		waitDur := time.Duration(*params.WaitReplySeconds+5) * time.Second
		if waitDur > timeout {
			timeout = waitDur
		}
	}
	return doJSONRequest[query.CommandEnvelope[broker.SendMessageResponse]](ctx, c.http, http.MethodPost, url, params, nil, timeout)
}

// WaitForMessage sends POST /messages/wait for non-blocking drain (0), bounded wait (> 0),
// or indefinite blocking wait (-1 / nil).
func (c *BrokerClient) WaitForMessage(
	ctx context.Context,
	params broker.WaitForMessageParams,
) (BrokerResponse[query.CommandEnvelope[broker.WaitForMessageResponse]], error) {
	url := c.baseURL + "/messages/wait"
	var timeout time.Duration
	if params.TimeoutSeconds != nil {
		switch {
		case *params.TimeoutSeconds == 0:
			timeout = c.timeout
		case *params.TimeoutSeconds > 0:
			waitDur := time.Duration(*params.TimeoutSeconds+5) * time.Second
			timeout = c.timeout
			if waitDur > timeout {
				timeout = waitDur
			}
		default:
			timeout = 0 // Indefinite wait: no client-side timeout.
		}
	}
	return doJSONRequest[query.CommandEnvelope[broker.WaitForMessageResponse]](ctx, c.http, http.MethodPost, url, params, nil, timeout)
}

// RevokeMessage sends POST /messages/revoke to revoke an unread message sent by the caller.
func (c *BrokerClient) RevokeMessage(
	ctx context.Context,
	params broker.RevokeMessageParams,
) (BrokerResponse[query.CommandEnvelope[broker.RevokeMessageResponse]], error) {
	url := c.baseURL + "/messages/revoke"
	return doJSONRequest[query.CommandEnvelope[broker.RevokeMessageResponse]](ctx, c.http, http.MethodPost, url, params, nil, c.timeout)
}

// CancelWaitersWithAuth sends POST /waiters/cancel for target with optional session_secret or admin_token.
func (c *BrokerClient) CancelWaitersWithAuth(
	ctx context.Context,
	target protocol.CancelTarget,
	sessionSecret string,
	adminToken string,
) (BrokerResponse[protocol.CancelWaitersResponse], error) {
	var payload protocol.CancelWaitersRequest
	if target.Kind == protocol.CancelTargetAll {
		allTrue := true
		payload.All = &allTrue
	} else {
		sid := target.SessionID.String()
		payload.SessionID = &sid
	}
	if sec := strings.TrimSpace(sessionSecret); sec != "" {
		payload.SessionSecret = &sec
	}
	return c.sendCancelWaiters(ctx, payload, adminToken)
}

// CancelWaitersOnExitWithSecret sends a scoped POST /waiters/cancel with clean_exit: true.
func (c *BrokerClient) CancelWaitersOnExitWithSecret(
	ctx context.Context,
	sessionID core.SessionId,
	sessionSecret string,
) (BrokerResponse[protocol.CancelWaitersResponse], error) {
	sid := sessionID.String()
	payload := protocol.CancelWaitersRequest{
		SessionID: &sid,
		CleanExit: true,
	}
	if sec := strings.TrimSpace(sessionSecret); sec != "" {
		payload.SessionSecret = &sec
	}
	return c.sendCancelWaiters(ctx, payload, "")
}

func (c *BrokerClient) sendCancelWaiters(
	ctx context.Context,
	payload protocol.CancelWaitersRequest,
	adminToken string,
) (BrokerResponse[protocol.CancelWaitersResponse], error) {
	url := c.baseURL + "/waiters/cancel"
	headers := map[string]string{}
	if tok := strings.TrimSpace(adminToken); tok != "" {
		headers[protocol.HeaderAdminToken] = tok
	}
	return doJSONRequest[protocol.CancelWaitersResponse](ctx, c.http, http.MethodPost, url, payload, headers, c.timeout)
}

// WaitForHealthz polls GET /healthz every 100ms until the broker reports healthy or timeout elapses.
func (c *BrokerClient) WaitForHealthz(ctx context.Context, timeout time.Duration) (protocol.HealthResponse, error) {
	url := c.baseURL + "/healthz"
	deadline := time.Now().Add(timeout)
	for {
		reply, err := c.Healthz(ctx)
		if err == nil && reply.IsHealthy() {
			return reply.Body, nil
		}
		if time.Now().After(deadline) || ctx.Err() != nil {
			return protocol.HealthResponse{}, &BrokerClientError{
				Kind:      ClientErrStartupTimeout,
				URL:       url,
				TimeoutMs: durationToMs(timeout),
			}
		}
		select {
		case <-ctx.Done():
			return protocol.HealthResponse{}, &BrokerClientError{
				Kind:      ClientErrStartupTimeout,
				URL:       url,
				TimeoutMs: durationToMs(timeout),
				Cause:     ctx.Err(),
			}
		case <-time.After(100 * time.Millisecond):
		}
	}
}

func sessionAuthHeaders(sessionID, sessionSecret string) map[string]string {
	headers := map[string]string{}
	if id := strings.TrimSpace(sessionID); id != "" {
		headers[protocol.HeaderSessionID] = id
	}
	if sec := strings.TrimSpace(sessionSecret); sec != "" {
		headers[protocol.HeaderSessionSecret] = sec
	}
	return headers
}

func withOptionalTimeout(ctx context.Context, timeout time.Duration) (context.Context, context.CancelFunc) {
	if ctx == nil {
		ctx = context.Background()
	}
	if timeout <= 0 {
		return ctx, func() {}
	}
	return context.WithTimeout(ctx, timeout)
}

func doJSONRequest[T any](
	ctx context.Context,
	httpClient *http.Client,
	method string,
	url string,
	body any,
	headers map[string]string,
	timeout time.Duration,
) (BrokerResponse[T], error) {
	reqCtx, cancel := withOptionalTimeout(ctx, timeout)
	defer cancel()

	var bodyReader io.Reader
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			return BrokerResponse[T]{}, &BrokerClientError{
				Kind:    ClientErrUnreachable,
				URL:     url,
				Message: fmt.Sprintf("marshal request: %v", err),
				Cause:   err,
			}
		}
		bodyReader = bytes.NewReader(encoded)
	}

	req, err := http.NewRequestWithContext(reqCtx, method, url, bodyReader)
	if err != nil {
		return BrokerResponse[T]{}, &BrokerClientError{Kind: ClientErrUnreachable, URL: url, Message: err.Error(), Cause: err}
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}

	resp, err := httpClient.Do(req)
	if err != nil {
		return BrokerResponse[T]{}, mapRequestError(url, timeout, err)
	}
	defer func() { _ = resp.Body.Close() }()

	raw, err := io.ReadAll(resp.Body)
	if err != nil {
		return BrokerResponse[T]{}, mapRequestError(url, timeout, err)
	}

	if resp.StatusCode >= 200 && resp.StatusCode < 300 {
		var parsed T
		if err := json.Unmarshal(raw, &parsed); err != nil {
			return BrokerResponse[T]{}, &BrokerClientError{
				Kind:       ClientErrInvalidJSON,
				URL:        url,
				StatusCode: resp.StatusCode,
				Message:    err.Error(),
				Cause:      err,
			}
		}
		return BrokerResponse[T]{
			URL:        url,
			StatusCode: resp.StatusCode,
			Data:       &parsed,
		}, nil
	}

	var apiErr protocol.ApiErrorResponse
	if err := json.Unmarshal(raw, &apiErr); err != nil {
		return BrokerResponse[T]{}, &BrokerClientError{
			Kind:       ClientErrInvalidJSON,
			URL:        url,
			StatusCode: resp.StatusCode,
			Message:    err.Error(),
			Cause:      err,
		}
	}
	return BrokerResponse[T]{
		URL:        url,
		StatusCode: resp.StatusCode,
		APIError:   &apiErr,
	}, nil
}

func mapRequestError(url string, timeout time.Duration, err error) *BrokerClientError {
	if errors.Is(err, context.DeadlineExceeded) {
		return &BrokerClientError{
			Kind:      ClientErrTimedOut,
			URL:       url,
			TimeoutMs: durationToMs(timeout),
			Cause:     err,
		}
	}
	var netErr net.Error
	if errors.As(err, &netErr) && netErr.Timeout() {
		return &BrokerClientError{
			Kind:      ClientErrTimedOut,
			URL:       url,
			TimeoutMs: durationToMs(timeout),
			Cause:     err,
		}
	}
	return &BrokerClientError{
		Kind:    ClientErrUnreachable,
		URL:     url,
		Message: err.Error(),
		Cause:   err,
	}
}

func durationToMs(d time.Duration) uint64 {
	if d <= 0 {
		return 0
	}
	return uint64(d.Milliseconds())
}
