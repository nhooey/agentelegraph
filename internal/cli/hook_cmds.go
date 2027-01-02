package cli

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"os"
	"strconv"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

func readAllStdin(r io.Reader) (string, error) {
	raw, err := io.ReadAll(r)
	if err != nil {
		return "", fmt.Errorf("hook error: failed to read stdin: %w", err)
	}
	return string(raw), nil
}

// tryFastHookDispatch handles latency-critical `agentelegraph hook <subcommand>` invocations
// without constructing the full 19-subcommand Cobra/pflag tree. Help flags fall through to Cobra.
func tryFastHookDispatch(args []string) (bool, error) {
	if len(args) != 2 || args[0] != "hook" {
		return false, nil
	}
	switch args[1] {
	case "claude-pre-register":
		return true, runClaudePreRegister(os.Stdin, os.Stdout)
	case "antigravity-pre-register":
		return true, runAntigravityPreRegister(os.Stdin, os.Stdout)
	case "antigravity-post-invocation":
		return true, runAntigravityPostInvocation(os.Stdin, os.Stdout)
	case "antigravity-post-register":
		return true, runAntigravityPostRegister(os.Stdin, os.Stdout)
	case "grok-pre-tool-use":
		return true, runGrokPreToolUse(os.Stdin, os.Stdout)
	case "grok-post-tool-use":
		return true, runGrokPostToolUse(os.Stdin)
	case "codex-pre-tool-use":
		return true, runCodexPreToolUse(os.Stdin, os.Stdout)
	case "codex-post-tool-use":
		return true, runCodexPostToolUse(os.Stdin)
	default:
		return false, nil
	}
}

func runCodexPreToolUse(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		return writeJSONLine(out, hooks.AllowDecision().ToCodexPreToolUseJSON())
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	env := hooks.CodexHookEnv{
		LaunchMode:  client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:  client.ReadNonEmptyEnv(client.EnvLaunchName),
		StateDir:    client.DefaultHarnessStateDir(harness.HarnessCodex),
		MuxMetadata: hooks.CollectMuxPaneMetadataFromEnv(),
	}
	dec, err := hooks.EvaluateCodexPreToolUse(input, env)
	if err != nil {
		return fmt.Errorf("hook error: %w", err)
	}
	if payload := dec.ToHookJSON(harness.HarnessCodex); payload != nil {
		return writeJSONLine(out, payload)
	}
	return nil
}

