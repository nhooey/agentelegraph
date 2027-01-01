package tailnet

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
)

type stubWhoIs struct {
	fn func(ctx context.Context, remoteAddr string) (*PeerIdentity, error)
}

func (s stubWhoIs) WhoIs(ctx context.Context, remoteAddr string) (*PeerIdentity, error) {
	return s.fn(ctx, remoteAddr)
}

func TestNewProviderDisabledPerformsZeroInitOrIO(t *testing.T) {
	t.Parallel()

	stateDir := filepath.Join(t.TempDir(), "must-not-be-created")
	envCalled := false
	fileCalled := false
	envKey := "TAILSCALE_AUTHKEY"

	provider, err := NewProvider(ProviderOptions{
		Config: config.TailscaleConfig{
			Enabled:    false,
			Hostname:   "agentelegraph",
			StateDir:   stateDir,
			AuthKeyEnv: &envKey,
		},
		ReadEnv: func(string) (string, bool) {
			envCalled = true
			return "", false
		},
		ReadFile: func(string) (string, error) {
			fileCalled = true
			return "", errors.New("should not read file")
		},
	})
	if err != nil {
		t.Fatalf("NewProvider(enabled=false) returned error: %v", err)
	}
	if provider != nil {
		t.Fatalf("NewProvider(enabled=false) returned non-nil provider: %T", provider)
	}
	if envCalled || fileCalled {
		t.Fatalf("expected zero secret lookups when tailscale.enabled=false (env=%v file=%v)", envCalled, fileCalled)
	}
	if _, statErr := os.Stat(stateDir); !errors.Is(statErr, os.ErrNotExist) {
		t.Fatalf("expected state_dir not to be created when tailscale.enabled=false, got err=%v", statErr)
	}
}

func TestResolveAuthKeyValidation(t *testing.T) {
	t.Parallel()

	t.Run("neither configured returns empty", func(t *testing.T) {
		key, err := ResolveAuthKeyWith(config.TailscaleConfig{}, "/home/test", nil, nil)
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		if key != "" {
			t.Fatalf("expected empty key, got %q", key)
		}
	})

	t.Run("conflicting env and file rejected", func(t *testing.T) {
		envVar := "TS_KEY"
		filePath := "/tmp/ts.key"
		_, err := ResolveAuthKeyWith(config.TailscaleConfig{
			AuthKeyEnv:  &envVar,
			AuthKeyFile: &filePath,
		}, "/home/test", nil, nil)
		if err == nil {
			t.Fatal("expected error for conflicting auth_key_env and auth_key_file")
		}
	})

	t.Run("env source resolves trimmed secret", func(t *testing.T) {
		envVar := "TS_KEY"
		key, err := ResolveAuthKeyWith(
			config.TailscaleConfig{AuthKeyEnv: &envVar},
			"/home/test",
			func(name string) (string, bool) {
				if name == envVar {
					return "  example-env-auth-key-value \n", true
				}
				return "", false
			},
			nil,
		)
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		if key != "example-env-auth-key-value" {
			t.Fatalf("got %q, want %q", key, "example-env-auth-key-value")
		}
	})

	t.Run("file source expands tilde and resolves secret", func(t *testing.T) {
		filePath := "~/secrets/ts.key"
		var gotPath string
		key, err := ResolveAuthKeyWith(
			config.TailscaleConfig{AuthKeyFile: &filePath},
			"/home/test",
			nil,
			func(path string) (string, error) {
				gotPath = path
				return "example-file-auth-key-value\n", nil
			},
		)
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		if gotPath != "/home/test/secrets/ts.key" {
			t.Fatalf("got path %q, want %q", gotPath, "/home/test/secrets/ts.key")
		}
		if key != "example-file-auth-key-value" {
			t.Fatalf("got %q, want %q", key, "example-file-auth-key-value")
		}
	})

	t.Run("missing env var fails closed without leaking secret", func(t *testing.T) {
		envVar := "MISSING_TS_KEY"
		_, err := ResolveAuthKeyWith(
			config.TailscaleConfig{AuthKeyEnv: &envVar},
			"/home/test",
			func(string) (string, bool) { return "", false },
			nil,
		)
		if err == nil {
			t.Fatal("expected error for missing env var")
		}
		if !config.HasSecretResolveCode(err, config.SecretResolveMissingEnvVar) {
			t.Fatalf("expected SecretResolveMissingEnvVar, got %v", err)
		}
	})
}

