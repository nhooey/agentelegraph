// Command agentelegraph-live-test runs an end-to-end ring-relay integration test
// using Nix-packaged claude, agy, codex, grok, and opencode CLIs against a local
// agentelegraph broker.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"strings"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

type liveTestConfig struct {
	agents         []harness.Harness
	timeoutSeconds uint64
	brokerBin      string
	keepTemp       bool
	jsonOutput     bool
	testContinue   bool
}

func parseAgentsFlag(raw string) ([]harness.Harness, error) {
	parts := strings.Split(raw, ",")
	out := make([]harness.Harness, 0, len(parts))
	for _, p := range parts {
		trimmed := strings.TrimSpace(p)
		if trimmed == "" {
			continue
		}
		h, ok := harness.Parse(trimmed)
		if !ok {
			return nil, fmt.Errorf("invalid agent %q (expected: claude, agy, codex, grok, opencode)", trimmed)
		}
		out = append(out, h)
	}
	if len(out) < 2 {
		return nil, fmt.Errorf("--agents must specify at least 2 agents to form a relay ring")
	}
	return out, nil
}

func newRootCmd(stdout, stderr io.Writer, runFn func(context.Context, *liveTestConfig, io.Writer) (BenchmarkReport, error)) *cobra.Command {
	var agentsRaw string
	cfg := &liveTestConfig{}

	cmd := &cobra.Command{
		Use:           "agentelegraph-live-test",
		Short:         "End-to-end ring-relay integration test using Nix-packaged claude, agy, codex, and opencode CLIs",
		SilenceUsage:  true,
		SilenceErrors: true,
		RunE: func(cmd *cobra.Command, _ []string) error {
			agents, err := parseAgentsFlag(agentsRaw)
			if err != nil {
				return err
			}
			cfg.agents = agents
			logOut := stdout
			if cfg.jsonOutput {
				logOut = stderr
			}
			report, err := runFn(cmd.Context(), cfg, logOut)
			if err != nil {
				return err
			}
			if cfg.jsonOutput {
				enc := json.NewEncoder(stdout)
				enc.SetIndent("", "  ")
				return enc.Encode(report)
			}
			_, _ = fmt.Fprintln(stdout)
			_, _ = fmt.Fprint(stdout, FormatBenchmarkTables(report))
			_, _ = fmt.Fprintln(stdout)
			_, _ = fmt.Fprintln(stdout, "PASS: all agents registered, relayed messages over MCP, and persisted delivered hops in the broker.")
			return nil
		},
	}

	flags := cmd.Flags()
	flags.StringVar(&agentsRaw, "agents", "claude,agy,codex,opencode", "Agents to include in the relay ring (comma-separated, in hop order)")
	flags.Uint64Var(&cfg.timeoutSeconds, "timeout-seconds", 120, "Overall timeout in seconds for each phase (peer registration and ring completion)")
	flags.StringVar(&cfg.brokerBin, "broker-bin", "agentelegraph", "Path to the agentelegraph broker binary (defaults to agentelegraph on PATH)")
	flags.BoolVar(&cfg.keepTemp, "keep-temp", false, "Keep the temporary workspace, database, and per-agent logs on exit")
	flags.BoolVar(&cfg.jsonOutput, "json", false, "Emit machine-readable benchmark telemetry JSON on stdout (progress logs go to stderr)")
	flags.BoolVar(&cfg.testContinue, "test-continue", false, "Also benchmark resuming each supported harness (agy, claude, grok, opencode) via --continue")

	cmd.SetOut(stdout)
	cmd.SetErr(stderr)
	return cmd
}

func main() {
	cmd := newRootCmd(os.Stdout, os.Stderr, runTest)
	if err := cmd.Execute(); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "FAIL: %v\n", err)
		os.Exit(1)
	}
}