func runCodexPostToolUse(in io.Reader) error {
	if hooks.IsHooksDisabledFromEnv() {
		return nil
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	env := hooks.CodexHookEnv{
		LaunchMode:  client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:  client.ReadNonEmptyEnv(client.EnvLaunchName),
		StateDir:    client.DefaultHarnessStateDir(harness.HarnessCodex),
		MuxMetadata: hooks.CollectMuxPaneMetadataFromEnv(),
	}
	if outcome := hooks.EvaluateCodexPostToolUse(input, env); outcome != nil {
		hooks.SyncMuxTitleFromEnv(outcome.RegisteredSessionID)
	}
	return nil
}

func runGrokPreToolUse(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		return nil
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	env := hooks.GrokHookEnv{
		LaunchMode:   client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:   client.ReadNonEmptyEnv(client.EnvLaunchName),
		StateDir:     client.DefaultHarnessStateDir(harness.HarnessGrok),
		MuxMetadata:  hooks.CollectMuxPaneMetadataFromEnv(),
		GrokHome:     hooks.DefaultGrokHome(),
		EnvSessionID: client.ReadNonEmptyEnv(harness.EnvGrokSessionID),
	}
	dec, err := hooks.EvaluateGrokPreToolUse(input, env)
	if err != nil {
		return fmt.Errorf("hook error: %w", err)
	}
	if payload := dec.ToHookJSON(harness.HarnessGrok); payload != nil {
		return writeJSONLine(out, payload)
	}
	return nil
}

func runGrokPostToolUse(in io.Reader) error {
	if hooks.IsHooksDisabledFromEnv() {
		return nil
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	env := hooks.GrokHookEnv{
		LaunchMode:   client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:   client.ReadNonEmptyEnv(client.EnvLaunchName),
		StateDir:     client.DefaultHarnessStateDir(harness.HarnessGrok),
		MuxMetadata:  hooks.CollectMuxPaneMetadataFromEnv(),
		GrokHome:     hooks.DefaultGrokHome(),
		EnvSessionID: client.ReadNonEmptyEnv(harness.EnvGrokSessionID),
	}
	if outcome := hooks.EvaluateGrokPostToolUse(input, env); outcome != nil {
		hooks.SyncMuxTitleFromEnv(outcome.RegisteredSessionID)
	}
	return nil
}

func runClaudePreRegister(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		return nil
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	env := hooks.ClaudeHookEnv{
		LaunchMode:  client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:  client.ReadNonEmptyEnv(client.EnvLaunchName),
		SecretsDir:  client.DefaultHarnessStateDir(harness.HarnessClaudeCode),
		MuxMetadata: hooks.CollectMuxPaneMetadataFromEnv(),
	}
	dec, err := hooks.EvaluateClaudePreRegister(input, env)
	if err != nil {
		return fmt.Errorf("hook error: %w", err)
	}
	if payload := dec.ToPreToolUseJSON(); payload != nil {
		return writeJSONLine(out, payload)
	}
	return nil
}

func runAntigravityPreRegister(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		return writeJSONLine(out, hooks.AllowDecision().ToAntigravityPreToolUseJSON())
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	stdinConvID := hooks.ExtractPayloadConversationID(input)
	convEnv, _ := hooks.ConversationServiceEnvFromEnv(stdinConvID)
	stateDir := client.DefaultAntigravityStateDir()
	envConvID := client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID)
	cwd, _ := os.Getwd()
	hookCtx := hooks.AntigravityPreRegisterContext{
		Workspace:      cwd,
		LaunchMode:     client.ReadNonEmptyEnv(client.EnvLaunchMode),
		ConversationID: envConvID,
		Metadata:       hooks.CollectMuxPaneMetadataFromEnv(),
	}
	outcome, err := hooks.EvaluateAntigravityPreRegister(context.Background(), input, convEnv, stateDir, envConvID, hookCtx, hooks.NowUnixMs())
	if err != nil {
		return fmt.Errorf("hook error: %w", err)
	}
	if outcome.ResolvedTitle != "" {
		hooks.SyncMuxTitleFromEnv(outcome.ResolvedTitle)
	}
	return writeJSONLine(out, outcome.Decision.ToAntigravityPreToolUseJSON())
}

func runAntigravityPostRegister(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		_, err := fmt.Fprintln(out, "{}")
		return err
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	cwd, _ := os.Getwd()
	outcome := hooks.EvaluateAntigravityPostRegister(
		input,
		client.DefaultAntigravityStateDir(),
		client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		client.ResolveSurfaceKeyFromEnv(),
		cwd,
		hooks.NowUnixMs(),
	)
	if outcome != nil {
		hooks.SyncMuxTitleFromEnv(outcome.RegisteredSessionID)
		return writeJSONLine(out, outcome.HookOutput)
	}
	_, err = fmt.Fprintln(out, "{}")
	return err
}

func runAntigravityPostInvocation(in io.Reader, out io.Writer) error {
	if hooks.IsHooksDisabledFromEnv() {
		_, err := fmt.Fprintln(out, "{}")
		return err
	}
	input, err := readAllStdin(in)
	if err != nil {
		return err
	}
	agyVersion, _ := workarounds.DetectAgyVersionFromEnv()
	payload := hooks.HandleAntigravityPostInvocation(
		input,
		client.DefaultAntigravityStateDir(),
		client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		agyVersion,
	)
	return writeJSONLine(out, payload)
}

func writeJSONLine(w io.Writer, val any) error {
	encoded, err := json.Marshal(val)
	if err != nil {
		return err
	}
	_, err = fmt.Fprintln(w, string(encoded))
	return err
}

func newHookCmd() *cobra.Command {
	hookCmd := &cobra.Command{
		Use:   "hook",
		Short: "Run a client PreToolUse / session-name parity hook",
		RunE: func(cmd *cobra.Command, args []string) error {
			if len(args) > 0 {
				return fmt.Errorf("unknown hook subcommand %q", args[0])
			}
			return cmd.Help()
		},
	}

	hookCmd.AddCommand(
		newHookClaudeSessionStartCmd(),
		newHookClaudePromptSubmitCmd(),
		newHookClaudePreRegisterCmd(),
		newHookClaudePostRegisterCmd(),
		newHookClaudePostWaitCmd(),
		newHookAgySessionStartCmd(),
		newHookAgyPromptSubmitCmd(),
		newHookAgyPreRegisterCmd(),
		newHookAgyPostRegisterCmd(),
		newHookAgyPostInvocationCmd(),
		newHookAgyStopCmd(),
		newHookCodexCheckSessionCmd(),
		newHookCodexSessionStartCmd(),
		newHookCodexPromptSubmitCmd(),
		newHookCodexPreToolUseCmd(),
		newHookCodexPostToolUseCmd(),
		newHookGrokSessionStartCmd(),
		newHookGrokPromptSubmitCmd(),
		newHookGrokPreToolUseCmd(),
		newHookGrokPostToolUseCmd(),
	)
	return hookCmd
}

func newHookClaudeSessionStartCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "claude-session-start",
		Short: "Emit resolved session context on Claude Code SessionStart",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.ClaudeHookEnvFromEnv()
			outcome := hooks.HandleClaudeSessionStart(cmd.Context(), input, env)
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			if outcome.HookOutput != nil {
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			return nil
		},
	}
}

func newHookClaudePromptSubmitCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "claude-prompt-submit",
		Short: "Record `/agentelegraph register` start timestamp on Claude Code UserPromptSubmit",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.ClaudeHookEnvFromEnv()
			outcome := hooks.HandleClaudePromptSubmit(cmd.Context(), input, hooks.DefaultRegisterTimingDir(), env, hooks.NowUnixMs())
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			if outcome.HookOutput != nil {
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			return nil
		},
	}
}

func newHookClaudePreRegisterCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "claude-pre-register",
		Short: "Enforce Claude Code session custom-title parity and auto-populate missing register inputs",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.ClaudeHookEnv{
				LaunchMode:  client.ReadNonEmptyEnv(client.EnvLaunchMode),
				LaunchName:  client.ReadNonEmptyEnv(client.EnvLaunchName),
				SecretsDir:  client.DefaultHarnessStateDir(harness.HarnessClaudeCode),
				MuxMetadata: hooks.CollectMuxPaneMetadataFromEnv(),
			}
			dec, err := hooks.EvaluateClaudePreRegister(input, env)
			if err != nil {
				return fmt.Errorf("hook error: %w", err)
			}
			if out := dec.ToPreToolUseJSON(); out != nil {
				return writeJSONLine(cmd.OutOrStdout(), out)
			}
			return nil
		},
	}
}

func newHookClaudePostToolCmd(use, short string, mode hooks.ClaudePostToolMode) *cobra.Command {
	return &cobra.Command{
		Use:   use,
		Short: short,
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			var env hooks.ClaudeHookEnv
			if mode == hooks.ClaudePostToolRegister {
				env = hooks.ClaudeHookEnv{
					LaunchMode:  client.ReadNonEmptyEnv(client.EnvLaunchMode),
					LaunchName:  client.ReadNonEmptyEnv(client.EnvLaunchName),
					SecretsDir:  client.DefaultHarnessStateDir(harness.HarnessClaudeCode),
					MuxMetadata: hooks.CollectMuxPaneMetadataFromEnv(),
				}
			}
			fmtCfg := hooks.EffectiveDisplayFormat()
			outcome := hooks.EvaluateClaudePostToolUse(input, mode, env, &fmtCfg)
			if outcome == nil {
				return nil
			}
			if outcome.RegisteredSessionID != "" {
				hooks.SyncMuxTitleFromEnv(outcome.RegisteredSessionID)
			}
			if outcome.HookOutput != nil {
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			return nil
		},
	}
}

func newHookClaudePostRegisterCmd() *cobra.Command {
	return newHookClaudePostToolCmd(
		"claude-post-register",
		"Cache session_secret and surface reconnect unread counts after Claude Code register",
		hooks.ClaudePostToolRegister,
	)
}