func TestAuthorizeWhoIsAndPeerCapMap(t *testing.T) {
	t.Parallel()

	ctx := context.Background()
	const requiredCap = "example.com/cap/agentelegraph"

	t.Run("nil lookup fails closed", func(t *testing.T) {
		_, err := Authorize(ctx, nil, "100.64.0.1:12345", "")
		if !errors.Is(err, ErrUnauthorized) {
			t.Fatalf("got %v, want ErrUnauthorized", err)
		}
	})

	t.Run("empty remoteAddr fails closed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return &PeerIdentity{NodeName: "peer-a"}, nil
		}}
		_, err := Authorize(ctx, lookup, "   ", "")
		if !errors.Is(err, ErrUnauthorized) {
			t.Fatalf("got %v, want ErrUnauthorized", err)
		}
	})

	t.Run("WhoIs error fails closed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return nil, errors.New("no such peer")
		}}
		_, err := Authorize(ctx, lookup, "100.64.0.2:443", "")
		if !errors.Is(err, ErrUnauthorized) {
			t.Fatalf("got %v, want ErrUnauthorized", err)
		}
	})

	t.Run("WhoIs nil identity fails closed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return nil, nil
		}}
		_, err := Authorize(ctx, lookup, "100.64.0.2:443", "")
		if !errors.Is(err, ErrUnauthorized) {
			t.Fatalf("got %v, want ErrUnauthorized", err)
		}
	})

	t.Run("WhoIs succeeds without required capability", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return &PeerIdentity{NodeName: "laptop-a", LoginName: "alice@example.com"}, nil
		}}
		id, err := Authorize(ctx, lookup, "100.64.0.3:5000", "")
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		if id.NodeName != "laptop-a" {
			t.Fatalf("got NodeName=%q, want laptop-a", id.NodeName)
		}
	})

	t.Run("missing required capability fails closed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return &PeerIdentity{
				NodeName: "rogue-peer",
				CapMap:   map[string][]json.RawMessage{"other.example/cap": nil},
			}, nil
		}}
		_, err := Authorize(ctx, lookup, "100.64.0.4:5000", requiredCap)
		if !errors.Is(err, ErrCapabilityDenied) {
			t.Fatalf("got %v, want ErrCapabilityDenied", err)
		}
	})

	t.Run("present capability with nil slice allowed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return &PeerIdentity{
				NodeName: "trusted-peer",
				CapMap:   map[string][]json.RawMessage{requiredCap: nil},
			}, nil
		}}
		id, err := Authorize(ctx, lookup, "100.64.0.5:5000", requiredCap)
		if err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
		if id.NodeName != "trusted-peer" {
			t.Fatalf("got NodeName=%q, want trusted-peer", id.NodeName)
		}
	})

	t.Run("present capability with JSON values allowed", func(t *testing.T) {
		lookup := stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
			return &PeerIdentity{
				NodeName: "trusted-peer-2",
				CapMap: map[string][]json.RawMessage{
					requiredCap: {json.RawMessage(`{"role":"peer"}`)},
				},
			}, nil
		}}
		if _, err := Authorize(ctx, lookup, "100.64.0.6:5000", requiredCap); err != nil {
			t.Fatalf("unexpected error: %v", err)
		}
	})
}

