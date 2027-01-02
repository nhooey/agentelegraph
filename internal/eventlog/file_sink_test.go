package eventlog_test

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

func readAllFileSinkLines(t *testing.T, activePath string) [][]byte {
	t.Helper()
	dir := filepath.Dir(activePath)
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("ReadDir(%q): %v", dir, err)
	}
	var paths []string
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".ndjson") {
			continue
		}
		paths = append(paths, filepath.Join(dir, e.Name()))
	}
	slices.Sort(paths)

	var all [][]byte
	for _, p := range paths {
		raw, err := os.ReadFile(p)
		if err != nil {
			t.Fatalf("ReadFile(%q): %v", p, err)
		}
		all = append(all, readNDJSONLines(t, bytes.NewBuffer(raw))...)
	}
	return all
}

func TestFileSinkPermissionsTighteningRotationAndRetention(t *testing.T) {
	t.Run("creates_0700_parent_dirs_and_0600_log_file", func(t *testing.T) {
		root := t.TempDir()
		nestedDir := filepath.Join(root, "level1", "level2")
		logPath := filepath.Join(nestedDir, "events.ndjson")

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:      logPath,
			SyncWrite: true,
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		t.Cleanup(func() { _ = sink.Close(context.Background()) })

		for _, dir := range []string{filepath.Join(root, "level1"), nestedDir} {
			info, err := os.Stat(dir)
			if err != nil {
				t.Fatalf("stat %q: %v", dir, err)
			}
			if got := info.Mode().Perm(); got != 0o700 {
				t.Errorf("dir %q perm = %04o, want 0700", dir, got)
			}
		}

		fileInfo, err := os.Stat(logPath)
		if err != nil {
			t.Fatalf("stat %q: %v", logPath, err)
		}
		if got := fileInfo.Mode().Perm(); got != 0o600 {
			t.Errorf("file %q perm = %04o, want 0600", logPath, got)
		}
	})

	t.Run("tightens_loose_preexisting_file_mode_to_0600", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		if err := os.WriteFile(logPath, nil, 0o644); err != nil {
			t.Fatalf("WriteFile: %v", err)
		}
		if err := os.Chmod(logPath, 0o644); err != nil {
			t.Fatalf("Chmod 0644: %v", err)
		}

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{Path: logPath})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		t.Cleanup(func() { _ = sink.Close(context.Background()) })

		info, err := os.Stat(logPath)
		if err != nil {
			t.Fatalf("stat %q: %v", logPath, err)
		}
		if got := info.Mode().Perm(); got != 0o600 {
			t.Fatalf("pre-existing file perm after open = %04o, want 0600", got)
		}
	})

	t.Run("preserves_0600_across_rotations_and_enforces_max_backups", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		now := time.Date(2026, 4, 1, 10, 0, 0, 0, time.UTC)

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logPath,
			MaxSizeBytes: 350, // Forces rotation after every 1-2 NDJSON lines.
			MaxBackups:   2,
			SyncWrite:    true,
			Now: func() time.Time {
				now = now.Add(time.Second)
				return now
			},
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}

		builder := eventlog.NewBuilder(eventlog.BuilderOptions{
			NodeID: "node-rot",
			Now:    func() time.Time { return now },
		})

		for i := range 8 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("sess-%d", i),
				SessionEpoch: uint64(i + 1),
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited(%d): %v", i, err)
			}
			if err := sink.Write(context.Background(), env); err != nil {
				t.Fatalf("Write(%d): %v", i, err)
			}
		}
		if err := sink.Close(context.Background()); err != nil {
			t.Fatalf("Close: %v", err)
		}

		entries, err := os.ReadDir(dir)
		if err != nil {
			t.Fatalf("ReadDir: %v", err)
		}
		var backups []string
		var activeFound bool
		for _, entry := range entries {
			info, err := entry.Info()
			if err != nil {
				t.Fatalf("entry.Info: %v", err)
			}
			if got := info.Mode().Perm(); got != 0o600 {
				t.Errorf("file %q perm = %04o, want 0600", entry.Name(), got)
			}
			if entry.Name() == "events.ndjson" {
				activeFound = true
			} else {
				backups = append(backups, entry.Name())
			}
		}
		if !activeFound {
			t.Fatalf("active events.ndjson missing after rotation")
		}
		if len(backups) != 2 {
			t.Fatalf("expected 2 retained backups (max_backups=2), got %d: %v", len(backups), backups)
		}
	})

	t.Run("enforces_max_backups_zero_and_max_age_pruning", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		curTime := time.Date(2026, 4, 10, 12, 0, 0, 0, time.UTC)

		// Pre-create an expired backup file older than MaxAge (24h).
		staleBackup := filepath.Join(dir, "events.20260401T000000.000000000Z.000001.ndjson")
		if err := os.WriteFile(staleBackup, []byte("{}\n"), 0o600); err != nil {
			t.Fatalf("create stale backup: %v", err)
		}
		staleTime := curTime.Add(-48 * time.Hour)
		if err := os.Chtimes(staleBackup, staleTime, staleTime); err != nil {
			t.Fatalf("Chtimes stale backup: %v", err)
		}

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logPath,
			MaxSizeBytes: 250,
			MaxBackups:   5,
			MaxAge:       24 * time.Hour,
			Now:          func() time.Time { return curTime },
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		builder := eventlog.NewBuilder(eventlog.BuilderOptions{NodeID: "node-age"})
		for i := range 3 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("age-%d", i),
				SessionEpoch: 1,
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited: %v", err)
			}
			if err := sink.Write(context.Background(), env); err != nil {
				t.Fatalf("Write: %v", err)
			}
		}
		_ = sink.Close(context.Background())

		if _, err := os.Stat(staleBackup); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected expired backup %q to be pruned, stat err = %v", staleBackup, err)
		}

		// Verify max_backups=0 keeps no backup files.
		dirZero := t.TempDir()
		logZero := filepath.Join(dirZero, "events.ndjson")
		sinkZero, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logZero,
			MaxSizeBytes: 250,
			MaxBackups:   0,
		})
		if err != nil {
			t.Fatalf("NewFileSink(max_backups=0): %v", err)
		}
		for i := range 4 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("zero-%d", i),
				SessionEpoch: 1,
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited: %v", err)
			}
			if err := sinkZero.Write(context.Background(), env); err != nil {
				t.Fatalf("Write: %v", err)
			}
		}
		_ = sinkZero.Close(context.Background())

		entries, err := os.ReadDir(dirZero)
		if err != nil {
			t.Fatalf("ReadDir(dirZero): %v", err)
		}
		if len(entries) != 1 || entries[0].Name() != "events.ndjson" {
			t.Fatalf("expected only active events.ndjson with max_backups=0, got %d entries", len(entries))
		}
	})
}
