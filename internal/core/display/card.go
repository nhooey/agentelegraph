package display

import (
	"fmt"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

const markdownCardDividerChar = '┄'

// CardRenderContext holds shared formatting parameters for message card renderers.
type CardRenderContext struct {
	Fmt           DisplayFormat
	Target        RenderTarget
	TerminalWidth *uint16
}

// MessageCard holds content fields for building a single-peer message DisplayCard.
type MessageCard struct {
	Prefix      string
	PeerSession string
	ThreadID    *string
	ID          int64
	SentAge     *string
	Body        string
}

// MultiRecipientItem is one recipient entry in a multi-recipient outbound card.
type MultiRecipientItem struct {
	SessionID string
	MessageID *int64
}

// MultiMessageCard holds content fields for building a multi-recipient or dry-run outbound card.
type MultiMessageCard struct {
	Prefix     string
	Recipients []MultiRecipientItem
	ThreadID   *string
	Body       string
	DryRun     bool
}

func formatBadge(badge DisplayBadge, fmtCfg DisplayFormat, target RenderTarget) string {
	asCode := badge.Style == BadgeStyleCode
	asQuoted := badge.Style == BadgeStyleQuoted
	return formatDenotedField(badge.Emoji, fmtCfg.FieldConnector, badge.Value, asCode, asQuoted, target)
}

func threadBadge(threadID *string, fmtCfg DisplayFormat) *DisplayBadge {
	norm := normalizedThreadID(threadID)
	if norm == nil {
		return nil
	}
	style := BadgeStyleCode
	if fmtCfg.QuoteThread {
		style = BadgeStyleQuoted
	}
	return &DisplayBadge{
		Emoji: fmtCfg.ThreadEmoji,
		Value: *norm,
		Style: style,
	}
}

func messageHeaderBadges(peerSession string, threadID *string, id int64, sentAge *string, fmtCfg DisplayFormat) []DisplayBadge {
	badges := make([]DisplayBadge, 0, 4)
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SessionEmoji,
		Value: peerSession,
		Style: BadgeStyleCode,
	})
	if tb := threadBadge(threadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SequenceEmoji,
		Value: strconv.FormatInt(id, 10),
		Style: BadgeStyleCode,
	})
	if sentAge != nil {
		trimmed := strings.TrimSpace(*sentAge)
		if trimmed != "" {
			badges = append(badges, DisplayBadge{
				Emoji: ageEmoji,
				Value: trimmed,
				Style: BadgeStyleCode,
			})
		}
	}
	return badges
}

// BuildMessageCard builds a pure DisplayCard IR from MessageCard and DisplayFormat.
func BuildMessageCard(card MessageCard, fmtCfg DisplayFormat) DisplayCard {
	return DisplayCard{
		Prefix:             card.Prefix,
		Badges:             messageHeaderBadges(card.PeerSession, card.ThreadID, card.ID, card.SentAge, fmtCfg),
		BodyLines:          normalizedBodyLines(card.Body),
		UnderlineWhenEmpty: true,
	}
}

// BuildOutboundConfirmationCard builds a concise single-recipient outbound confirmation DisplayCard.
func BuildOutboundConfirmationCard(prefix, peerSession string, threadID *string, id int64, fmtCfg DisplayFormat) DisplayCard {
	return BuildOutboundConfirmationCardWithState(prefix, peerSession, threadID, id, core.DeliveryStatePending, fmtCfg)
}

// BuildOutboundConfirmationCardWithState builds a single-recipient outbound confirmation DisplayCard
// carrying "(queued_for_peer)" for remote outbox sends.
func BuildOutboundConfirmationCardWithState(prefix, peerSession string, threadID *string, id int64, state core.DeliveryState, fmtCfg DisplayFormat) DisplayCard {
	var suffix *string
	if state == core.DeliveryStateQueuedForPeer {
		s := "(queued_for_peer)"
		suffix = &s
	}
	return DisplayCard{
		Prefix: prefix,
		Badges: messageHeaderBadges(peerSession, threadID, id, nil, fmtCfg),
		Suffix: suffix,
	}
}

