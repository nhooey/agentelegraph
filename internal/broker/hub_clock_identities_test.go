package broker

import (
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
)

func mustSessionID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func strPtr(s string) *string { return &s }
func boolPtr(b bool) *bool    { return &b }
func u64Ptr(v uint64) *uint64 { return &v }
func i64Ptr(v int64) *int64   { return &v }
func intPtr(v int) *int       { return &v }

func TestManualClockDeterministicAdvanceAndConcurrency(t *testing.T) {
	clk, err := NewManualClockMillis(10_000)
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}
	if got := clk.Current().Int64(); got != 10_000 {
		t.Fatalf("expected 10000, got %d", got)
	}
	if got := clk.AdvanceSecs(5).Int64(); got != 15_000 {
		t.Fatalf("expected 15000, got %d", got)
	}
	if got := clk.Advance(250 * time.Millisecond).Int64(); got != 15_250 {
		t.Fatalf("expected 15250, got %d", got)
	}

	var wg sync.WaitGroup
	for range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for range 100 {
				clk.AdvanceMs(1)
			}
		}()
	}
	wg.Wait()
	if got := clk.Current().Int64(); got != 16_050 {
		t.Fatalf("expected 16050 after concurrent advances, got %d", got)
	}
}

func TestWakeupHubSupersedeCancelAndConcurrentRace(t *testing.T) {
	hub := NewWakeupHub()
	sid := mustSessionID(t, "agy-session")

	first := hub.RegisterWaiter(sid)
	if first.IsCancelled() {
		t.Fatalf("first waiter should be active")
	}
	second := hub.RegisterWaiter(sid)
	if !first.IsCancelled() {
		t.Fatalf("first waiter must be cancelled when superseded")
	}
	if second.IsCancelled() {
		t.Fatalf("second waiter must remain active")
	}

	// Closing superseded first waiter must not evict second.
	first.Close()
	if !hub.HasActiveWaiter(sid) || hub.ActiveWaiterCount() != 1 {
		t.Fatalf("second waiter should remain active after first.Close()")
	}
	second.Close()
	if hub.HasActiveWaiter(sid) || hub.ActiveWaiterCount() != 0 {
		t.Fatalf("hub should be empty after second.Close()")
	}

	// Concurrent notify & register/close leaves hub empty and race-free.
	var wg sync.WaitGroup
	for range 6 {
		wg.Add(2)
		go func() {
			defer wg.Done()
			for range 100 {
				hub.Notify(sid)
			}
		}()
		go func() {
			defer wg.Done()
			for range 100 {
				g := hub.RegisterWaiter(sid)
				g.Close()
			}
		}()
	}
	wg.Wait()
	if hub.ActiveWaiterCount() != 0 {
		t.Fatalf("expected 0 active waiters, got %d", hub.ActiveWaiterCount())
	}
}

func TestWakeupHubReplyWaitersAndOwnerScopedCancel(t *testing.T) {
	hub := NewWakeupHub()
	sender := mustSessionID(t, "sender")
	peerA := mustSessionID(t, "peer-a")
	peerB := mustSessionID(t, "peer-b")

	general := hub.RegisterWaiterWithOwner(sender, strPtr("mcp-general"))
	defer general.Close()
	replyA := hub.RegisterReplyWaiterWithOwner(sender, peerA, strPtr("t1"), strPtr("mcp-reply"))
	defer replyA.Close()
	replyB := hub.RegisterReplyWaiter(sender, peerB, nil)
	defer replyB.Close()

	if general.IsCancelled() {
		t.Fatalf("reply waiter must not supersede general waiter")
	}
	if hub.NotifyReplyWaiters(sender, peerA, strPtr("t2")) {
		t.Fatalf("wrong thread must not wake replyA")
	}
	if !hub.NotifyReplyWaiters(sender, peerA, strPtr("t1")) {
		t.Fatalf("matching peer+thread must wake replyA")
	}
	select {
	case <-replyA.NotifyCh():
	case <-time.After(time.Second):
		t.Fatalf("expected replyA NotifyCh to be signaled")
	}

	// Wildcard thread matches any thread from peerB.
	if !hub.NotifyReplyWaiters(sender, peerB, strPtr("any-thread")) {
		t.Fatalf("wildcard thread must wake replyB")
	}
	select {
	case <-replyB.NotifyCh():
	case <-time.After(time.Second):
		t.Fatalf("expected replyB NotifyCh to be signaled")
	}

	// Owner-scoped cancellation only cancels the matching MCP session owner.
	if hub.CancelWaiterIfOwner(sender, "mcp-other") {
		t.Fatalf("unrelated owner must not cancel anything")
	}
	if !hub.CancelWaiterIfOwner(sender, "mcp-reply") {
		t.Fatalf("matching reply owner should cancel replyA")
	}
	if !replyA.IsCancelled() || general.IsCancelled() || replyB.IsCancelled() {
		t.Fatalf("only replyA should be cancelled")
	}

	// CancelAllWaiters cancels remaining general + replyB.
	if n := hub.CancelAllWaiters(); n != 2 {
		t.Fatalf("expected 2 cancelled waiters, got %d", n)
	}
	if !general.IsCancelled() || !replyB.IsCancelled() {
		t.Fatalf("all waiters must be cancelled")
	}
}

