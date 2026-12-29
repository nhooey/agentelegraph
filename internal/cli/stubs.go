package cli

import (
	"fmt"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/client"
)

func newLaunchCmd() *cobra.Command {
	var (
		brokerArgs      BrokerEndpointArgs
		binPath         string
		name            string
		mode            string
		promptName      bool
		noPromptName    bool
		noAgentelegraph bool
		checkBroker     bool
		healthzTimeout  uint64
		dryRun          bool
	)
	cmd := &cobra.Command{
		Use:   "launch <harness> [-- extra-args...]",
		Short: "Launch a supported AI CLI pre-named and registered with agentelegraph",
		Args:  cobra.MinimumNArgs(1),
		RunE: func(_ *cobra.Command, _ []string) error {
			return fmt.Errorf("launch subcommand is implemented in Plan 18 leaf 06/02")
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&binPath, "bin", "", "Explicit path to the target executable to exec")
	cmd.Flags().StringVar(&name, "name", "", "Session name / conversation title to register under")
	cmd.Flags().StringVar(&name, "session-title", "", "Alias for --name")
	cmd.Flags().StringVar(&mode, "mode", "", "Registration mode (listen, on-demand, send-only)")
	cmd.Flags().BoolVar(&promptName, "prompt-name", false, "Always prompt on /dev/tty for a session name")
	cmd.Flags().BoolVar(&noPromptName, "no-prompt-name", false, "Never prompt for a session name")
	cmd.MarkFlagsMutuallyExclusive("prompt-name", "no-prompt-name")
	cmd.Flags().BoolVar(&noAgentelegraph, "no-agentelegraph", false, "Bypass agentelegraph completely and exec harness directly")
	cmd.Flags().BoolVar(&noAgentelegraph, "no-register", false, "Alias for --no-agentelegraph")
	cmd.Flags().BoolVar(&checkBroker, "check-broker", false, "Probe /healthz before launching and fail fast if unhealthy")
	cmd.Flags().BoolVar(&checkBroker, "require-broker", false, "Alias for --check-broker")
	_ = cmd.Flags().MarkHidden("require-broker")
	cmd.Flags().Uint64Var(&healthzTimeout, "healthz-timeout-ms", client.DefaultLaunchHealthzTimeoutMs, "Timeout in ms for --check-broker /healthz probe")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "Print the resolved command without executing it")
	return cmd
}

func newMCPProxyCmd() *cobra.Command {
	var (
		brokerArgs       BrokerURLArgs
		reconnectTimeout uint64
	)
	cmd := &cobra.Command{
		Use:   "mcp-proxy",
		Short: "Run a stdio-to-Streamable-HTTP MCP reconnect proxy shielding listeners across broker restarts",
		Args:  cobra.NoArgs,
		RunE: func(_ *cobra.Command, _ []string) error {
			return fmt.Errorf("mcp-proxy subcommand is implemented in Plan 18 leaf 06/02")
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().Uint64Var(&reconnectTimeout, "reconnect-timeout-seconds", 0, "Maximum seconds to wait for broker /healthz recovery")
	return cmd
}

func newSessionTitleCmd() *cobra.Command {
	var (
		setTitle    string
		ensureTitle string
		jsonOut     bool
	)
	cmd := &cobra.Command{
		Use:   "session-title",
		Short: "Read or update the current Antigravity conversation title via local ConversationService",
		Args:  cobra.NoArgs,
		RunE: func(_ *cobra.Command, _ []string) error {
			return fmt.Errorf("session-title subcommand is implemented in Plan 18 leaf 06/02")
		},
	}
	cmd.Flags().StringVar(&setTitle, "set", "", "Unconditionally set the conversation title to <NAME>")
	cmd.Flags().StringVar(&ensureTitle, "ensure", "", "Set the conversation title to <DEFAULT> only if currently unset")
	cmd.MarkFlagsMutuallyExclusive("set", "ensure")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output structured JSON")
	return cmd
}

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
		RunE: func(_ *cobra.Command, _ []string) error {
			return fmt.Errorf("push-bridge subcommand is implemented in Plan 18 leaf 06/02")
		},
	}
	cmd.Flags().StringVar(&harnessName, "harness", "antigravity-app", "Target harness adapter for the push bridge")
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&stateDir, "state-dir", "", "Override directory containing Antigravity conversation state cache files")
	cmd.Flags().Uint64Var(&pollIntervalMs, "poll-interval-ms", 1000, "Poll interval in milliseconds between broker inbox checks")
	cmd.Flags().Uint64Var(&agentapiMs, "agentapi-timeout-ms", 10000, "Bounded timeout in milliseconds for each agentapi send-message invocation")
	cmd.Flags().BoolVar(&once, "once", false, "Run a single discovery and delivery cycle and then exit")
	return cmd
}