func newHookClaudePostWaitCmd() *cobra.Command {
	return newHookClaudePostToolCmd(
		"claude-post-wait-for-message",
		"Display inbound wait_for_message results via Claude Code PostToolUse systemMessage",
		hooks.ClaudePostToolDisplay,
	)
}

func newHookAgySessionStartCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-session-start",
		Short: "Sync multiplexer tab title and pre-set Antigravity conversation title on SessionStart",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				_, err := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return err
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.AntigravitySessionStartEnvFromEnv()
			outcome := hooks.HandleAntigravitySessionStart(cmd.Context(), input, env, hooks.NowUnixMs())
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
		},
	}
}

func newHookAgyPromptSubmitCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-prompt-submit",
		Short: "Record `/agentelegraph register` start timestamp on Antigravity PreInvocation",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				_, err := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return err
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.AntigravityPromptSubmitEnvFromEnv()
			outcome := hooks.HandleAntigravityPromptSubmit(cmd.Context(), input, env, hooks.NowUnixMs())
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
		},
	}
}

func newHookAgyPreRegisterCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-pre-register",
		Short: "Enforce Antigravity conversation title parity and inject cached session_secret",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return writeJSONLine(cmd.OutOrStdout(), hooks.AllowDecision().ToAntigravityPreToolUseJSON())
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			stdinConvID := hooks.ExtractPayloadConversationID(input)
			convEnv, _ := hooks.ConversationServiceEnvFromEnv(stdinConvID)
			stateDir := client.DefaultAntigravityStateDir()
			envConvID := client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID)
			cwd, _ := os.Getwd()
			hookCtx := hooks.AntigravityPreRegisterContext{
				Workspace:      cwd,
				LaunchMode:     client.ReadNonEmptyEnv(client.EnvLaunchMode),
				ConversationID: envConvID,
				Metadata:       hooks.CollectMuxPaneMetadataFromEnv(),
			}
			outcome, err := hooks.EvaluateAntigravityPreRegister(cmd.Context(), input, convEnv, stateDir, envConvID, hookCtx, hooks.NowUnixMs())
			if err != nil {
				return fmt.Errorf("hook error: %w", err)
			}
			if outcome.ResolvedTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.ResolvedTitle)
			}
			return writeJSONLine(cmd.OutOrStdout(), outcome.Decision.ToAntigravityPreToolUseJSON())
		},
	}
}

func newHookAgyPostRegisterCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-post-register",
		Short: "Cache session_id and session_secret after Antigravity register",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				_, err := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return err
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			cwd, _ := os.Getwd()
			outcome := hooks.EvaluateAntigravityPostRegister(
				input,
				client.DefaultAntigravityStateDir(),
				client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
				client.ResolveSurfaceKeyFromEnv(),
				cwd,
				hooks.NowUnixMs(),
			)
			if outcome != nil {
				hooks.SyncMuxTitleFromEnv(outcome.RegisteredSessionID)
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			_, err = fmt.Fprintln(cmd.OutOrStdout(), "{}")
			return err
		},
	}
}

func newHookAgyPostInvocationCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-post-invocation",
		Short: "Drain queued broker Markdown cards on Antigravity PostInvocation",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				_, err := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return err
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			agyVersion, _ := workarounds.DetectAgyVersionFromEnv()
			out := hooks.HandleAntigravityPostInvocation(
				input,
				client.DefaultAntigravityStateDir(),
				client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
				agyVersion,
			)
			return writeJSONLine(cmd.OutOrStdout(), out)
		},
	}
}

func newHookAgyStopCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "antigravity-stop",
		Short: "Opt-in guarded Antigravity Stop hook checking whether a listen-mode session needs to re-park",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				_, err := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return err
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			effective, err := config.LoadFromEnvironment(nil, config.FlagOverrides{})
			if err != nil || !effective.Config.Hooks.AntigravityStopRepark {
				_, wErr := fmt.Fprintln(cmd.OutOrStdout(), "{}")
				return wErr
			}
			cwd, _ := os.Getwd()
			baseURL := "http://" + net.JoinHostPort(effective.Config.Server.Host, strconv.Itoa(int(effective.Config.Server.Port)))
			out := hooks.HandleAntigravityStop(cmd.Context(), input, hooks.AntigravityStopContext{
				Enabled:           true,
				StateDir:          client.DefaultAntigravityStateDir(),
				EnvConversationID: client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
				SurfaceKey:        client.ResolveSurfaceKeyFromEnv(),
				Cwd:               cwd,
				LaunchName:        client.ReadNonEmptyEnv(client.EnvLaunchName),
				BrokerClient:      client.FromBaseURL(baseURL, hooks.StopHookBrokerTimeout),
			})
			return writeJSONLine(cmd.OutOrStdout(), out)
		},
	}
}

