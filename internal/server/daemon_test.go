package server_test

import (
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

func TestRunDaemonStartupAndGracefulShutdown(t *testing.T) {
	dir := t.TempDir()
	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = filepath.Join(dir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = true
	cfg.Storage.Archive.Dir = filepath.Join(dir, "archive")
	cfg.Storage.Archive.SweepInterval = "1h"

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener: ln,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case err := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}

	resp, err := http.Get("http://" + addr.String() + "/healthz")
	if err != nil {
		t.Fatalf("GET /healthz: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /healthz status = %d, want 200", resp.StatusCode)
	}

	cancel()
	select {
	case err := <-errCh:
		if err != nil {
			t.Fatalf("RunDaemon returned error on graceful shutdown: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}
}

func TestRunDaemonArchiveSweeper(t *testing.T) {
	dir := t.TempDir()
	bboltPath := filepath.Join(dir, "broker.bbolt")
	archiveDir := filepath.Join(dir, "archive")

	// Seed a bbolt broker database with two sessions and one old terminal message.
	t0, _ := core.NewTimestampMs(1_700_000_000_000)
	t1, _ := core.NewTimestampMs(1_700_000_001_000)
	vendor, _ := core.ParseClientVendor("codex")
	aliceID, _ := core.ParseSessionId("alice")
	bobID, _ := core.ParseSessionId("bob")
	const aliceRawSecret = "alice-secret-value-123456"
	const bobRawSecret = "bob-secret-value-123456"
	aliceSecret, _ := core.ParseSessionSecret(aliceRawSecret)
	bobSecret, _ := core.ParseSessionSecret(bobRawSecret)

	seedStore, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	if _, err := seedStore.Register(core.RegisterInput{
		SessionID:       aliceID,
		Vendor:          vendor,
		Workspace:       "/repo",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: aliceSecret,
		Now:             t0,
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := seedStore.Register(core.RegisterInput{
		SessionID:       bobID,
		Vendor:          vendor,
		Workspace:       "/repo",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: bobSecret,
		Now:             t0,
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}
	sent, err := seedStore.SendMessage(core.SendMessageInput{
		FromSession: aliceID,
		ToSession:   bobID,
		Body:        "seeded and archived payload",
		Now:         t0,
	})
	if err != nil {
		t.Fatalf("SendMessage: %v", err)
	}
	if _, err := seedStore.DrainUnread(bobID, t1, core.RedeliveryPolicy{}); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}
	if err := seedStore.Close(); err != nil {
		t.Fatalf("seedStore.Close: %v", err)
	}
	msgID := sent.Message.ID

	// Start daemon 10 days after the message was created so the archive sweeper seals it.
	clk, err := broker.NewManualClockMillis(t0.Int64() + int64(10*24*time.Hour/time.Millisecond))
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}

	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = bboltPath
	cfg.Storage.Archive.Enabled = true
	cfg.Storage.Archive.Dir = archiveDir
	cfg.Storage.Archive.IncludeInQueries = true
	cfg.Storage.Archive.MinAge = "1h"
	cfg.Storage.Archive.MaxAge = "24h"
	cfg.Storage.Archive.SweepInterval = "20ms"
	cfg.Storage.Archive.CompactAfterArchive = true
	cfg.Storage.Archive.CompactMinReclaimRatio = 0.0

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener: ln,
			Clock:    clk,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case err := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", err)
	case <-time.After(5 * time.Second):
		cancel()
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}
	stopped := false
	defer func() {
		if !stopped {
			cancel()
			if err := <-errCh; err != nil {
				t.Errorf("RunDaemon shutdown: %v", err)
			}
		}
	}()

	// Wait for the background archive-sweeper to seal the terminal message.
	deadline := time.Now().Add(5 * time.Second)
	var archived bool
	for time.Now().Before(deadline) {
		status, inspectErr := archive.InspectStatus(nil, archiveDir)
		if inspectErr == nil && status.ArchivedMessages >= 1 {
			archived = true
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if !archived {
		t.Fatalf("timed out waiting for background archive sweeper to seal message")
	}

	// Verify GET /messages/{id} serves the sealed message transparently via TieredStore.
	req, err := http.NewRequest(http.MethodGet, fmt.Sprintf("http://%s/messages/%d", addr.String(), msgID.Int64()), nil)
	if err != nil {
		t.Fatalf("NewRequest: %v", err)
	}
	req.Header.Set(protocol.HeaderSessionID, aliceID.String())
	req.Header.Set(protocol.HeaderSessionSecret, aliceRawSecret)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("GET /messages/%d: %v", msgID.Int64(), err)
	}
	bodyBytes, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /messages/%d status = %d, want 200 (body=%s)", msgID.Int64(), resp.StatusCode, string(bodyBytes))
	}
	if !strings.Contains(string(bodyBytes), "seeded and archived payload") {
		t.Fatalf("expected archived message payload in response, got: %s", string(bodyBytes))
	}

	// Shut down cleanly and verify the archived message was removed from active bbolt.
	cancel()
	select {
	case err := <-errCh:
		stopped = true
		if err != nil {
			t.Fatalf("RunDaemon returned error on graceful shutdown: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}

	reopened, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("reopen broker.bbolt: %v", err)
	}
	defer func() { _ = reopened.Close() }()
	if len(reopened.State().Messages) != 0 {
		t.Fatalf("expected 0 active messages in bbolt after sweep, got %d", len(reopened.State().Messages))
	}
}
