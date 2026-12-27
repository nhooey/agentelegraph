//! Antigravity `transcript.jsonl` tail inspection and `PreInvocation` step deduplication.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::{non_empty_trimmed, sanitize_filename_component};

use super::fnv1a_128;

const PRE_INVOCATION_DEDUPE_SUBDIR: &str = "pre-invocation";
/// Per-turn deduplication window in milliseconds for identical `(conversationId, prompt)` pairs
/// when transcript step indices are unavailable.
pub const PRE_INVOCATION_DEDUPE_WINDOW_MS: i64 = 60_000;
const TRANSCRIPT_TAIL_WINDOWS: [u64; 3] = [65_536, 262_144, 1_048_576];

/// Summary extracted from the tail of an Antigravity `transcript.jsonl` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTail {
    /// Highest `step_index` observed in the transcript tail.
    pub last_step_index: u64,
    /// `type` of the most recent step whose `source` is not `"SYSTEM_SDK"`
    /// (skipping hook-injected steps).
    pub last_non_sdk_type: Option<String>,
    /// `step_index` of the most recent `"USER_INPUT"` step visible in the tail.
    pub last_user_step_index: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct TranscriptStepHeader {
    step_index: u64,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "type")]
    step_type: Option<String>,
}

/// Parses complete JSONL step records from the tail of a `transcript.jsonl` byte slice.
///
/// When `started_at_bof` is `false`, the leading slice before the first `\n` is skipped
/// because seeking into the middle of a file lands inside a partial line.
#[must_use]
pub fn parse_transcript_tail_lines(
    tail_bytes: &[u8],
    started_at_bof: bool,
) -> Option<TranscriptTail> {
    let slice = if started_at_bof {
        tail_bytes
    } else {
        let first_nl = tail_bytes.iter().position(|&b| b == b'\n')?;
        tail_bytes.get(first_nl + 1..)?
    };

    let mut last_step_index: Option<u64> = None;
    let mut last_non_sdk_type: Option<String> = None;
    let mut last_user_step_index: Option<u64> = None;

    for raw_line in slice.split(|&b| b == b'\n') {
        let trimmed = raw_line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(header) = serde_json::from_slice::<TranscriptStepHeader>(trimmed) else {
            continue;
        };
        last_step_index = Some(header.step_index);
        if header.source.as_deref() != Some("SYSTEM_SDK") {
            last_non_sdk_type = header.step_type.clone();
        }
        if header.step_type.as_deref() == Some("USER_INPUT") {
            last_user_step_index = Some(header.step_index);
        }
    }

    Some(TranscriptTail {
        last_step_index: last_step_index?,
        last_non_sdk_type,
        last_user_step_index,
    })
}

/// Reads the tail of an Antigravity `transcript.jsonl` file using progressive bounded
/// backward seeks (`64 KiB -> 256 KiB -> 1 MiB`), expanding whenever `last_user_step_index`
/// is not yet found, and extracts [`TranscriptTail`] metadata.
#[must_use]
pub fn inspect_transcript_tail(path: &Path) -> Option<TranscriptTail> {
    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len == 0 {
        return None;
    }

    let mut best: Option<TranscriptTail> = None;
    for window in TRANSCRIPT_TAIL_WINDOWS {
        let offset = file_len.saturating_sub(window);
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return best;
        }
        let mut buf = Vec::new();
        if file.by_ref().take(window).read_to_end(&mut buf).is_err() {
            return best;
        }
        if let Some(tail) = parse_transcript_tail_lines(&buf, offset == 0) {
            let found_user_step = tail.last_user_step_index.is_some();
            best = Some(tail);
            if found_user_step || offset == 0 {
                return best;
            }
        } else if offset == 0 {
            break;
        }
    }
    best
}

