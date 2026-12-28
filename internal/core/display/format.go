package display

import (
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

const ageEmoji = "🕒"

// ProgrammaticRenderPolicy controls whether verbatim rendered Markdown echoes are suppressed
// when a harness can display broker cards programmatically.
type ProgrammaticRenderPolicy string

const (
	ProgrammaticRenderAuto   ProgrammaticRenderPolicy = "auto"
	ProgrammaticRenderAlways ProgrammaticRenderPolicy = "always"
	ProgrammaticRenderNever  ProgrammaticRenderPolicy = "never"
)

// DisplayCapability classifies how an interactive agent harness displays broker cards.
type DisplayCapability string

const (
	DisplayCapabilityProgrammaticInlineMarkdown DisplayCapability = "programmatic_inline_markdown"
	DisplayCapabilityProgrammaticChannelAndHook DisplayCapability = "programmatic_channel_and_hook"
	DisplayCapabilityProgrammaticTuiToast       DisplayCapability = "programmatic_tui_toast"
	DisplayCapabilitySkillEcho                  DisplayCapability = "skill_echo"
)

// IsProgrammatic reports whether the harness displays broker cards programmatically.
func (c DisplayCapability) IsProgrammatic() bool {
	switch c {
	case DisplayCapabilityProgrammaticInlineMarkdown,
		DisplayCapabilityProgrammaticChannelAndHook,
		DisplayCapabilityProgrammaticTuiToast:
		return true
	default:
		return false
	}
}

// ShouldEchoRendered resolves whether the broker should emit echo_rendered: true under policy.
func (c DisplayCapability) ShouldEchoRendered(policy ProgrammaticRenderPolicy) bool {
	switch policy {
	case ProgrammaticRenderAlways:
		return false
	case ProgrammaticRenderNever:
		return true
	default:
		return !c.IsProgrammatic()
	}
}

// DisplayFormat holds message and session list display formatting configuration.
type DisplayFormat struct {
	RegisterPrefix              string                   `json:"register_prefix"`
	InboundPrefix               string                   `json:"inbound_prefix"`
	OutboundPrefix              string                   `json:"outbound_prefix"`
	SessionsPrefix              string                   `json:"sessions_prefix"`
	UnreadAlertPrefix           string                   `json:"unread_alert_prefix"`
	SessionEmoji                string                   `json:"session_emoji"`
	ThreadEmoji                 string                   `json:"thread_emoji"`
	SequenceEmoji               string                   `json:"sequence_emoji"`
	FieldConnector              string                   `json:"field_connector"`
	GroupSeparator              string                   `json:"group_separator"`
	QuoteThread                 bool                     `json:"quote_thread"`
	UnderlineHeaders            bool                     `json:"underline_headers"`
	UnderlineChar               string                   `json:"underline_char"`
	FrameBody                   bool                     `json:"frame_body"`
	RuleMaxWidth                uint16                   `json:"rule_max_width"`
	RuleFallbackWidth           uint16                   `json:"rule_fallback_width"`
	ProgrammaticRender          ProgrammaticRenderPolicy `json:"programmatic_render"`
	OutboundUnreadFooter        bool                     `json:"outbound_unread_footer"`
	OutboundUnreadMinAgeSeconds uint64                   `json:"outbound_unread_min_age_seconds"`
	OutboundUnreadMaxItems      int                      `json:"outbound_unread_max_items"`
	InboundUnreadFooter         bool                     `json:"inbound_unread_footer"`
}

// DefaultDisplayFormat returns the shipped default DisplayFormat matching config/defaults.yaml.
func DefaultDisplayFormat() DisplayFormat {
	return DisplayFormat{
		RegisterPrefix:              "📡 ❯",
		InboundPrefix:               "📩 ❮❮❮",
		OutboundPrefix:              "📤 ❯❯❯",
		SessionsPrefix:              "📋 ❯",
		UnreadAlertPrefix:           "⏳ ❯",
		SessionEmoji:                "🤖",
		ThreadEmoji:                 "🧵",
		SequenceEmoji:               "🔖",
		FieldConnector:              "·",
		GroupSeparator:              "  ",
		QuoteThread:                 true,
		UnderlineHeaders:            true,
		UnderlineChar:               "─",
		FrameBody:                   true,
		RuleMaxWidth:                120,
		RuleFallbackWidth:           80,
		ProgrammaticRender:          ProgrammaticRenderAuto,
		OutboundUnreadFooter:        true,
		OutboundUnreadMinAgeSeconds: 30,
		OutboundUnreadMaxItems:      5,
		InboundUnreadFooter:         true,
	}
}

// EffectiveRuleWidth resolves the horizontal rule, card border, and header underline width in columns.
func (f DisplayFormat) EffectiveRuleWidth(terminalWidth *uint16) int {
	maxWidth := max(int(f.RuleMaxWidth), 1)
	var width int
	if terminalWidth != nil && *terminalWidth > 0 {
		width = min(int(*terminalWidth), maxWidth)
	} else {
		width = min(int(f.RuleFallbackWidth), maxWidth)
	}
	return max(width, 1)
}

// ParseColumnsEnv parses an optional COLUMNS environment value into a positive terminal column width.
func ParseColumnsEnv(raw *string) *uint16 {
	if raw == nil {
		return nil
	}
	parsed, err := strconv.ParseUint(strings.TrimSpace(*raw), 10, 32)
	if err != nil || parsed == 0 {
		return nil
	}
	var w uint16
	if parsed > math.MaxUint16 {
		w = math.MaxUint16
	} else {
		w = uint16(parsed)
	}
	return &w
}

// RenderTargetKind distinguishes plain, Markdown, and terminal output targets.
type RenderTargetKind string

const (
	RenderTargetKindPlain    RenderTargetKind = "plain"
	RenderTargetKindMarkdown RenderTargetKind = "markdown"
	RenderTargetKindTerminal RenderTargetKind = "terminal"
)

// RenderTarget selects the output format and optional ANSI color capability.
type RenderTarget struct {
	Kind  RenderTargetKind
	Color bool
}

// PlainTarget returns RenderTarget for compact plain text (zero ANSI, backticks, or frames).
func PlainTarget() RenderTarget {
	return RenderTarget{Kind: RenderTargetKindPlain}
}

// MarkdownTarget returns RenderTarget for clean GFM Markdown (zero ANSI).
func MarkdownTarget() RenderTarget {
	return RenderTarget{Kind: RenderTargetKindMarkdown}
}

// TerminalTarget returns RenderTarget for Unicode box-drawn terminal output with optional ANSI styling.
func TerminalTarget(color bool) RenderTarget {
	return RenderTarget{Kind: RenderTargetKindTerminal, Color: color}
}

// UsesColor reports whether this target permits ANSI color/styling escapes.
func (t RenderTarget) UsesColor() bool {
	return t.Kind == RenderTargetKindTerminal && t.Color
}

// PreviewMode selects caller preference for RenderTarget detection.
type PreviewMode string

const (
	PreviewModeAuto     PreviewMode = "auto"
	PreviewModeTerminal PreviewMode = "terminal"
	PreviewModeMarkdown PreviewMode = "markdown"
)

// DetectRenderTarget chooses between Markdown and Terminal targets based on mode and environment.
func DetectRenderTarget(mode PreviewMode, isTTY, inAgentContext, noColor bool) RenderTarget {
	switch mode {
	case PreviewModeMarkdown:
		return MarkdownTarget()
	case PreviewModeTerminal:
		return TerminalTarget(!noColor)
	default:
		if inAgentContext || !isTTY {
			return MarkdownTarget()
		}
		return TerminalTarget(!noColor)
	}
}

// DetectTerminalTableTarget selects terminal box-drawn table output with color only on TTY without NO_COLOR.
func DetectTerminalTableTarget(isTTY, noColor bool) RenderTarget {
	return TerminalTarget(isTTY && !noColor)
}

func collapseNewlines(value string) string {
	if !strings.ContainsAny(value, "\r\n") {
		return value
	}
	s := strings.ReplaceAll(value, "\r\n", " ")
	s = strings.ReplaceAll(s, "\n", " ")
	s = strings.ReplaceAll(s, "\r", " ")
	return s
}

func maxBacktickRun(value string) int {
	maxRun := 0
	cur := 0
	for _, r := range value {
		if r == '`' {
			cur++
			if cur > maxRun {
				maxRun = cur
			}
		} else {
			cur = 0
		}
	}
	return maxRun
}

func formatMarkdownCodeSpan(value string) string {
	clean := collapseNewlines(StripANSI(value))
	fence := strings.Repeat("`", maxBacktickRun(clean)+1)
	needsPadding := strings.HasPrefix(clean, "`") ||
		strings.HasSuffix(clean, "`") ||
		(strings.HasPrefix(clean, " ") && strings.HasSuffix(clean, " ") && strings.Trim(clean, " ") != "")
	if needsPadding {
		return fence + " " + clean + " " + fence
	}
	return fence + clean + fence
}

func formatMarkdownTableCodeCell(value string) string {
	clean := collapseNewlines(StripANSI(value))
	pipeEscaped := strings.ReplaceAll(clean, "|", `\|`)
	return formatMarkdownCodeSpan(pipeEscaped)
}

func normalizedThreadID(threadID *string) *string {
	if threadID == nil {
		return nil
	}
	trimmed := strings.TrimSpace(*threadID)
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

func normalizedBodyLines(body string) []string {
	if strings.TrimSpace(body) == "" {
		return nil
	}
	cleaned := strings.ReplaceAll(body, "\r\n", "\n")
	cleaned = strings.TrimSuffix(cleaned, "\n")
	lines := strings.Split(cleaned, "\n")
	end := len(lines)
	for end > 0 && strings.TrimSpace(lines[end-1]) == "" {
		end--
	}
	return lines[:end]
}

func formatDenotedField(emoji, connector, value string, asCode, asQuoted bool, target RenderTarget) string {
	var styled string
	switch target.Kind {
	case RenderTargetKindPlain:
		clean := collapseNewlines(StripANSI(value))
		if asQuoted {
			styled = `"` + clean + `"`
		} else {
			styled = clean
		}
	case RenderTargetKindMarkdown:
		clean := collapseNewlines(StripANSI(value))
		if asQuoted {
			styled = formatMarkdownCodeSpan(`"` + clean + `"`)
		} else if asCode {
			styled = formatMarkdownCodeSpan(clean)
		} else {
			styled = clean
		}
	default:
		var raw string
		if target.Color {
			if asQuoted {
				raw = `"` + value + `"`
			} else {
				raw = value
			}
		} else {
			clean := collapseNewlines(StripANSI(value))
			if asQuoted {
				raw = `"` + clean + `"`
			} else {
				raw = clean
			}
		}
		if target.Color && (asQuoted || asCode) {
			styled = "\x1b[36m" + raw + "\x1b[0m"
		} else {
			styled = raw
		}
	}
	if emoji == "" {
		return styled
	}
	return emoji + connector + styled
}

func repeatRuleChars(ch rune, columns int) string {
	chWidth := max(displayWidthRune(ch), 1)
	count := columns / chWidth
	if count <= 0 {
		return ""
	}
	return strings.Repeat(string(ch), count)
}

func firstRuneOr(s string, fallback rune) rune {
	for _, r := range s {
		return r
	}
	return fallback
}

func formatOptionalUnderline(header string, fmtCfg DisplayFormat, target RenderTarget, terminalWidth *uint16) string {
	if target.Kind == RenderTargetKindPlain || !fmtCfg.UnderlineHeaders {
		return header
	}
	ch := firstRuneOr(fmtCfg.UnderlineChar, '─')
	bar := repeatRuleChars(ch, fmtCfg.EffectiveRuleWidth(terminalWidth))
	switch target.Kind {
	case RenderTargetKindMarkdown:
		return header + "  \n" + bar + "  "
	case RenderTargetKindTerminal:
		if target.Color {
			return header + "\n\x1b[2m" + bar + "\x1b[0m"
		}
		return header + "\n" + bar
	default:
		return header
	}
}

// FormatRelativeAge formats a human-readable relative age between now and then.
func FormatRelativeAge(now, then core.TimestampMs) string {
	diffMs := core.ElapsedMsSince(now, then)
	secs := diffMs / 1_000
	switch {
	case secs < 5:
		return "just now"
	case secs < 60:
		return fmt.Sprintf("%ds ago", secs)
	case secs < 3_600:
		mins := secs / 60
		rem := secs % 60
		if rem == 0 {
			return fmt.Sprintf("%dm ago", mins)
		}
		return fmt.Sprintf("%dm %ds ago", mins, rem)
	case secs < 86_400:
		hours := secs / 3_600
		mins := (secs % 3_600) / 60
		if mins == 0 {
			return fmt.Sprintf("%dh ago", hours)
		}
		return fmt.Sprintf("%dh %dm ago", hours, mins)
	default:
		days := secs / 86_400
		hours := (secs % 86_400) / 3_600
		if hours == 0 {
			return fmt.Sprintf("%dd ago", days)
		}
		return fmt.Sprintf("%dd %dh ago", days, hours)
	}
}

// FormatUTCTimestamp formats a Unix millisecond timestamp as YYYY-MM-DD HH:MM:SS UTC.
func FormatUTCTimestamp(ts core.TimestampMs) string {
	secs := ts.Int64() / 1_000
	return time.Unix(secs, 0).UTC().Format("2006-01-02 15:04:05 UTC")
}

// FormatHumantimeMs formats a millisecond duration into a compact human-readable string.
func FormatHumantimeMs(ms uint64) string {
	return alerts.FormatHumantimeMs(ms)
}

// FormatDurationSeconds formats whole seconds into a compact human-readable string.
func FormatDurationSeconds(seconds uint64) string {
	return alerts.FormatDurationSeconds(seconds)
}
