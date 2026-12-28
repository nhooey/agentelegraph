package display

// BadgeStyle controls how a DisplayBadge value is projected per render target.
type BadgeStyle string

const (
	// BadgeStyleCode renders inline code in Markdown (`value`), cyan in colored terminal, verbatim in plain.
	BadgeStyleCode BadgeStyle = "code"
	// BadgeStyleQuoted renders quoted inline code in Markdown (`"value"`), cyan quoted in colored terminal, quoted in plain.
	BadgeStyleQuoted BadgeStyle = "quoted"
)

// DisplayBadge is one labeled metadata badge in a DisplayCard or SessionsTable header.
type DisplayBadge struct {
	Emoji string
	Value string
	Style BadgeStyle
}

// CardRecipient is one recipient entry attached to a multi-recipient DisplayCard.
type CardRecipient struct {
	SessionID string
	MessageID *int64
}

// CardRecipients is a recipient summary subheader for multi-recipient or dry-run outbound cards.
type CardRecipients struct {
	Label   string
	Entries []CardRecipient
}

// DisplayCard is the pure structured IR for a message, confirmation, revocation, or registration card.
type DisplayCard struct {
	Prefix             string
	Badges             []DisplayBadge
	Suffix             *string
	Recipients         *CardRecipients
	BodyLines          []string
	Warnings           []string
	UnderlineWhenEmpty bool
}

// ColumnAlign selects horizontal alignment for a column in SessionsTable.
type ColumnAlign string

const (
	ColumnAlignLeft  ColumnAlign = "left"
	ColumnAlignRight ColumnAlign = "right"
)

// TableColumn holds column header metadata for SessionsTable.
type TableColumn struct {
	Label string
	Align ColumnAlign
}

// SessionsTableRow holds owned row data inside SessionsTable.
type SessionsTableRow struct {
	SessionID      string
	Vendor         string
	UnreadCount    int
	Workspace      string
	ConversationID *string
}

// SessionsTable is the pure structured IR for an active-sessions table.
type SessionsTable struct {
	Prefix     string
	CountBadge DisplayBadge
	Columns    []TableColumn
	Rows       []SessionsTableRow
}

// DisplayViewKind discriminates top-level DisplayView variants.
type DisplayViewKind string

const (
	DisplayViewCard      DisplayViewKind = "card"
	DisplayViewCardBatch DisplayViewKind = "card_batch"
	DisplayViewTable     DisplayViewKind = "table"
)

// DisplayView is the top-level structured IR produced from a broker MCP tool response envelope.
type DisplayView struct {
	Kind         DisplayViewKind
	Card         *DisplayCard
	Cards        []DisplayCard
	PlainCompact bool
	Table        *SessionsTable
}
