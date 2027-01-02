package cli

import (
	"context"
	"fmt"
	"math"
	"net"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/pushbridge"
)

func newPushBridgeCmd() *cobra.Command {
	var (
		harnessName    string
		brokerArgs     BrokerURLArgs
		stateDir       string
		pollIntervalMs uint64
		agentapiMs     uint64
		once           bool
	)
	cmd := &cobra.Command{
		Use:   "push-bridge",
		Short: "Run an opt-in sidecar bridge forwarding inbound broker messages to a desktop harness",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			normalizedHarness := strings.ToLower(strings.TrimSpace(harnessName))
			if normalizedHarness != pushbridge.HarnessAntigravityApp {
				return fmt.Errorf("unsupported push-bridge harness %q (supported: %s)", harnessName, pushbridge.HarnessAntigravityApp)
			}

			effective, err := config.LoadFromEnvironment(brokerArgs.ConfigPathPtr(), brokerArgs.ToFlagOverrides())
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			baseURL := "http://" + net.JoinHostPort(effective.Config.Server.Host, strconv.Itoa(int(effective.Config.Server.Port)))

			resolvedStateDir := strings.TrimSpace(stateDir)
			if resolvedStateDir == "" {
				resolvedStateDir = hooks.DefaultAntigravityStateDir()
			}

			cfg := pushbridge.Config{
				Harness:           pushbridge.HarnessAntigravityApp,
				BaseURL:           baseURL,
				StateDir:          resolvedStateDir,
				BridgeHostRuntime: pushbridge.DetectAntigravityHostRuntimeFromEnv(),
				BridgeAppDataDir:  client.ReadNonEmptyEnv(hooks.EnvAntigravityAppDataDir),
				Display:           broker.DisplayFormatFromConfig(effective.Config.Display),
				PollInterval:      durationFromMs(pollIntervalMs),
				AgentAPITimeout:   durationFromMs(agentapiMs),
				Once:              once,
			}

			parentCtx := cmd.Context()
			if parentCtx == nil {
				parentCtx = context.Background()
			}
			ctx, stop := signal.NotifyContext(parentCtx, syscall.SIGINT, syscall.SIGTERM)
			defer stop()

			if err := pushbridge.Run(ctx, cfg, pushbridge.SystemAgentAPIRunner{}, cmd.ErrOrStderr()); err != nil {
				return &ExitError{Code: 1, Err: err}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&harnessName, "harness", pushbridge.HarnessAntigravityApp, "Target harness adapter for the push bridge")
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&stateDir, "state-dir", "", "Override directory containing Antigravity conversation state cache files")
	cmd.Flags().Uint64Var(&pollIntervalMs, "poll-interval-ms", uint64(pushbridge.DefaultPollInterval/time.Millisecond), "Poll interval in milliseconds between broker inbox checks")
	cmd.Flags().Uint64Var(&agentapiMs, "agentapi-timeout-ms", uint64(pushbridge.DefaultAgentAPITimeout/time.Millisecond), "Bounded timeout in milliseconds for each agentapi send-message invocation")
	cmd.Flags().BoolVar(&once, "once", false, "Run a single discovery and delivery cycle and then exit")
	return cmd
}

func durationFromMs(ms uint64) time.Duration {
	const maxMs = uint64(math.MaxInt64 / int64(time.Millisecond))
	if ms > maxMs {
		return time.Duration(math.MaxInt64)
	}
	return time.Duration(ms) * time.Millisecond
}

type wireSessionRow struct {
	SessionID string
}

func queryBrokerSessions(ctx context.Context, baseURL string, timeout time.Duration, sessionID string) ([]wireSessionRow, error) {
	q := query.Query{View: query.QueryViewSessions}
	if sid := strings.TrimSpace(sessionID); sid != "" {
		q.Sessions = &query.SessionSelector{SessionID: &sid}
	}
	resp, err := client.FromBaseURL(baseURL, timeout).Query(ctx, q)
	if err != nil {
		return nil, err
	}
	if !resp.IsSuccess() {
		return nil, fmt.Errorf("POST /query HTTP %d", resp.StatusCode)
	}
	if resp.Data.Data.View != query.QueryViewSessions {
		return nil, nil
	}
	rows := make([]wireSessionRow, 0, len(resp.Data.Data.Sessions))
	for _, s := range resp.Data.Data.Sessions {
		rows = append(rows, wireSessionRow{SessionID: s.SessionID.String()})
	}
	return rows, nil
}
