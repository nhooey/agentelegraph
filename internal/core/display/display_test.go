package display_test

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

func strPtr(s string) *string { return &s }
func u16Ptr(v uint16) *uint16 { return &v }
func u64Ptr(v uint64) *uint64 { return &v }
func i64Ptr(v int64) *int64   { return &v }
func intPtr(v int) *int       { return &v }

func mustSID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func mustMID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func readGolden(t *testing.T, name string) string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join("testdata", name))
	if err != nil {
		t.Fatalf("readGolden(%s): %v", name, err)
	}
	return string(data)
}

func TestDisplayIRSemanticAssertions(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()

	// 1. MessageCard IR badges & body normalization (trailing blank lines stripped).
	card := display.BuildMessageCard(display.MessageCard{
		Prefix:      fmtCfg.InboundPrefix,
		PeerSession: "claude-reviewer",
		ThreadID:    strPtr("  PR review  "),
		ID:          57,
		SentAge:     strPtr("5m 10s ago"),
		Body:        "Line 1\n\nLine 2\n\n",
	}, fmtCfg)
	if card.Prefix != fmtCfg.InboundPrefix || len(card.Badges) != 4 {
		t.Fatalf("unexpected card header: %+v", card)
	}
	if card.Badges[0].Value != "claude-reviewer" || card.Badges[1].Value != "PR review" || card.Badges[1].Style != display.BadgeStyleQuoted || card.Badges[2].Value != "57" || card.Badges[3].Value != "5m 10s ago" {
		t.Fatalf("unexpected card badges: %+v", card.Badges)
	}
	if len(card.BodyLines) != 3 || card.BodyLines[0] != "Line 1" || card.BodyLines[1] != "" || card.BodyLines[2] != "Line 2" {
		t.Fatalf("unexpected normalized body lines: %+v", card.BodyLines)
	}

	// 2. Outbound confirmation IR distinguishes queued_for_peer vs local pending.
	remoteConf := display.BuildOutboundConfirmationCardWithState(fmtCfg.OutboundPrefix, "worker@node-b", nil, 9, core.DeliveryStateQueuedForPeer, fmtCfg)
	if remoteConf.Suffix == nil || *remoteConf.Suffix != "(queued_for_peer)" {
		t.Fatalf("expected (queued_for_peer) suffix, got %+v", remoteConf.Suffix)
	}
	localConf := display.BuildOutboundConfirmationCard(fmtCfg.OutboundPrefix, "bob", nil, 10, fmtCfg)
	if localConf.Suffix != nil {
		t.Fatalf("expected nil suffix for local confirmation, got %+v", localConf.Suffix)
	}

	// 3. Multi-recipient IR range compression (>=4 IDs -> first..=last) & dry-run.
	multi := display.BuildMultiMessageCard(display.MultiMessageCard{
		Prefix: fmtCfg.OutboundPrefix,
		Recipients: []display.MultiRecipientItem{
			{SessionID: "a", MessageID: i64Ptr(10)},
			{SessionID: "b", MessageID: i64Ptr(11)},
			{SessionID: "c", MessageID: i64Ptr(12)},
			{SessionID: "d", MessageID: i64Ptr(13)},
		},
		Body: "hello",
	}, fmtCfg)
	if multi.Badges[0].Value != "4 recipients" || multi.Badges[1].Value != "10..=13" {
		t.Fatalf("unexpected multi card badges: %+v", multi.Badges)
	}

	// 4. Broker alert IR for structured unread timeout & ack timeout.
	idle := core.RecipientStatusIdle
	unreadMeta := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: mustMID(t, 42),
		OriginalToSession: mustSID(t, "peer-b"),
		DeliveryState:     core.DeliveryStatePending,
		RecipientStatus:   &idle,
		WaitedSeconds:     300,
	}.ToMetadata()
	alertCard := display.BuildBrokerAlertCardParts(99, strPtr("deploy"), "single line fallback", unreadMeta, fmtCfg)
	if alertCard.Prefix != "⏳ ❯ Unread after 5m:" || alertCard.Suffix == nil || *alertCard.Suffix != "(still pending, idle)" || len(alertCard.BodyLines) != 0 {
		t.Fatalf("unexpected structured unread alert card: %+v", alertCard)
	}

	// 5. CallerAwarenessFooter IR filtering, truncation, aged totals, and resolved_outbound pass-through.
	awareness := query.CallerAwareness{
		PendingOutbound: []query.PendingOutboundSummary{
			{MessageID: mustMID(t, 1), ToSession: mustSID(t, "peer-a"), ThreadID: strPtr("\x1b[31m  review\nthread  \x1b[0m"), DeliveryState: core.DeliveryStatePending, AgeSeconds: 90, RecipientStatus: &idle, UnreadAlertInSeconds: u64Ptr(0)},
			{MessageID: mustMID(t, 2), ToSession: mustSID(t, "peer-b"), DeliveryState: core.DeliveryStatePending, AgeSeconds: 45, RecipientStatus: &idle},
			{MessageID: mustMID(t, 3), ToSession: mustSID(t, "peer-c"), DeliveryState: core.DeliveryStatePending, AgeSeconds: 10, RecipientStatus: &idle},
		},
		PendingOutboundTotal:     7,
		PendingOutboundAgedTotal: intPtr(4),
		PendingInboundCount:      2,
		ResolvedOutbound: []query.ResolvedOutboundSummary{
			{MessageID: mustMID(t, 99), ToSession: mustSID(t, "peer-z"), State: query.ResolvedOutboundDelivered, WaitedSeconds: u64Ptr(62)},
		},
	}
	footerCfg := fmtCfg
	footerCfg.OutboundUnreadMinAgeSeconds = 30
	footerCfg.OutboundUnreadMaxItems = 1
	footer := display.BuildCallerAwarenessFooter(awareness, footerCfg)
	if footer == nil || footer.Outbound == nil {
		t.Fatalf("expected non-nil footer and outbound section")
	}
	// Item #3 (age 10s < 30s) was filtered out, so eligible=2, total clamps to 2, maxItems=1, overflow=1.
	if footer.Outbound.TotalCount != 2 || len(footer.Outbound.Items) != 1 || footer.Outbound.OverflowCount != 1 {
		t.Fatalf("unexpected outbound awareness section: %+v", footer.Outbound)
	}
	if footer.Outbound.Items[0].ThreadID == nil || *footer.Outbound.Items[0].ThreadID != "review thread" {
		t.Fatalf("expected sanitized thread id, got %+v", footer.Outbound.Items[0].ThreadID)
	}
	if footer.PendingInboundCount == nil || *footer.PendingInboundCount != 2 {
		t.Fatalf("expected pending_inbound_count=2, got %+v", footer.PendingInboundCount)
	}
	if len(footer.Resolved) != 1 || footer.Resolved[0].State != query.ResolvedOutboundDelivered {
		t.Fatalf("unexpected resolved outbound items: %+v", footer.Resolved)
	}
}