func TestResolveStaticIdentitiesWithEnvFileAndValidation(t *testing.T) {
	configured := map[string]config.StaticIdentityConfig{
		"bot-env": {
			SecretEnv:           strPtr("BOT_ENV_SECRET"),
			Description:         strPtr("  Build bot  "),
			AllowTakeover:       boolPtr(false),
			Roles:               []string{"ci", "builder"},
			WakeCommand:         []string{"/usr/bin/true"},
			WakeCooldownSeconds: u64Ptr(15),
			WakeTimeoutSeconds:  u64Ptr(60),
			WakeWorkingDir:      strPtr("~/work/bot"),
		},
		"bot-file": {
			SecretFile: strPtr("~/secrets/bot.key"),
		},
	}

	resolved, err := ResolveStaticIdentitiesWith(
		configured,
		"/home/tester",
		func(name string) (string, bool) {
			if name == "BOT_ENV_SECRET" {
				return "  super-secret-env-token\n", true
			}
			return "", false
		},
		func(path string) (string, error) {
			if path == "/home/tester/secrets/bot.key" {
				return "file-secret-token\n", nil
			}
			return "", errors.New("not found")
		},
	)
	if err != nil {
		t.Fatalf("ResolveStaticIdentitiesWith: %v", err)
	}

	botEnv := resolved[mustSessionID(t, "bot-env")]
	if botEnv.Secret.Expose() != "super-secret-env-token" {
		t.Fatalf("unexpected env secret")
	}
	if botEnv.AllowTakeover {
		t.Fatalf("expected allow_takeover=false")
	}
	if botEnv.Description == nil || *botEnv.Description != "Build bot" {
		t.Fatalf("unexpected description: %v", botEnv.Description)
	}
	if botEnv.Wake == nil || botEnv.Wake.WorkingDir == nil || *botEnv.Wake.WorkingDir != "/home/tester/work/bot" {
		t.Fatalf("unexpected wake working dir: %#v", botEnv.Wake)
	}

	botFile := resolved[mustSessionID(t, "bot-file")]
	if botFile.Secret.Expose() != "file-secret-token" || !botFile.AllowTakeover {
		t.Fatalf("unexpected bot-file identity: %#v", botFile)
	}

	// Missing env var error must not leak secrets and must have typed code.
	_, err = ResolveStaticIdentitiesWith(
		map[string]config.StaticIdentityConfig{
			"broken": {SecretEnv: strPtr("MISSING_VAR")},
		},
		"",
		func(string) (string, bool) { return "", false },
		func(string) (string, error) { return "", errors.New("unused") },
	)
	if !HasStaticIdentityErrorCode(err, StaticIdentityErrMissingEnvVar) {
		t.Fatalf("expected MissingEnvVar error, got %v", err)
	}

	// Invalid secret (control char) must not leak the raw secret string.
	_, err = ResolveStaticIdentitiesWith(
		map[string]config.StaticIdentityConfig{
			"bad-sec": {SecretEnv: strPtr("BAD_SECRET")},
		},
		"",
		func(string) (string, bool) { return "raw-secret-\x07-value", true },
		func(string) (string, error) { return "", nil },
	)
	if !HasStaticIdentityErrorCode(err, StaticIdentityErrInvalidSecret) {
		t.Fatalf("expected InvalidSecret error, got %v", err)
	}
	if strings.Contains(err.Error(), "raw-secret") {
		t.Fatalf("error message leaked raw secret: %v", err)
	}
}