func TestHTTPAuthMiddleware(t *testing.T) {
	t.Parallel()

	const capKey = "example.com/cap/agentelegraph"
	lookup := stubWhoIs{fn: func(_ context.Context, addr string) (*PeerIdentity, error) {
		switch {
		case strings.HasPrefix(addr, "100.64.0.10:"):
			return &PeerIdentity{
				NodeName: "allowed-peer",
				CapMap:   map[string][]json.RawMessage{capKey: nil},
			}, nil
		case strings.HasPrefix(addr, "100.64.0.11:"):
			return &PeerIdentity{
				NodeName: "no-cap-peer",
			}, nil
		default:
			return nil, errors.New("unknown tailnet peer")
		}
	}}

	var downstreamCalled atomic.Bool
	handler := HTTPAuthMiddleware(lookup, capKey, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		downstreamCalled.Store(true)
		id, ok := PeerIdentityFromContext(r.Context())
		if !ok || id.NodeName != "allowed-peer" {
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(id.NodeName))
	}))

	// 1. Unknown peer -> 401 Unauthorized, downstream never invoked.
	req1 := httptest.NewRequest(http.MethodGet, "http://agentelegraph/healthz", nil)
	req1.RemoteAddr = "100.64.0.99:40000"
	rec1 := httptest.NewRecorder()
	handler.ServeHTTP(rec1, req1)
	if rec1.Code != http.StatusUnauthorized {
		t.Fatalf("unknown peer: got status %d, want 401", rec1.Code)
	}
	if downstreamCalled.Load() {
		t.Fatal("downstream handler should not be called for unauthorized peer")
	}

	// 2. Peer without capability -> 403 Forbidden, downstream never invoked.
	req2 := httptest.NewRequest(http.MethodGet, "http://agentelegraph/healthz", nil)
	req2.RemoteAddr = "100.64.0.11:40001"
	rec2 := httptest.NewRecorder()
	handler.ServeHTTP(rec2, req2)
	if rec2.Code != http.StatusForbidden {
		t.Fatalf("missing cap peer: got status %d, want 403", rec2.Code)
	}
	if downstreamCalled.Load() {
		t.Fatal("downstream handler should not be called for peer missing capability")
	}

	// 3. Authorized peer -> 200 OK with PeerIdentity in context.
	req3 := httptest.NewRequest(http.MethodGet, "http://agentelegraph/healthz", nil)
	req3.RemoteAddr = "100.64.0.10:40002"
	rec3 := httptest.NewRecorder()
	handler.ServeHTTP(rec3, req3)
	if rec3.Code != http.StatusOK {
		t.Fatalf("authorized peer: got status %d, want 200", rec3.Code)
	}
	if rec3.Body.String() != "allowed-peer" {
		t.Fatalf("got body %q, want allowed-peer", rec3.Body.String())
	}
}

func startEchoServer(t *testing.T) (addr string, acceptedCount *atomic.Int64, cleanup func()) {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen echo server: %v", err)
	}
	var count atomic.Int64
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for {
			c, acceptErr := ln.Accept()
			if acceptErr != nil {
				return
			}
			count.Add(1)
			wg.Add(1)
			go func(conn net.Conn) {
				defer wg.Done()
				defer func() { _ = conn.Close() }()
				_, _ = io.Copy(conn, conn)
			}(c)
		}
	}()
	return ln.Addr().String(), &count, func() {
		_ = ln.Close()
		wg.Wait()
	}
}

func TestInboundLeafBridgeAuthorizeAndSplice(t *testing.T) {
	t.Parallel()

	echoAddr, echoAccepted, stopEcho := startEchoServer(t)
	defer stopEcho()

	mockTailnetLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen mock tailnet: %v", err)
	}

	const capKey = "example.com/cap/nats-leaf"
	var allowPeer atomic.Bool

	lookup := stubWhoIs{fn: func(_ context.Context, _ string) (*PeerIdentity, error) {
		if !allowPeer.Load() {
			return &PeerIdentity{NodeName: "denied-peer"}, nil
		}
		return &PeerIdentity{
			NodeName: "allowed-peer",
			CapMap:   map[string][]json.RawMessage{capKey: nil},
		}, nil
	}}

	bridge := NewInboundLeafBridge(mockTailnetLn, lookup, echoAddr, capKey, BridgeOptions{
		MaxConnections: 4,
		WhoIsTimeout:   2 * time.Second,
		DialTimeout:    2 * time.Second,
	})

	ctx, cancel := context.WithCancel(context.Background())
	serveDone := make(chan error, 1)
	go func() {
		serveDone <- bridge.Serve(ctx)
	}()

	// 1. Denied peer is closed immediately and never touches the loopback NATS port.
	allowPeer.Store(false)
	deniedConn, err := net.DialTimeout("tcp", mockTailnetLn.Addr().String(), 2*time.Second)
	if err != nil {
		t.Fatalf("dial denied conn: %v", err)
	}
	_ = deniedConn.SetDeadline(time.Now().Add(2 * time.Second))
	_, _ = deniedConn.Write([]byte("ping"))
	buf := make([]byte, 16)
	n, readErr := deniedConn.Read(buf)
	_ = deniedConn.Close()
	if n != 0 || readErr == nil {
		t.Fatalf("expected denied connection to close immediately (n=%d err=%v)", n, readErr)
	}
	if echoAccepted.Load() != 0 {
		t.Fatalf("expected 0 upstream dials for denied peer, got %d", echoAccepted.Load())
	}

	// 2. Authorized peer splices bidirectionally to loopback echo server.
	allowPeer.Store(true)
	okConn, err := net.DialTimeout("tcp", mockTailnetLn.Addr().String(), 2*time.Second)
	if err != nil {
		t.Fatalf("dial authorized conn: %v", err)
	}
	_ = okConn.SetDeadline(time.Now().Add(2 * time.Second))
	payload := []byte("hello-nats-leaf-over-tsnet")
	if _, err := okConn.Write(payload); err != nil {
		t.Fatalf("write authorized payload: %v", err)
	}
	if tc, ok := okConn.(*net.TCPConn); ok {
		_ = tc.CloseWrite()
	}
	echoed, err := io.ReadAll(okConn)
	_ = okConn.Close()
	if err != nil {
		t.Fatalf("read echoed payload: %v", err)
	}
	if !bytes.Equal(echoed, payload) {
		t.Fatalf("echoed %q, want %q", echoed, payload)
	}
	if echoAccepted.Load() != 1 {
		t.Fatalf("expected 1 upstream dial for authorized peer, got %d", echoAccepted.Load())
	}

	// 3. Context cancellation tears down listener and drains cleanly.
	cancel()
	select {
	case serveErr := <-serveDone:
		if serveErr != nil {
			t.Fatalf("bridge.Serve returned error on cancel: %v", serveErr)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for InboundLeafBridge.Serve to exit")
	}
}

