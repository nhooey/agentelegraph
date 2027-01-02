package launch

import (
	"fmt"
	"os"
	"os/exec"
	"slices"
	"strings"
	"syscall"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// EnvDisable disables `agentelegraph launch` wrapping when set to a truthy value.
	EnvDisable = "AGENTELEGRAPH_DISABLE"
	// EnvLaunchMode carries the structured registration mode from `agentelegraph launch`.
	EnvLaunchMode = client.EnvLaunchMode
	// EnvLaunchName carries the resolved session name from `agentelegraph launch`.
	EnvLaunchName = client.EnvLaunchName
	// EnvLaunchResumeToken carries a unique per-launch token when resuming agy.
	EnvLaunchResumeToken = "AGENTELEGRAPH_LAUNCH_RESUME_TOKEN"

	promptHintPrefix = "> "
	registerCmd      = "/agentelegraph register"
	renameAndRerun   = "/rename and re-run /agentelegraph register"
)

// LaunchSpec holds the concrete program, argument vector, and env overrides for launching a harness.
type LaunchSpec struct {
	Program   string
	Args      []string
	Env       []EnvPair
	EnvRemove []string
}

// LaunchPromptOptions controls startup prompt injection when programmatic pre-registration is active.
type LaunchPromptOptions struct {
	PreRegistrationEnabled  bool
	PreRegisteredBeforeExec bool
}

// DefaultLaunchPromptOptions returns LaunchPromptOptions with pre-registration enabled.
func DefaultLaunchPromptOptions() LaunchPromptOptions {
	return LaunchPromptOptions{
		PreRegistrationEnabled:  true,
		PreRegisteredBeforeExec: false,
	}
}

// LaunchScrubEnvVars returns inherited environment variable names to scrub before launching h.
func LaunchScrubEnvVars(h harness.Harness, isResuming bool) []string {
	if isResuming {
		return nil
	}
	var vars []string
	if adapter, ok := harness.Lookup(h); ok && len(adapter.FreshLaunchScrubEnvVars) > 0 {
		vars = append(vars, adapter.FreshLaunchScrubEnvVars...)
	}
	if !slices.Contains(vars, EnvLaunchResumeToken) {
		vars = append(vars, EnvLaunchResumeToken)
	}
	return vars
}

// TakeAgyInteractivePrompt strips any interactive prompt flag (--prompt-interactive / -i)
// appearing before -- from s.Args and returns (strippedSpec, prompt, true).
func (s LaunchSpec) TakeAgyInteractivePrompt() (LaunchSpec, string, bool) {
	var extracted string
	found := false
	filtered := make([]string, 0, len(s.Args))

	for i := 0; i < len(s.Args); i++ {
		arg := s.Args[i]
		if arg == "--" {
			filtered = append(filtered, s.Args[i:]...)
			break
		}
		if arg == "--prompt-interactive" || arg == "-i" {
			if i+1 < len(s.Args) {
				i++
				extracted = s.Args[i]
				found = true
			}
			continue
		}
		if val, ok := strings.CutPrefix(arg, "--prompt-interactive="); ok {
			extracted = val
			found = true
			continue
		}
		if val, ok := strings.CutPrefix(arg, "-i="); ok {
			extracted = val
			found = true
			continue
		}
		filtered = append(filtered, arg)
	}

	if !found {
		return s, "", false
	}
	stripped := s
	stripped.Args = filtered
	stripped.Env = slices.Clone(s.Env)
	stripped.EnvRemove = slices.Clone(s.EnvRemove)
	return stripped, extracted, true
}

// PropagateMuxPaneEnv appends safe multiplexer pane env overrides not already present in s.Env.
func (s *LaunchSpec) PropagateMuxPaneEnv(overrides []EnvPair) {
	for _, ov := range overrides {
		exists := false
		for _, cur := range s.Env {
			if cur.Key == ov.Key {
				exists = true
				break
			}
		}
		if !exists {
			s.Env = append(s.Env, ov)
		}
	}
}

// EnvValue returns the value for key in s.Env, if present.
func (s LaunchSpec) EnvValue(key string) (string, bool) {
	for _, pair := range s.Env {
		if pair.Key == key {
			return pair.Value, true
		}
	}
	return "", false
}

