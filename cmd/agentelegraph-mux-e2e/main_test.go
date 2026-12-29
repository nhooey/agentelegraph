package main

import (
	"bytes"
	"encoding/json"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/muxe2e"
)

func execMuxE2E(args ...string) (string, int, error) {
	var stdout, stderr bytes.Buffer
	exitCode := muxe2e.ExitOK
	cmd := newRootCmd(&stdout, &stderr, &exitCode)
	cmd.SetArgs(args)
	err := cmd.Execute()
	return stdout.String(), exitCode, err
}

func TestDryRunAndPlanJSONParityWithShellCheckContract(t *testing.T) {
	tmp := t.TempDir()

	// Contract 1: --help exits 0.
	helpOut, code, err := execMuxE2E("--help")
	if err != nil || code != 0 || !strings.Contains(helpOut, "agentelegraph-mux-e2e") {
		t.Fatalf("--help failed: code=%d err=%v", code, err)
	}

	// Contract 2: plan --backend tmux --scenario mock --run-id check-tmux --state-dir $TMPDIR --json
	// jq: .summary.total_ops == 8 and .backend == "tmux"
	mockOut, code, err := execMuxE2E("plan", "--backend", "tmux", "--scenario", "mock", "--run-id", "check-tmux", "--state-dir", tmp, "--json")
	if err != nil || code != 0 {
		t.Fatalf("plan mock failed: code=%d err=%v", code, err)
	}
	var mockPlan muxe2e.ReconcilePlan
	if err := json.Unmarshal([]byte(mockOut), &mockPlan); err != nil {
		t.Fatalf("unmarshal mock plan: %v\n%s", err, mockOut)
	}
	if mockPlan.Summary.TotalOps != 8 || mockPlan.Backend != muxe2e.BackendTmux || mockPlan.Scenario != muxe2e.ScenarioMock {
		t.Fatalf("unexpected mock plan: %+v", mockPlan)
	}

	// Contract 3: plan --backend tmux --scenario live --agents agy,claude --run-id check-tmux-live --state-dir $TMPDIR --json
	// jq: .summary.total_ops == 8 and .backend == "tmux" and .scenario == "live"
	liveOut, code, err := execMuxE2E("plan", "--backend", "tmux", "--scenario", "live", "--agents", "agy,claude", "--run-id", "check-tmux-live", "--state-dir", tmp, "--json")
	if err != nil || code != 0 {
		t.Fatalf("plan live failed: code=%d err=%v", code, err)
	}
	var livePlan muxe2e.ReconcilePlan
	if err := json.Unmarshal([]byte(liveOut), &livePlan); err != nil {
		t.Fatalf("unmarshal live plan: %v\n%s", err, liveOut)
	}
	if livePlan.Summary.TotalOps != 8 || livePlan.Backend != muxe2e.BackendTmux || livePlan.Scenario != muxe2e.ScenarioLive {
		t.Fatalf("unexpected live plan: %+v", livePlan)
	}

	// Contract 4: --dry-run --backend tmux --scenario mock --run-id check-dry --state-dir $TMPDIR
	dryOut, code, err := execMuxE2E("--dry-run", "--backend", "tmux", "--scenario", "mock", "--run-id", "check-dry", "--state-dir", tmp)
	if err != nil || code != 0 || !strings.Contains(dryOut, "Plan: agentelegraph-e2e") {
		t.Fatalf("--dry-run failed: code=%d err=%v out=%s", code, err, dryOut)
	}

	// Aliases: status (observe) and clean (teardown --dry-run).
	statusOut, code, err := execMuxE2E("status", "--run-id", "check-status", "--state-dir", tmp, "--json")
	if err != nil || code != 0 {
		t.Fatalf("status failed: code=%d err=%v", code, err)
	}
	var obs muxe2e.ObservedState
	if err := json.Unmarshal([]byte(statusOut), &obs); err != nil || obs.RunID != "check-status" {
		t.Fatalf("unexpected status JSON: err=%v obs=%+v", err, obs)
	}

	cleanOut, code, err := execMuxE2E("clean", "--dry-run", "--run-id", "check-clean", "--state-dir", tmp, "--json")
	if err != nil || code != 0 || !strings.Contains(cleanOut, `"dry_run": true`) {
		t.Fatalf("clean --dry-run failed: code=%d err=%v out=%s", code, err, cleanOut)
	}
}
