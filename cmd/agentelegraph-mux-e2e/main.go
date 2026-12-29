// Command agentelegraph-mux-e2e is the declarative multiplexer integration test
// driver for agentelegraph.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"
	"time"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/nhooey/agentelegraph/internal/muxe2e"
)

type commonFlags struct {
	backend        string
	scenario       string
	agents         string
	runID          string
	timeoutSeconds string
	checkpoints    string
	transport      string
	workflows      string
	brokerBin      string
	stateDir       string
	keepTemp       bool
	dryRun         bool
	jsonOutput     bool
}

func bindCommonFlags(fs *pflag.FlagSet, f *commonFlags) {
	fs.StringVar(&f.backend, "backend", "tmux", "Multiplexer backend adapter (default: tmux)")
	fs.StringVar(&f.scenario, "scenario", "mock", "Test peer scenario: mock or live (default: mock)")
	fs.StringVar(&f.agents, "agents", "", "Comma-separated peer list (mock default: peer-alpha,peer-beta; live default: agy,claude,codex,opencode)")
	fs.StringVar(&f.runID, "run-id", "", "Unique descriptive run identifier (default: run-YYYYMMDD-HHMMSS-pid<pid>)")
	fs.StringVar(&f.timeoutSeconds, "timeout-seconds", "", "Bounded wait timeout in seconds (mock default: 45; live default: 120)")
	fs.StringVar(&f.checkpoints, "checkpoints", "", "Strictly increasing soak durations (e.g. 50ms,100ms or 10s,1m30s,5m,2h)")
	fs.StringVar(&f.transport, "transport", "stdio-proxy", "MCP transport mode for harness plugins: stdio-proxy or direct-http")
	fs.StringVar(&f.workflows, "workflows", "", "Comma-separated verification workflows: core, sync-reply, restart, continue, all (default: core)")
	fs.StringVar(&f.brokerBin, "broker-bin", "", "Path to agentelegraph binary (default: resolve agentelegraph on PATH)")
	fs.StringVar(&f.stateDir, "state-dir", "", "Parent directory for agentelegraph-e2e-<run-id> workspace (default: $TMPDIR or /tmp)")
	fs.BoolVar(&f.keepTemp, "keep-temp", false, "Preserve run workspace, broker store, and logs on teardown")
	fs.BoolVar(&f.dryRun, "dry-run", false, "Preview planned operations without mutating state")
	fs.BoolVar(&f.jsonOutput, "json", false, "Emit machine-readable JSON on stdout (diagnostics go to stderr)")
}

func resolveConfig(cmdKind muxe2e.CommandKind, f *commonFlags, stdout, stderr io.Writer) (*muxe2e.RunConfig, error) {
	backend, err := muxe2e.ParseBackend(f.backend)
	if err != nil {
		return nil, err
	}
	scenario, err := muxe2e.ParseScenario(f.scenario)
	if err != nil {
		return nil, err
	}
	transport, err := muxe2e.ParseTransport(f.transport)
	if err != nil {
		return nil, err
	}

	agentsRaw := f.agents
	if agentsRaw == "" {
		if scenario == muxe2e.ScenarioLive {
			agentsRaw = "agy,claude,codex,opencode"
		} else {
			agentsRaw = "peer-alpha,peer-beta"
		}
	}
	peers, err := muxe2e.ParsePeersSpec(agentsRaw, scenario)
	if err != nil {
		return nil, err
	}

	var timeoutSecs uint64
	if f.timeoutSeconds != "" {
		timeoutSecs, err = muxe2e.ParsePositiveTimeout(f.timeoutSeconds)
		if err != nil {
			return nil, err
		}
	} else if scenario == muxe2e.ScenarioLive {
		timeoutSecs = 120
	} else {
		timeoutSecs = 45
	}

	runID := f.runID
	if runID != "" {
		if err := muxe2e.ValidateRunID(runID); err != nil {
			return nil, err
		}
	} else {
		runID = muxe2e.GenerateDefaultRunID()
	}

	checkpoints, err := muxe2e.ParseCheckpoints(f.checkpoints)
	if err != nil {
		return nil, err
	}

	workflows := muxe2e.CoreOnlyWorkflows()
	if f.workflows != "" {
		workflows, err = muxe2e.ParseWorkflows(f.workflows)
		if err != nil {
			return nil, err
		}
	}

	stateDir := f.stateDir
	if stateDir == "" {
		stateDir = muxe2e.DefaultStateDir()
	}
	runDir := filepath.Join(muxe2e.CanonicalizeMissing(stateDir), "agentelegraph-e2e-"+runID)

	return &muxe2e.RunConfig{
		Command:        cmdKind,
		Backend:        backend,
		Scenario:       scenario,
		Transport:      transport,
		Workflows:      workflows,
		RunID:          runID,
		TimeoutSeconds: timeoutSecs,
		Checkpoints:    checkpoints,
		CheckpointsRaw: f.checkpoints,
		Peers:          peers,
		BrokerBinOpt:   f.brokerBin,
		RunDir:         runDir,
		KeepTemp:       f.keepTemp,
		DryRun:         f.dryRun,
		JSON:           f.jsonOutput,
		Stdout:         stdout,
		Stderr:         stderr,
	}, nil
}

