package launch

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"sort"
	"strings"
	"syscall"

	"github.com/nhooey/agentelegraph/internal/config"
)

// PromptDecisionKind classifies the pre-launch session-name prompt decision.
type PromptDecisionKind int

const (
	// PromptDecisionSkip keeps the initial resolved name without prompting.
	PromptDecisionSkip PromptDecisionKind = iota
	// PromptDecisionPrompt prompts interactively on /dev/tty.
	PromptDecisionPrompt
	// PromptDecisionAutoRename adopts ResolvedName on collision in non-TTY environments.
	PromptDecisionAutoRename
)

// PromptDecision holds the outcome of evaluating pre-launch name-prompt eligibility.
type PromptDecision struct {
	Kind           PromptDecisionKind
	DefaultName    string
	ResolvedName   string
	CollidingName  string
	ActiveSessions []string
}

// PromptEligibilityInput holds inputs for ShouldPromptForName.
type PromptEligibilityInput struct {
	Policy            config.PromptNamePolicy
	NameSource        NameSource
	IsResuming        bool
	DryRun            bool
	TTYAvailable      bool
	BaseName          string
	ActiveSessions    []string
	HasActiveSessions bool
}

// TtyPromptOutcomeKind classifies the result of prompting on /dev/tty.
type TtyPromptOutcomeKind int

const (
	TtyPromptConfirmed TtyPromptOutcomeKind = iota
	TtyPromptSkipRegistration
	TtyPromptAborted
	TtyPromptUnavailable
)

// TtyPromptOutcome is the result of interactive /dev/tty session-name prompting.
type TtyPromptOutcome struct {
	Kind TtyPromptOutcomeKind
	Name string
}

// SessionNamePrompt holds display and shorthand context for the interactive prompt.
type SessionNamePrompt struct {
	HarnessExe     string
	DefaultName    string
	RepoBasename   string
	CollidingName  string
	ActiveSessions []string
	NameShorthand  bool
}

// ShouldQueryBrokerForPrompt reports whether a launch invocation should query the broker
// for active sessions and evaluate prompting.
func ShouldQueryBrokerForPrompt(
	policy config.PromptNamePolicy,
	nameSource NameSource,
	isResuming bool,
	dryRun bool,
) bool {
	if dryRun || isResuming {
		return false
	}
	if policy == config.PromptNameNever {
		return false
	}
	return nameSource == NameSourceWorkspaceDefault
}

// HasSessionCollision reports whether candidate matches any active session name.
func HasSessionCollision(candidate string, activeNames []string) bool {
	return slices.Contains(activeNames, candidate)
}

// NextAvailableSessionName computes the first name in [base, base-2, base-3, ...] not in activeNames.
func NextAvailableSessionName(base string, activeNames []string) string {
	active := make(map[string]struct{}, len(activeNames))
	for _, n := range activeNames {
		active[n] = struct{}{}
	}
	if _, exists := active[base]; !exists {
		return base
	}
	for n := 2; ; n++ {
		cand := fmt.Sprintf("%s-%d", base, n)
		if _, exists := active[cand]; !exists {
			return cand
		}
	}
}

// ExpandNameShorthand expands a trimmed prompt input according to launch.name_shorthand.
func ExpandNameShorthand(input, repoBasename string, nameShorthand bool) string {
	trimmed := strings.TrimSpace(input)
	if trimmed == "" || !nameShorthand {
		return trimmed
	}
	if literal, ok := strings.CutPrefix(trimmed, "="); ok {
		return strings.TrimSpace(literal)
	}
	if strings.Contains(trimmed, ":") || (repoBasename != "" && strings.HasPrefix(trimmed, repoBasename)) {
		return trimmed
	}
	if repoBasename == "" {
		return trimmed
	}
	return repoBasename + ": " + trimmed
}

// FormatPromptedSessionName formats raw user input, falling back to defaultName on empty input.
func FormatPromptedSessionName(rawInput, defaultName, repoBasename string, nameShorthand bool) string {
	expanded := ExpandNameShorthand(rawInput, repoBasename, nameShorthand)
	if expanded == "" {
		return defaultName
	}
	return expanded
}

// ShouldPromptForName evaluates whether launch should skip prompting, prompt on /dev/tty,
// or auto-rename on collision in non-TTY environments.
func ShouldPromptForName(input PromptEligibilityInput) PromptDecision {
	if !ShouldQueryBrokerForPrompt(input.Policy, input.NameSource, input.IsResuming, input.DryRun) {
		return PromptDecision{Kind: PromptDecisionSkip}
	}

	colliding := input.HasActiveSessions && HasSessionCollision(input.BaseName, input.ActiveSessions)
	var collidingName string
	defaultName := input.BaseName
	if colliding {
		collidingName = input.BaseName
		defaultName = NextAvailableSessionName(input.BaseName, input.ActiveSessions)
	}
	activeCopy := slices.Clone(input.ActiveSessions)

	switch input.Policy {
	case config.PromptNameNever:
		return PromptDecision{Kind: PromptDecisionSkip}
	case config.PromptNameOnCollision:
		if collidingName == "" {
			return PromptDecision{Kind: PromptDecisionSkip}
		}
		if !input.TTYAvailable {
			return PromptDecision{
				Kind:          PromptDecisionAutoRename,
				ResolvedName:  defaultName,
				CollidingName: collidingName,
			}
		}
		return PromptDecision{
			Kind:           PromptDecisionPrompt,
			DefaultName:    defaultName,
			CollidingName:  collidingName,
			ActiveSessions: activeCopy,
		}
	case config.PromptNameAlways:
		if !input.TTYAvailable {
			if collidingName != "" {
				return PromptDecision{
					Kind:          PromptDecisionAutoRename,
					ResolvedName:  defaultName,
					CollidingName: collidingName,
				}
			}
			return PromptDecision{Kind: PromptDecisionSkip}
		}
		return PromptDecision{
			Kind:           PromptDecisionPrompt,
			DefaultName:    defaultName,
			CollidingName:  collidingName,
			ActiveSessions: activeCopy,
		}
	default:
		return PromptDecision{Kind: PromptDecisionSkip}
	}
}