func TestRuleWidthClamping(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()
	fmtCfg.RuleFallbackWidth = 80
	fmtCfg.RuleMaxWidth = 100

	if got := fmtCfg.EffectiveRuleWidth(nil); got != 80 {
		t.Fatalf("nil width should use fallback 80, got %d", got)
	}
	if got := fmtCfg.EffectiveRuleWidth(u16Ptr(0)); got != 80 {
		t.Fatalf("zero width should use fallback 80, got %d", got)
	}
	if got := fmtCfg.EffectiveRuleWidth(u16Ptr(60)); got != 60 {
		t.Fatalf("narrow width 60 should stay 60, got %d", got)
	}
	if got := fmtCfg.EffectiveRuleWidth(u16Ptr(160)); got != 100 {
		t.Fatalf("wide width 160 should clamp to rule_max_width 100, got %d", got)
	}

	fmtCfg.RuleFallbackWidth = 140
	if got := fmtCfg.EffectiveRuleWidth(nil); got != 100 {
		t.Fatalf("fallback > max should clamp to 100, got %d", got)
	}
}

func TestGoldenRenderMarkdownCard(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()
	card := display.BuildMessageCard(display.MessageCard{
		Prefix:      fmtCfg.InboundPrefix,
		PeerSession: "claude-reviewer",
		ThreadID:    strPtr("PR review"),
		ID:          57,
		SentAge:     strPtr("5m 10s ago"),
		Body:        "Looks good — one quick note:\n\n```rust\nlet ready = true;\n```\n\n",
	}, fmtCfg)

	got := display.RenderMarkdown(card, fmtCfg, nil)
	if strings.ContainsRune(got, '\x1b') {
		t.Fatalf("Markdown output must be ANSI-free: %q", got)
	}
	want := readGolden(t, "render_markdown_card.golden")
	if got != want {
		t.Fatalf("RenderMarkdown mismatch:\n--- got ---\n%s\n--- want ---\n%s", got, want)
	}

	// RenderPlain must be ANSI-free and backtick/frame-free.
	plain := display.RenderPlain(card, fmtCfg)
	if strings.ContainsRune(plain, '\x1b') || strings.Contains(plain, "╭") || strings.Contains(plain, "> ") {
		t.Fatalf("RenderPlain must be ANSI-free and unframed: %q", plain)
	}
}

func TestGoldenRenderTerminalBoxCard(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()
	card := display.BuildMessageCard(display.MessageCard{
		Prefix:      fmtCfg.OutboundPrefix,
		PeerSession: "peer-日本語",
		ThreadID:    strPtr("✨ release"),
		ID:          7,
		SentAge:     nil,
		Body:        "中文测试 cafe\u0301 ✅ ⚠️ ⏳ ✨ status ok\n\nWrapping long paragraph cleanly inside a narrow terminal box.",
	}, fmtCfg)

	plain := display.RenderTerminal(card, fmtCfg, false, u16Ptr(44))
	if strings.ContainsRune(plain, '\x1b') {
		t.Fatalf("uncolored terminal output must be ANSI-free: %q", plain)
	}
	for _, line := range strings.Split(plain, "\n") {
		if w := display.VisibleWidthANSI(line); w != 44 {
			t.Fatalf("terminal box line width = %d, want 44: %q", w, line)
		}
	}

	want := readGolden(t, "render_terminal_box_card.golden")
	if plain != want {
		t.Fatalf("RenderTerminal mismatch:\n--- got ---\n%s\n--- want ---\n%s", plain, want)
	}

	colored := display.RenderTerminal(card, fmtCfg, true, u16Ptr(44))
	if !strings.HasPrefix(colored, "\x1b[2m╭") {
		t.Fatalf("colored terminal box should start with dim border, got %q", colored)
	}
	if display.StripANSI(colored) != plain {
		t.Fatalf("StripANSI(colored) != plain")
	}
	for _, line := range strings.Split(colored, "\n") {
		if w := display.VisibleWidthANSI(line); w != 44 {
			t.Fatalf("colored terminal box line width = %d, want 44: %q", w, line)
		}
	}
}