func runPublicCommand(ctx context.Context, cfg *muxe2e.RunConfig) (int, error) {
	brokerBin, err := muxe2e.ResolveBrokerBinOptional(cfg.BrokerBinOpt)
	if err != nil {
		return muxe2e.ExitCodeOf(err), err
	}
	desired := muxe2e.ComputeDesiredSpec(cfg, brokerBin)

	switch cfg.Command {
	case muxe2e.CmdPlan:
		obs := muxe2e.ObserveState(ctx, cfg, desired)
		plan := muxe2e.BuildPlan(desired, obs)
		return emitPlan(cfg, plan)

	case muxe2e.CmdObserve:
		obs := muxe2e.ObserveState(ctx, cfg, desired)
		if cfg.JSON {
			s, err := muxe2e.ToPrettyJSON(obs)
			if err != nil {
				return muxe2e.ExitFail, err
			}
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		} else {
			_, _ = fmt.Fprint(cfg.Stdout, muxe2e.RenderObserveHuman(obs))
		}
		return muxe2e.ExitOK, nil

	case muxe2e.CmdApply:
		if _, err := muxe2e.RequireBrokerBinReady(brokerBin); err != nil {
			return muxe2e.ExitCodeOf(err), err
		}
		if cfg.DryRun {
			obs := muxe2e.ObserveState(ctx, cfg, desired)
			return emitPlan(cfg, muxe2e.BuildPlan(desired, obs))
		}
		report, code, err := muxe2e.ExecuteApply(ctx, cfg, brokerBin)
		if err != nil {
			return code, err
		}
		if cfg.JSON {
			s, err := muxe2e.ToPrettyJSON(report)
			if err != nil {
				return muxe2e.ExitFail, err
			}
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		} else {
			_, _ = fmt.Fprintf(cfg.Stdout, "Apply completed: run-id=%s converged=%v transport=%s total_apply_ms=%d\n",
				cfg.RunID, report.Converged, report.Transport, report.TotalApplyMs)
		}
		return code, nil

	case muxe2e.CmdVerify:
		return muxe2e.RunVerifyWithCheckpoints(ctx, cfg, desired)

	case muxe2e.CmdTeardown:
		if cfg.DryRun {
			var portPtr *uint16
			if p, ok := muxe2e.ReadBrokerPort(cfg.RunDir); ok {
				portPtr = &p
			}
			if cfg.JSON {
				s, err := muxe2e.ToPrettyJSON(map[string]any{
					"dry_run":                   true,
					"run_id":                    cfg.RunID,
					"backend":                   cfg.Backend,
					"would_cancel_waiters_port": portPtr,
					"would_stop_pids_in":        filepath.Join(cfg.RunDir, "pids"),
					"would_teardown_mux":        true,
					"would_remove_run_dir":      !cfg.KeepTemp,
				})
				if err != nil {
					return muxe2e.ExitFail, err
				}
				_, _ = fmt.Fprintln(cfg.Stdout, s)
			} else {
				_, _ = fmt.Fprintf(cfg.Stdout, "Teardown dry-run: run_id=%s backend=%s run_dir=%s keep_temp=%v\n",
					cfg.RunID, cfg.Backend, cfg.RunDir, cfg.KeepTemp)
			}
			return muxe2e.ExitOK, nil
		}
		report, err := muxe2e.ExecuteTeardown(ctx, cfg)
		if err != nil {
			return muxe2e.ExitCodeOf(err), err
		}
		if cfg.JSON {
			s, err := muxe2e.ToPrettyJSON(report)
			if err != nil {
				return muxe2e.ExitFail, err
			}
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		} else {
			_, _ = fmt.Fprintf(cfg.Stdout, "Teardown complete: run-id=%s backend=%s removed_run_dir=%v\n",
				cfg.RunID, cfg.Backend, report.RunDirRemoved)
		}
		return muxe2e.ExitOK, nil

	case muxe2e.CmdRun:
		if cfg.DryRun {
			obs := muxe2e.ObserveState(ctx, cfg, desired)
			return emitPlan(cfg, muxe2e.BuildPlan(desired, obs))
		}
		runCtx, stopSignals := signal.NotifyContext(ctx, os.Interrupt, syscall.SIGTERM)
		defer stopSignals()

		if len(cfg.Checkpoints) > 0 {
			if !cfg.JSON {
				obs := muxe2e.ObserveState(runCtx, cfg, desired)
				_, _ = fmt.Fprint(cfg.Stdout, muxe2e.RenderPlanHuman(muxe2e.BuildPlan(desired, obs), cfg.CheckpointsRaw))
			}
			_, rc, applyErr := muxe2e.ExecuteApply(runCtx, cfg, brokerBin)
			if applyErr != nil {
				_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", applyErr)
			}
			if rc == muxe2e.ExitOK {
				vrc, verr := muxe2e.RunVerifyWithCheckpoints(runCtx, cfg, desired)
				if verr != nil {
					_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", verr)
				}
				rc = vrc
			} else if cfg.JSON {
				muxe2e.EmitSoakSummary(cfg, false, 0, len(cfg.Checkpoints)+1, 0, rc)
			}
			_, _ = muxe2e.ExecuteTeardown(context.Background(), cfg)
			return rc, nil
		}

		runStarted := time.Now()
		obs := muxe2e.ObserveState(runCtx, cfg, desired)
		plan := muxe2e.BuildPlan(desired, obs)
		if !cfg.JSON {
			_, _ = fmt.Fprint(cfg.Stdout, muxe2e.RenderPlanHuman(plan, cfg.CheckpointsRaw))
		}
		applyReport, rc, applyErr := muxe2e.ExecuteApply(runCtx, cfg, brokerBin)
		if applyErr != nil {
			_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", applyErr)
		}
		var verifyReport *muxe2e.VerifyPassReport
		if rc == muxe2e.ExitOK {
			vr, verr := muxe2e.VerifyCheckpointPass(runCtx, cfg, desired, "0s", 0, 0, 0)
			if verr != nil {
				_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", verr)
				rc = muxe2e.ExitCodeOf(verr)
			} else {
				verifyReport = &vr
			}
		}
		tdReport, _ := muxe2e.ExecuteTeardown(context.Background(), cfg)
		totalRunMs := uint64(time.Since(runStarted).Milliseconds())
		if cfg.JSON {
			enc := json.NewEncoder(cfg.Stdout)
			enc.SetIndent("", "  ")
			_ = enc.Encode(map[string]any{
				"ok":           rc == muxe2e.ExitOK,
				"exit_code":    rc,
				"run_id":       cfg.RunID,
				"backend":      cfg.Backend,
				"scenario":     cfg.Scenario,
				"transport":    cfg.Transport,
				"workflows":    cfg.Workflows.Kinds(),
				"total_run_ms": totalRunMs,
				"plan":         plan,
				"apply":        applyReport,
				"verify":       verifyReport,
				"teardown":     tdReport,
			})
		}
		return rc, nil
	default:
		return muxe2e.ExitUsage, muxe2e.UsageErr("unknown command %q", cfg.Command)
	}
}