func TestOutboundLeafForwarderSpliceAndCleanup(t *testing.T) {
	t.Parallel()

	remoteAddr, remoteAccepted, stopRemote := startEchoServer(t)
	defer stopRemote()

	var dialedTarget atomic.Value
	dialFn := func(ctx context.Context, network, addr string) (net.Conn, error) {
		dialedTarget.Store(addr)
		var d net.Dialer
		return d.DialContext(ctx, network, remoteAddr)
	}

	fwd, err := NewOutboundLeafForwarder(dialFn, "node-b.tailnet.ts.net:7422", BridgeOptions{
		MaxConnections: 4,
		DialTimeout:    2 * time.Second,
	})
	if err != nil {
		t.Fatalf("NewOutboundLeafForwarder failed: %v", err)
	}
	if !strings.HasPrefix(fwd.LocalAddr(), "127.0.0.1:") {
		t.Fatalf("expected 127.0.0.1:<port> loopback bind, got %q", fwd.LocalAddr())
	}

	ctx, cancel := context.WithCancel(context.Background())
	serveDone := make(chan error, 1)
	go func() {
		serveDone <- fwd.Serve(ctx)
	}()

	conn, err := net.DialTimeout("tcp", fwd.LocalAddr(), 2*time.Second)
	if err != nil {
		t.Fatalf("dial outbound forwarder: %v", err)
	}
	_ = conn.SetDeadline(time.Now().Add(2 * time.Second))
	payload := []byte("outbound-leaf-frame")
	if _, err := conn.Write(payload); err != nil {
		t.Fatalf("write payload: %v", err)
	}
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.CloseWrite()
	}
	got, err := io.ReadAll(conn)
	_ = conn.Close()
	if err != nil {
		t.Fatalf("read echoed payload: %v", err)
	}
	if !bytes.Equal(got, payload) {
		t.Fatalf("got %q, want %q", got, payload)
	}
	if dialedTarget.Load() != "node-b.tailnet.ts.net:7422" {
		t.Fatalf("got dialed target %v, want node-b.tailnet.ts.net:7422", dialedTarget.Load())
	}
	if remoteAccepted.Load() != 1 {
		t.Fatalf("expected 1 remote accept, got %d", remoteAccepted.Load())
	}

	// Open an idle connection to verify Close() forcibly drains active connections.
	idleConn, err := net.DialTimeout("tcp", fwd.LocalAddr(), 2*time.Second)
	if err != nil {
		t.Fatalf("dial idle conn: %v", err)
	}
	defer func() { _ = idleConn.Close() }()

	cancel()
	select {
	case serveErr := <-serveDone:
		if serveErr != nil {
			t.Fatalf("fwd.Serve returned error on cancel: %v", serveErr)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for OutboundLeafForwarder.Serve to exit")
	}
}

type flakyAcceptListener struct {
	mu      sync.Mutex
	closed  bool
	accepts atomic.Int64
	err     error
}

func (l *flakyAcceptListener) Accept() (net.Conn, error) {
	l.mu.Lock()
	closed := l.closed
	l.mu.Unlock()
	if closed {
		return nil, net.ErrClosed
	}
	l.accepts.Add(1)
	return nil, l.err
}

