package display

import (
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

var sessionTableBaseColumns = []TableColumn{
	{Label: "Session", Align: ColumnAlignLeft},
	{Label: "Vendor", Align: ColumnAlignLeft},
	{Label: "Unread", Align: ColumnAlignRight},
	{Label: "Workspace", Align: ColumnAlignLeft},
}

var sessionTableConversationColumn = TableColumn{
	Label: "Conversation",
	Align: ColumnAlignLeft,
}

// SessionRow holds minimal fields needed to render a row in an active-sessions table.
type SessionRow struct {
	SessionID      string
	Vendor         string
	UnreadCount    int
	Workspace      string
	ConversationID *string
}

// SessionRowFromPeer projects a core.PeerSummary into a SessionRow.
func SessionRowFromPeer(peer core.PeerSummary) SessionRow {
	return SessionRow{
		SessionID:      peer.SessionID.String(),
		Vendor:         peer.Vendor.String(),
		UnreadCount:    peer.UnreadCount,
		Workspace:      peer.Workspace,
		ConversationID: peer.ConversationID,
	}
}

// BuildSessionsTable builds a pure compact SessionsTable IR from active-session rows.
func BuildSessionsTable(rows []SessionRow, fmtCfg DisplayFormat) SessionsTable {
	return BuildSessionsTableWithOptions(rows, fmtCfg, false)
}

// BuildSessionsTableWithOptions builds a pure SessionsTable IR, optionally including the Conversation column.
func BuildSessionsTableWithOptions(rows []SessionRow, fmtCfg DisplayFormat, verbose bool) SessionsTable {
	cols := make([]TableColumn, len(sessionTableBaseColumns), len(sessionTableBaseColumns)+1)
	copy(cols, sessionTableBaseColumns)
	if verbose {
		cols = append(cols, sessionTableConversationColumn)
	}

	irRows := make([]SessionsTableRow, len(rows))
	for i, row := range rows {
		var conv *string
		if row.ConversationID != nil {
			trimmed := strings.TrimSpace(*row.ConversationID)
			if trimmed != "" {
				conv = &trimmed
			}
		}
		irRows[i] = SessionsTableRow{
			SessionID:      row.SessionID,
			Vendor:         row.Vendor,
			UnreadCount:    row.UnreadCount,
			Workspace:      row.Workspace,
			ConversationID: conv,
		}
	}

	return SessionsTable{
		Prefix: fmtCfg.SessionsPrefix,
		CountBadge: DisplayBadge{
			Emoji: fmtCfg.SessionEmoji,
			Value: strconv.Itoa(len(rows)),
			Style: BadgeStyleCode,
		},
		Columns: cols,
		Rows:    irRows,
	}
}

// RenderTable projects a SessionsTable IR into Markdown, plain text, or Unicode box-drawn terminal output.
func RenderTable(table SessionsTable, fmtCfg DisplayFormat, target RenderTarget) string {
	countPart := formatBadge(table.CountBadge, fmtCfg, target)
	header := table.Prefix + " " + countPart
	if len(table.Rows) == 0 {
		return header
	}

	includeConv := false
	for _, col := range table.Columns {
		if col.Label == sessionTableConversationColumn.Label {
			includeConv = true
			break
		}
	}

	if target.Kind == RenderTargetKindMarkdown {
		headerLabels := make([]string, len(table.Columns))
		alignMarkers := make([]string, len(table.Columns))
		for i, col := range table.Columns {
			headerLabels[i] = col.Label
			if col.Align == ColumnAlignRight {
				alignMarkers[i] = "---:"
			} else {
				alignMarkers[i] = "---"
			}
		}
		mdRows := make([]string, len(table.Rows))
		for i, row := range table.Rows {
			session := formatMarkdownTableCodeCell(row.SessionID)
			vendor := formatMarkdownTableCodeCell(row.Vendor)
			workspace := formatMarkdownTableCodeCell(row.Workspace)
			unread := strconv.Itoa(row.UnreadCount)
			if includeConv {
				conv := "-"
				if row.ConversationID != nil {
					conv = formatMarkdownTableCodeCell(*row.ConversationID)
				}
				mdRows[i] = "| " + session + " | " + vendor + " | " + unread + " | " + workspace + " | " + conv + " |"
			} else {
				mdRows[i] = "| " + session + " | " + vendor + " | " + unread + " | " + workspace + " |"
			}
		}
		return header + "\n\n| " + strings.Join(headerLabels, " | ") + " |\n| " +
			strings.Join(alignMarkers, " | ") + " |\n" + strings.Join(mdRows, "\n")
	}

	color := target.UsesColor()
	gridRows := make([][]string, len(table.Rows))
	for i, row := range table.Rows {
		sid := row.SessionID
		vendor := row.Vendor
		ws := row.Workspace
		if color {
			sid = "\x1b[36m" + sid + "\x1b[0m"
		} else {
			sid = StripANSI(sid)
			vendor = StripANSI(vendor)
			ws = StripANSI(ws)
		}
		cells := []string{sid, vendor, strconv.Itoa(row.UnreadCount), ws}
		if includeConv {
			conv := "-"
			if row.ConversationID != nil {
				conv = *row.ConversationID
				if !color {
					conv = StripANSI(conv)
				}
			}
			cells = append(cells, conv)
		}
		gridRows[i] = cells
	}
	return header + "\n\n" + renderUTF8FullTable(table.Columns, gridRows, color)
}

// RenderPlainUTF8Table renders an uncolored Unicode UTF8_FULL box-drawn table.
func RenderPlainUTF8Table(columns []TableColumn, rows [][]string) string {
	return renderUTF8FullTable(columns, rows, false)
}

// FormatSessionsWithStyle builds and renders an active-sessions table.
func FormatSessionsWithStyle(rows []SessionRow, fmtCfg DisplayFormat, target RenderTarget) string {
	return RenderTable(BuildSessionsTable(rows, fmtCfg), fmtCfg, target)
}

// renderUTF8FullTable renders a table matching comfy-table's UTF8_FULL preset byte-for-byte:
//
//	┌───┬───┐
//	│ H ┆ H │
//	╞═══╪═══╡
//	│ a ┆ b │
//	├╌╌╌┼╌╌╌┤
//	│ c ┆ d │
//	└───┴───┘
func renderUTF8FullTable(columns []TableColumn, rows [][]string, color bool) string {
	colCount := len(columns)
	if colCount == 0 {
		return ""
	}
	widths := make([]int, colCount)
	for i, col := range columns {
		widths[i] = VisibleWidthANSI(col.Label)
	}
	for _, row := range rows {
		for i := 0; i < colCount && i < len(row); i++ {
			if w := VisibleWidthANSI(row[i]); w > widths[i] {
				widths[i] = w
			}
		}
	}

	makeBorder := func(left, fill, mid, right string) string {
		parts := make([]string, colCount)
		for i, w := range widths {
			parts[i] = strings.Repeat(fill, w+2)
		}
		return left + strings.Join(parts, mid) + right
	}

	padCell := func(content string, width int, align ColumnAlign) string {
		pad := max(width-VisibleWidthANSI(content), 0)
		if align == ColumnAlignRight {
			return " " + strings.Repeat(" ", pad) + content + " "
		}
		return " " + content + strings.Repeat(" ", pad) + " "
	}

	lines := make([]string, 0, len(rows)*2+4)
	lines = append(lines, makeBorder("┌", "─", "┬", "┐"))

	headerCells := make([]string, colCount)
	for i, col := range columns {
		label := col.Label
		if color {
			label = "\x1b[1m" + label + "\x1b[0m"
		}
		headerCells[i] = padCell(label, widths[i], col.Align)
	}
	lines = append(lines, "│"+strings.Join(headerCells, "┆")+"│")
	lines = append(lines, makeBorder("╞", "═", "╪", "╡"))

	for rowIdx, row := range rows {
		if rowIdx > 0 {
			lines = append(lines, makeBorder("├", "╌", "┼", "┤"))
		}
		rowCells := make([]string, colCount)
		for i, col := range columns {
			val := ""
			if i < len(row) {
				val = row[i]
			}
			rowCells[i] = padCell(val, widths[i], col.Align)
		}
		lines = append(lines, "│"+strings.Join(rowCells, "┆")+"│")
	}

	lines = append(lines, makeBorder("└", "─", "┴", "┘"))
	return strings.Join(lines, "\n")
}
