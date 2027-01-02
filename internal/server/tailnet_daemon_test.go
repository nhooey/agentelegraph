package server

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/tailnet"
)

type mockTailnetProvider struct {
	mu           sync.Mutex
	upCalled     atomic.Bool
	closed       atomic.Bool
	listeners    map[string]net.Listener
	certDomains  []string
	whoIsFn      func(ctx context.Context, remoteAddr string) (*tailnet.PeerIdentity, error)
	dialFn       func(ctx context.Context, network, addr string) (net.Conn, error)
	listenCalled []string
}

func newMockTailnetProvider() *mockTailnetProvider {
	return &mockTailnetProvider{
		listeners: map[string]net.Listener{},
	}
}

func (m *mockTailnetProvider) Up(context.Context) error {
	m.upCalled.Store(true)
	return nil
}

func (m *mockTailnetProvider) Listen(_ string, addr string) (net.Listener, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	m.mu.Lock()
	m.listeners[addr] = ln
	m.listenCalled = append(m.listenCalled, addr)
	m.mu.Unlock()
	return ln, nil
}

func (m *mockTailnetProvider) ListenTLS(network, addr string) (net.Listener, error) {
	return m.Listen(network, "tls:"+addr)
}

func (m *mockTailnetProvider) Dial(ctx context.Context, network, addr string) (net.Conn, error) {
	if m.dialFn != nil {
		return m.dialFn(ctx, network, addr)
	}
	return nil, errors.New("mock dial not configured")
}

func (m *mockTailnetProvider) WhoIs(ctx context.Context, remoteAddr string) (*tailnet.PeerIdentity, error) {
	if m.whoIsFn != nil {
		return m.whoIsFn(ctx, remoteAddr)
	}
	return nil, errors.New("unknown peer")
}

func (m *mockTailnetProvider) CertDomains() []string {
	return m.certDomains
}

func (m *mockTailnetProvider) Close() error {
	m.closed.Store(true)
	m.mu.Lock()
	defer m.mu.Unlock()
	for _, ln := range m.listeners {
		_ = ln.Close()
	}
	return nil
}

func (m *mockTailnetProvider) listenerAddr(key string) string {
	m.mu.Lock()
	defer m.mu.Unlock()
	if ln, ok := m.listeners[key]; ok {
		return ln.Addr().String()
	}
	return ""
}

