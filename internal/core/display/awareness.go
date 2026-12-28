package display

import (
	"fmt"
	"strings"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// MaxAwarenessThreadWidth is the maximum visible terminal columns rendered for a thread subject
// inside a single-line caller awareness footer before truncating with "…".
const MaxAwarenessThreadWidth = 48

// OutboundAwarenessItem is one pending or queued_for_peer outbound message projected for the footer.
type OutboundAwarenessItem struct {
	MessageID            core.MessageId
	ToSession            core.SessionId
	ThreadID             *string
	DeliveryState        core.DeliveryState
	RecipientStatus      *core.RecipientStatus
	AgeSeconds           uint64
	UnreadAlertInSeconds *uint64
}

// OutboundAwarenessSection is the outbound-unread summary segment inside CallerAwarenessFooter.
type OutboundAwarenessSection struct {
	TotalCount    int
	Items         []OutboundAwarenessItem
	OverflowCount int
}

// ResolvedOutboundAwarenessItem is one previously surfaced unread outbound message that has since
// been delivered or revoked, projected for the caller awareness footer.
type ResolvedOutboundAwarenessItem struct {
	MessageID     core.MessageId
	ToSession     core.SessionId
	ThreadID      *string
	State         query.ResolvedOutboundState
	WaitedSeconds *uint64
}

// CallerAwarenessFooter is the pure structured IR for the compact caller awareness footer.
type CallerAwarenessFooter struct {
	Resolved            []ResolvedOutboundAwarenessItem
	Outbound            *OutboundAwarenessSection
	PendingInboundCount *int
}

func normalizeAwarenessThreadID(threadID *string) *string {
	if threadID == nil {
		return nil
	}
	stripped := StripANSI(*threadID)
	var b strings.Builder
	b.Grow(len(stripped))
	for _, r := range stripped {
		if unicode.IsSpace(r) {
			b.WriteByte(' ')
		} else if !unicode.IsControl(r) {
			b.WriteRune(r)
		}
	}
	fields := strings.Fields(b.String())
	if len(fields) == 0 {
		return nil
	}
	truncated := TruncateDisplayWidth(strings.Join(fields, " "), MaxAwarenessThreadWidth)
	return &truncated
}

func projectOutboundItem(item query.PendingOutboundSummary) OutboundAwarenessItem {
	var status *core.RecipientStatus
	if item.RecipientStatus != nil {
		st := *item.RecipientStatus
		status = &st
	}
	var alertIn *uint64
	if item.UnreadAlertInSeconds != nil {
		v := *item.UnreadAlertInSeconds
		alertIn = &v
	}
	state := item.DeliveryState
	if state == "" {
		state = core.DeliveryStatePending
	}
	return OutboundAwarenessItem{
		MessageID:            item.MessageID,
		ToSession:            item.ToSession,
		ThreadID:             normalizeAwarenessThreadID(item.ThreadID),
		DeliveryState:        state,
		RecipientStatus:      status,
		AgeSeconds:           item.AgeSeconds,
		UnreadAlertInSeconds: alertIn,
	}
}

func projectResolvedItem(item query.ResolvedOutboundSummary) ResolvedOutboundAwarenessItem {
	var waited *uint64
	if item.State == query.ResolvedOutboundDelivered && item.WaitedSeconds != nil {
		v := *item.WaitedSeconds
		waited = &v
	}
	return ResolvedOutboundAwarenessItem{
		MessageID:     item.MessageID,
		ToSession:     item.ToSession,
		ThreadID:      normalizeAwarenessThreadID(item.ThreadID),
		State:         item.State,
		WaitedSeconds: waited,
	}
}

func buildOutboundSection(awareness query.CallerAwareness, fmtCfg DisplayFormat) *OutboundAwarenessSection {
	if !fmtCfg.OutboundUnreadFooter || awareness.PendingOutboundTotal == 0 {
		return nil
	}
	if len(awareness.PendingOutbound) == 0 {
		if fmtCfg.OutboundUnreadMinAgeSeconds == 0 {
			return &OutboundAwarenessSection{
				TotalCount:    awareness.PendingOutboundTotal,
				Items:         []OutboundAwarenessItem{},
				OverflowCount: 0,
			}
		}
		return nil
	}

	eligible := make([]OutboundAwarenessItem, 0, len(awareness.PendingOutbound))
	for _, item := range awareness.PendingOutbound {
		if item.AgeSeconds >= fmtCfg.OutboundUnreadMinAgeSeconds {
			eligible = append(eligible, projectOutboundItem(item))
		}
	}
	if len(eligible) == 0 {
		return nil
	}

	var totalCount int
	switch {
	case len(eligible) < len(awareness.PendingOutbound):
		totalCount = len(eligible)
	case fmtCfg.OutboundUnreadMinAgeSeconds > 0 && awareness.PendingOutboundAgedTotal != nil:
		totalCount = max(*awareness.PendingOutboundAgedTotal, len(eligible))
	default:
		totalCount = max(awareness.PendingOutboundTotal, len(eligible))
	}

	maxItems := max(fmtCfg.OutboundUnreadMaxItems, 1)
	items := eligible
	if len(items) > maxItems {
		items = items[:maxItems]
	}
	overflow := max(totalCount-len(items), 0)

	return &OutboundAwarenessSection{
		TotalCount:    totalCount,
		Items:         items,
		OverflowCount: overflow,
	}
}

// BuildCallerAwarenessFooter builds a pure CallerAwarenessFooter IR from awareness and fmtCfg,
// returning nil when empty, disabled, or fully filtered out by min-age settings.
// One-time resolved_outbound items always pass through regardless of footer toggle settings.
func BuildCallerAwarenessFooter(awareness query.CallerAwareness, fmtCfg DisplayFormat) *CallerAwarenessFooter {
	if awareness.IsEmpty() {
		return nil
	}

	resolved := make([]ResolvedOutboundAwarenessItem, 0, len(awareness.ResolvedOutbound))
	for _, item := range awareness.ResolvedOutbound {
		resolved = append(resolved, projectResolvedItem(item))
	}
	outbound := buildOutboundSection(awareness, fmtCfg)

	var pendingInbound *int
	if fmtCfg.InboundUnreadFooter && awareness.PendingInboundCount > 0 {
		c := awareness.PendingInboundCount
		pendingInbound = &c
	}

	if len(resolved) == 0 && outbound == nil && pendingInbound == nil {
		return nil
	}
	return &CallerAwarenessFooter{
		Resolved:            resolved,
		Outbound:            outbound,
		PendingInboundCount: pendingInbound,
	}
}

func formatAwarenessTarget(messageID core.MessageId, toSession core.SessionId, threadID *string) string {
	if threadID != nil {
		return fmt.Sprintf("#%s → %s: %s", messageID, toSession, *threadID)
	}
	return fmt.Sprintf("#%s → %s", messageID, toSession)
}

func outboundStatusLabel(state core.DeliveryState, status *core.RecipientStatus) string {
	if state == core.DeliveryStateQueuedForPeer {
		return string(core.DeliveryStateQueuedForPeer)
	}
	if state == core.DeliveryStatePending {
		if status != nil {
			return string(*status)
		}
		return string(core.DeliveryStatePending)
	}
	return string(state)
}

func renderOutboundItem(item OutboundAwarenessItem) string {
	target := formatAwarenessTarget(item.MessageID, item.ToSession, item.ThreadID)
	status := outboundStatusLabel(item.DeliveryState, item.RecipientStatus)
	age := FormatDurationSeconds(item.AgeSeconds)
	if item.UnreadAlertInSeconds == nil {
		return fmt.Sprintf("%s (%s, %s ago)", target, status, age)
	}
	if *item.UnreadAlertInSeconds == 0 {
		return fmt.Sprintf("%s (%s, %s ago, alert due)", target, status, age)
	}
	return fmt.Sprintf("%s (%s, %s ago, alert in %s)", target, status, age, FormatDurationSeconds(*item.UnreadAlertInSeconds))
}

func renderOutboundSection(section OutboundAwarenessSection) string {
	if len(section.Items) == 0 {
		return fmt.Sprintf("⏳ Unread outbound (%d)", section.TotalCount)
	}
	parts := make([]string, 0, len(section.Items)+1)
	for _, item := range section.Items {
		parts = append(parts, renderOutboundItem(item))
	}
	if section.OverflowCount > 0 {
		parts = append(parts, fmt.Sprintf("+%d more", section.OverflowCount))
	}
	return fmt.Sprintf("⏳ Unread outbound (%d): %s", section.TotalCount, strings.Join(parts, " · "))
}

// RenderCallerAwarenessFooter projects a CallerAwarenessFooter IR into a single compact footer line.
func RenderCallerAwarenessFooter(footer CallerAwarenessFooter) string {
	var deliveredParts []string
	var revokedParts []string
	for _, item := range footer.Resolved {
		target := formatAwarenessTarget(item.MessageID, item.ToSession, item.ThreadID)
		switch item.State {
		case query.ResolvedOutboundDelivered:
			if item.WaitedSeconds != nil {
				deliveredParts = append(deliveredParts, fmt.Sprintf("%s (after %s)", target, FormatDurationSeconds(*item.WaitedSeconds)))
			} else {
				deliveredParts = append(deliveredParts, target)
			}
		case query.ResolvedOutboundRevoked:
			revokedParts = append(revokedParts, target)
		}
	}

	segments := make([]string, 0, 4)
	if len(deliveredParts) > 0 {
		segments = append(segments, "✅ Read: "+strings.Join(deliveredParts, " · "))
	}
	if len(revokedParts) > 0 {
		segments = append(segments, "↩️ Revoked: "+strings.Join(revokedParts, " · "))
	}
	if footer.Outbound != nil {
		segments = append(segments, renderOutboundSection(*footer.Outbound))
	}
	if footer.PendingInboundCount != nil {
		segments = append(segments, fmt.Sprintf("📬 %d unread inbound waiting", *footer.PendingInboundCount))
	}
	return strings.Join(segments, " | ")
}

// FormatCallerAwarenessFooter formats awareness into an optional compact footer line.
func FormatCallerAwarenessFooter(awareness query.CallerAwareness, fmtCfg DisplayFormat) *string {
	footer := BuildCallerAwarenessFooter(awareness, fmtCfg)
	if footer == nil {
		return nil
	}
	rendered := RenderCallerAwarenessFooter(*footer)
	return &rendered
}

// AppendAwarenessFooter appends the formatted caller awareness footer below rendered when non-empty.
func AppendAwarenessFooter(rendered string, awareness *query.CallerAwareness, fmtCfg DisplayFormat) string {
	if awareness == nil {
		return rendered
	}
	footer := FormatCallerAwarenessFooter(*awareness, fmtCfg)
	if footer == nil {
		return rendered
	}
	trimmed := strings.TrimRight(rendered, "\n")
	if trimmed == "" {
		return *footer
	}
	return trimmed + "\n\n" + *footer
}
