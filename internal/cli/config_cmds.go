package cli

import (
	"fmt"
	"net"
	"os"
	"runtime"
	"strconv"
	"strings"

	"github.com/spf13/cobra"
	"go.yaml.in/yaml/v3"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/setup"
)

func newConfigCmd() *cobra.Command {
	cmd := &cobra.Command{
		Use:   "config",
		Short: "Inspect shipped defaults, YAML schema, or effective merged configuration",
	}

	var showOverrides ServeOverrides
	showCmd := &cobra.Command{
		Use:   "show",
		Short: "Print effective merged YAML configuration",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			var cfgPath *string
			if strings.TrimSpace(showOverrides.Config) != "" {
				p := showOverrides.Config
				cfgPath = &p
			}
			effective, err := config.LoadFromEnvironment(cfgPath, showOverrides.ToFlagOverrides())
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			for _, w := range effective.Warnings {
				_, _ = fmt.Fprintf(cmd.ErrOrStderr(), "config warning: %s\n", w.String())
			}
			rendered, err := yaml.Marshal(effective.Config)
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			_, err = cmd.OutOrStdout().Write(rendered)
			return err
		},
	}
	showOverrides.AddFlags(showCmd.Flags())

	var checkOverrides ServeOverrides
	checkCmd := &cobra.Command{
		Use:   "check",
		Short: "Validate configuration and exit 0 on success or 2 on error",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			var cfgPath *string
			if strings.TrimSpace(checkOverrides.Config) != "" {
				p := checkOverrides.Config
				cfgPath = &p
			}
			effective, err := config.LoadFromEnvironment(cfgPath, checkOverrides.ToFlagOverrides())
			if err != nil {
				return &ExitError{Code: 2, Err: fmt.Errorf("config error: %w", err)}
			}
			for _, w := range effective.Warnings {
				_, _ = fmt.Fprintf(cmd.ErrOrStderr(), "config warning: %s\n", w.String())
			}
			return nil
		},
	}
	checkOverrides.AddFlags(checkCmd.Flags())

	printDefaultCmd := &cobra.Command{
		Use:   "print-default",
		Short: "Print the complete shipped defaults YAML verbatim",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			_, err := cmd.OutOrStdout().Write(agentelegraph.DefaultsYAML)
			return err
		},
	}

	schemaCmd := &cobra.Command{
		Use:   "schema",
		Short: "Print the JSON Schema (serialized as YAML) for editor autocomplete and validation",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			_, err := cmd.OutOrStdout().Write(agentelegraph.SchemaYAML)
			return err
		},
	}

	cmd.AddCommand(showCmd, checkCmd, printDefaultCmd, schemaCmd)
	return cmd
}

func newPreviewCmd() *cobra.Command {
	var (
		systemConfig string
		configPath   string
		format       string
	)
	cmd := &cobra.Command{
		Use:   "preview",
		Short: "Render a sample peer exchange using the effective `display` configuration",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			var mode display.PreviewMode
			switch strings.ToLower(strings.TrimSpace(format)) {
			case "", "auto":
				mode = display.PreviewModeAuto
			case "terminal":
				mode = display.PreviewModeTerminal
			case "markdown":
				mode = display.PreviewModeMarkdown
			default:
				return fmt.Errorf("invalid --format %q (expected auto, terminal, or markdown)", format)
			}

			var flags config.FlagOverrides
			if strings.TrimSpace(systemConfig) != "" {
				s := systemConfig
				flags.SystemConfig = &s
			}
			var cfgPtr *string
			if strings.TrimSpace(configPath) != "" {
				c := configPath
				cfgPtr = &c
			}
			effective, err := config.LoadFromEnvironment(cfgPtr, flags)
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			fmtCfg := broker.DisplayFormatFromConfig(effective.Config.Display)
			target := DetectCLIRenderTarget(mode)
			var cols *uint16
			if rawCols, ok := os.LookupEnv("COLUMNS"); ok {
				cols = display.ParseColumnsEnv(&rawCols)
			}
			ctx := display.CardRenderContext{Fmt: fmtCfg, Target: target, TerminalWidth: cols}
			thread := "Release check"
			age := "12s ago"
			regCard := display.RenderCard(display.BuildRegistrationCard("claude-main", core.RegisterModeListen, nil, fmtCfg), ctx)
			outCard := display.RenderCard(display.BuildOutboundConfirmationCard(fmtCfg.OutboundPrefix, "agy-worker", &thread, 41, fmtCfg), ctx)
			inCard := display.FormatMessageCard(display.MessageCard{
				Prefix:      fmtCfg.InboundPrefix,
				PeerSession: "agy-worker",
				ThreadID:    &thread,
				ID:          42,
				SentAge:     &age,
				Body:        "All tests green and ready to merge.",
			}, ctx)
			rendered := strings.Join([]string{regCard, outCard, inCard}, "\n\n")
			_, err = fmt.Fprintln(cmd.OutOrStdout(), rendered)
			return err
		},
	}
	cmd.Flags().StringVar(&systemConfig, "system-config", "", "Path to an optional system YAML config file")
	cmd.Flags().StringVar(&configPath, "config", "", "Path to a sparse user YAML config file")
	cmd.Flags().StringVar(&format, "format", "auto", "Output rendering target (auto, terminal, or markdown)")
	return cmd
}