func emitPlan(cfg *muxe2e.RunConfig, plan muxe2e.ReconcilePlan) (int, error) {
	if cfg.JSON {
		s, err := muxe2e.ToPrettyJSON(plan)
		if err != nil {
			return muxe2e.ExitFail, err
		}
		_, _ = fmt.Fprintln(cfg.Stdout, s)
	} else {
		_, _ = fmt.Fprint(cfg.Stdout, muxe2e.RenderPlanHuman(plan, cfg.CheckpointsRaw))
	}
	return muxe2e.ExitOK, nil
}

func newRootCmd(stdout, stderr io.Writer, exitCode *int) *cobra.Command {
	rootFlags := &commonFlags{}
	root := &cobra.Command{
		Use:   "agentelegraph-mux-e2e",
		Short: "Declarative multiplexer integration test driver for agentelegraph",
		Long: `Declarative multiplexer integration test driver for agentelegraph.

EXIT CODES:
  0  Pass / converged / help printed
  1  Assertion or runtime failure
  2  CLI usage or argument validation error
  3  Bounded wait timeout exceeded`,
		SilenceUsage:  true,
		SilenceErrors: true,
		RunE: func(cmd *cobra.Command, _ []string) error {
			cfg, err := resolveConfig(muxe2e.CmdRun, rootFlags, stdout, stderr)
			if err != nil {
				*exitCode = muxe2e.ExitCodeOf(err)
				return err
			}
			code, err := runPublicCommand(cmd.Context(), cfg)
			*exitCode = code
			return err
		},
	}
	bindCommonFlags(root.Flags(), rootFlags)
	root.SetOut(stdout)
	root.SetErr(stderr)

	addPublicSub := func(use, short string, aliases []string, kind muxe2e.CommandKind) {
		f := &commonFlags{}
		sub := &cobra.Command{
			Use:           use,
			Aliases:       aliases,
			Short:         short,
			SilenceUsage:  true,
			SilenceErrors: true,
			RunE: func(cmd *cobra.Command, _ []string) error {
				cfg, err := resolveConfig(kind, f, stdout, stderr)
				if err != nil {
					*exitCode = muxe2e.ExitCodeOf(err)
					return err
				}
				code, err := runPublicCommand(cmd.Context(), cfg)
				*exitCode = code
				return err
			},
		}
		bindCommonFlags(sub.Flags(), f)
		root.AddCommand(sub)
	}

	addPublicSub("run", "Execute plan -> apply -> verify with automatic teardown", nil, muxe2e.CmdRun)
	addPublicSub("plan", "Print declarative reconciliation plan without mutating state", nil, muxe2e.CmdPlan)
	addPublicSub("observe", "Read fresh observed state without mutating state", []string{"status"}, muxe2e.CmdObserve)
	addPublicSub("apply", "Idempotently converge workspace, mux panes, broker, and peers", nil, muxe2e.CmdApply)
	addPublicSub("verify", "Verify MCP tools, sessions, round-trip delivery, and PTY output", nil, muxe2e.CmdVerify)
	addPublicSub("teardown", "Stop run-owned processes, mux target, and temp workspace", []string{"clean"}, muxe2e.CmdTeardown)

	// Hidden `_role-launch` subcommand.
	var rlArgs muxe2e.RoleLaunchArgs
	roleLaunchCmd := &cobra.Command{
		Use:    "_role-launch",
		Hidden: true,
		RunE: func(_ *cobra.Command, args []string) error {
			rlArgs.Command = args
			*exitCode = muxe2e.RunRoleLaunch(rlArgs)
			return nil
		},
	}
	roleLaunchCmd.Flags().StringVar(&rlArgs.PIDFile, "pid-file", "", "PID file path")
	roleLaunchCmd.Flags().StringVar(&rlArgs.WorkDir, "work-dir", "", "Working directory")
	roleLaunchCmd.Flags().StringArrayVar(&rlArgs.Envs, "env", nil, "KEY=VALUE environment overrides")
	root.AddCommand(roleLaunchCmd)

	// Hidden `_mock-peer` subcommand.
	var mpArgs muxe2e.MockPeerArgs
	var mpTransport string
	mockPeerCmd := &cobra.Command{
		Use:    "_mock-peer",
		Hidden: true,
		RunE: func(_ *cobra.Command, _ []string) error {
			t, err := muxe2e.ParseTransport(mpTransport)
			if err != nil {
				*exitCode = muxe2e.ExitUsage
				return err
			}
			mpArgs.Transport = t
			*exitCode = muxe2e.RunInteractivePeer(mpArgs, os.Stdin, stdout)
			return nil
		},
	}
	mockPeerCmd.Flags().StringVar(&mpArgs.RunID, "run-id", "", "Run ID")
	mockPeerCmd.Flags().StringVar(&mpArgs.Role, "role", "", "Peer role")
	mockPeerCmd.Flags().StringVar(&mpArgs.SessionID, "session-id", "", "Session ID")
	mockPeerCmd.Flags().StringVar(&mpArgs.Vendor, "vendor", "mock", "Vendor label")
	mockPeerCmd.Flags().StringVar(&mpArgs.Workspace, "workspace", "", "Workspace path")
	mockPeerCmd.Flags().StringVar(&mpArgs.MCPURL, "mcp-url", "", "Broker MCP URL")
	mockPeerCmd.Flags().StringVar(&mpTransport, "transport", "direct-http", "MCP transport")
	mockPeerCmd.Flags().StringVar(&mpArgs.BrokerBin, "broker-bin", "", "Broker binary path")
	mockPeerCmd.Flags().StringVar(&mpArgs.StateFile, "state-file", "", "Mock state file path")
	mockPeerCmd.Flags().BoolVar(&mpArgs.Resume, "resume", false, "Resume from state file")
	root.AddCommand(mockPeerCmd)

	return root
}

func main() {
	exitCode := muxe2e.ExitOK
	cmd := newRootCmd(os.Stdout, os.Stderr, &exitCode)
	if err := cmd.Execute(); err != nil {
		if exitCode == muxe2e.ExitOK {
			exitCode = muxe2e.ExitUsage
		}
		_, _ = fmt.Fprintf(os.Stderr, "error: %v\n", err)
	}
	os.Exit(exitCode)
}
