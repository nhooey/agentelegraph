//! Atomic owner-only per-conversation Markdown display card queue for Antigravity hooks.

use std::path::{Path, PathBuf};

use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::{non_empty_trimmed, sanitize_filename_component};

const DISPLAY_QUEUE_SUBDIR: &str = "display";

/// Resolves the per-conversation pending-display queue directory under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/display/<sanitized_conversation_id>`.
#[must_use]
pub fn display_queue_dir(state_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    let clean_conv_id = non_empty_trimmed(Some(conversation_id))?;
    let stem = sanitize_filename_component(clean_conv_id)?;
    Some(state_dir.join(DISPLAY_QUEUE_SUBDIR).join(stem))
}

/// Atomically appends a formatted Markdown card into the owner-only (`0o600`)
/// per-conversation pending-display queue under `<state_dir>/display/<conversation_id>/`.
///
/// Each card is written as an independent atomic `.md` file so concurrent writers
/// (`mcp-proxy`, `SessionStart`, `PreInvocation`) never lose updates and concurrent
/// drainers never render duplicates.
pub fn enqueue_display_card(
    state_dir: &Path,
    conversation_id: &str,
    markdown: &str,
    now_ms: i64,
) -> Result<bool, std::io::Error> {
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let Some(queue_dir) = display_queue_dir(state_dir, conversation_id) else {
        return Ok(false);
    };
    let display_root = state_dir.join(DISPLAY_QUEUE_SUBDIR);
    for dir in [state_dir, display_root.as_path(), queue_dir.as_path()] {
        ensure_owner_only_dir(dir)?;
    }

    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let filename = format!("{ts:016}-{}.md", uuid::Uuid::new_v4().simple());
    let final_path = queue_dir.join(filename);
    write_owner_only_atomic(&final_path, trimmed.as_bytes())?;
    Ok(true)
}

/// Atomically drains all pending Markdown display cards for `conversation_id` in
/// chronological order, returning them joined by `\n\n` (or `None` if empty).
///
/// Each card file is claimed via POSIX atomic `rename` before reading and deleting,
/// guaranteeing at-most-once rendering even if `PreInvocation` and `PostInvocation`
/// race concurrently.
#[must_use]
pub fn drain_display_cards(state_dir: &Path, conversation_id: &str) -> Option<String> {
    let queue_dir = display_queue_dir(state_dir, conversation_id)?;
    let entries = std::fs::read_dir(&queue_dir).ok()?;

    let mut card_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| !name.starts_with('.') && name.ends_with(".md"))
        })
        .collect();
    card_paths.sort();

    let mut cards = Vec::with_capacity(card_paths.len());
    for path in card_paths {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("card");
        let claim_path = queue_dir.join(format!(
            ".{stem}.{}.claiming",
            uuid::Uuid::new_v4().simple()
        ));
        if std::fs::rename(&path, &claim_path).is_err() {
            // Another concurrent drainer already claimed this card.
            continue;
        }
        let content = std::fs::read_to_string(&claim_path).ok();
        let _ = std::fs::remove_file(&claim_path);
        if let Some(raw) = content {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                cards.push(trimmed.to_owned());
            }
        }
    }

    if cards.is_empty() {
        None
    } else {
        Some(cards.join("\n\n"))
    }
}