/// Returns `true` when `tail` proves the current `PreInvocation` turn was woken by a
/// non-user event (such as a completed background `wait` task or scheduled
/// timer) rather than a new `USER_INPUT` step.
#[must_use]
pub fn is_non_user_wakeup(tail: &TranscriptTail, initial_num_steps: Option<u64>) -> bool {
    tail.last_non_sdk_type
        .as_deref()
        .is_some_and(|step_type| step_type != "USER_INPUT")
        && initial_num_steps.is_none_or(|steps| tail.last_step_index.saturating_add(1) >= steps)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PreInvocationDedupeRecord {
    prompt_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_step_index: Option<u64>,
    handled_at_ms: i64,
}

/// Checks whether `(conversation_id, prompt)` was already handled within
/// [`PRE_INVOCATION_DEDUPE_WINDOW_MS`], and records the new `(prompt_hash, now_ms)` pair when
/// not a duplicate.
///
/// Returns `true` when this invocation is a duplicate and should be skipped, or `false` when
/// the caller should proceed. I/O failures fail open (`false`) so hooks never block.
pub fn is_duplicate_pre_invocation_and_record(
    state_dir: &Path,
    conversation_id: &str,
    prompt: &str,
    now_ms: i64,
) -> bool {
    is_duplicate_pre_invocation_with_step_and_record(
        state_dir,
        conversation_id,
        prompt,
        None,
        now_ms,
    )
}

/// Step-aware variant of [`is_duplicate_pre_invocation_and_record`].
///
/// - When both the persisted record and the current invocation supply a `user_step_index`,
///   matching indices always deduplicate (regardless of elapsed wall-clock time) and distinct
///   indices always proceed (even within 60 seconds, such as after `/rename`).
/// - When either side lacks `user_step_index`, falls back to the `(prompt_hash, 60s)` window
///   and backfills `user_step_index` when available so later wakeups remain deduplicated.
pub fn is_duplicate_pre_invocation_with_step_and_record(
    state_dir: &Path,
    conversation_id: &str,
    prompt: &str,
    user_step_index: Option<u64>,
    now_ms: i64,
) -> bool {
    let Some(clean_conv_id) = non_empty_trimmed(Some(conversation_id)) else {
        return false;
    };
    let Some(stem) = sanitize_filename_component(clean_conv_id) else {
        return false;
    };
    let dedupe_dir = state_dir.join(PRE_INVOCATION_DEDUPE_SUBDIR);
    let path = dedupe_dir.join(format!("{stem}.json"));
    let prompt_hash = format!("{:032x}", fnv1a_128(&[prompt.trim().as_bytes()]));

    let write_record = |record: &PreInvocationDedupeRecord| {
        if ensure_owner_only_dir(state_dir).is_ok()
            && ensure_owner_only_dir(&dedupe_dir).is_ok()
            && let Ok(payload) = serde_json::to_vec(record)
        {
            let _ = write_owner_only_atomic(&path, &payload);
        }
    };

    if let Ok(contents) = std::fs::read_to_string(&path)
        && let Ok(existing) = serde_json::from_str::<PreInvocationDedupeRecord>(&contents)
    {
        match (existing.user_step_index, user_step_index) {
            (Some(prev_step), Some(curr_step)) => {
                if prev_step == curr_step {
                    return true;
                }
            }
            _ => {
                let age_ms = now_ms.saturating_sub(existing.handled_at_ms);
                if existing.prompt_hash == prompt_hash
                    && (0..=PRE_INVOCATION_DEDUPE_WINDOW_MS).contains(&age_ms)
                {
                    if existing.user_step_index.is_none() && user_step_index.is_some() {
                        write_record(&PreInvocationDedupeRecord {
                            prompt_hash,
                            user_step_index,
                            handled_at_ms: existing.handled_at_ms,
                        });
                    }
                    return true;
                }
            }
        }
    }

    write_record(&PreInvocationDedupeRecord {
        prompt_hash,
        user_step_index,
        handled_at_ms: now_ms,
    });
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::io::Write;

    use tempfile::NamedTempFile;

    use super::*;

    fn write_large_transcript_with_user_step_at_tail_distance(
        trailing_filler_bytes: usize,
    ) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            "{{\"step_index\":7,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}}"
        )
        .unwrap();

        let payload = "a".repeat(1000);
        let mut written = 0usize;
        let mut step = 8u64;
        while written < trailing_filler_bytes {
            let line = format!(
                "{{\"step_index\":{step},\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"payload\":\"{payload}\"}}\n"
            );
            file.write_all(line.as_bytes()).unwrap();
            written += line.len();
            step += 1;
        }
        file.flush().unwrap();
        file
    }

    #[test]
    fn inspect_transcript_tail_expands_64k_to_256k_to_1m_until_user_step_found() {
        // 1. USER_INPUT ~100 KiB from EOF (> 64 KiB, < 256 KiB): expands to 256 KiB window.
        let file_256k = write_large_transcript_with_user_step_at_tail_distance(100 * 1024);
        let tail_256k = inspect_transcript_tail(file_256k.path()).unwrap();
        assert_eq!(tail_256k.last_user_step_index, Some(7));
        assert_eq!(
            tail_256k.last_non_sdk_type.as_deref(),
            Some("PLANNER_RESPONSE")
        );

        // 2. USER_INPUT ~400 KiB from EOF (> 256 KiB, < 1 MiB): expands to 1 MiB window.
        let file_1m = write_large_transcript_with_user_step_at_tail_distance(400 * 1024);
        let tail_1m = inspect_transcript_tail(file_1m.path()).unwrap();
        assert_eq!(tail_1m.last_user_step_index, Some(7));
        assert_eq!(
            tail_1m.last_non_sdk_type.as_deref(),
            Some("PLANNER_RESPONSE")
        );

        // 3. USER_INPUT > 1.2 MiB from EOF (> 1 MiB cap): stays bounded, returns latest
        //    step metadata with last_user_step_index = None.
        let file_over_1m = write_large_transcript_with_user_step_at_tail_distance(1_200 * 1024);
        let tail_over_1m = inspect_transcript_tail(file_over_1m.path()).unwrap();
        assert_eq!(tail_over_1m.last_user_step_index, None);
        assert_eq!(
            tail_over_1m.last_non_sdk_type.as_deref(),
            Some("PLANNER_RESPONSE")
        );
        assert!(tail_over_1m.last_step_index > 100);
    }
}