// BuildMultiMessageCard builds a pure DisplayCard IR for a multi-recipient or dry-run send.
func BuildMultiMessageCard(card MultiMessageCard, fmtCfg DisplayFormat) DisplayCard {
	count := len(card.Recipients)
	countLabel := fmt.Sprintf("%d recipients", count)
	if count == 1 {
		countLabel = "1 recipient"
	}

	badges := make([]DisplayBadge, 0, 3)
	badges = append(badges, DisplayBadge{
		Emoji: fmtCfg.SessionEmoji,
		Value: countLabel,
		Style: BadgeStyleCode,
	})
	if tb := threadBadge(card.ThreadID, fmtCfg); tb != nil {
		badges = append(badges, *tb)
	}

	ids := make([]int64, 0, len(card.Recipients))
	for _, r := range card.Recipients {
		if r.MessageID != nil {
			ids = append(ids, *r.MessageID)
		}
	}
	if !card.DryRun && len(ids) > 0 {
		var idSummary string
		switch len(ids) {
		case 1:
			idSummary = strconv.FormatInt(ids[0], 10)
		case 2:
			idSummary = fmt.Sprintf("%d, %d", ids[0], ids[1])
		case 3:
			idSummary = fmt.Sprintf("%d, %d, %d", ids[0], ids[1], ids[2])
		default:
			idSummary = fmt.Sprintf("%d..=%d", ids[0], ids[len(ids)-1])
		}
		badges = append(badges, DisplayBadge{
			Emoji: fmtCfg.SequenceEmoji,
			Value: idSummary,
			Style: BadgeStyleCode,
		})
	}

	prefix := card.Prefix
	label := "Recipients"
	if card.DryRun {
		prefix = card.Prefix + " [dry-run]"
		label = "Matched"
	}
	entries := make([]CardRecipient, len(card.Recipients))
	for i, r := range card.Recipients {
		var mid *int64
		if r.MessageID != nil {
			v := *r.MessageID
			mid = &v
		}
		entries[i] = CardRecipient{SessionID: r.SessionID, MessageID: mid}
	}

	return DisplayCard{
		Prefix:     prefix,
		Badges:     badges,
		Recipients: &CardRecipients{Label: label, Entries: entries},
		BodyLines:  normalizedBodyLines(card.Body),
	}
}

// BuildRevokeCard builds a pure DisplayCard IR for a local message revocation confirmation.
func BuildRevokeCard(toSession string, id int64, fmtCfg DisplayFormat) DisplayCard {
	return BuildRevokeCardWithRemote(toSession, id, false, fmtCfg)
}

// BuildRevokeCardWithRemote builds a pure DisplayCard IR for local or best-effort remote revocation.
func BuildRevokeCardWithRemote(toSession string, id int64, remoteRevokeQueued bool, fmtCfg DisplayFormat) DisplayCard {
	suffix := "revoked"
	if remoteRevokeQueued {
		suffix = "remote revoke queued (best-effort)"
	}
	return DisplayCard{
		Prefix: "↩️ ❯",
		Badges: []DisplayBadge{
			{Emoji: fmtCfg.SessionEmoji, Value: toSession, Style: BadgeStyleCode},
			{Emoji: fmtCfg.SequenceEmoji, Value: strconv.FormatInt(id, 10), Style: BadgeStyleCode},
		},
		Suffix: &suffix,
	}
}

// BuildRegistrationCard builds a pure DisplayCard IR for a session registration status line.
func BuildRegistrationCard(sessionID string, mode core.RegisterMode, durationMs *uint64, fmtCfg DisplayFormat) DisplayCard {
	var status string
	switch mode {
	case core.RegisterModeOnDemand:
		status = "registered, check inbox on demand"
	case core.RegisterModeSendOnly:
		status = "registered, send-only"
	default:
		status = "listening for inbound messages"
	}
	suffix := status
	if durationMs != nil {
		suffix = fmt.Sprintf("%s (%s)", status, FormatHumantimeMs(*durationMs))
	}
	return DisplayCard{
		Prefix: fmtCfg.RegisterPrefix,
		Badges: []DisplayBadge{
			{Emoji: fmtCfg.SessionEmoji, Value: sessionID, Style: BadgeStyleCode},
		},
		Suffix: &suffix,
	}
}

