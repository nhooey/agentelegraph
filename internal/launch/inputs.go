// Package launch implements `agentelegraph launch`, including CLI argument
// normalization, `/dev/tty` session-name prompting, multiplexer title sync,
// ANSI-tolerant PTY stream matchers, and the Unix PTY runner (`creack/pty`).
package launch

import (
	"path/filepath"
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// NameSource records how the session name in a launch prompt was determined.
type NameSource int

const (
	// NameSourceExplicit means --session-title / --name (or Claude's native --name) was passed.
	NameSourceExplicit NameSource = iota
	// NameSourceWorkspaceDefault means no explicit name and not resuming; defaulted to <cwd-basename>.
	NameSourceWorkspaceDefault
	// NameSourceResumedTitle means resuming an existing conversation without overriding its title.
	NameSourceResumedTitle
)

// ResolvedName pairs an optional session name with its NameSource provenance.
type ResolvedName struct {
	SessionName string
	NameSource  NameSource
}

// LaunchInputs holds normalized launch inputs before session-name collision prompting.
type LaunchInputs struct {
	Harness           harness.Harness
	FilteredExtraArgs []string
	IsResuming        bool
	InitialName       ResolvedName
}

// IsDisableEnvValue reports whether raw enables AGENTELEGRAPH_DISABLE (1, true, yes, on).
func IsDisableEnvValue(raw string) bool {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "1", "true", "yes", "on":
		return true
	default:
		return false
	}
}

// ExtractNoAgentelegraphFromExtraArgs intercepts --no-agentelegraph and --no-register
// before a literal -- separator, returning (bypassRequested, filteredArgs).
func ExtractNoAgentelegraphFromExtraArgs(extraArgs []string) (bool, []string) {
	bypass := false
	filtered := make([]string, 0, len(extraArgs))
	for i := 0; i < len(extraArgs); i++ {
		arg := extraArgs[i]
		if arg == "--" {
			filtered = append(filtered, extraArgs[i:]...)
			break
		}
		if arg == "--no-agentelegraph" || arg == "--no-register" {
			bypass = true
			continue
		}
		filtered = append(filtered, arg)
	}
	return bypass, filtered
}

func extractValueFlagsFromExtraArgs(flags []string, extraArgs []string) (string, []string) {
	var extracted string
	filtered := make([]string, 0, len(extraArgs))
	for i := 0; i < len(extraArgs); i++ {
		arg := extraArgs[i]
		if arg == "--" {
			filtered = append(filtered, extraArgs[i:]...)
			break
		}
		matched := false
		for _, flag := range flags {
			if arg == flag {
				matched = true
				if i+1 < len(extraArgs) {
					i++
					if trimmed := strings.TrimSpace(extraArgs[i]); trimmed != "" {
						extracted = trimmed
					}
				}
				break
			}
			if rest, ok := strings.CutPrefix(arg, flag+"="); ok {
				matched = true
				if trimmed := strings.TrimSpace(rest); trimmed != "" {
					extracted = trimmed
				}
				break
			}
		}
		if matched {
			continue
		}
		filtered = append(filtered, arg)
	}
	return extracted, filtered
}

// StripUniversalSessionTitleFromExtraArgs strips --session-title before -- without touching native flags.
func StripUniversalSessionTitleFromExtraArgs(extraArgs []string) []string {
	_, filtered := extractValueFlagsFromExtraArgs([]string{"--session-title"}, extraArgs)
	return filtered
}

// ExtractSessionTitleFromExtraArgs intercepts universal --session-title (and Claude native --name)
// from extraArgs before --, returning the last non-empty value and filtered args.
func ExtractSessionTitleFromExtraArgs(h harness.Harness, extraArgs []string) (string, []string) {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return extractValueFlagsFromExtraArgs([]string{"--session-title"}, extraArgs)
	}
	return extractValueFlagsFromExtraArgs(adapter.SessionTitleFlags, extraArgs)
}

// DefaultSessionName derives a fallback session name from the workspace directory basename,
// avoiding collision with the reserved broker system session ID ("_broker").
func DefaultSessionName(workspace string) string {
	cleaned := filepath.Clean(workspace)
	base := strings.TrimSpace(filepath.Base(cleaned))
	if base == "" || base == "." || base == "/" || base == string(filepath.Separator) {
		return "session"
	}
	if base == core.BrokerSystemSessionID {
		return base + "-dev"
	}
	return base
}

