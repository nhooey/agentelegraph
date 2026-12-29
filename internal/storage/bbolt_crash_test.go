package storage_test

import (
	"bufio"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

const (
	crashHelperEnvKey    = "AGENTELEGRAPH_BBOLT_CRASH_HELPER"
	crashHelperDBPathKey = "AGENTELEGRAPH_BBOLT_CRASH_DB_PATH"
	crashHelperCycleKey  = "AGENTELEGRAPH_BBOLT_CRASH_CYCLE"
)

// TestBboltCrashHelperProcess is the child subprocess entry point spawned by
// TestBboltCrashSigkillDurability. It exits immediately unless invoked with the helper env guard.
func TestBboltCrashHelperProcess(t *testing.T) {
	if os.Getenv(crashHelperEnvKey) != "1" {
		return
	}
	os.Exit(runBboltCrashHelper())
}

func runBboltCrashHelper() int {
	dbPath := os.Getenv(crashHelperDBPathKey)
	if dbPath == "" {
		_, _ = fmt.Fprintln(os.Stderr, "missing crash helper db path")
		return 2
	}
	cycle := os.Getenv(crashHelperCycleKey)

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "bbolt.Open failed: %v\n", err)
		return 2
	}
	defer func() { _ = store.Close() }()

	sender, err := core.ParseSessionId("crash-sender")
	if err != nil {
		return 2
	}
	receiver, err := core.ParseSessionId("crash-receiver")
	if err != nil {
		return 2
	}
	vendor, _ := core.ParseClientVendor("codex")
	secA, _ := core.ParseSessionSecret("crash-sec-a")
	secB, _ := core.ParseSessionSecret("crash-sec-b")
	now0, _ := core.NewTimestampMs(1_000_000)

	if _, err := store.Register(core.RegisterInput{
		SessionID:         sender,
		Vendor:            vendor,
		Workspace:         "/repo/crash",
		Mode:              core.RegisterModeListen,
		GeneratedSecret:   secA,
		ProvidedSecret:    &secA,
		SessionTTLSeconds: 3600,
		Now:               now0,
	}); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "Register sender failed: %v\n", err)
		return 2
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:         receiver,
		Vendor:            vendor,
		Workspace:         "/repo/crash",
		Mode:              core.RegisterModeListen,
		GeneratedSecret:   secB,
		ProvidedSecret:    &secB,
		SessionTTLSeconds: 3600,
		Now:               now0,
	}); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "Register receiver failed: %v\n", err)
		return 2
	}

	// Signal readiness to parent.
	_, _ = fmt.Fprintln(os.Stdout, "READY")

	for seq := 1; ; seq++ {
		now, _ := core.NewTimestampMs(1_000_000 + int64(seq)*10)
		body := fmt.Sprintf("cycle-%s-seq-%d", cycle, seq)
		sent, err := store.SendMessage(core.SendMessageInput{
			FromSession: sender,
			ToSession:   receiver,
			Body:        body,
			Metadata: map[string]string{
				"cycle": cycle,
				"seq":   strconv.Itoa(seq),
			},
			Now: now,
		})
		if err != nil {
			_, _ = fmt.Fprintf(os.Stderr, "SendMessage seq=%d failed: %v\n", seq, err)
			return 2
		}

		// Also interleave MCP session updates so multiple buckets are written before SIGKILL.
		if seq%5 == 0 {
			mcpID := fmt.Sprintf("mcp-cycle-%s-%d", cycle, seq)
			if err := store.SaveMcpSession(storage.StoredMcpSession{
				McpSessionID:         mcpID,
				InitializeParamsJSON: `{"protocolVersion":"2025-03-26"}`,
				BoundSessionID:       &sender,
				SessionEpoch:         1,
				UpdatedAtMs:          now,
			}); err != nil {
				_, _ = fmt.Fprintf(os.Stderr, "SaveMcpSession seq=%d failed: %v\n", seq, err)
				return 2
			}
			_, _ = fmt.Fprintf(os.Stdout, "MCP %s\n", mcpID)
		}

		// Report committed write only after bbolt Update transaction has returned cleanly.
		_, _ = fmt.Fprintf(os.Stdout, "COMMITTED %d %s\n", sent.Message.ID.Int64(), body)
	}
}