func newSetupCmd() *cobra.Command {
	var (
		brokerArgs BrokerURLArgs
		dryRun     bool
		clientsRaw []string
		service    bool
		directHTTP bool
	)
	cmd := &cobra.Command{
		Use:   "setup",
		Short: "Install plugins, shared skill, and optional launchd plist for non-Nix setups",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			effective, err := config.LoadFromEnvironment(brokerArgs.ConfigPathPtr(), brokerArgs.ToFlagOverrides())
			if err != nil {
				return fmt.Errorf("config error: %w", err)
			}
			brokerURL := "http://" + net.JoinHostPort(effective.Config.Server.Host, strconv.Itoa(int(effective.Config.Server.Port))) + effective.Config.Server.MCPPath

			home := os.Getenv("HOME")
			if strings.TrimSpace(home) == "" {
				return fmt.Errorf("setup error: HOME is not set")
			}
			binPath, err := os.Executable()
			if err != nil {
				return fmt.Errorf("setup error: failed to resolve current executable: %w", err)
			}
			if setup.IsTemporaryBuildPath(binPath) {
				_, _ = fmt.Fprintf(cmd.ErrOrStderr(), "warning: current executable (%s) looks like a temporary target/debug/ build path; install a stable binary before running setup\n", binPath)
			}
			if service && runtime.GOOS != "darwin" {
				_, _ = fmt.Fprintln(cmd.ErrOrStderr(), "warning: --service generates a macOS launchd plist, which is not used on this OS")
			}

			xdgConfigHome := strings.TrimSpace(os.Getenv("XDG_CONFIG_HOME"))
			var selected []setup.ClientKind
			if cmd.Flags().Changed("clients") {
				for _, raw := range clientsRaw {
					parsed, err := setup.ParseSetupClient(raw)
					if err != nil {
						return err
					}
					selected = append(selected, parsed)
				}
			} else {
				selected = setup.DetectInstalledClients(os.Getenv("PATH"), home, xdgConfigHome)
			}

			transport := setup.MCPTransportStdioProxy
			if directHTTP {
				transport = setup.MCPTransportDirectHTTP
			}
			for _, notice := range setup.DirectHTTPFallbackNotices(selected, transport) {
				_, _ = fmt.Fprintln(cmd.ErrOrStderr(), notice)
			}

			files, err := setup.PlanSetupFromDisk(setup.SetupPlanInput{
				Clients:        selected,
				InstallService: service,
				HomeDir:        home,
				XDGConfigHome:  xdgConfigHome,
				BinPath:        binPath,
				BrokerURL:      brokerURL,
				ConfigPath:     brokerArgs.Config,
				Transport:      transport,
			})
			if err != nil {
				return fmt.Errorf("setup error: %w", err)
			}
			if len(files) == 0 {
				_, _ = fmt.Fprintf(cmd.OutOrStdout(), "No clients detected or selected; pass --clients %s or --service.\n",
					strings.Join(setup.SupportedClientCLINames(), ","))
				return nil
			}
			verb := "write"
			if dryRun {
				verb = "would write"
			}
			for _, f := range files {
				_, _ = fmt.Fprintf(cmd.OutOrStdout(), "%s: %s\n", verb, f.Path)
			}
			if err := setup.ApplyPlan(files, dryRun); err != nil {
				return fmt.Errorf("setup error: %w", err)
			}
			if service && !dryRun && runtime.GOOS == "darwin" {
				plistPath := setup.LaunchdPlistPath(home)
				_, _ = fmt.Fprintf(cmd.OutOrStdout(), "Next step: load the launchd agent with:\n  launchctl bootstrap gui/$(id -u) %s\n",
					setup.ShellQuote(plistPath))
			}
			return nil
		},
	}

	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "Preview planned writes without modifying disk")
	cmd.Flags().StringSliceVar(&clientsRaw, "clients", nil, "Clients to configure (agents-window,agy,claude,claude-desktop,codex,grok,opencode)")
	cmd.Flags().BoolVar(&service, "service", false, "Also write ~/Library/LaunchAgents/io.github.nhooey.agentelegraph.plist")
	cmd.Flags().BoolVar(&directHTTP, "direct-http", false, "Write direct Streamable HTTP URLs instead of stdio `agentelegraph mcp-proxy` commands")
	return cmd
}