// IsResumingSession reports whether extraArgs includes a resume/continue flag before --.
func IsResumingSession(extraArgs []string) bool {
	for _, arg := range extraArgs {
		if arg == "--" {
			break
		}
		switch arg {
		case "--continue", "--resume", "--conversation", "-c", "-r":
			return true
		}
		if strings.HasPrefix(arg, "--resume=") ||
			strings.HasPrefix(arg, "--continue=") ||
			strings.HasPrefix(arg, "--conversation=") {
			return true
		}
	}
	return false
}

func isExplicitConversationFlag(arg string) bool {
	switch arg {
	case "--conversation", "--resume", "-r":
		return true
	}
	return strings.HasPrefix(arg, "--conversation=") || strings.HasPrefix(arg, "--resume=")
}

func isBareContinueFlag(arg string) bool {
	return arg == "--continue" || arg == "-c"
}

// RewriteAgyContinueArg rewrites bare --continue / -c flags in Antigravity extraArgs to
// --conversation=<conversationID> when a per-surface conversation mapping exists and no
// explicit --conversation / --resume / -r flag is already present before --.
func RewriteAgyContinueArg(h harness.Harness, extraArgs []string, conversationID string) []string {
	adapter, ok := harness.Lookup(h)
	if !ok || !adapter.SupportsSurfaceContinueRewrite {
		return slices.Clone(extraArgs)
	}
	convID := strings.TrimSpace(conversationID)
	if convID == "" {
		return slices.Clone(extraArgs)
	}

	scanEnd := len(extraArgs)
	if idx := slices.Index(extraArgs, "--"); idx >= 0 {
		scanEnd = idx
	}
	beforeDash := extraArgs[:scanEnd]

	hasExplicit := false
	hasBareContinue := false
	for _, arg := range beforeDash {
		if isExplicitConversationFlag(arg) {
			hasExplicit = true
		}
		if isBareContinueFlag(arg) {
			hasBareContinue = true
		}
	}
	if hasExplicit || !hasBareContinue {
		return slices.Clone(extraArgs)
	}

	replacement := "--conversation=" + convID
	rewritten := make([]string, 0, len(extraArgs))
	replaced := false
	for _, arg := range beforeDash {
		if isBareContinueFlag(arg) {
			if !replaced {
				rewritten = append(rewritten, replacement)
				replaced = true
			}
			continue
		}
		rewritten = append(rewritten, arg)
	}
	rewritten = append(rewritten, extraArgs[scanEnd:]...)
	return rewritten
}

// HasExistingPromptArg reports whether extraArgs already carries a prompt flag for h before --.
func HasExistingPromptArg(h harness.Harness, extraArgs []string) bool {
	adapter, ok := harness.Lookup(h)
	if !ok || len(adapter.PromptFlagPrefixes) == 0 {
		return false
	}
	for _, arg := range extraArgs {
		if arg == "--" {
			break
		}
		for _, prefix := range adapter.PromptFlagPrefixes {
			if arg == prefix || strings.HasPrefix(arg, prefix+"=") {
				return true
			}
		}
	}
	return false
}

// ResolveLaunchInputs resolves launch inputs (filtered arguments, resume detection, and initial
// session name) following the canonical precedence order.
func ResolveLaunchInputs(
	h harness.Harness,
	explicitName string,
	inheritedName string,
	workspace string,
	extraArgs []string,
) LaunchInputs {
	extractedTitle, filtered := ExtractSessionTitleFromExtraArgs(h, extraArgs)
	isResuming := IsResumingSession(filtered)

	chosen := strings.TrimSpace(explicitName)
	if chosen == "" {
		chosen = strings.TrimSpace(extractedTitle)
	}
	if chosen == "" {
		chosen = strings.TrimSpace(inheritedName)
	}

	var initial ResolvedName
	switch {
	case chosen != "":
		initial = ResolvedName{
			SessionName: chosen,
			NameSource:  NameSourceExplicit,
		}
	case isResuming:
		initial = ResolvedName{
			SessionName: "",
			NameSource:  NameSourceResumedTitle,
		}
	default:
		initial = ResolvedName{
			SessionName: DefaultSessionName(workspace),
			NameSource:  NameSourceWorkspaceDefault,
		}
	}

	return LaunchInputs{
		Harness:           h,
		FilteredExtraArgs: filtered,
		IsResuming:        isResuming,
		InitialName:       initial,
	}
}
