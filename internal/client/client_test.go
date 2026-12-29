package client

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

func TestBrokerClientHealthzAndQuery(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/healthz":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(protocol.NewHealthResponseOK("0.3.0-go", 2, 1, 0, 5))
		case "/query":
			if r.Header.Get(protocol.HeaderSessionID) != "alice" || r.Header.Get(protocol.HeaderSessionSecret) != "sec-1" {
				w.WriteHeader(http.StatusUnauthorized)
				_ = json.NewEncoder(w).Encode(protocol.NewApiErrorResponse("unauthorized"))
				return
			}
			w.Header().Set("Content-Type", "application/json")
			resp := query.NewCommandEnvelope(query.QueryResponse{
				View:     query.QueryViewSessions,
				Sessions: []query.SessionQueryRow{},
			})
			_ = json.NewEncoder(w).Encode(resp)
		default:
			w.WriteHeader(http.StatusNotFound)
			_ = json.NewEncoder(w).Encode(protocol.NewApiErrorResponse("not found"))
		}
	}))
	defer srv.Close()

	c := FromBaseURL(srv.URL, time.Second)
	reply, err := c.ProbeHealthz(context.Background())
	if err != nil {
		t.Fatalf("ProbeHealthz: %v", err)
	}
	if !reply.IsHealthy() || reply.Body.ActiveSessions == nil || *reply.Body.ActiveSessions != 2 {
		t.Fatalf("unexpected healthz reply: %+v", reply)
	}

	// Unauthenticated query returns 401 ApiErrorResponse cleanly.
	unauth, err := c.Query(context.Background(), query.Query{View: query.QueryViewSessions})
	if err != nil {
		t.Fatalf("unauth Query: %v", err)
	}
	if unauth.IsSuccess() || unauth.StatusCode != http.StatusUnauthorized || unauth.APIError == nil {
		t.Fatalf("expected 401 APIError, got %+v", unauth)
	}

	// Authenticated query succeeds.
	auth, err := c.QueryWithAuth(context.Background(), query.Query{View: query.QueryViewSessions}, "alice", "sec-1")
	if err != nil {
		t.Fatalf("auth Query: %v", err)
	}
	if !auth.IsSuccess() || auth.Data == nil || auth.Data.Data.View != query.QueryViewSessions {
		t.Fatalf("unexpected auth query response: %+v", auth)
	}
}

func TestStateStoreConcurrentRMWAndOwnerOnlyPermissions(t *testing.T) {
	dir := t.TempDir()
	storeDir := filepath.Join(dir, "antigravity")

	type counter struct {
		Count int `json:"count"`
	}
	const goroutines = 8
	const iters = 20
	var wg sync.WaitGroup
	wg.Add(goroutines)
	for range goroutines {
		go func() {
			defer wg.Done()
			for range iters {
				if _, err := UpdateLockedJSON(storeDir, "shared-conv", func(existing *counter) *counter {
					c := counter{}
					if existing != nil {
						c = *existing
					}
					c.Count++
					return &c
				}); err != nil {
					t.Errorf("UpdateLockedJSON: %v", err)
				}
			}
		}()
	}
	wg.Wait()

	final, ok := ReadLockedJSON[counter](storeDir, "shared-conv")
	if !ok || final.Count != goroutines*iters {
		t.Fatalf("expected count %d, got %+v (ok=%v)", goroutines*iters, final, ok)
	}

	// Verify 0o700 dir and 0o600 file permissions.
	saved, err := SaveCredential(dir, harness.HarnessCodex, "codex-1", CredentialUpdate{
		SessionID:     "codex-worker",
		SessionSecret: "sec-codex",
		Mode:          "on-demand",
		Workspace:     "/repo/app",
	}, 12345)
	if err != nil || saved == nil {
		t.Fatalf("SaveCredential: %v", err)
	}
	codexDir := HarnessStateDir(dir, harness.HarnessCodex)
	dirInfo, err := os.Stat(codexDir)
	if err != nil {
		t.Fatal(err)
	}
	if perm := dirInfo.Mode().Perm(); perm != 0o700 {
		t.Errorf("dir perm = %#o, want 0700", perm)
	}
	filePath, _ := EntryPath(codexDir, "codex-1")
	fileInfo, err := os.Stat(filePath)
	if err != nil {
		t.Fatal(err)
	}
	if perm := fileInfo.Mode().Perm(); perm != 0o600 {
		t.Errorf("file perm = %#o, want 0600", perm)
	}
}

func TestResolveCredentialsNeverLeaksAmbientSecretToOtherPeer(t *testing.T) {
	dir := t.TempDir()
	claudeDir := filepath.Join(dir, "secrets")
	if _, err := SaveCredentialInDir(claudeDir, harness.HarnessClaudeCode, "claude-uuid-1", CredentialUpdate{
		SessionID:     "claude-own",
		SessionSecret: "sec-own",
		Mode:          "listen",
	}, 1000); err != nil {
		t.Fatal(err)
	}

	ctx := CredentialResolutionContext{
		HarnessStateDirs: map[harness.Harness]string{
			harness.HarnessClaudeCode: claudeDir,
		},
	}
	lookup := func(k string) (string, bool) {
		if k == harness.EnvClaudeSessionID {
			return "claude-uuid-1", true
		}
		return "", false
	}

	// Ambient resolution succeeds for own session.
	own := ResolveCredentialsWith("", "", ctx, lookup)
	if own.SessionID != "claude-own" || own.SessionSecret != "sec-own" {
		t.Fatalf("unexpected own creds: %+v", own)
	}

	// Explicit --from other-peer must NOT inherit ambient secret.
	other := ResolveCredentialsWith("other-peer", "", ctx, lookup)
	if other.SessionID != "other-peer" || other.SessionSecret != "" {
		t.Fatalf("leaked ambient secret onto other-peer: %+v", other)
	}
}
