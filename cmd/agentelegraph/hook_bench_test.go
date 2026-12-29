package main

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"
)

func buildHookBenchBinary(t testing.TB) string {
	t.Helper()
	goBin, err := exec.LookPath("go")
	if err != nil {
		goBin = filepath.Join(runtime.GOROOT(), "bin", "go")
	}
	binPath := filepath.Join(t.TempDir(), "agentelegraph-go")
	buildArgs := []string{"build", "-trimpath", "-ldflags=-s -w"}
	if info, statErr := os.Stat(filepath.Join("..", "..", "vendor")); statErr == nil && info.IsDir() {
		buildArgs = append(buildArgs, "-mod=vendor")
	}
	buildArgs = append(buildArgs, "-o", binPath, ".")
	buildCmd := exec.Command(goBin, buildArgs...)
	buildCmd.Env = append(buildCmd.Environ(), "CGO_ENABLED=0")
	if out, err := buildCmd.CombinedOutput(); err != nil {
		t.Fatalf("go build failed: %v\n%s", err, string(out))
	}
	return binPath
}

func TestHookColdStartLatency(t *testing.T) {
	binPath := buildHookBenchBinary(t)

	const runs = 50
	budget := 50 * time.Millisecond
	if os.Getenv("AGENTELEGRAPH_STRICT_HOOK_BUDGET") == "1" {
		budget = 10 * time.Millisecond
	}

	cases := []struct {
		name  string
		args  []string
		stdin string
	}{
		{
			name:  "claude-pre-register",
			args:  []string{"hook", "claude-pre-register"},
			stdin: `{"tool_name":"Bash","tool_input":{"command":"echo hi"}}`,
		},
		{
			name:  "antigravity-pre-register",
			args:  []string{"hook", "antigravity-pre-register"},
			stdin: `{"tool_name":"read_file","tool_input":{"Path":"/tmp/a"}}`,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			// Single warmup execution to fault binary pages into OS cache.
			warm := exec.Command(binPath, tc.args...)
			warm.Stdin = strings.NewReader(tc.stdin)
			if out, err := warm.CombinedOutput(); err != nil {
				t.Fatalf("warmup %s failed: %v\n%s", tc.name, err, string(out))
			}

			durations := make([]time.Duration, 0, runs)
			for range runs {
				cmd := exec.Command(binPath, tc.args...)
				cmd.Stdin = strings.NewReader(tc.stdin)
				var stdout, stderr bytes.Buffer
				cmd.Stdout = &stdout
				cmd.Stderr = &stderr
				start := time.Now()
				err := cmd.Run()
				elapsed := time.Since(start)
				if err != nil {
					t.Fatalf("run %s failed: %v\nstderr=%s", tc.name, err, stderr.String())
				}
				durations = append(durations, elapsed)
			}

			slices.Sort(durations)
			p50 := durations[runs/2]
			p95 := durations[(runs*95)/100]
			t.Logf("%s cold-start (%d runs): p50=%v p95=%v min=%v max=%v", tc.name, runs, p50, p95, durations[0], durations[runs-1])
			if p95 >= budget {
				t.Errorf("%s cold-start p95=%v exceeded %v budget (p50=%v, max=%v)", tc.name, p95, budget, p50, durations[runs-1])
			}
		})
	}
}