func (l *flakyAcceptListener) Close() error {
	l.mu.Lock()
	l.closed = true
	l.mu.Unlock()
	return nil
}

func (l *flakyAcceptListener) Addr() net.Addr {
	return &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 7422}
}

func TestInboundLeafBridgeAcceptErrorBackoffAndFastClose(t *testing.T) {
	t.Parallel()

	ln := &flakyAcceptListener{err: errors.New("temporary EMFILE")}
	bridge := NewInboundLeafBridge(ln, stubWhoIs{fn: func(context.Context, string) (*PeerIdentity, error) {
		return nil, errors.New("unused")
	}}, "127.0.0.1:1", "", BridgeOptions{})

	serveDone := make(chan error, 1)
	go func() {
		serveDone <- bridge.Serve(context.Background())
	}()

	// Poll up to 500ms until at least 2 accept attempts occur, then verify backoff keeps
	// subsequent retries bounded rather than spinning tightly.
	deadline := time.Now().Add(500 * time.Millisecond)
	for ln.accepts.Load() < 2 && time.Now().Before(deadline) {
		time.Sleep(5 * time.Millisecond)
	}
	base := ln.accepts.Load()
	if base < 2 {
		t.Fatalf("expected at least 2 accept attempts within 500ms, got %d", base)
	}
	time.Sleep(30 * time.Millisecond)
	if delta := ln.accepts.Load() - base; delta > 10 {
		t.Fatalf("expected bounded backoff accept rate (<=10 attempts in 30ms), got %d", delta)
	}

	// Close must interrupt backoff sleep immediately and terminate Serve without blocking.
	closeStart := time.Now()
	if err := bridge.Close(); err != nil {
		t.Fatalf("bridge.Close(): %v", err)
	}
	if elapsed := time.Since(closeStart); elapsed > 200*time.Millisecond {
		t.Fatalf("bridge.Close() took %v, expected non-blocking return", elapsed)
	}

	select {
	case err := <-serveDone:
		if err != nil {
			t.Fatalf("bridge.Serve returned error after Close: %v", err)
		}
	case <-time.After(1 * time.Second):
		t.Fatal("timed out waiting for bridge.Serve to exit mid-backoff on Close")
	}

	// Repeated Close is idempotent.
	if err := bridge.Close(); err != nil {
		t.Fatalf("second bridge.Close(): %v", err)
	}
}

func TestBridgeCloseIsNonBlockingWhenHandlerBlocked(t *testing.T) {
	t.Parallel()

	mockLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}

	whoIsEntered := make(chan struct{})
	whoIsCtxCanceled := make(chan struct{})
	releaseWhoIs := make(chan struct{})

	lookup := stubWhoIs{fn: func(ctx context.Context, _ string) (*PeerIdentity, error) {
		close(whoIsEntered)
		<-ctx.Done()
		close(whoIsCtxCanceled)
		<-releaseWhoIs
		return nil, ctx.Err()
	}}

	bridge := NewInboundLeafBridge(mockLn, lookup, "127.0.0.1:1", "", BridgeOptions{
		WhoIsTimeout: 10 * time.Second,
	})

	serveDone := make(chan error, 1)
	go func() {
		serveDone <- bridge.Serve(context.Background())
	}()

	conn, err := net.DialTimeout("tcp", mockLn.Addr().String(), 2*time.Second)
	if err != nil {
		t.Fatalf("dial: %v", err)
	}
	defer func() { _ = conn.Close() }()

	select {
	case <-whoIsEntered:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for WhoIs handler")
	}

	// Close must return immediately even while WhoIs is blocked on releaseWhoIs,
	// and must cancel WhoIs's context immediately.
	closeDone := make(chan error, 1)
	go func() {
		closeDone <- bridge.Close()
	}()

	select {
	case closeErr := <-closeDone:
		if closeErr != nil {
			t.Fatalf("bridge.Close(): %v", closeErr)
		}
	case <-time.After(500 * time.Millisecond):
		t.Fatal("bridge.Close() blocked waiting for in-flight handler goroutine")
	}

	select {
	case <-whoIsCtxCanceled:
	case <-time.After(1 * time.Second):
		t.Fatal("bridge.Close() did not cancel in-flight WhoIs context")
	}

	close(releaseWhoIs)
	select {
	case serveErr := <-serveDone:
		if serveErr != nil {
			t.Fatalf("bridge.Serve(): %v", serveErr)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for bridge.Serve to drain after handler unblocked")
	}
}
