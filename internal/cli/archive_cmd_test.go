package cli

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core/query"
)

func TestIncludeArchiveFlagsOnQueryMessagesAndUnread(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	var captured []query.Query
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/query" {
			http.NotFound(w, r)
			return
		}
		var q query.Query
		if err := json.NewDecoder(r.Body).Decode(&q); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		captured = append(captured, q)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(query.CommandEnvelope[query.QueryResponse]{
			Data: query.QueryResponse{
				View:     q.EffectiveView(),
				Messages: []query.MessageQueryRow{},
			},
		})
	}))
	defer srv.Close()

	parsedURL, err := url.Parse(srv.URL)
	if err != nil {
		t.Fatalf("parse mock URL: %v", err)
	}
	host := parsedURL.Hostname()
	port := parsedURL.Port()

	runCmd := func(args ...string) error {
		root := NewRootCmd()
		var out, errOut bytes.Buffer
		root.SetOut(&out)
		root.SetErr(&errOut)
		root.SetArgs(args)
		return root.Execute()
	}

	// 1. query messages: default nil, --include-archive true, --no-archive false, conflict error.
	if err := runCmd("query", "messages", "--host", host, "--port", port, "--no-body", "--json"); err != nil {
		t.Fatalf("query default: %v", err)
	}
	if err := runCmd("query", "messages", "--host", host, "--port", port, "--no-body", "--include-archive", "--json"); err != nil {
		t.Fatalf("query --include-archive: %v", err)
	}
	if err := runCmd("query", "messages", "--host", host, "--port", port, "--no-body", "--no-archive", "--json"); err != nil {
		t.Fatalf("query --no-archive: %v", err)
	}
	if err := runCmd("query", "messages", "--host", host, "--port", port, "--no-body", "--include-archive", "--no-archive"); err == nil {
		t.Fatalf("expected error for conflicting --include-archive and --no-archive on query")
	}

	// 2. messages (both uniform query mode and history mode).
	if err := runCmd("messages", "--host", host, "--port", port, "--no-body", "--include-archive", "--json"); err != nil {
		t.Fatalf("messages uniform --include-archive: %v", err)
	}
	if err := runCmd("messages", "--host", host, "--port", port, "--session-id", "alice", "--secret", "sec", "--include-archive", "--json"); err != nil {
		t.Fatalf("messages history --include-archive: %v", err)
	}
	if err := runCmd("messages", "--host", host, "--port", port, "--session-id", "alice", "--secret", "sec", "--no-archive", "--json"); err != nil {
		t.Fatalf("messages history --no-archive: %v", err)
	}
	if err := runCmd("messages", "--host", host, "--port", port, "--include-archive", "--no-archive"); err == nil {
		t.Fatalf("expected error for conflicting --include-archive and --no-archive on messages")
	}

	// 3. unread.
	if err := runCmd("unread", "--host", host, "--port", port, "--include-archive", "--json"); err != nil {
		t.Fatalf("unread --include-archive: %v", err)
	}
	if err := runCmd("unread", "--host", host, "--port", port, "--no-archive", "--json"); err != nil {
		t.Fatalf("unread --no-archive: %v", err)
	}
	if err := runCmd("unread", "--host", host, "--port", port, "--include-archive", "--no-archive"); err == nil {
		t.Fatalf("expected error for conflicting --include-archive and --no-archive on unread")
	}

	if len(captured) != 8 {
		t.Fatalf("expected 8 captured /query requests, got %d", len(captured))
	}

	assertBoolPtr := func(idx int, label string, want *bool) {
		t.Helper()
		got := captured[idx].IncludeArchive
		if want == nil {
			if got != nil {
				t.Fatalf("req[%d] (%s): expected IncludeArchive=nil, got %v", idx, label, *got)
			}
			return
		}
		if got == nil || *got != *want {
			t.Fatalf("req[%d] (%s): expected IncludeArchive=%v, got %v", idx, label, *want, got)
		}
	}

	tr, fa := true, false
	assertBoolPtr(0, "query default", nil)
	assertBoolPtr(1, "query --include-archive", &tr)
	assertBoolPtr(2, "query --no-archive", &fa)
	assertBoolPtr(3, "messages uniform --include-archive", &tr)
	assertBoolPtr(4, "messages history --include-archive", &tr)
	assertBoolPtr(5, "messages history --no-archive", &fa)
	assertBoolPtr(6, "unread --include-archive", &tr)
	assertBoolPtr(7, "unread --no-archive", &fa)
}