func formatHeaderLine(card DisplayCard, fmtCfg DisplayFormat, target RenderTarget) string {
	metaParts := make([]string, len(card.Badges))
	for i, badge := range card.Badges {
		metaParts[i] = formatBadge(badge, fmtCfg, target)
	}
	meta := strings.Join(metaParts, fmtCfg.GroupSeparator)

	prefix := card.Prefix
	if !target.UsesColor() {
		prefix = StripANSI(prefix)
	}
	base := prefix
	if meta != "" {
		base = prefix + " " + meta
	}
	if card.Suffix != nil {
		s := *card.Suffix
		if !target.UsesColor() {
			s = StripANSI(s)
		}
		return base + " " + s
	}
	return base
}

func formatRecipientsLine(recipients CardRecipients, target RenderTarget) string {
	if len(recipients.Entries) == 0 {
		return recipients.Label + ": (none)"
	}
	parts := make([]string, len(recipients.Entries))
	for i, entry := range recipients.Entries {
		switch target.Kind {
		case RenderTargetKindMarkdown:
			span := formatMarkdownCodeSpan(entry.SessionID)
			if entry.MessageID != nil {
				parts[i] = fmt.Sprintf("%s (#%d)", span, *entry.MessageID)
			} else {
				parts[i] = span
			}
		case RenderTargetKindTerminal:
			sid := entry.SessionID
			if !target.Color {
				sid = StripANSI(sid)
			}
			if entry.MessageID != nil {
				parts[i] = fmt.Sprintf("%s (#%d)", sid, *entry.MessageID)
			} else {
				parts[i] = sid
			}
		default:
			sid := StripANSI(entry.SessionID)
			if entry.MessageID != nil {
				parts[i] = fmt.Sprintf("%s (#%d)", sid, *entry.MessageID)
			} else {
				parts[i] = sid
			}
		}
	}
	return recipients.Label + ": " + strings.Join(parts, ", ")
}

func markdownDividerWidth(headerLines []string, fmtCfg DisplayFormat, terminalWidth *uint16) int {
	maxWidth := max(int(fmtCfg.RuleMaxWidth), 3)
	capWidth := maxWidth
	if terminalWidth != nil && *terminalWidth > 0 {
		capWidth = min(int(*terminalWidth), maxWidth)
	}
	headerWidth := 1
	for _, line := range headerLines {
		if w := StripANSIAndBackticksWidth(line); w > headerWidth {
			headerWidth = w
		}
	}
	return max(min(headerWidth, max(capWidth-2, 1)), 1)
}

func formatMarkdownBlockquote(bodyLines []string) string {
	out := make([]string, len(bodyLines))
	for i, line := range bodyLines {
		if strings.TrimSpace(line) == "" {
			out[i] = ">"
		} else {
			out[i] = "> " + line
		}
	}
	return strings.Join(out, "\n")
}

func formatMarkdownBlockquoteCard(headerLines, bodyLines []string, fmtCfg DisplayFormat, terminalWidth *uint16) string {
	dividerWidth := markdownDividerWidth(headerLines, fmtCfg, terminalWidth)
	divider := "> " + repeatRuleChars(markdownCardDividerChar, dividerWidth)
	quotedBody := formatMarkdownBlockquote(bodyLines)

	out := make([]string, 0, len(headerLines)+2)
	for _, line := range headerLines {
		out = append(out, "> "+line)
	}
	out = append(out, divider, quotedBody)
	return strings.Join(out, "\n")
}