func TestGoldenRenderSessionsTableUnicode(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()
	rows := []display.SessionRow{
		{SessionID: "peer-日本語", Vendor: "antigravity", UnreadCount: 0, Workspace: "🚀/repo-✨"},
		{SessionID: "cafe\u0301-ops", Vendor: "claude-code", UnreadCount: 42, Workspace: "中文/workspace"},
		{SessionID: "plain-ascii", Vendor: "codex", UnreadCount: 3, Workspace: "agentelegraph"},
	}
	table := display.BuildSessionsTable(rows, fmtCfg)

	plain := display.RenderTable(table, fmtCfg, display.PlainTarget())
	termNoColor := display.RenderTable(table, fmtCfg, display.TerminalTarget(false))
	if plain != termNoColor {
		t.Fatalf("plain and uncolored terminal tables should match")
	}
	if strings.ContainsRune(termNoColor, '\x1b') {
		t.Fatalf("uncolored table must be ANSI-free")
	}

	want := readGolden(t, "render_sessions_table_unicode.golden")
	if termNoColor != want {
		t.Fatalf("RenderTable mismatch:\n--- got ---\n%s\n--- want ---\n%s", termNoColor, want)
	}

	termColor := display.RenderTable(table, fmtCfg, display.TerminalTarget(true))
	if display.StripANSI(termColor) != termNoColor {
		t.Fatalf("StripANSI(colored table) != uncolored table")
	}
	if !strings.Contains(termColor, "\x1b[1m") || !strings.Contains(termColor, "\x1b[36m") {
		t.Fatalf("colored table missing bold header or cyan session styling")
	}
}

func TestWrapANSILineToWidthNonCSIEscapesTerminateCleanly(t *testing.T) {
	cases := []struct {
		name     string
		line     string
		maxWidth int
		wantText string
	}{
		{
			name:     "OSC 8 BEL-terminated hyperlink wraps words",
			line:     "\x1b]8;;https://example.com/path\x07click here to inspect\x1b]8;;\x07",
			maxWidth: 10,
			wantText: "click here to inspect",
		},
		{
			name:     "OSC 8 ST-terminated oversized hyperlink splits cleanly",
			line:     "\x1b]8;;https://example.com\x1b\\supercalifragilistic\x1b]8;;\x1b\\",
			maxWidth: 6,
			wantText: "supercalifragilistic",
		},
		{
			name:     "charset designation escape wraps cleanly",
			line:     "\x1b(Bhello world \x1b)0charsettest",
			maxWidth: 8,
			wantText: "hello world charsettest",
		},
		{
			name:     "trailing lone ESC in wrapped line terminates",
			line:     "alpha beta gamma\x1b",
			maxWidth: 8,
			wantText: "alpha beta gamma",
		},
		{
			name:     "trailing lone ESC in oversized word terminates",
			line:     "abcdefghij\x1b",
			maxWidth: 4,
			wantText: "abcdefghij",
		},
		{
			name:     "truncated charset and unterminated OSC terminate",
			line:     "prefix \x1b]8;;unterminated-link",
			maxWidth: 4,
			wantText: "prefix",
		},
		{
			name:     "two-byte escape and DCS control string with SGR carryover",
			line:     "\x1b[32m\x1b7\x1bP1$r0m\x1b\\colored words wrapping\x1b[0m",
			maxWidth: 10,
			wantText: "colored words wrapping",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			lines := display.WrapANSILineToWidth(tc.line, tc.maxWidth, true)
			if len(lines) == 0 {
				t.Fatalf("expected at least 1 wrapped line")
			}
			var stripped []string
			for _, ln := range lines {
				if w := display.VisibleWidthANSI(ln); w > tc.maxWidth {
					t.Fatalf("wrapped line width %d exceeds maxWidth %d: %q", w, tc.maxWidth, ln)
				}
				stripped = append(stripped, display.StripANSI(ln))
			}
			joined := strings.TrimSpace(strings.Join(stripped, " "))
			compactWant := strings.Join(strings.Fields(tc.wantText), "")
			compactGot := strings.Join(strings.Fields(joined), "")
			if compactGot != compactWant {
				t.Fatalf("stripped wrapped text = %q (lines=%q), want characters %q", joined, stripped, tc.wantText)
			}
		})
	}
}