// 15-space indent matching the exact width of "agentelegraph: ".
const promptBulletIndent = "               "

// FormatCollisionNotice formats a concise collision header line listing related active sessions.
func FormatCollisionNotice(collidingName string, activeSessions []string) string {
	dashPrefix := collidingName + "-"
	colonPrefix := collidingName + ":"
	seen := make(map[string]struct{})
	var related []string
	for _, name := range activeSessions {
		if name == collidingName || strings.HasPrefix(name, dashPrefix) || strings.HasPrefix(name, colonPrefix) {
			if _, ok := seen[name]; !ok {
				seen[name] = struct{}{}
				related = append(related, name)
			}
		}
	}
	sort.Strings(related)
	if len(related) > 1 {
		return fmt.Sprintf("agentelegraph: session %q is already active (active: %s):", collidingName, strings.Join(related, ", "))
	}
	return fmt.Sprintf("agentelegraph: session %q is already active:", collidingName)
}

// FormatPromptHeader formats the aligned multi-line header printed above the /dev/tty prompt.
func FormatPromptHeader(harnessExe, collidingName string, activeSessions []string) string {
	firstLine := "agentelegraph: choose a session name:"
	if collidingName != "" {
		firstLine = FormatCollisionNotice(collidingName, activeSessions)
	}
	return fmt.Sprintf(
		"%s\n%s- Set session name to \"-\" to avoid registering agentelegraph.\n%s- Related command-line options: %s --session-title <name> | --no-agentelegraph",
		firstLine,
		promptBulletIndent,
		promptBulletIndent,
		harnessExe,
	)
}

// PromptSessionNameWithIO prompts for a session name over an injectable reader/writer pair.
func PromptSessionNameWithIO(reader io.Reader, writer io.Writer, prompt SessionNamePrompt) (TtyPromptOutcome, error) {
	header := FormatPromptHeader(prompt.HarnessExe, prompt.CollidingName, prompt.ActiveSessions)
	if _, err := fmt.Fprintf(writer, "%s\n\nagentelegraph session name [%s]: ", header, prompt.DefaultName); err != nil {
		return TtyPromptOutcome{}, err
	}

	br := bufio.NewReader(reader)
	line, err := br.ReadString('\n')
	if err != nil {
		if errors.Is(err, syscall.EINTR) {
			_, _ = fmt.Fprintln(writer)
			return TtyPromptOutcome{Kind: TtyPromptAborted}, nil
		}
		if errors.Is(err, io.EOF) {
			if len(line) == 0 {
				_, _ = fmt.Fprintln(writer)
				return TtyPromptOutcome{Kind: TtyPromptConfirmed, Name: prompt.DefaultName}, nil
			}
		} else {
			return TtyPromptOutcome{}, err
		}
	}

	if strings.TrimSpace(line) == "-" {
		return TtyPromptOutcome{Kind: TtyPromptSkipRegistration}, nil
	}
	resolved := FormatPromptedSessionName(line, prompt.DefaultName, prompt.RepoBasename, prompt.NameShorthand)
	return TtyPromptOutcome{Kind: TtyPromptConfirmed, Name: resolved}, nil
}

// IsTTYAvailable reports whether /dev/tty can be opened for reading and writing.
func IsTTYAvailable() bool {
	r, err := os.Open("/dev/tty")
	if err != nil {
		return false
	}
	_ = r.Close()
	w, err := os.OpenFile("/dev/tty", os.O_WRONLY, 0)
	if err != nil {
		return false
	}
	_ = w.Close()
	return true
}

// PromptSessionNameOnTTY opens /dev/tty with separate read/write handles and runs PromptSessionNameWithIO.
func PromptSessionNameOnTTY(prompt SessionNamePrompt) TtyPromptOutcome {
	r, err := os.Open("/dev/tty")
	if err != nil {
		return TtyPromptOutcome{Kind: TtyPromptUnavailable}
	}
	defer func() { _ = r.Close() }()
	w, err := os.OpenFile("/dev/tty", os.O_WRONLY, 0)
	if err != nil {
		return TtyPromptOutcome{Kind: TtyPromptUnavailable}
	}
	defer func() { _ = w.Close() }()

	outcome, err := PromptSessionNameWithIO(r, w, prompt)
	if err != nil {
		return TtyPromptOutcome{Kind: TtyPromptUnavailable}
	}
	return outcome
}
