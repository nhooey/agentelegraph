//! Pure intermediate representation (IR) for formatted message cards and session tables.
//!
//! Separates structured view construction (`build_*`) from final target-specific string
//! projection (`render_markdown`, `render_terminal`, `render_plain`, `render_table`) so
//! semantic tests assert on typed data while minimal golden snapshots guard final layout.

/// Styling hint for a [`DisplayBadge`] value during target projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeStyle {
    /// Inline code in Markdown (`` `value` ``), cyan in colored terminal, verbatim in plain text.
    Code,
    /// Quoted inline code in Markdown (`` `"value"` ``), cyan quoted in colored terminal, quoted in plain text.
    Quoted,
}

/// One labeled metadata badge in a [`DisplayCard`] or [`SessionsTable`] header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayBadge {
    pub emoji: String,
    pub value: String,
    pub style: BadgeStyle,
}

/// One recipient entry attached to a multi-recipient [`DisplayCard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRecipient {
    pub session_id: String,
    pub message_id: Option<i64>,
}

/// Recipient summary subheader for multi-recipient or dry-run outbound cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRecipients {
    pub label: &'static str,
    pub entries: Vec<CardRecipient>,
}

/// Pure structured representation of a message, confirmation, revocation, or registration card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayCard {
    pub prefix: String,
    pub badges: Vec<DisplayBadge>,
    pub suffix: Option<String>,
    pub recipients: Option<CardRecipients>,
    pub body_lines: Vec<String>,
    pub warnings: Vec<String>,
    pub underline_when_empty: bool,
}

/// Horizontal alignment for a column in [`SessionsTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnAlign {
    Left,
    Right,
}

/// Column header metadata for [`SessionsTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableColumn {
    pub label: &'static str,
    pub align: ColumnAlign,
}

/// Owned row data inside [`SessionsTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsTableRow {
    pub session_id: String,
    pub vendor: String,
    pub unread_count: usize,
    pub workspace: String,
    pub conversation_id: Option<String>,
}

/// Pure structured representation of an active-sessions table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsTable {
    pub prefix: String,
    pub count_badge: DisplayBadge,
    pub columns: Vec<TableColumn>,
    pub rows: Vec<SessionsTableRow>,
}

/// Top-level structured view produced from a broker MCP tool response envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayView {
    Card(DisplayCard),
    CardBatch {
        cards: Vec<DisplayCard>,
        /// When `true`, `RenderTarget::Plain` joins cards with `"\n"` instead of `"\n\n"`.
        plain_compact: bool,
    },
    Table(SessionsTable),
}
