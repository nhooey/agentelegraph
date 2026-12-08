//! Active-sessions table formatting and full example exchange preview rendering.

use crate::core::model::{PeerSummary, RegisterMode};

use super::card::{CardRenderContext, MessageCard, format_message_card};
use super::format::{DisplayFormat, RenderTarget, format_denoted_field};
use super::format_registration_with_style;
use super::wrap::strip_ansi_and_backticks_width;

/// Minimal borrowed fields needed to render a row in an active-sessions listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRow<'a> {
    pub session_id: &'a str,
    pub vendor: &'a str,
    pub unread_count: usize,
    pub workspace: &'a str,
}

impl<'a> From<&'a PeerSummary> for SessionRow<'a> {
    fn from(peer: &'a PeerSummary) -> Self {
        Self {
            session_id: peer.session_id.as_str(),
            vendor: peer.vendor.as_label(),
            unread_count: peer.unread_count,
            workspace: peer.workspace.as_str(),
        }
    }
}

/// Formats active sessions using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_sessions_with_style(
    rows: &[SessionRow<'_>],
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let count_text = rows.len().to_string();
    let count_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        &count_text,
        true,
        false,
        target,
    );
    let header = format!("{} {count_part}", fmt.sessions_prefix);
    if rows.is_empty() {
        return header;
    }

    match target {
        RenderTarget::Markdown => {
            let md_rows = rows
                .iter()
                .map(|row| {
                    format!(
                        "| `{}` | `{}` | {} | `{}` |",
                        row.session_id, row.vendor, row.unread_count, row.workspace
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{header}\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n{md_rows}"
            )
        }
        RenderTarget::Plain | RenderTarget::Terminal { .. } => {
            let color = matches!(target, RenderTarget::Terminal { color: true });
            let w0 = rows
                .iter()
                .map(|r| r.session_id.len())
                .max()
                .unwrap_or(0)
                .max("Session".len());
            let w1 = rows
                .iter()
                .map(|r| r.vendor.len())
                .max()
                .unwrap_or(0)
                .max("Vendor".len());
            let w2 = rows
                .iter()
                .map(|r| r.unread_count.to_string().len())
                .max()
                .unwrap_or(0)
                .max("Unread".len());
            let w3 = rows
                .iter()
                .map(|r| r.workspace.len())
                .max()
                .unwrap_or(0)
                .max("Workspace".len());

            let h = |n: usize| "─".repeat(n + 2);
            let top = format!("┌{}┬{}┬{}┬{}┐", h(w0), h(w1), h(w2), h(w3));
            let mid = format!("├{}┼{}┼{}┼{}┤", h(w0), h(w1), h(w2), h(w3));
            let bot = format!("└{}┴{}┴{}┴{}┘", h(w0), h(w1), h(w2), h(w3));
            let head_row = if color {
                format!(
                    "│ \x1b[1m{:<w0$}\x1b[0m │ \x1b[1m{:<w1$}\x1b[0m │ \x1b[1m{:>w2$}\x1b[0m │ \x1b[1m{:<w3$}\x1b[0m │",
                    "Session", "Vendor", "Unread", "Workspace"
                )
            } else {
                format!(
                    "│ {:<w0$} │ {:<w1$} │ {:>w2$} │ {:<w3$} │",
                    "Session", "Vendor", "Unread", "Workspace"
                )
            };
            let body_rows = rows
                .iter()
                .map(|row| {
                    let session = row.session_id;
                    let vendor = row.vendor;
                    let unread = row.unread_count;
                    let workspace = row.workspace;
                    if color {
                        format!(
                            "│ \x1b[36m{session:<w0$}\x1b[0m │ {vendor:<w1$} │ {unread:>w2$} │ {workspace:<w3$} │"
                        )
                    } else {
                        format!("│ {session:<w0$} │ {vendor:<w1$} │ {unread:>w2$} │ {workspace:<w3$} │")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{header}\n\n{top}\n{head_row}\n{mid}\n{body_rows}\n{bot}")
        }
    }
}

/// Renders a complete, realistic multi-turn example exchange using `fmt` and `target`
/// with unknown terminal width (uses `fmt.rule_fallback_width`).
pub fn render_example_exchange(fmt: &DisplayFormat, target: RenderTarget) -> String {
    render_example_exchange_with_width(fmt, target, None)
}

/// Renders a complete, realistic multi-turn example exchange using `fmt`, `target`, and an
/// optional detected `terminal_width`.
pub fn render_example_exchange_with_width(
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let ctx = CardRenderContext {
        fmt,
        target,
        terminal_width,
    };
    let section_title = |emoji: &str, title: &str| match target {
        RenderTarget::Markdown => format!("### {emoji} {title}"),
        RenderTarget::Terminal { color: true } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("\x1b[1;35m{emoji} {title}\x1b[0m\n\x1b[2;35m{bar}\x1b[0m")
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("{emoji} {title}\n{bar}")
        }
    };
    let tool_line = |ts: &str, prefix: &str, action: &str, suffix: &str| match target {
        RenderTarget::Markdown => {
            if suffix.is_empty() {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}`")
            } else {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}` *{suffix}*")
            }
        }
        RenderTarget::Terminal { color: true } => {
            if suffix.is_empty() {
                format!("\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action}")
            } else {
                format!(
                    "\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action} \x1b[2m({suffix})\x1b[0m"
                )
            }
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            if suffix.is_empty() {
                format!("● [{ts}] {prefix} agentelegraph: {action}")
            } else {
                format!("● [{ts}] {prefix} agentelegraph: {action} ({suffix})")
            }
        }
    };
    let stack = |lines: &[String]| match target {
        RenderTarget::Markdown => lines.join("  \n"),
        RenderTarget::Plain | RenderTarget::Terminal { .. } => lines.join("\n"),
    };
    let section_gap = match target {
        RenderTarget::Markdown => "\n\n---\n\n",
        RenderTarget::Plain | RenderTarget::Terminal { .. } => "\n\n\n",
    };

    let reg_listen =
        format_registration_with_style("agentelegraph", RegisterMode::Listen, fmt, target);
    let reg_ondemand =
        format_registration_with_style("agentelegraph", RegisterMode::OnDemand, fmt, target);
    let reg_sendonly =
        format_registration_with_style("agentelegraph", RegisterMode::SendOnly, fmt, target);

    let outbound_threaded = format_message_card(
        &MessageCard {
            prefix: &fmt.outbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("Round-trip check"),
            id: 12,
            sent_age: None,
            body: "Hey reviewer — live round-trip check from `agentelegraph`.\nLet me know once you see this and whether PR #42 is green.",
        },
        &ctx,
    );

    let inbound_threaded = format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("Round-trip check"),
            id: 13,
            sent_age: Some("just now"),
            body: "Received!\nPR #42 is green and ready to merge.",
        },
        &ctx,
    );

    let inbound_unthreaded = format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "ops-agent",
            thread_id: None,
            id: 14,
            sent_age: Some("2m 15s ago"),
            body: "Switch complete — `agentelegraph` daemon restarted cleanly.",
        },
        &ctx,
    );

    let sessions = format_sessions_with_style(
        &[
            SessionRow {
                session_id: "agentelegraph",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "agentelegraph",
            },
            SessionRow {
                session_id: "reviewer-agy",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "api-service",
            },
            SessionRow {
                session_id: "ops-agent",
                vendor: "claude-code",
                unread_count: 1,
                workspace: "infra-config",
            },
        ],
        fmt,
        target,
    );

    [
        format!(
            "{}\n\n{}\n\n{}",
            section_title("🧭", "1. Registering & parking listener"),
            stack(&[
                tool_line("16:42:01", &fmt.register_prefix, "Registering session", ""),
                tool_line(
                    "16:42:02",
                    &fmt.register_prefix,
                    "Listening for inbound messages",
                    "running"
                ),
            ]),
            stack(&[reg_listen, reg_ondemand, reg_sendonly]),
        ),
        format!(
            "{}\n\n{}\n\n{outbound_threaded}",
            section_title("📝", "2. Sending a threaded message"),
            tool_line("16:42:10", &fmt.outbound_prefix, "Sending message", ""),
        ),
        format!(
            "{}\n\n{}\n\n{inbound_threaded}",
            section_title("💬", "3. Receiving a threaded reply & re-parking"),
            stack(&[
                tool_line(
                    "16:42:14",
                    &fmt.inbound_prefix,
                    "Listening for inbound messages",
                    "completed"
                ),
                tool_line(
                    "16:42:15",
                    &fmt.register_prefix,
                    "Listening for inbound messages",
                    "running"
                ),
            ]),
        ),
        format!(
            "{}\n\n{inbound_unthreaded}",
            section_title("🔔", "4. Receiving an unthreaded message"),
        ),
        format!(
            "{}\n\n{}\n\n{sessions}",
            section_title("🗂️", "5. Listing active sessions"),
            tool_line(
                "16:42:30",
                &fmt.sessions_prefix,
                "Listing active sessions",
                ""
            ),
        ),
    ]
    .join(section_gap)
}
