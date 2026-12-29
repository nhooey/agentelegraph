package main

import (
	"bytes"
	"encoding/json"
	"testing"

	"github.com/nhooey/agentelegraph/internal/workarounds"
)

func runCLI(args ...string) (string, int, error) {
	var stdout, stderr bytes.Buffer
	exitCode := 0
	cmd := newRootCmd(&stdout, &stderr, &exitCode)
	cmd.SetArgs(args)
	err := cmd.Execute()
	return stdout.String(), exitCode, err
}

func TestDryRunJSONParityWithShellCheckContract(t *testing.T) {
	stdout, code, err := runCLI("--dry-run", "--json")
	if err != nil || code != 0 {
		t.Fatalf("dry-run failed: code=%d err=%v", code, err)
	}
	var report workarounds.DryRunReport
	if err := json.Unmarshal([]byte(stdout), &report); err != nil {
		t.Fatalf("unmarshal dry-run JSON: %v\n%s", err, stdout)
	}
	if !report.DryRun || report.ExitCode != 0 || len(report.PlannedProbes) != 9 {
		t.Fatalf("unexpected dry-run report: %+v", report)
	}

	for _, probe := range workarounds.AllProbes {
		out, c, runErr := runCLI("--check", string(probe), "--dry-run", "--json")
		if runErr != nil || c != 0 {
			t.Fatalf("--check %s failed: code=%d err=%v", probe, c, runErr)
		}
		var single workarounds.DryRunReport
		if err := json.Unmarshal([]byte(out), &single); err != nil {
			t.Fatalf("unmarshal single probe %s: %v", probe, err)
		}
		if len(single.PlannedProbes) != 1 || single.PlannedProbes[0].Name != string(probe) {
			t.Fatalf("probe %s mismatch: %+v", probe, single.PlannedProbes)
		}
	}
}

func TestListFilterAndInconclusiveExitCode(t *testing.T) {
	stdout, code, err := runCLI("--list", "--json")
	if err != nil || code != 0 {
		t.Fatalf("--list failed: code=%d err=%v", code, err)
	}
	var specs []workarounds.ProbeSpec
	if err := json.Unmarshal([]byte(stdout), &specs); err != nil {
		t.Fatalf("unmarshal --list JSON: %v", err)
	}
	if len(specs) != 9 {
		t.Fatalf("expected 9 specs, got %d", len(specs))
	}

	// Missing agy binary returns exit code 2 (inconclusive).
	incOut, incCode, incErr := runCLI("--agy-bin", "/nonexistent/agy-does-not-exist", "--json")
	if incErr != nil || incCode != 2 {
		t.Fatalf("expected inconclusive exit code 2, got code=%d err=%v", incCode, incErr)
	}
	var final workarounds.FinalReport
	if err := json.Unmarshal([]byte(incOut), &final); err != nil {
		t.Fatalf("unmarshal inconclusive JSON: %v", err)
	}
	if final.Status != workarounds.StatusInconclusive || final.ExitCode != 2 {
		t.Fatalf("unexpected inconclusive report: %+v", final)
	}

	// Invalid --filter returns exit code 2.
	_, badCode, _ := runCLI("--filter", "does-not-exist")
	if badCode != 2 {
		t.Fatalf("expected exit code 2 for invalid --filter, got %d", badCode)
	}
}