func newHookCodexCheckSessionCmd() *cobra.Command {
	var (
		rollout   string
		sessionID string
	)
	cmd := &cobra.Command{
		Use:   "codex-check-session",
		Short: "Verify a Codex rollout JSONL file's title matches session_id",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			dec := hooks.CheckCodexRolloutFile(rollout, sessionID)
			if dec.Kind == hooks.DecisionDeny {
				return fmt.Errorf("%s", dec.Reason)
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&rollout, "rollout", "", "Path to the Codex rollout JSONL file")
	cmd.Flags().StringVar(&sessionID, "session-id", "", "Requested session_id to verify")
	_ = cmd.MarkFlagRequired("rollout")
	_ = cmd.MarkFlagRequired("session-id")
	return cmd
}

func newHookCodexSessionStartCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "codex-session-start",
		Short: "Pre-register session over loopback HTTP and emit session context on Codex SessionStart",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.CodexHookEnvFromEnv()
			outcome := hooks.HandleCodexSessionStart(cmd.Context(), input, env)
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			if outcome.HookOutput != nil {
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			return nil
		},
	}
}

func newHookCodexPromptSubmitCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "codex-prompt-submit",
		Short: "Pre-register `/agentelegraph register` prompt and record timing on Codex UserPromptSubmit",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.CodexHookEnvFromEnv()
			outcome := hooks.HandleCodexPromptSubmit(cmd.Context(), input, hooks.DefaultRegisterTimingDir(), env, hooks.NowUnixMs())
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			if outcome.HookOutput != nil {
				return writeJSONLine(cmd.OutOrStdout(), outcome.HookOutput)
			}
			return nil
		},
	}
}

func newHookCodexPreToolUseCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "codex-pre-tool-use",
		Short: "Enforce Codex rollout title parity and patch missing MCP tool inputs",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runCodexPreToolUse(cmd.InOrStdin(), cmd.OutOrStdout())
		},
	}
}

func newHookCodexPostToolUseCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "codex-post-tool-use",
		Short: "Cache session_secret to 0o600 Codex credentials after register or wait",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runCodexPostToolUse(cmd.InOrStdin())
		},
	}
}

func newHookGrokSessionStartCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "grok-session-start",
		Short: "Pre-register session over loopback HTTP and sync mux title on Grok SessionStart",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.GrokHookEnvFromEnv()
			outcome := hooks.HandleGrokSessionStart(cmd.Context(), input, env)
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			return nil
		},
	}
}

func newHookGrokPromptSubmitCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "grok-prompt-submit",
		Short: "Pre-register `/agentelegraph register` prompt on Grok UserPromptSubmit",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if hooks.IsHooksDisabledFromEnv() {
				return nil
			}
			input, err := readAllStdin(cmd.InOrStdin())
			if err != nil {
				return err
			}
			env := hooks.GrokHookEnvFromEnv()
			outcome := hooks.HandleGrokPromptSubmit(cmd.Context(), input, hooks.DefaultRegisterTimingDir(), env, hooks.NowUnixMs())
			if outcome.MuxTitle != "" {
				hooks.SyncMuxTitleFromEnv(outcome.MuxTitle)
			}
			return nil
		},
	}
}

func newHookGrokPreToolUseCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "grok-pre-tool-use",
		Short: "Enforce Grok summary.json title parity and patch missing MCP tool inputs",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runGrokPreToolUse(cmd.InOrStdin(), cmd.OutOrStdout())
		},
	}
}

func newHookGrokPostToolUseCmd() *cobra.Command {
	return &cobra.Command{
		Use:   "grok-post-tool-use",
		Short: "Cache session_secret to 0o600 Grok credentials after register or wait",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			return runGrokPostToolUse(cmd.InOrStdin())
		},
	}
}
