package cli

import (
	"fmt"
	"sort"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

const bodyPreviewMaxRunes = 60

// CellTone tags a table cell with semantic ANSI color intent.
type CellTone int

const (
	ToneDefault CellTone = iota
	ToneSession
	ToneGood
	ToneWarn
	ToneDanger
	ToneMuted
)

// StyledCell is a single aligned and semantically tagged cell inside QueryTableIR.
type StyledCell struct {
	Text  string
	Align display.ColumnAlign
	Tone  CellTone
}

// QueryTableIR is the pure structured table intermediate representation for any QueryResponse view.
type QueryTableIR struct {
	EmptyMessage string
	Columns      []display.TableColumn
	Rows         [][]StyledCell
}

func recipientStatusTone(status core.RecipientStatus) CellTone {
	switch status {
	case core.RecipientStatusListening:
		return ToneGood
	case core.RecipientStatusIdle:
		return ToneWarn
	case core.RecipientStatusStale:
		return ToneDanger
	default:
		return ToneDefault
	}
}

func deliveryStateTone(state core.DeliveryState) CellTone {
	switch state {
	case core.DeliveryStateQueuedForPeer, core.DeliveryStatePending:
		return ToneWarn
	case core.DeliveryStateDelivered:
		return ToneGood
	case core.DeliveryStateRevoked:
		return ToneMuted
	default:
		return ToneDefault
	}
}

func compactBodyPreview(body string) string {
	collapsed := strings.Join(strings.Fields(body), " ")
	runes := []rune(collapsed)
	if len(runes) > bodyPreviewMaxRunes {
		return string(runes[:bodyPreviewMaxRunes]) + "…"
	}
	return collapsed
}

func formatSessionMetadataCell(meta map[string]string) string {
	if len(meta) == 0 {
		return "-"
	}
	keys := make([]string, 0, len(meta))
	for k := range meta {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	parts := make([]string, 0, len(keys))
	for _, k := range keys {
		parts = append(parts, fmt.Sprintf("%s=%s", k, meta[k]))
	}
	return strings.Join(parts, ", ")
}

func formatMessageStatusCell(row query.MessageQueryRow) (string, CellTone) {
	label := "-"
	baseTone := ToneDefault
	if row.RecipientStatus != nil {
		label = string(*row.RecipientStatus)
		baseTone = recipientStatusTone(*row.RecipientStatus)
	}
	if row.AckExpired {
		return fmt.Sprintf("%s / %s (EXPIRED)", label, string(row.AckState)), ToneDanger
	}
	if row.RequireAck || row.AckState != core.AckStateUnacked {
		tone := baseTone
		switch row.AckState {
		case core.AckStateFailed:
			tone = ToneDanger
		case core.AckStateFinished:
			tone = ToneGood
		}
		return fmt.Sprintf("%s / %s", label, string(row.AckState)), tone
	}
	return label, baseTone
}

// BuildQueryTable projects any QueryResponse into a pure QueryTableIR.
func BuildQueryTable(resp query.QueryResponse, verbose bool) QueryTableIR {
	switch resp.View {
	case query.QueryViewSessions:
		return buildSessionsQueryTable(resp.Sessions, verbose)
	case query.QueryViewMessages:
		return buildMessagesQueryTable(resp.Messages)
	case query.QueryViewThreads:
		return buildThreadsQueryTable(resp.Threads)
	case query.QueryViewSummary:
		return buildSummaryQueryTable(resp.Summary)
	default:
		return QueryTableIR{EmptyMessage: "No matching results."}
	}
}

func buildSessionsQueryTable(rows []query.SessionQueryRow, verbose bool) QueryTableIR {
	includeMeta := false
	if verbose {
		for _, r := range rows {
			if len(r.Metadata) > 0 {
				includeMeta = true
				break
			}
		}
	}
	cols := []display.TableColumn{
		{Label: "SESSION", Align: display.ColumnAlignLeft},
		{Label: "STATUS", Align: display.ColumnAlignLeft},
		{Label: "MODE", Align: display.ColumnAlignLeft},
		{Label: "VENDOR", Align: display.ColumnAlignLeft},
		{Label: "UNREAD", Align: display.ColumnAlignRight},
		{Label: "WORKSPACE", Align: display.ColumnAlignLeft},
		{Label: "DESCRIPTION", Align: display.ColumnAlignLeft},
	}
	if verbose {
		cols = append(cols, display.TableColumn{Label: "CONVERSATION", Align: display.ColumnAlignLeft})
	}
	if includeMeta {
		cols = append(cols, display.TableColumn{Label: "METADATA", Align: display.ColumnAlignLeft})
	}

	irRows := make([][]StyledCell, 0, len(rows))
	for _, r := range rows {
		desc := "-"
		if r.Description != nil && strings.TrimSpace(*r.Description) != "" {
			desc = strings.TrimSpace(*r.Description)
		}
		unreadTone := ToneDefault
		if r.UnreadCount > 0 {
			unreadTone = ToneWarn
		}
		cells := []StyledCell{
			{Text: r.SessionID.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: string(r.Status), Align: display.ColumnAlignLeft, Tone: recipientStatusTone(r.Status)},
			{Text: string(r.Mode), Align: display.ColumnAlignLeft, Tone: ToneDefault},
			{Text: r.Vendor.String(), Align: display.ColumnAlignLeft, Tone: ToneDefault},
			{Text: strconv.Itoa(r.UnreadCount), Align: display.ColumnAlignRight, Tone: unreadTone},
			{Text: r.Workspace, Align: display.ColumnAlignLeft, Tone: ToneDefault},
			{Text: desc, Align: display.ColumnAlignLeft, Tone: ToneDefault},
		}
		if verbose {
			conv := "-"
			if r.ConversationID != nil && strings.TrimSpace(*r.ConversationID) != "" {
				conv = strings.TrimSpace(*r.ConversationID)
			}
			cells = append(cells, StyledCell{Text: conv, Align: display.ColumnAlignLeft, Tone: ToneDefault})
		}
		if includeMeta {
			cells = append(cells, StyledCell{Text: formatSessionMetadataCell(r.Metadata), Align: display.ColumnAlignLeft, Tone: ToneDefault})
		}
		irRows = append(irRows, cells)
	}
	return QueryTableIR{
		EmptyMessage: "No matching sessions.",
		Columns:      cols,
		Rows:         irRows,
	}
}

func buildMessagesQueryTable(rows []query.MessageQueryRow) QueryTableIR {
	includeBody := false
	for _, r := range rows {
		if r.Body != nil {
			includeBody = true
			break
		}
	}
	cols := []display.TableColumn{
		{Label: "ID", Align: display.ColumnAlignRight},
		{Label: "STATE", Align: display.ColumnAlignLeft},
		{Label: "FROM", Align: display.ColumnAlignLeft},
		{Label: "TO", Align: display.ColumnAlignLeft},
		{Label: "THREAD", Align: display.ColumnAlignLeft},
		{Label: "AGE", Align: display.ColumnAlignRight},
		{Label: "STATUS", Align: display.ColumnAlignLeft},
	}
	if includeBody {
		cols = append(cols, display.TableColumn{Label: "BODY", Align: display.ColumnAlignLeft})
	}

	irRows := make([][]StyledCell, 0, len(rows))
	for _, r := range rows {
		thread := "-"
		if r.ThreadID != nil && strings.TrimSpace(*r.ThreadID) != "" {
			thread = strings.TrimSpace(*r.ThreadID)
		}
		statusText, statusTone := formatMessageStatusCell(r)
		cells := []StyledCell{
			{Text: strconv.FormatInt(r.ID.Int64(), 10), Align: display.ColumnAlignRight, Tone: ToneDefault},
			{Text: string(r.State), Align: display.ColumnAlignLeft, Tone: deliveryStateTone(r.State)},
			{Text: r.FromSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: r.ToSession.String(), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: thread, Align: display.ColumnAlignLeft, Tone: ToneDefault},
			{Text: display.FormatDurationSeconds(r.AgeSeconds), Align: display.ColumnAlignRight, Tone: ToneDefault},
			{Text: statusText, Align: display.ColumnAlignLeft, Tone: statusTone},
		}
		if includeBody {
			preview := "-"
			if r.Body != nil {
				if p := compactBodyPreview(*r.Body); p != "" {
					preview = p
				}
			}
			cells = append(cells, StyledCell{Text: preview, Align: display.ColumnAlignLeft, Tone: ToneDefault})
		}
		irRows = append(irRows, cells)
	}
	return QueryTableIR{
		EmptyMessage: "No matching messages.",
		Columns:      cols,
		Rows:         irRows,
	}
}

func buildThreadsQueryTable(rows []query.ThreadSummaryRow) QueryTableIR {
	cols := []display.TableColumn{
		{Label: "THREAD", Align: display.ColumnAlignLeft},
		{Label: "PARTICIPANTS", Align: display.ColumnAlignLeft},
		{Label: "MESSAGES", Align: display.ColumnAlignRight},
		{Label: "PENDING", Align: display.ColumnAlignRight},
		{Label: "LATEST", Align: display.ColumnAlignLeft},
		{Label: "IDLE", Align: display.ColumnAlignRight},
	}
	irRows := make([][]StyledCell, 0, len(rows))
	for _, r := range rows {
		thread := "(unthreaded)"
		if r.ThreadID != nil && strings.TrimSpace(*r.ThreadID) != "" {
			thread = strings.TrimSpace(*r.ThreadID)
		}
		parts := make([]string, len(r.Participants))
		for i, p := range r.Participants {
			parts[i] = p.String()
		}
		var pendingText string
		pendingTone := ToneDefault
		switch {
		case r.QueuedForPeerCount == 0:
			pendingText = strconv.Itoa(r.PendingCount)
			if r.PendingCount > 0 {
				pendingTone = ToneWarn
			}
		case r.PendingCount == 0:
			pendingText = fmt.Sprintf("%d queued", r.QueuedForPeerCount)
			pendingTone = ToneWarn
		default:
			pendingText = fmt.Sprintf("%d (+%d queued)", r.PendingCount, r.QueuedForPeerCount)
			pendingTone = ToneWarn
		}

		latestText := string(r.LatestState)
		latestTone := deliveryStateTone(r.LatestState)
		if r.AckExpiredCount > 0 {
			latestText = fmt.Sprintf("%s (%d ack expired)", string(r.LatestState), r.AckExpiredCount)
			latestTone = ToneDanger
		}
		irRows = append(irRows, []StyledCell{
			{Text: thread, Align: display.ColumnAlignLeft, Tone: ToneDefault},
			{Text: strings.Join(parts, ", "), Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: strconv.Itoa(r.MessageCount), Align: display.ColumnAlignRight, Tone: ToneDefault},
			{Text: pendingText, Align: display.ColumnAlignRight, Tone: pendingTone},
			{Text: latestText, Align: display.ColumnAlignLeft, Tone: latestTone},
			{Text: display.FormatDurationSeconds(r.IdleSeconds), Align: display.ColumnAlignRight, Tone: ToneDefault},
		})
	}
	return QueryTableIR{
		EmptyMessage: "No matching threads.",
		Columns:      cols,
		Rows:         irRows,
	}
}

func buildSummaryQueryTable(buckets []query.SummaryBucket) QueryTableIR {
	cols := []display.TableColumn{
		{Label: "KEY", Align: display.ColumnAlignLeft},
		{Label: "COUNT", Align: display.ColumnAlignRight},
	}
	irRows := make([][]StyledCell, 0, len(buckets))
	for _, b := range buckets {
		irRows = append(irRows, []StyledCell{
			{Text: b.Key, Align: display.ColumnAlignLeft, Tone: ToneSession},
			{Text: strconv.Itoa(b.Count), Align: display.ColumnAlignRight, Tone: ToneDefault},
		})
	}
	return QueryTableIR{
		EmptyMessage: "No matching summary buckets.",
		Columns:      cols,
		Rows:         irRows,
	}
}

func applyCellTone(text string, tone CellTone, color bool) string {
	if !color {
		return display.StripANSI(text)
	}
	switch tone {
	case ToneSession:
		return "\x1b[36m" + text + "\x1b[0m"
	case ToneGood:
		return "\x1b[32m" + text + "\x1b[0m"
	case ToneWarn:
		return "\x1b[33m" + text + "\x1b[0m"
	case ToneDanger:
		return "\x1b[1;31m" + text + "\x1b[0m"
	case ToneMuted:
		return "\x1b[90m" + text + "\x1b[0m"
	default:
		return text
	}
}

// RenderQueryTable renders QueryTableIR as a Unicode box-drawn terminal table (or its empty message).
func RenderQueryTable(ir QueryTableIR, color bool) string {
	if len(ir.Rows) == 0 {
		return ir.EmptyMessage
	}
	colCount := len(ir.Columns)
	widths := make([]int, colCount)
	for i, col := range ir.Columns {
		widths[i] = display.DisplayWidth(col.Label)
	}
	renderedRows := make([][]string, len(ir.Rows))
	for rIdx, row := range ir.Rows {
		cells := make([]string, colCount)
		for cIdx := 0; cIdx < colCount && cIdx < len(row); cIdx++ {
			styled := applyCellTone(row[cIdx].Text, row[cIdx].Tone, color)
			cells[cIdx] = styled
			w := display.VisibleWidthANSI(styled)
			if w > widths[cIdx] {
				widths[cIdx] = w
			}
		}
		renderedRows[rIdx] = cells
	}

	var b strings.Builder
	writeBorder := func(left, mid, right string) {
		b.WriteString(left)
		for i, w := range widths {
			if i > 0 {
				b.WriteString(mid)
			}
			b.WriteString(strings.Repeat("─", w+2))
		}
		b.WriteString(right)
	}
	padCell := func(text string, width int, align display.ColumnAlign) string {
		vis := display.VisibleWidthANSI(text)
		pad := max(width-vis, 0)
		if align == display.ColumnAlignRight {
			return strings.Repeat(" ", pad) + text
		}
		return text + strings.Repeat(" ", pad)
	}

	writeBorder("┌", "┬", "┐")
	b.WriteByte('\n')
	b.WriteString("│")
	for i, col := range ir.Columns {
		label := col.Label
		if color {
			label = "\x1b[1m" + label + "\x1b[0m"
		}
		b.WriteByte(' ')
		b.WriteString(padCell(label, widths[i], col.Align))
		b.WriteString(" │")
	}
	b.WriteByte('\n')
	writeBorder("├", "┼", "┤")
	for _, row := range renderedRows {
		b.WriteByte('\n')
		b.WriteString("│")
		for i, cell := range row {
			b.WriteByte(' ')
			b.WriteString(padCell(cell, widths[i], ir.Columns[i].Align))
			b.WriteString(" │")
		}
	}
	b.WriteByte('\n')
	writeBorder("└", "┴", "┘")
	return b.String()
}
