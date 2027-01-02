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
			_ = json.NewEncoder(w).Encode(protocol.NewHealthResponseOK("0.7.0", 2, 1, 0, 5))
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

func TestFindCredentialAcrossDirsSelectsNewestUpdatedAtMs(t *testing.T) {
	dir := t.TempDir()
	claudeDir := filepath.Join(dir, "secrets")
	codexDir := filepath.Join(dir, "codex")
	grokDir := filepath.Join(dir, "grok")

	// Earlier directory has an older timestamp; later directory has a fresher timestamp.
	if _, err := SaveCredentialInDir(claudeDir, harness.HarnessClaudeCode, "c1", CredentialUpdate{
		SessionID:     "shared-peer",
		SessionSecret: "sec-old",
		Mode:          "listen",
	}, 1_000); err != nil {
		t.Fatal(err)
	}
	if _, err := SaveCredentialInDir(codexDir, harness.HarnessCodex, "x1", CredentialUpdate{
		SessionID:     "shared-peer",
		SessionSecret: "sec-newest",
		Mode:          "listen",
	}, 5_000); err != nil {
		t.Fatal(err)
	}
	if _, err := SaveCredentialInDir(grokDir, harness.HarnessGrok, "g1", CredentialUpdate{
		SessionID:     "shared-peer",
		SessionSecret: "sec-mid",
		Mode:          "listen",
	}, 3_000); err != nil {
		t.Fatal(err)
	}

	dirs := []HarnessDir{
		{Harness: harness.HarnessClaudeCode, Dir: claudeDir},
		{Harness: harness.HarnessCodex, Dir: codexDir},
		{Harness: harness.HarnessGrok, Dir: grokDir},
	}
	rec, found := FindCredentialAcrossDirsBySessionID(dirs, "shared-peer")
	if !found || rec == nil || rec.SessionSecret == nil || *rec.SessionSecret != "sec-newest" {
		t.Fatalf("expected freshest credential sec-newest, got %+v (found=%v)", rec, found)
	}

	// Exact UpdatedAtMs tie preserves directory priority order.
	if _, err := SaveCredentialInDir(claudeDir, harness.HarnessClaudeCode, "c1", CredentialUpdate{
		SessionID:     "shared-peer",
		SessionSecret: "sec-tie-claude",
		Mode:          "listen",
	}, 5_000); err != nil {
		t.Fatal(err)
	}
	recTie, found := FindCredentialAcrossDirsBySessionID(dirs, "shared-peer")
	if !found || recTie == nil || recTie.SessionSecret == nil || *recTie.SessionSecret != "sec-tie-claude" {
		t.Fatalf("expected earlier dir to win exact timestamp tie, got %+v (found=%v)", recTie, found)
	}
}

