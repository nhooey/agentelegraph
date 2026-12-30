package cli

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/launch"
)

const exitSIGINT = 130

func newLaunchCmd() *cobra.Command {
	var (
		brokerArgs      BrokerEndpointArgs
		binPath         string
		name            string
		modeStr         string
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
		RunE: func(cmd *cobra.Command, args []string) error {
			h, ok := harness.Parse(args[0])
			if !ok {
				return fmt.Errorf("unsupported harness %q (supported: antigravity, claude-code, codex, grok, opencode)", args[0])
			}
			extraArgs := args[1:]

			var explicitMode *core.RegisterMode
			if strings.TrimSpace(modeStr) != "" {
				parsed, err := core.ParseRegisterMode(modeStr)
				if err != nil {
					return fmt.Errorf("invalid --mode %q: %w", modeStr, err)
				}
				explicitMode = &parsed
			}

			var promptOverride *config.PromptNamePolicy
			if promptName {
				p := config.PromptNameAlways
				promptOverride = &p
			} else if noPromptName {
				p := config.PromptNameNever
				promptOverride = &p
			}

			return runLaunch(cmd, launchRequest{
				harness:            h,
				broker:             &brokerArgs,
				binPath:            binPath,
				name:               name,
				mode:               explicitMode,
				promptNameOverride: promptOverride,
				noAgentelegraph:    noAgentelegraph,
				checkBroker:        checkBroker,
				healthzTimeoutMs:   healthzTimeout,
				dryRun:             dryRun,
				extraArgs:          extraArgs,
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().StringVar(&binPath, "bin", "", "Explicit path to the target executable to exec")
	cmd.Flags().StringVar(&name, "name", "", "Session name / conversation title to register under")
	cmd.Flags().StringVar(&name, "session-title", "", "Alias for --name")
	cmd.Flags().StringVar(&modeStr, "mode", "", "Registration mode (listen, on-demand, send-only)")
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

type launchRequest struct {
	harness            harness.Harness
	broker             *BrokerEndpointArgs
	binPath            string
	name               string
	mode               *core.RegisterMode
	promptNameOverride *config.PromptNamePolicy
	noAgentelegraph    bool
	checkBroker        bool
	healthzTimeoutMs   uint64
	dryRun             bool
	extraArgs          []string
}

func runLaunch(cmd *cobra.Command, req launchRequest) error {
	ctx := cmd.Context()
	if ctx == nil {
		ctx = context.Background()
	}

	envDisabled := launch.IsDisableEnvValue(os.Getenv(launch.EnvDisable))
	extraDisabled, _ := launch.ExtractNoAgentelegraphFromExtraArgs(req.extraArgs)
	if req.noAgentelegraph || envDisabled || extraDisabled {
		directSpec := launch.BuildDirectLaunchSpec(req.harness, req.extraArgs, req.binPath)
		return execDirectOrDryRun(cmd, directSpec, req.binPath, req.dryRun)
	}

	overrides := req.broker.ToFlagOverrides()
	if req.promptNameOverride != nil {
		overrides.PromptName = req.promptNameOverride
	}
	effective, err := config.LoadFromEnvironment(req.broker.ConfigPathPtr(), overrides)
	if err != nil {
		return fmt.Errorf("config error: %w", err)
	}

	ip, err := netip.ParseAddr(effective.Config.Server.Host)
	if err != nil {
		return fmt.Errorf("config error: invalid server.host %q: %w", effective.Config.Server.Host, err)
	}
	bindAddr := netip.AddrPortFrom(ip, effective.Config.Server.Port)

	if req.checkBroker {
		timeout := time.Duration(req.healthzTimeoutMs) * time.Millisecond
		bc := client.FromAddrPort(bindAddr, timeout)
		if _, err := bc.ProbeHealthz(ctx); err != nil {
			return &ExitError{
				Code: client.ExitBrokerUnavailable,
				Err:  fmt.Errorf("launch error: %w", err),
			}
		}
	}

	workspace, err := os.Getwd()
	if err != nil {
		return fmt.Errorf("launch error: failed to determine current directory: %w", err)
	}

	inheritedName := os.Getenv(launch.EnvLaunchName)
	effectiveMode := core.RegisterModeListen
	if req.mode != nil {
		effectiveMode = *req.mode
	} else if rawMode := strings.TrimSpace(os.Getenv(launch.EnvLaunchMode)); rawMode != "" {
		if parsed, err := core.ParseRegisterMode(rawMode); err == nil {
			effectiveMode = parsed
		}
	}

	inputs := launch.ResolveLaunchInputs(req.harness, req.name, inheritedName, workspace, req.extraArgs)
	if inputs.Harness == harness.HarnessAntigravity {
		if surfaceKey := hooks.ResolveSurfaceKeyFromEnv(); surfaceKey != nil {
			if stateDir := hooks.DefaultAntigravityStateDir(); stateDir != "" {
				if surf, ok := hooks.LoadSurfaceConversationState(stateDir, *surfaceKey, workspace); ok && surf != nil {
					inputs.FilteredExtraArgs = launch.RewriteAgyContinueArg(
						inputs.Harness,
						inputs.FilteredExtraArgs,
						surf.ConversationID,
					)
				}
			}
		}
	}

	ttyAvailable := launch.ShouldQueryBrokerForPrompt(
		effective.Config.Launch.PromptName,
		inputs.InitialName.NameSource,
		inputs.IsResuming,
		req.dryRun,
	) && launch.IsTTYAvailable()

	finalName, skipReg, err := resolveFinalLaunchName(
		ctx,
		inputs,
		effective.Config.Launch,
		bindAddr,
		time.Duration(req.healthzTimeoutMs)*time.Millisecond,
		req.dryRun,
		ttyAvailable,
		launch.PromptSessionNameOnTTY,
	)
	if err != nil {
		return err
	}
	if skipReg {
		directSpec := launch.BuildDirectLaunchSpec(req.harness, inputs.FilteredExtraArgs, req.binPath)
		return execDirectOrDryRun(cmd, directSpec, req.binPath, req.dryRun)
	}

	adapter, _ := harness.Lookup(req.harness)
	preRegisteredBeforeExec := false
	if !req.dryRun && effective.Config.Launch.HookPreRegister && adapter.SupportsLaunchPreRegister && finalName.SessionName != "" {
		stateDir := client.DefaultHarnessStateDir(req.harness)
		launchMeta := launch.CollectMuxPaneMetadataFromEnv()
		preRegisteredBeforeExec = preRegisterHarnessSession(
			ctx,
			req.harness,
			bindAddr,
			workspace,
			finalName.SessionName,
			effectiveMode,
			stateDir,
			launchMeta,
		)
	}

	isResumingAgy := inputs.Harness == harness.HarnessAntigravity && inputs.IsResuming
	promptOrigin := launch.PromptOriginAutoRegister
	if launch.HasExistingPromptArg(inputs.Harness, inputs.FilteredExtraArgs) {
		promptOrigin = launch.PromptOriginExplicitUser
	}

	spec := launch.BuildLaunchSpecFromInputsWithOptions(
		inputs,
		finalName,
		effectiveMode,
		req.binPath,
		launch.LaunchPromptOptions{
			PreRegistrationEnabled:  effective.Config.Launch.HookPreRegister,
			PreRegisteredBeforeExec: preRegisteredBeforeExec,
		},
	)

	if req.dryRun {
		rendered := launch.FormatShellCommandWithEnv(spec.Env, spec.Program, spec.Args)
		_, _ = fmt.Fprintln(cmd.OutOrStdout(), rendered)
		return nil
	}

	if isResumingAgy {
		spec.Env = append(spec.Env, launch.EnvPair{
			Key:   launch.EnvLaunchResumeToken,
			Value: fmt.Sprintf("%d-%d", time.Now().UnixMilli(), os.Getpid()),
		})
	}
	spec.PropagateMuxPaneEnv(launch.MuxPaneEnvOverridesFromEnv())

	launchSessionName, _ := spec.EnvValue(launch.EnvLaunchName)
	if launchSessionName != "" {
		launch.SyncMuxTitle(launchSessionName, launch.MuxTitleOptionsFromConfig(effective.Config.Plugins.Multiplexer))
	}

	if timingDir := hooks.DefaultRegisterTimingDir(); timingDir != "" {
		var sidPtr *string
		if launchSessionName != "" {
			s := launchSessionName
			sidPtr = &s
		}
		_, _ = hooks.RecordRegisterTiming(timingDir, hooks.RegisterTimingRecord{
			StartedAtMs: time.Now().UnixMilli(),
			Workspace:   workspace,
			SessionID:   sidPtr,
		}, false)
	}

	usePtyProxy := req.harness == harness.HarnessAntigravity && launch.ShouldUsePtyProxy()
	if usePtyProxy {
		cancelCtx := launch.PtyCancelContext{
			BrokerAddr:  bindAddr,
			Workspace:   workspace,
			SessionName: launchSessionName,
		}
		ptySpec := spec
		var promptInj *launch.PtyPromptInjection
		if baseline, ok := launch.SnapshotMCPToolsListedCount(ctx, bindAddr); ok {
			if stripped, promptText, hasPrompt := spec.TakeAgyInteractivePrompt(); hasPrompt {
				ptySpec = stripped
				promptInj = &launch.PtyPromptInjection{
					Prompt:              promptText,
					Origin:              promptOrigin,
					BaselineToolsListed: baseline,
					FallbackTimeout:     launch.ResolveMCPReadyFallbackTimeout(),
				}
			}
		}
		code, ptyErr := launch.RunPtyLaunch(ctx, ptySpec, cancelCtx, promptInj)
		if ptyErr != nil {
			return formatLaunchExecError(ptyErr, ptySpec.Program, req.binPath)
		}
		if code != 0 {
			return &ExitError{Code: code}
		}
		return nil
	}

	if err := launch.ExecLaunch(spec); err != nil {
		return formatLaunchExecError(err, spec.Program, req.binPath)
	}
	return nil
}

func execDirectOrDryRun(cmd *cobra.Command, spec launch.LaunchSpec, binOverride string, dryRun bool) error {
	if dryRun {
		rendered := launch.FormatShellCommandWithEnv(spec.Env, spec.Program, spec.Args)
		_, _ = fmt.Fprintln(cmd.OutOrStdout(), rendered)
		return nil
	}
	if err := launch.ExecDirectLaunch(spec); err != nil {
		return formatLaunchExecError(err, spec.Program, binOverride)
	}
	return nil
}

func formatLaunchExecError(err error, program, binOverride string) error {
	if errors.Is(err, exec.ErrNotFound) || errors.Is(err, os.ErrNotExist) {
		if strings.TrimSpace(binOverride) != "" {
			return fmt.Errorf("launch error: executable %q not found", program)
		}
		return fmt.Errorf("launch error: %q not found on PATH", program)
	}
	return fmt.Errorf("launch error: failed to exec %q: %w", program, err)
}

func fetchActiveSessionNames(ctx context.Context, bindAddr netip.AddrPort, timeout time.Duration) ([]string, bool) {
	sessions, err := queryBrokerSessions(ctx, "http://"+bindAddr.String(), timeout, "")
	if err != nil {
		return nil, false
	}
	names := make([]string, 0, len(sessions))
	for _, s := range sessions {
		names = append(names, s.SessionID)
	}
	return names, true
}

func resolveFinalLaunchName(
	ctx context.Context,
	inputs launch.LaunchInputs,
	launchCfg config.LaunchConfig,
	bindAddr netip.AddrPort,
	lookupTimeout time.Duration,
	dryRun bool,
	ttyAvailable bool,
	promptTTY func(launch.SessionNamePrompt) launch.TtyPromptOutcome,
) (launch.ResolvedName, bool, error) {
	baseName := inputs.InitialName.SessionName
	if baseName == "" {
		return inputs.InitialName, false, nil
	}
	if !launch.ShouldQueryBrokerForPrompt(launchCfg.PromptName, inputs.InitialName.NameSource, inputs.IsResuming, dryRun) {
		return inputs.InitialName, false, nil
	}

	activeSessions, hasSessions := fetchActiveSessionNames(ctx, bindAddr, lookupTimeout)
	decision := launch.ShouldPromptForName(launch.PromptEligibilityInput{
		Policy:            launchCfg.PromptName,
		NameSource:        inputs.InitialName.NameSource,
		IsResuming:        inputs.IsResuming,
		DryRun:            dryRun,
		TTYAvailable:      ttyAvailable,
		BaseName:          baseName,
		ActiveSessions:    activeSessions,
		HasActiveSessions: hasSessions,
	})

	switch decision.Kind {
	case launch.PromptDecisionSkip:
		return inputs.InitialName, false, nil
	case launch.PromptDecisionAutoRename:
		fmt.Fprintf(os.Stderr, "launch: session %q is already active; using %q (no TTY available)\n", decision.CollidingName, decision.ResolvedName)
		return launch.ResolvedName{
			SessionName: decision.ResolvedName,
			NameSource:  launch.NameSourceExplicit,
		}, false, nil
	case launch.PromptDecisionPrompt:
		adapter, _ := harness.Lookup(inputs.Harness)
		outcome := promptTTY(launch.SessionNamePrompt{
			HarnessExe:     adapter.BinaryName,
			DefaultName:    decision.DefaultName,
			RepoBasename:   baseName,
			CollidingName:  decision.CollidingName,
			ActiveSessions: decision.ActiveSessions,
			NameShorthand:  launchCfg.NameShorthand,
		})
		switch outcome.Kind {
		case launch.TtyPromptConfirmed:
			return launch.ResolvedName{
				SessionName: outcome.Name,
				NameSource:  launch.NameSourceExplicit,
			}, false, nil
		case launch.TtyPromptSkipRegistration:
			return launch.ResolvedName{}, true, nil
		case launch.TtyPromptAborted:
			return launch.ResolvedName{}, false, &ExitError{Code: exitSIGINT}
		default:
			if decision.CollidingName != "" {
				fmt.Fprintf(os.Stderr, "launch: session %q is already active; using %q (no TTY available)\n", decision.CollidingName, decision.DefaultName)
				return launch.ResolvedName{
					SessionName: decision.DefaultName,
					NameSource:  launch.NameSourceExplicit,
				}, false, nil
			}
			return inputs.InitialName, false, nil
		}
	default:
		return inputs.InitialName, false, nil
	}
}

func preRegisterHarnessSession(
	ctx context.Context,
	h harness.Harness,
	bindAddr netip.AddrPort,
	workspace string,
	sessionName string,
	mode core.RegisterMode,
	stateDir string,
	metadata map[string]string,
) bool {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return false
	}

	var cachedSecret *string
	if stateDir != "" {
		if rec, found := client.LoadCredentialInDir(stateDir, sessionName); found {
			if sid, ok := client.NonEmptyTrimmedPtr(rec.SessionID); ok && sid == sessionName {
				if sec, ok := client.NonEmptyTrimmedPtr(rec.SessionSecret); ok {
					cachedSecret = &sec
				}
			}
		}
	}

	sid := sessionName
	supportsCC := adapter.DefaultSupportsClaudeChannel
	bc := client.FromAddrPort(bindAddr, client.DefaultRegisterTimeout)
	resp, err := bc.RegisterSession(ctx, broker.RegisterParams{
		SessionID:             &sid,
		Vendor:                adapter.CanonicalVendorLabel,
		Workspace:             workspace,
		Metadata:              hooks.SanitizeSafeMetadata(metadata),
		SupportsClaudeChannel: &supportsCC,
		SessionSecret:         cachedSecret,
		Mode:                  &mode,
	})
	if err != nil || !resp.IsSuccess() || resp.Data == nil {
		return false
	}

	reg := resp.Data.Data
	if stateDir != "" {
		_, _ = client.SaveCredentialInDir(stateDir, h, reg.Session.SessionID.String(), client.CredentialUpdate{
			SessionID:     reg.Session.SessionID.String(),
			SessionSecret: reg.SessionSecret,
			Vendor:        adapter.CanonicalVendorLabel,
			Mode:          string(reg.Mode),
			Workspace:     workspace,
		}, time.Now().UnixMilli())
	}
	return true
}

var _ = net.JoinHostPort
var _ = strconv.Itoa
