package cli

import (
	"context"
	"fmt"
	"os/signal"
	"syscall"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/proxy"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

func newMCPProxyCmd() *cobra.Command {
	var (
		brokerArgs       BrokerURLArgs
		reconnectTimeout uint64
	)
	cmd := &cobra.Command{
		Use:   "mcp-proxy",
		Short: "Run a stdio-to-Streamable-HTTP MCP reconnect proxy shielding listeners across broker restarts",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			overrides := brokerArgs.ToFlagOverrides()
			if cmd.Flags().Changed("reconnect-timeout-seconds") {
				v := reconnectTimeout
				overrides.ReconnectTimeoutSeconds = &v
			}
			effective, err := config.LoadFromEnvironment(brokerArgs.ConfigPathPtr(), overrides)
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}

			endpoint := proxy.EndpointFromHostPort(
				effective.Config.Server.Host,
				effective.Config.Server.Port,
				effective.Config.Server.MCPPath,
			)
			retryPolicy := proxy.RetryPolicyFromConfig(effective.Config.Proxy)
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			agyVersion, _ := workarounds.DetectAgyVersionFromEnv()
			rtCfg := proxy.RuntimeConfigFromStartup(fmtCfg, agyVersion)

			parentCtx := cmd.Context()
			if parentCtx == nil {
				parentCtx = context.Background()
			}
			ctx, stop := signal.NotifyContext(parentCtx, syscall.SIGINT, syscall.SIGTERM)
			defer stop()

			return proxy.RunStdioProxy(ctx, endpoint, retryPolicy, rtCfg)
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().Uint64Var(&reconnectTimeout, "reconnect-timeout-seconds", 0, "Maximum seconds to wait for broker /healthz recovery")
	return cmd
}