func TestSurfaceStateConcurrentLockedRMWAndCanonicalPath(t *testing.T) {
	dir := t.TempDir()
	stateDir := filepath.Join(dir, "antigravity")
	realWS := filepath.Join(dir, "real-ws")
	if err := os.MkdirAll(realWS, 0o755); err != nil {
		t.Fatal(err)
	}
	linkWS := filepath.Join(dir, "link-ws")
	if err := os.Symlink(realWS, linkWS); err != nil {
		t.Fatal(err)
	}

	key := SurfaceKey{TmuxPane: "%12"}
	if _, err := RecordSurfaceConversationState(stateDir, key, linkWS, "conv-surf-1", "agy-worker", 1_000); err != nil {
		t.Fatalf("RecordSurfaceConversationState: %v", err)
	}
	if _, err := RecordRegistrationCredentials(stateDir, "conv-surf-1", "agy-worker", "sec-surf-1", 1_000); err != nil {
		t.Fatalf("RecordRegistrationCredentials: %v", err)
	}

	// Canonical symlink resolution matches ResolveCredentialsWith via realWS and linkWS.
	for _, ws := range []string{realWS, linkWS} {
		loaded, ok := LoadSurfaceConversationState(stateDir, key, ws)
		if !ok || loaded == nil || loaded.ConversationID != "conv-surf-1" || loaded.SessionID == nil || *loaded.SessionID != "agy-worker" {
			t.Fatalf("LoadSurfaceConversationState(%q) = %+v (ok=%v)", ws, loaded, ok)
		}
		creds := ResolveCredentialsWith("", "", CredentialResolutionContext{
			HarnessStateDirs: map[harness.Harness]string{harness.HarnessAntigravity: stateDir},
			Cwd:              ws,
		}, func(k string) (string, bool) {
			if k == EnvTmuxPane {
				return "%12", true
			}
			return "", false
		})
		if creds.SessionID != "agy-worker" || creds.SessionSecret != "sec-surf-1" {
			t.Fatalf("ResolveCredentialsWith(%q) = %+v, want agy-worker/sec-surf-1", ws, creds)
		}
	}

	// Relative paths (".", relative symlink, relative dir) canonicalize identically to absolute paths.
	wantCanonical, ok := CanonicalizeWorkspacePath(realWS)
	if !ok || !filepath.IsAbs(wantCanonical) {
		t.Fatalf("CanonicalizeWorkspacePath(%q) = (%q, %v), want absolute path", realWS, wantCanonical, ok)
	}
	t.Run("relative_dot_and_relative_symlink", func(t *testing.T) {
		t.Chdir(realWS)
		if got, ok := CanonicalizeWorkspacePath("."); !ok || got != wantCanonical {
			t.Fatalf("CanonicalizeWorkspacePath(\".\") = (%q, %v), want %q", got, ok, wantCanonical)
		}
		if loaded, ok := LoadSurfaceConversationState(stateDir, key, "."); !ok || loaded == nil || loaded.ConversationID != "conv-surf-1" {
			t.Fatalf("LoadSurfaceConversationState(\".\") = %+v (ok=%v)", loaded, ok)
		}
		t.Chdir(dir)
		for _, rel := range []string{"real-ws", "link-ws"} {
			if got, ok := CanonicalizeWorkspacePath(rel); !ok || got != wantCanonical {
				t.Fatalf("CanonicalizeWorkspacePath(%q) = (%q, %v), want %q", rel, got, ok, wantCanonical)
			}
			if loaded, ok := LoadSurfaceConversationState(stateDir, key, rel); !ok || loaded == nil || loaded.ConversationID != "conv-surf-1" {
				t.Fatalf("LoadSurfaceConversationState(%q) = %+v (ok=%v)", rel, loaded, ok)
			}
		}
	})

	// Concurrent RMW under -race preserves SessionID when empty-sessionID updates interleave.
	const goroutines = 6
	const iters = 20
	var wg sync.WaitGroup
	wg.Add(goroutines)
	for g := range goroutines {
		go func(id int) {
			defer wg.Done()
			for i := range iters {
				sid := ""
				if id%2 == 0 {
					sid = "agy-worker"
				}
				if _, err := RecordSurfaceConversationState(stateDir, key, realWS, "conv-surf-1", sid, int64(2_000+i)); err != nil {
					t.Errorf("concurrent RecordSurfaceConversationState: %v", err)
				}
				if loaded, ok := LoadSurfaceConversationState(stateDir, key, realWS); !ok || loaded == nil || loaded.SessionID == nil || *loaded.SessionID != "agy-worker" {
					t.Errorf("concurrent LoadSurfaceConversationState lost session_id: %+v (ok=%v)", loaded, ok)
				}
			}
		}(g)
	}
	wg.Wait()
}

func TestConversationStatePreservesAppDataDirAndStepIndex(t *testing.T) {
	dir := t.TempDir()
	step := int64(4)
	if _, err := UpdateLockedJSON(dir, "conv-preserve", func(_ *AntigravityConversationState) *AntigravityConversationState {
		st := MergeConversationState(nil, "conv-preserve", ConversationStateUpdate{
			Title:      "old-title",
			AppDataDir: "/tmp/agy-app-data",
		}, 1_000)
		st.LastHandledUserStepIndex = &step
		return st
	}); err != nil {
		t.Fatal(err)
	}

	updated, err := RecordRegistrationCredentialsClearingStaleTitle(dir, "conv-preserve", "new-sid", "sec-new", "listen", "", 2_000)
	if err != nil || updated == nil {
		t.Fatalf("RecordRegistrationCredentialsClearingStaleTitle: %v", err)
	}
	if updated.Title != nil {
		t.Fatalf("expected stale title to be cleared, got %q", *updated.Title)
	}
	if updated.AppDataDir == nil || *updated.AppDataDir != "/tmp/agy-app-data" {
		t.Fatalf("expected AppDataDir to be preserved, got %+v", updated.AppDataDir)
	}
	if updated.LastHandledUserStepIndex == nil || *updated.LastHandledUserStepIndex != 4 {
		t.Fatalf("expected LastHandledUserStepIndex=4 to be preserved, got %+v", updated.LastHandledUserStepIndex)
	}

	// Clearing stale title while providing a fresh AppDataDir records it when state is new.
	fresh, err := RecordRegistrationCredentialsClearingStaleTitle(dir, "conv-fresh", "fresh-sid", "sec-fresh", "on-demand", "/tmp/agy-fresh", 3_000)
	if err != nil || fresh == nil || fresh.AppDataDir == nil || *fresh.AppDataDir != "/tmp/agy-fresh" {
		t.Fatalf("expected fresh AppDataDir to be saved, got %+v (err=%v)", fresh, err)
	}
}