func TestRunDaemonWithTailnetHTTPAndGrantsEnforcement(t *testing.T) {
	t.Parallel()

	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults failed: %v", err)
	}
	tmpDir := t.TempDir()
	capKey := "example.com/cap/agentelegraph"
	cfg := eff.Config
	cfg.Storage.BboltPath = filepath.Join(tmpDir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = false
	cfg.Tailscale.Enabled = true
	cfg.Tailscale.Hostname = "agentelegraph-ts"
	cfg.Tailscale.StateDir = filepath.Join(tmpDir, "tsnet")
	cfg.Tailscale.ServeHTTP = true
	cfg.Tailscale.GrantCapability = &capKey

	var mode atomic.Int32 // 0 = unknown, 1 = missing cap, 2 = allowed
	mockTS := newMockTailnetProvider()
	mockTS.certDomains = []string{"agentelegraph-ts.example.ts.net"}
	mockTS.whoIsFn = func(_ context.Context, _ string) (*tailnet.PeerIdentity, error) {
		switch mode.Load() {
		case 1:
			return &tailnet.PeerIdentity{NodeName: "peer-no-cap"}, nil
		case 2:
			return &tailnet.PeerIdentity{
				NodeName: "peer-ok",
				CapMap:   map[string][]json.RawMessage{capKey: nil},
			}, nil
		default:
			return nil, errors.New("peer not in tailnet")
		}
	}

	loopLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen loopback: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunDaemonWithOptions(ctx, cfg, DaemonOptions{
			Listener:        loopLn,
			TailnetProvider: mockTS,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	select {
	case <-readyCh:
	case runErr := <-errCh:
		t.Fatalf("daemon exited early: %v", runErr)
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for daemon ready")
	}

	if !mockTS.upCalled.Load() {
		t.Fatal("expected TailnetProvider.Up to be called")
	}
	tsHTTPAddr := mockTS.listenerAddr(":80")
	if tsHTTPAddr == "" {
		t.Fatal("expected tailnet HTTP listener on :80")
	}

	client := &http.Client{Timeout: 2 * time.Second}

	// Loopback listener remains directly accessible without WhoIs.
	loopResp, err := client.Get("http://" + loopLn.Addr().String() + "/healthz")
	if err != nil {
		t.Fatalf("GET loopback /healthz failed: %v", err)
	}
	_ = loopResp.Body.Close()
	if loopResp.StatusCode != http.StatusOK {
		t.Fatalf("loopback /healthz status=%d, want 200", loopResp.StatusCode)
	}

	// Tailnet listener rejects unknown peer (401).
	mode.Store(0)
	req0, _ := http.NewRequest(http.MethodGet, "http://"+tsHTTPAddr+"/healthz", nil)
	req0.Host = "agentelegraph-ts.example.ts.net"
	resp0, err := client.Do(req0)
	if err != nil {
		t.Fatalf("GET tailnet /healthz (unknown) failed: %v", err)
	}
	_ = resp0.Body.Close()
	if resp0.StatusCode != http.StatusUnauthorized {
		t.Fatalf("tailnet unknown peer status=%d, want 401", resp0.StatusCode)
	}

	// Tailnet listener rejects peer missing grant_capability (403).
	mode.Store(1)
	req1, _ := http.NewRequest(http.MethodGet, "http://"+tsHTTPAddr+"/healthz", nil)
	req1.Host = "agentelegraph-ts.example.ts.net"
	resp1, err := client.Do(req1)
	if err != nil {
		t.Fatalf("GET tailnet /healthz (no cap) failed: %v", err)
	}
	_ = resp1.Body.Close()
	if resp1.StatusCode != http.StatusForbidden {
		t.Fatalf("tailnet missing cap status=%d, want 403", resp1.StatusCode)
	}

	// Tailnet listener allows peer with matching grant_capability (200).
	mode.Store(2)
	req2, _ := http.NewRequest(http.MethodGet, "http://"+tsHTTPAddr+"/healthz", nil)
	req2.Host = "agentelegraph-ts.example.ts.net"
	resp2, err := client.Do(req2)
	if err != nil {
		t.Fatalf("GET tailnet /healthz (allowed) failed: %v", err)
	}
	_ = resp2.Body.Close()
	if resp2.StatusCode != http.StatusOK {
		t.Fatalf("tailnet allowed peer status=%d, want 200", resp2.StatusCode)
	}

	cancel()
	select {
	case runErr := <-errCh:
		if runErr != nil {
			t.Fatalf("RunDaemonWithOptions returned error on shutdown: %v", runErr)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for daemon shutdown")
	}
	if !mockTS.closed.Load() {
		t.Fatal("expected TailnetProvider.Close to be called on shutdown")
	}
}

func TestRunDaemonWithTailnetFederationLoopbackBridge(t *testing.T) {
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults failed: %v", err)
	}
	tmpDir := t.TempDir()
	nodeID := "node-a"
	peerSecretEnv := "TEST_TS_FED_PEER_SECRET"
	t.Setenv(peerSecretEnv, "peer-shared-secret-value")

	cfg := eff.Config
	cfg.Node.ID = &nodeID
	cfg.Storage.BboltPath = filepath.Join(tmpDir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = false
	cfg.Federation.Mode = config.FederationModePeer
	cfg.Federation.NATS.StoreDir = filepath.Join(tmpDir, "nats")
	cfg.Federation.NATS.LeafPort = 7422
	cfg.Federation.Peers = map[string]config.FederationPeerConfig{
		"node-b": {
			LeafURL:   "nats://node-b.tailnet.ts.net:7422",
			SecretEnv: &peerSecretEnv,
		},
	}
	cfg.Tailscale.Enabled = true
	cfg.Tailscale.Hostname = "node-a"
	cfg.Tailscale.StateDir = filepath.Join(tmpDir, "tsnet")

	mockTS := newMockTailnetProvider()
	loopLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen loopback: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunDaemonWithOptions(ctx, cfg, DaemonOptions{
			Listener:        loopLn,
			TailnetProvider: mockTS,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	select {
	case <-readyCh:
	case runErr := <-errCh:
		t.Fatalf("daemon exited early: %v", runErr)
	case <-time.After(10 * time.Second):
		t.Fatal("timed out waiting for daemon ready")
	}

	if mockTS.listenerAddr(":7422") == "" {
		t.Fatal("expected tailnet inbound NATS LeafNode listener on :7422")
	}

	cancel()
	select {
	case runErr := <-errCh:
		if runErr != nil {
			t.Fatalf("RunDaemonWithOptions returned error on shutdown: %v", runErr)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for daemon shutdown")
	}
	if !mockTS.closed.Load() {
		t.Fatal("expected TailnetProvider.Close to be called on shutdown")
	}
}