func renderBoxSection(section []string, innerWidth int, leftBorder, rightBorder string, color bool) []string {
	var out []string
	for _, raw := range section {
		wrapped := WrapANSILineToWidth(raw, innerWidth, color)
		for _, line := range wrapped {
			pad := max(innerWidth-VisibleWidthANSI(line), 0)
			out = append(out, leftBorder+line+strings.Repeat(" ", pad)+rightBorder)
		}
	}
	return out
}

func formatTerminalBoxLines(headerLines, bodyLines []string, fmtCfg DisplayFormat, color bool, terminalWidth *uint16) []string {
	const minBoxWidth = 20
	boxWidth := max(fmtCfg.EffectiveRuleWidth(terminalWidth), minBoxWidth)
	innerWidth := max(boxWidth-4, 1)
	barCh := firstRuneOr(fmtCfg.UnderlineChar, '─')
	bar := repeatRuleChars(barCh, boxWidth-2)

	var top, divider, leftBorder, rightBorder, bottom string
	if color {
		top = "\x1b[2m╭" + bar + "╮\x1b[0m"
		divider = "\x1b[2m├" + bar + "┤\x1b[0m"
		leftBorder = "\x1b[2m│\x1b[0m "
		rightBorder = " \x1b[2m│\x1b[0m"
		bottom = "\x1b[2m╰" + bar + "╯\x1b[0m"
	} else {
		top = "╭" + bar + "╮"
		divider = "├" + bar + "┤"
		leftBorder = "│ "
		rightBorder = " │"
		bottom = "╰" + bar + "╯"
	}

	lines := make([]string, 0, len(headerLines)+len(bodyLines)+3)
	lines = append(lines, top)
	lines = append(lines, renderBoxSection(headerLines, innerWidth, leftBorder, rightBorder, color)...)
	lines = append(lines, divider)
	lines = append(lines, renderBoxSection(bodyLines, innerWidth, leftBorder, rightBorder, color)...)
	lines = append(lines, bottom)
	return lines
}

func sanitizeLines(lines []string, strip bool) []string {
	if !strip {
		return lines
	}
	out := make([]string, len(lines))
	for i, line := range lines {
		out[i] = StripANSI(line)
	}
	return out
}

func appendWarnings(base string, warnings []string) string {
	if len(warnings) == 0 {
		return base
	}
	return base + "\n\n" + strings.Join(warnings, "\n")
}

func renderUnframedCard(headerLine string, recipientsLine *string, bodyLines []string, fmtCfg DisplayFormat, target RenderTarget, terminalWidth *uint16) string {
	norm := make([]string, len(bodyLines))
	for i, line := range bodyLines {
		if strings.TrimSpace(line) == "" {
			norm[i] = ""
		} else {
			norm[i] = line
		}
	}
	normalizedBody := strings.Join(norm, "\n")
	header := formatOptionalUnderline(headerLine, fmtCfg, target, terminalWidth)
	if recipientsLine != nil {
		return header + "\n" + *recipientsLine + "\n" + normalizedBody
	}
	if target.Kind == RenderTargetKindPlain || fmtCfg.UnderlineHeaders {
		return header + "\n" + normalizedBody
	}
	return header + "\n\n" + normalizedBody
}

// RenderMarkdown projects a DisplayCard into GFM Markdown output (zero ANSI escapes).
func RenderMarkdown(card DisplayCard, fmtCfg DisplayFormat, terminalWidth *uint16) string {
	target := MarkdownTarget()
	headerLine := formatHeaderLine(card, fmtCfg, target)
	var recipientsLine *string
	if card.Recipients != nil {
		s := formatRecipientsLine(*card.Recipients, target)
		recipientsLine = &s
	}
	bodyLines := sanitizeLines(card.BodyLines, true)
	warnings := sanitizeLines(card.Warnings, true)

	var base string
	switch {
	case len(bodyLines) == 0:
		if recipientsLine != nil {
			base = headerLine + "  \n" + *recipientsLine
		} else if card.UnderlineWhenEmpty {
			base = formatOptionalUnderline(headerLine, fmtCfg, target, terminalWidth)
		} else {
			base = headerLine
		}
	case fmtCfg.FrameBody:
		headerRefs := []string{headerLine}
		if recipientsLine != nil {
			headerRefs = append(headerRefs, *recipientsLine)
		}
		base = formatMarkdownBlockquoteCard(headerRefs, bodyLines, fmtCfg, terminalWidth)
	default:
		base = renderUnframedCard(headerLine, recipientsLine, bodyLines, fmtCfg, target, terminalWidth)
	}
	return appendWarnings(base, warnings)
}