// TestBboltCrashSigkillDurability spawns a helper subprocess performing continuous BboltStore
// writes, terminates it abruptly with SIGKILL across multiple cycles, reopens broker.bbolt,
// and verifies zero corruption and 100% durability of every acknowledged write.
func TestBboltCrashSigkillDurability(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("SIGKILL subprocess crash test requires POSIX signals")
	}

	dir := t.TempDir()
	dbPath := filepath.Join(dir, "broker.bbolt")

	type committedMsg struct {
		id   core.MessageId
		body string
	}
	var allCommitted []committedMsg
	var allMcpIDs []string

	const (
		crashCycles    = 3
		writesPerCycle = 20
		cycleTimeout   = 30 * time.Second
	)

	sender, _ := core.ParseSessionId("crash-sender")
	receiver, _ := core.ParseSessionId("crash-receiver")

	for cycle := 1; cycle <= crashCycles; cycle++ {
		cmd := exec.Command(os.Args[0], "-test.run=^TestBboltCrashHelperProcess$")
		cmd.Env = append(os.Environ(),
			crashHelperEnvKey+"=1",
			crashHelperDBPathKey+"="+dbPath,
			crashHelperCycleKey+"="+strconv.Itoa(cycle),
		)

		stdout, err := cmd.StdoutPipe()
		if err != nil {
			t.Fatalf("cycle %d: StdoutPipe: %v", cycle, err)
		}
		var stderrBuf strings.Builder
		cmd.Stderr = &stderrBuf

		if err := cmd.Start(); err != nil {
			t.Fatalf("cycle %d: Start helper: %v", cycle, err)
		}

		linesCh := make(chan string, 64)
		scanErrCh := make(chan error, 1)
		go func() {
			scanner := bufio.NewScanner(stdout)
			for scanner.Scan() {
				linesCh <- scanner.Text()
			}
			scanErrCh <- scanner.Err()
			close(linesCh)
		}()

		cycleCommitted := 0
		deadline := time.NewTimer(cycleTimeout)
		for cycleCommitted < writesPerCycle {
			select {
			case line, ok := <-linesCh:
				if !ok {
					t.Fatalf("cycle %d: helper exited prematurely after %d commits; stderr:\n%s",
						cycle, cycleCommitted, stderrBuf.String())
				}
				switch {
				case line == "READY":
					continue
				case strings.HasPrefix(line, "MCP "):
					allMcpIDs = append(allMcpIDs, strings.TrimPrefix(line, "MCP "))
				case strings.HasPrefix(line, "COMMITTED "):
					fields := strings.SplitN(line, " ", 3)
					if len(fields) != 3 {
						t.Fatalf("cycle %d: malformed COMMITTED line %q", cycle, line)
					}
					rawID, err := strconv.ParseInt(fields[1], 10, 64)
					if err != nil {
						t.Fatalf("cycle %d: parse id in %q: %v", cycle, line, err)
					}
					msgID, err := core.NewMessageId(rawID)
					if err != nil {
						t.Fatalf("cycle %d: NewMessageId(%d): %v", cycle, rawID, err)
					}
					allCommitted = append(allCommitted, committedMsg{id: msgID, body: fields[2]})
					cycleCommitted++
				}
			case <-deadline.C:
				_ = cmd.Process.Signal(syscall.SIGKILL)
				_ = cmd.Wait()
				t.Fatalf("cycle %d: timed out waiting for %d committed writes (got %d); stderr:\n%s",
					cycle, writesPerCycle, cycleCommitted, stderrBuf.String())
			}
		}
		deadline.Stop()

		// Terminate the helper abruptly with SIGKILL while it is still actively writing.
		if err := cmd.Process.Signal(syscall.SIGKILL); err != nil {
			t.Fatalf("cycle %d: SIGKILL failed: %v", cycle, err)
		}
		// Drain remaining buffered stdout lines (any writes flushed before SIGKILL) and reap child.
		for line := range linesCh {
			if strings.HasPrefix(line, "COMMITTED ") {
				fields := strings.SplitN(line, " ", 3)
				if len(fields) == 3 {
					if rawID, err := strconv.ParseInt(fields[1], 10, 64); err == nil {
						if msgID, err := core.NewMessageId(rawID); err == nil {
							allCommitted = append(allCommitted, committedMsg{id: msgID, body: fields[2]})
						}
					}
				}
			} else if strings.HasPrefix(line, "MCP ") {
				allMcpIDs = append(allMcpIDs, strings.TrimPrefix(line, "MCP "))
			}
		}
		scanErr := <-scanErrCh
		_ = scanErr
		_ = cmd.Wait()

		// Reopen broker.bbolt in parent and verify zero corruption + 100% durability.
		reopened, err := bbolt.Open(dbPath, nil)
		if err != nil {
			t.Fatalf("cycle %d: reopen after SIGKILL failed: %v", cycle, err)
		}
		if err := reopened.HealthCheck(); err != nil {
			_ = reopened.Close()
			t.Fatalf("cycle %d: HealthCheck after SIGKILL failed: %v", cycle, err)
		}

		var maxCommittedID int64
		for _, want := range allCommitted {
			if want.id.Int64() > maxCommittedID {
				maxCommittedID = want.id.Int64()
			}
			got, err := reopened.GetMessage(receiver, want.id)
			if err != nil {
				_ = reopened.Close()
				t.Fatalf("cycle %d: acknowledged message %s (%q) missing after SIGKILL: %v",
					cycle, want.id, want.body, err)
			}
			if got.Body != want.body {
				_ = reopened.Close()
				t.Fatalf("cycle %d: message %s body corrupted: want=%q got=%q",
					cycle, want.id, want.body, got.Body)
			}
		}

		for _, mcpID := range allMcpIDs {
			rec, err := reopened.LoadMcpSession(mcpID)
			if err != nil || rec == nil {
				_ = reopened.Close()
				t.Fatalf("cycle %d: acknowledged mcp session %q missing after SIGKILL: rec=%v err=%v",
					cycle, mcpID, rec, err)
			}
		}

		// Verify post-crash writes continue cleanly with strictly monotonic next_message_id.
		stateBefore := reopened.State()
		if stateBefore.NextMessageID <= maxCommittedID {
			_ = reopened.Close()
			t.Fatalf("cycle %d: NextMessageID (%d) <= maxCommittedID (%d)",
				cycle, stateBefore.NextMessageID, maxCommittedID)
		}
		postNow, _ := core.NewTimestampMs(2_000_000 + int64(cycle)*100)
		postSent, err := reopened.SendMessage(core.SendMessageInput{
			FromSession: sender,
			ToSession:   receiver,
			Body:        fmt.Sprintf("parent-post-crash-%d", cycle),
			Now:         postNow,
		})
		if err != nil {
			_ = reopened.Close()
			t.Fatalf("cycle %d: parent post-crash SendMessage failed: %v", cycle, err)
		}
		if postSent.Message.ID.Int64() < stateBefore.NextMessageID {
			_ = reopened.Close()
			t.Fatalf("cycle %d: non-monotonic post-crash id %d < %d",
				cycle, postSent.Message.ID.Int64(), stateBefore.NextMessageID)
		}
		allCommitted = append(allCommitted, committedMsg{id: postSent.Message.ID, body: postSent.Message.Body})

		// Verify Compact succeeds cleanly on the post-crash database.
		if err := reopened.Compact(0); err != nil {
			_ = reopened.Close()
			t.Fatalf("cycle %d: Compact after SIGKILL failed: %v", cycle, err)
		}
		if err := reopened.Close(); err != nil {
			t.Fatalf("cycle %d: Close after verification failed: %v", cycle, err)
		}
	}

	t.Logf("verified 100%% durability across %d SIGKILL crash cycles (%d messages, %d mcp sessions)",
		crashCycles, len(allCommitted), len(allMcpIDs))
}
