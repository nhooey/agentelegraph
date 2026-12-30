package muxe2e

import (
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/core/display"
)

// RequiredMCPTools lists the 6 canonical MCP tools exposed by agentelegraph.
var RequiredMCPTools = []string{"register", "query", "send", "revoke", "wait", "ack"}

// AckToolsCheck holds the result of verifying `ACK_TOOLS=` on a captured PTY screen.
type AckToolsCheck struct {
	OK      bool
	Matched []string
	Missing []string
	Error   string
}

// StripANSI removes ANSI escape sequences and carriage returns from rawText.
func StripANSI(rawText string) string {
	return strings.ReplaceAll(display.StripANSI(rawText), "\r", "")
}

// MatchesCanonicalTool reports whether token matches canonical or a namespaced suffix of canonical.
func MatchesCanonicalTool(token, canonical string) bool {
	cleaned := strings.Trim(strings.TrimSpace(token), "`'\"()[]{}<>.,;:")
	if cleaned == "" {
		return false
	}
	if cleaned == canonical {
		return true
	}
	for _, sep := range []string{"_", ":", "/", "."} {
		if strings.HasSuffix(cleaned, sep+canonical) {
			return true
		}
	}
	return false
}

func isWrapTokenRune(r rune) bool {
	return (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') ||
		r == '_' || r == '.' || r == ':' || r == '/' || r == '-'
}

func matchesWrapTokenPattern(stripped string) bool {
	runes := []rune(stripped)
	i := 0
	for {
		segLen := 0
		for i < len(runes) && isWrapTokenRune(runes[i]) {
			i++
			segLen++
		}
		if segLen == 0 {
			return false
		}
		if i >= len(runes) {
			return true
		}
		if runes[i] != ',' {
			return false
		}
		i++
		if i >= len(runes) {
			return true
		}
		for i < len(runes) && unicode.IsSpace(runes[i]) {
			i++
		}
		if i >= len(runes) {
			return false
		}
	}
}

func isWrappedContinuation(line string) bool {
	stripped := strings.TrimSpace(line)
	if stripped == "" || strings.Contains(stripped, "=") {
		return false
	}
	for _, prefix := range []rune{'>', '❯', '─', '│', '?', '●', '○', '▸', '•'} {
		if strings.HasPrefix(stripped, string(prefix)) {
			return false
		}
	}
	return matchesWrapTokenPattern(stripped)
}

func appendWrappedSegment(acc, segment string) string {
	if acc == "" {
		return segment
	}
	if strings.HasSuffix(acc, ",") {
		return acc + " " + segment
	}
	tail := acc
	if idx := strings.LastIndex(acc, ","); idx >= 0 {
		tail = acc[idx+1:]
	}
	fields := strings.Fields(tail)
	lastTok := ""
	if len(fields) > 0 {
		lastTok = fields[len(fields)-1]
	}
	for _, tool := range RequiredMCPTools {
		if MatchesCanonicalTool(lastTok, tool) {
			return acc + " " + segment
		}
	}
	return acc + segment
}

func collectWrappedPayload(lines []string, startIdx int, prefix string) string {
	first := lines[startIdx]
	pos := strings.Index(first, prefix)
	if pos < 0 {
		return ""
	}
	acc := strings.TrimSpace(first[pos+len(prefix):])
	endIdx := min(startIdx+5, len(lines))
	hadCont := false
	for _, line := range lines[startIdx+1 : endIdx] {
		if !isWrappedContinuation(line) {
			break
		}
		hadCont = true
		acc = appendWrappedSegment(acc, strings.TrimSpace(line))
	}
	if acc == "" && !hadCont {
		return ""
	}
	return strings.TrimSpace(acc)
}

// ExtractPrefixedPayloads extracts wrapped payloads following prefix across screenText lines.
func ExtractPrefixedPayloads(screenText, prefix string) []string {
	cleaned := StripANSI(screenText)
	lines := strings.Split(cleaned, "\n")
	var out []string
	for idx, line := range lines {
		if strings.Contains(line, prefix) {
			if payload := collectWrappedPayload(lines, idx, prefix); payload != "" {
				out = append(out, payload)
			}
		}
	}
	return out
}

// CheckAckToolsScreen validates that the latest ACK_TOOLS= line includes all 6 canonical MCP tools.
func CheckAckToolsScreen(screenText string) AckToolsCheck {
	payloads := ExtractPrefixedPayloads(screenText, "ACK_TOOLS=")
	if len(payloads) == 0 {
		missing := make([]string, len(RequiredMCPTools))
		copy(missing, RequiredMCPTools)
		return AckToolsCheck{
			OK:      false,
			Missing: missing,
			Error:   "missing ACK_TOOLS= output line on captured PTY screen",
		}
	}
	best := payloads[len(payloads)-1]
	tokens := strings.FieldsFunc(best, func(r rune) bool {
		return unicode.IsSpace(r) || r == ',' || r == ';' || r == '`' || r == '|' || r == '│'
	})

	var matched, missing []string
	for _, tool := range RequiredMCPTools {
		found := false
		for _, tok := range tokens {
			if MatchesCanonicalTool(tok, tool) {
				found = true
				break
			}
		}
		if found {
			matched = append(matched, tool)
		} else {
			missing = append(missing, tool)
		}
	}
	if len(missing) > 0 {
		return AckToolsCheck{
			OK:      false,
			Matched: matched,
			Missing: missing,
			Error:   fmt.Sprintf("ACK_TOOLS= output missing required tools: %s", strings.Join(missing, ", ")),
		}
	}
	return AckToolsCheck{OK: true, Matched: matched}
}

// CheckSentinelOnScreen verifies sentinel appears on screenText (handling wrapped KEY=VALUE lines).
func CheckSentinelOnScreen(screenText, sentinel string) error {
	cleaned := StripANSI(screenText)
	for line := range strings.SplitSeq(cleaned, "\n") {
		if strings.Contains(line, sentinel) {
			return nil
		}
	}
	if key, expectedVal, ok := strings.Cut(sentinel, "="); ok {
		payloads := ExtractPrefixedPayloads(screenText, key+"=")
		if slices.ContainsFunc(payloads, func(p string) bool { return strings.Contains(p, expectedVal) }) {
			return nil
		}
	}
	return fmt.Errorf("missing sentinel %q on captured PTY screen", sentinel)
}

// MatchesInkOption matches Ink TUI selection cursors such as `❯ 1. Yes` or `> No, exit`.
func MatchesInkOption(screen, optionPrefix string) bool {
	cleaned := StripANSI(screen)
	for line := range strings.SplitSeq(cleaned, "\n") {
		trimmed := strings.TrimLeftFunc(line, unicode.IsSpace)
		var after string
		if rest, ok := strings.CutPrefix(trimmed, "❯"); ok {
			after = rest
		} else if rest, ok := strings.CutPrefix(trimmed, ">"); ok {
			after = rest
		} else {
			continue
		}
		rest := strings.TrimLeftFunc(after, unicode.IsSpace)
		digits := 0
		for digits < len(rest) && rest[digits] >= '0' && rest[digits] <= '9' {
			digits++
		}
		if digits > 0 && digits < len(rest) && rest[digits] == '.' {
			rest = strings.TrimLeftFunc(rest[digits+1:], unicode.IsSpace)
		}
		if strings.HasPrefix(rest, optionPrefix) {
			return true
		}
	}
	return false
}

// MatchesInkTrustPrompt reports whether screen shows an interactive folder/project trust prompt.
func MatchesInkTrustPrompt(screen string) bool {
	cleaned := StripANSI(screen)
	return strings.Contains(cleaned, "trust this folder") ||
		strings.Contains(cleaned, "Yes, proceed") ||
		strings.Contains(cleaned, "trust the contents of this project")
}

// MatchesInkBypassPrompt reports whether screen shows a bypass-permissions confirmation prompt.
func MatchesInkBypassPrompt(screen string) bool {
	cleaned := StripANSI(screen)
	return strings.Contains(cleaned, "Bypass Permissions mode") || strings.Contains(cleaned, "Yes, I accept")
}

// MatchesAgyThoughtPrompt reports whether screen shows agy's "Auto mode:" + "Thought for <N>" state.
func MatchesAgyThoughtPrompt(screen string) bool {
	cleaned := StripANSI(screen)
	if !strings.Contains(cleaned, "Auto mode:") {
		return false
	}
	const needle = "Thought for "
	offset := 0
	for {
		idx := strings.Index(cleaned[offset:], needle)
		if idx < 0 {
			return false
		}
		digitIdx := offset + idx + len(needle)
		if digitIdx < len(cleaned) && cleaned[digitIdx] >= '0' && cleaned[digitIdx] <= '9' {
			return true
		}
		offset = digitIdx
	}
}

// AckScreenStateKind classifies captured PTY screens while awaiting ACK_TOOLS=.
type AckScreenStateKind int

const (
	AckScreenMissingPrefix AckScreenStateKind = iota
	AckScreenIncomplete
	AckScreenComplete
)

// AckScreenState holds the classified screen state and optional error text.
type AckScreenState struct {
	Kind  AckScreenStateKind
	Error string
}

// ClassifyAckScreen projects AckToolsCheck into AckScreenState.
func ClassifyAckScreen(check AckToolsCheck) AckScreenState {
	if check.OK {
		return AckScreenState{Kind: AckScreenComplete}
	}
	if len(check.Matched) == 0 && strings.HasPrefix(check.Error, "missing ACK_TOOLS=") {
		return AckScreenState{Kind: AckScreenMissingPrefix}
	}
	errMsg := check.Error
	if errMsg == "" {
		errMsg = fmt.Sprintf("ACK_TOOLS= output missing required tools: %s", strings.Join(check.Missing, ", "))
	}
	return AckScreenState{Kind: AckScreenIncomplete, Error: errMsg}
}

// AckWaitPhase tracks grace-period state while waiting for ACK_TOOLS=.
type AckWaitPhase struct {
	InGrace       bool
	GraceDeadline time.Time
}

// AckWaitStepKind is the pure step decision from StepAckWait.
type AckWaitStepKind int

const (
	AckWaitContinue AckWaitStepKind = iota
	AckWaitVerified
	AckWaitFailed
	AckWaitTimedOut
)

// AckWaitStep is the result of one StepAckWait transition.
type AckWaitStep struct {
	Kind      AckWaitStepKind
	NextPhase AckWaitPhase
	Error     string
}

// StepAckWait advances the ACK_TOOLS= wait state machine purely.
func StepAckWait(
	phase AckWaitPhase,
	screenState AckScreenState,
	now, overallDeadline time.Time,
	graceWindow time.Duration,
) AckWaitStep {
	switch screenState.Kind {
	case AckScreenComplete:
		return AckWaitStep{Kind: AckWaitVerified}
	case AckScreenIncomplete:
		graceDeadline := phase.GraceDeadline
		if !phase.InGrace {
			graceDeadline = now.Add(graceWindow)
		}
		if !now.Before(graceDeadline) || !now.Before(overallDeadline) {
			return AckWaitStep{Kind: AckWaitFailed, Error: screenState.Error}
		}
		return AckWaitStep{
			Kind:      AckWaitContinue,
			NextPhase: AckWaitPhase{InGrace: true, GraceDeadline: graceDeadline},
		}
	default:
		if !now.Before(overallDeadline) {
			return AckWaitStep{Kind: AckWaitTimedOut}
		}
		return AckWaitStep{Kind: AckWaitContinue, NextPhase: phase}
	}
}