func buildPrompt(sessionName string, nameSource NameSource, mode core.RegisterMode) string {
	var modePrefix string
	switch mode {
	case core.RegisterModeOnDemand:
		modePrefix = "on-demand; "
	case core.RegisterModeSendOnly:
		modePrefix = "send-only; "
	}

	var cmd, hint string
	switch {
	case sessionName != "" && nameSource == NameSourceWorkspaceDefault:
		cmd = fmt.Sprintf("%s as %q", registerCmd, sessionName)
		hint = fmt.Sprintf(
			"%sdefaulted from workspace directory; pass --session-title \"<name>\" | --no-agentelegraph at launch, or cancel, /rename, and re-run %s",
			modePrefix,
			registerCmd,
		)
	case sessionName != "" && nameSource == NameSourceExplicit:
		cmd = fmt.Sprintf("%s as %q", registerCmd, sessionName)
		hint = fmt.Sprintf("%sfrom --session-title; to change later, %s", modePrefix, renameAndRerun)
	default:
		switch mode {
		case core.RegisterModeOnDemand:
			cmd = registerCmd + " on-demand"
		case core.RegisterModeSendOnly:
			cmd = registerCmd + " send-only"
		default:
			cmd = registerCmd
		}
		hint = fmt.Sprintf("preserving resumed session title; to change, %s", renameAndRerun)
	}
	return fmt.Sprintf("%s\n%s(%s)", cmd, promptHintPrefix, hint)
}

func buildPreRegisteredHint(sessionName string) string {
	if sessionName != "" {
		return fmt.Sprintf(
			"agentelegraph session %q is pre-registered in listen mode; call `wait` when polling for inbound peer messages.",
			sessionName,
		)
	}
	return "agentelegraph session is pre-registered in listen mode; call `wait` when polling for inbound peer messages."
}

// ShouldInjectRegisterPrompt reports whether launch should inject a Turn 1 register prompt.
func ShouldInjectRegisterPrompt(h harness.Harness, mode core.RegisterMode, opts LaunchPromptOptions) bool {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return !opts.PreRegistrationEnabled
	}
	return adapter.ShouldInjectRegisterPrompt(mode, opts.PreRegistrationEnabled, opts.PreRegisteredBeforeExec)
}

func resolveLaunchProgram(h harness.Harness, binOverride string) string {
	if strings.TrimSpace(binOverride) != "" {
		return binOverride
	}
	if adapter, ok := harness.Lookup(h); ok {
		return adapter.BinaryName
	}
	return string(h)
}

// BuildLaunchSpecFromInputsWithOptions assembles a LaunchSpec from resolved LaunchInputs and options.
func BuildLaunchSpecFromInputsWithOptions(
	inputs LaunchInputs,
	finalName ResolvedName,
	mode core.RegisterMode,
	binOverride string,
	opts LaunchPromptOptions,
) LaunchSpec {
	prompt := buildPrompt(finalName.SessionName, finalName.NameSource, mode)
	injectPrompt := ShouldInjectRegisterPrompt(inputs.Harness, mode, opts)

	env := []EnvPair{
		{Key: EnvLaunchMode, Value: string(mode)},
	}
	if finalName.SessionName != "" {
		env = append(env, EnvPair{Key: EnvLaunchName, Value: finalName.SessionName})
	}

	hasExistingPrompt := HasExistingPromptArg(inputs.Harness, inputs.FilteredExtraArgs)
	preRegisteredHint := buildPreRegisteredHint(finalName.SessionName)

	var sessPtr *string
	if finalName.SessionName != "" {
		s := finalName.SessionName
		sessPtr = &s
	}

	adapter, _ := harness.Lookup(inputs.Harness)
	args := adapter.BuildLaunchArgs(harness.LaunchArgInput{
		FilteredExtraArgs:    inputs.FilteredExtraArgs,
		SessionName:          sessPtr,
		Mode:                 mode,
		Prompt:               prompt,
		HasExistingPrompt:    hasExistingPrompt,
		InjectRegisterPrompt: injectPrompt,
		PreRegisteredHint:    preRegisteredHint,
	})

	return LaunchSpec{
		Program:   resolveLaunchProgram(inputs.Harness, binOverride),
		Args:      args,
		Env:       env,
		EnvRemove: LaunchScrubEnvVars(inputs.Harness, inputs.IsResuming),
	}
}

// BuildLaunchSpecFromInputs assembles a LaunchSpec with default LaunchPromptOptions.
func BuildLaunchSpecFromInputs(
	inputs LaunchInputs,
	finalName ResolvedName,
	mode core.RegisterMode,
	binOverride string,
) LaunchSpec {
	return BuildLaunchSpecFromInputsWithOptions(inputs, finalName, mode, binOverride, DefaultLaunchPromptOptions())
}

// BuildLaunchSpecWithInherited resolves inputs and builds a LaunchSpec.
func BuildLaunchSpecWithInherited(
	h harness.Harness,
	explicitName string,
	inheritedName string,
	workspace string,
	mode core.RegisterMode,
	extraArgs []string,
	binOverride string,
) LaunchSpec {
	inputs := ResolveLaunchInputs(h, explicitName, inheritedName, workspace, extraArgs)
	return BuildLaunchSpecFromInputs(inputs, inputs.InitialName, mode, binOverride)
}

