// Package cli implements the spf13/cobra command tree for `agentelegraph`,
// keeping all short-lived CLI and hook subcommands strictly isolated from
// daemon initialization (`internal/server.RunDaemon` is invoked only on `serve`).
package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/signal"
	"strings"
	"syscall"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/server"
)

// Version is the Go single-binary version string.
const Version = "0.3.0-go"

// ExitError wraps an error with a specific process exit code (for example exit 2 on `config check`).
type ExitError struct {
	Code int
	Err  error
}

func (e *ExitError) Error() string {
	if e.Err == nil {
		return ""
	}
	return e.Err.Error()
}

func (e *ExitError) Unwrap() error {
	return e.Err
}

// ExitCode extracts the process exit code from err (0 for nil, ExitError.Code, or 1).
func ExitCode(err error) int {
	if err == nil {
		return 0
	}
	var ee *ExitError
	if errors.As(err, &ee) {
		return ee.Code
	}
	return 1
}

// NewRootCmd constructs the complete `agentelegraph` Cobra command tree.
// Additional subcommands (such as Plan 19's `migrate-sqlite`) can be attached via extraCmds.
func NewRootCmd(extraCmds ...*cobra.Command) *cobra.Command {
	var rootOverrides ServeOverrides

	rootCmd := &cobra.Command{
		Use:           "agentelegraph",
		Short:         "Lightweight local Streamable HTTP MCP broker for peer-to-peer AI coding agent messaging",
		Version:       Version,
		SilenceUsage:  true,
		SilenceErrors: true,
		PersistentPreRunE: func(cmd *cobra.Command, _ []string) error {
			if cmd == cmd.Root() {
				return nil
			}
			if flags := rootOverrides.ProvidedFlags(); len(flags) > 0 {
				return fmt.Errorf(
					"top-level serve option(s) %s cannot be used before a subcommand; pass subcommand options after the subcommand name",
					strings.Join(flags, ", "),
				)
			}
			return nil
		},
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runServe(cmd.Context(), &rootOverrides)
		},
	}

	rootCmd.SetVersionTemplate("agentelegraph {{.Version}}\n")
	rootOverrides.AddFlags(rootCmd.PersistentFlags())
	// Match Rust clap's `-V` / `--version` shorthand.
	rootCmd.Flags().BoolP("version", "V", false, "Print version")

	rootCmd.AddCommand(
		newServeCmd(),
		newStatusCmd(),
		newActivityCmd(),
		newQueryCmd(),
		newUnreadCmd(),
		newSendCmd(),
		newWaitCmd(),
		newRevokeCmd(),
		newAckCmd(),
		newMessagesCmd(),
		newCancelWaiterCmd(),
		newConfigCmd(),
		newHookCmd(),
		newSetupCmd(),
		newLaunchCmd(),
		newMCPProxyCmd(),
		newPreviewCmd(),
		newSessionTitleCmd(),
		newPushBridgeCmd(),
	)
	for _, extra := range extraCmds {
		if extra != nil {
			rootCmd.AddCommand(extra)
		}
	}

	return rootCmd
}

func newServeCmd() *cobra.Command {
	var overrides ServeOverrides
	cmd := &cobra.Command{
		Use:   "serve",
		Short: "Run the local Streamable HTTP MCP broker (default when no subcommand is given)",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runServe(cmd.Context(), &overrides)
		},
	}
	overrides.AddFlags(cmd.Flags())
	return cmd
}

func runServe(parentCtx context.Context, overrides *ServeOverrides) error {
	var cfgPath *string
	if strings.TrimSpace(overrides.Config) != "" {
		p := overrides.Config
		cfgPath = &p
	}
	effective, err := config.LoadFromEnvironment(cfgPath, overrides.ToFlagOverrides())
	if err != nil {
		return fmt.Errorf("config error: %w", err)
	}
	for _, w := range effective.Warnings {
		fmt.Fprintf(os.Stderr, "config warning: %s\n", w.String())
	}

	if parentCtx == nil {
		parentCtx = context.Background()
	}
	ctx, stop := signal.NotifyContext(parentCtx, syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	return server.RunDaemonWithOptions(ctx, effective.Config, server.DaemonOptions{
		Version: Version,
	})
}

// Execute runs the root CLI command against os.Args and returns any error.
func Execute(extraCmds ...*cobra.Command) error {
	if handled, err := tryFastHookDispatch(os.Args[1:]); handled {
		return err
	}
	root := NewRootCmd(extraCmds...)
	return root.Execute()
}