// RenderTerminal projects a DisplayCard into terminal output (rounded box frame or unframed).
func RenderTerminal(card DisplayCard, fmtCfg DisplayFormat, color bool, terminalWidth *uint16) string {
	target := TerminalTarget(color)
	headerLine := formatHeaderLine(card, fmtCfg, target)
	var recipientsLine *string
	if card.Recipients != nil {
		s := formatRecipientsLine(*card.Recipients, target)
		recipientsLine = &s
	}
	bodyLines := sanitizeLines(card.BodyLines, !color)
	warnings := sanitizeLines(card.Warnings, !color)

	var base string
	switch {
	case len(bodyLines) == 0:
		if recipientsLine != nil {
			base = headerLine + "\n" + *recipientsLine
		} else if card.UnderlineWhenEmpty {
			base = formatOptionalUnderline(headerLine, fmtCfg, target, terminalWidth)
		} else {
			base = headerLine
		}
	case fmtCfg.FrameBody:
		headerRefs := []string{headerLine}
		if recipientsLine != nil {
			headerRefs = append(headerRefs, *recipientsLine)
		}
		base = strings.Join(formatTerminalBoxLines(headerRefs, bodyLines, fmtCfg, color, terminalWidth), "\n")
	default:
		base = renderUnframedCard(headerLine, recipientsLine, bodyLines, fmtCfg, target, terminalWidth)
	}
	return appendWarnings(base, warnings)
}

// RenderPlain projects a DisplayCard into compact plain text (no backticks, frames, or ANSI escapes).
func RenderPlain(card DisplayCard, fmtCfg DisplayFormat) string {
	target := PlainTarget()
	headerLine := formatHeaderLine(card, fmtCfg, target)
	var recipientsLine *string
	if card.Recipients != nil {
		s := formatRecipientsLine(*card.Recipients, target)
		recipientsLine = &s
	}
	bodyLines := sanitizeLines(card.BodyLines, true)
	warnings := sanitizeLines(card.Warnings, true)

	var base string
	if len(bodyLines) == 0 {
		if recipientsLine != nil {
			base = headerLine + "\n" + *recipientsLine
		} else {
			base = headerLine
		}
	} else {
		base = renderUnframedCard(headerLine, recipientsLine, bodyLines, fmtCfg, target, nil)
	}
	return appendWarnings(base, warnings)
}

// RenderCard projects a DisplayCard using the target and width in CardRenderContext.
func RenderCard(card DisplayCard, ctx CardRenderContext) string {
	switch ctx.Target.Kind {
	case RenderTargetKindPlain:
		return RenderPlain(card, ctx.Fmt)
	case RenderTargetKindMarkdown:
		return RenderMarkdown(card, ctx.Fmt, ctx.TerminalWidth)
	default:
		return RenderTerminal(card, ctx.Fmt, ctx.Target.Color, ctx.TerminalWidth)
	}
}

// FormatMessageCard builds and renders a single-peer MessageCard.
func FormatMessageCard(card MessageCard, ctx CardRenderContext) string {
	return RenderCard(BuildMessageCard(card, ctx.Fmt), ctx)
}

// FormatOutboundConfirmationWithState builds and renders an outbound confirmation header.
func FormatOutboundConfirmationWithState(prefix, peerSession string, threadID *string, id int64, state core.DeliveryState, fmtCfg DisplayFormat, target RenderTarget) string {
	return RenderCard(
		BuildOutboundConfirmationCardWithState(prefix, peerSession, threadID, id, state, fmtCfg),
		CardRenderContext{Fmt: fmtCfg, Target: target},
	)
}