// BuildLaunchSpec builds a LaunchSpec without an inherited name.
func BuildLaunchSpec(
	h harness.Harness,
	explicitName string,
	workspace string,
	mode core.RegisterMode,
	extraArgs []string,
	binOverride string,
) LaunchSpec {
	return BuildLaunchSpecWithInherited(h, explicitName, "", workspace, mode, extraArgs, binOverride)
}

// BuildDirectLaunchSpec builds a direct LaunchSpec that bypasses agentelegraph completely.
func BuildDirectLaunchSpec(h harness.Harness, extraArgs []string, binOverride string) LaunchSpec {
	_, withoutBypass := ExtractNoAgentelegraphFromExtraArgs(extraArgs)
	filtered := StripUniversalSessionTitleFromExtraArgs(withoutBypass)
	return LaunchSpec{
		Program:   resolveLaunchProgram(h, binOverride),
		Args:      filtered,
		Env:       []EnvPair{{Key: EnvDisable, Value: "1"}},
		EnvRemove: LaunchScrubEnvVars(h, IsResumingSession(filtered)),
	}
}

// ShellQuote quotes a single POSIX shell word safely.
func ShellQuote(raw string) string {
	if raw == "" {
		return "''"
	}
	safe := true
	for i := 0; i < len(raw); i++ {
		c := raw[i]
		isSafe := (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') ||
			c == '_' || c == '-' || c == '.' || c == '/' || c == ':' || c == '=' || c == '@' || c == ','
		if !isSafe {
			safe = false
			break
		}
	}
	if safe {
		return raw
	}
	return "'" + strings.ReplaceAll(raw, "'", `'\''`) + "'"
}

// FormatShellCommandWithEnv renders env overrides, program, and args as a copy-pasteable shell command.
func FormatShellCommandWithEnv(env []EnvPair, program string, args []string) string {
	parts := make([]string, 0, len(env)+1+len(args))
	for _, pair := range env {
		parts = append(parts, pair.Key+"="+ShellQuote(pair.Value))
	}
	parts = append(parts, ShellQuote(program))
	for _, arg := range args {
		parts = append(parts, ShellQuote(arg))
	}
	return strings.Join(parts, " ")
}

// BuildChildEnv constructs the effective environment slice for a child process from os.Environ(),
// applying envRemove (plus AGENTELEGRAPH_LAUNCH_RESUME_TOKEN and optional AGENTELEGRAPH_LAUNCH_*
// scrubbing) and spec.Env overrides.
func BuildChildEnv(baseEnv []string, spec LaunchSpec, scrubLaunchEnv bool) []string {
	removeSet := make(map[string]struct{}, len(spec.EnvRemove)+3)
	removeSet[EnvLaunchResumeToken] = struct{}{}
	if scrubLaunchEnv {
		removeSet[EnvLaunchMode] = struct{}{}
		removeSet[EnvLaunchName] = struct{}{}
	}
	for _, k := range spec.EnvRemove {
		removeSet[k] = struct{}{}
	}
	overrideSet := make(map[string]struct{}, len(spec.Env))
	for _, pair := range spec.Env {
		overrideSet[pair.Key] = struct{}{}
	}

	out := make([]string, 0, len(baseEnv)+len(spec.Env))
	for _, entry := range baseEnv {
		k, _, ok := strings.Cut(entry, "=")
		if !ok {
			continue
		}
		if _, rem := removeSet[k]; rem {
			continue
		}
		if _, ov := overrideSet[k]; ov {
			continue
		}
		out = append(out, entry)
	}
	for _, pair := range spec.Env {
		out = append(out, pair.Key+"="+pair.Value)
	}
	return out
}

// ExecLaunch replaces the current process on Unix with spec.
func ExecLaunch(spec LaunchSpec) error {
	return execLaunchWithScrub(spec, false)
}

// ExecDirectLaunch replaces the current process on Unix with a bypassed direct spec,
// scrubbing any inherited AGENTELEGRAPH_LAUNCH_* environment variables.
func ExecDirectLaunch(spec LaunchSpec) error {
	return execLaunchWithScrub(spec, true)
}

func execLaunchWithScrub(spec LaunchSpec, scrubLaunchEnv bool) error {
	binary, err := exec.LookPath(spec.Program)
	if err != nil {
		return err
	}
	argv := make([]string, 0, len(spec.Args)+1)
	argv = append(argv, spec.Program)
	argv = append(argv, spec.Args...)
	env := BuildChildEnv(os.Environ(), spec, scrubLaunchEnv)
	return syscall.Exec(binary, argv, env)
}
