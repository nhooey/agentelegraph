use agentelegraph::util::ansi::strip_ansi as strip_ansi_raw;

pub(crate) const REQUIRED_MCP_TOOLS: [&str; 5] = [
    "register",
    "list_sessions",
    "send_message",
    "revoke_message",
    "wait_for_message",
];

const WRAP_STOP_PREFIXES: [char; 9] = ['>', '❯', '─', '│', '?', '●', '○', '▸', '•'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AckToolsCheck {
    pub(crate) ok: bool,
    pub(crate) matched: Vec<String>,
    pub(crate) missing: Vec<String>,
    pub(crate) error: Option<String>,
}

pub(crate) fn strip_ansi(raw_text: &str) -> String {
    strip_ansi_raw(raw_text).replace('\r', "")
}

pub(crate) fn matches_canonical_tool(token: &str, canonical: &str) -> bool {
    let cleaned = token.trim().trim_matches(|c: char| {
        matches!(
            c,
            '`' | '\''
                | '"'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '.'
                | ','
                | ';'
                | ':'
        )
    });
    if cleaned.is_empty() {
        return false;
    }
    if cleaned == canonical {
        return true;
    }
    ['_', ':', '/', '.']
        .iter()
        .any(|sep| cleaned.ends_with(&format!("{sep}{canonical}")))
}

fn is_wrap_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '/' | '-')
}

fn matches_wrap_token_pattern(stripped: &str) -> bool {
    let mut chars = stripped.chars().peekable();

    loop {
        let mut seg_len = 0usize;
        while chars.peek().is_some_and(|c| is_wrap_token_char(*c)) {
            let _ = chars.next();
            seg_len += 1;
        }
        if seg_len == 0 {
            return false;
        }

        match chars.peek() {
            None => return true,
            Some(',') => {
                let _ = chars.next();
                if chars.peek().is_none() {
                    return true;
                }
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    let _ = chars.next();
                }
                if chars.peek().is_none() {
                    return false;
                }
            }
            Some(_) => return false,
        }
    }
}

pub(crate) fn is_wrapped_continuation(line: &str) -> bool {
    let stripped = line.trim();
    !stripped.is_empty()
        && !stripped.starts_with(WRAP_STOP_PREFIXES)
        && !stripped.contains('=')
        && matches_wrap_token_pattern(stripped)
}

pub(crate) fn append_wrapped_segment(acc: &str, segment: &str) -> String {
    if acc.is_empty() {
        return segment.to_owned();
    }
    if acc.ends_with(',') {
        return format!("{acc} {segment}");
    }
    let tail = acc
        .rsplit(',')
        .next()
        .and_then(|part| part.split_whitespace().last())
        .unwrap_or("");
    let tail_complete = REQUIRED_MCP_TOOLS
        .iter()
        .any(|tool| matches_canonical_tool(tail, tool));
    if tail_complete {
        format!("{acc} {segment}")
    } else {
        format!("{acc}{segment}")
    }
}

pub(crate) fn collect_wrapped_payload(lines: &[&str], start_idx: usize, prefix: &str) -> String {
    let first = lines[start_idx];
    let Some(pos) = first.find(prefix) else {
        return String::new();
    };
    let initial_tail = first[pos + prefix.len()..].trim();
    let end_idx = (start_idx + 5).min(lines.len());
    let continuations: Vec<&str> = lines[start_idx + 1..end_idx]
        .iter()
        .copied()
        .take_while(|line| is_wrapped_continuation(line))
        .map(str::trim)
        .collect();
    if initial_tail.is_empty() && continuations.is_empty() {
        return String::new();
    }
    continuations
        .into_iter()
        .fold(initial_tail.to_owned(), |acc, seg| {
            append_wrapped_segment(&acc, seg)
        })
        .trim()
        .to_owned()
}

pub(crate) fn extract_prefixed_payloads(screen_text: &str, prefix: &str) -> Vec<String> {
    let cleaned = strip_ansi(screen_text);
    let lines: Vec<&str> = cleaned.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains(prefix))
        .map(|(idx, _)| collect_wrapped_payload(&lines, idx, prefix))
        .filter(|item| !item.is_empty())
        .collect()
}

pub(crate) fn check_ack_tools_screen(screen_text: &str) -> AckToolsCheck {
    let payloads = extract_prefixed_payloads(screen_text, "ACK_TOOLS=");
    let Some(best_payload) = payloads.last() else {
        return AckToolsCheck {
            ok: false,
            matched: Vec::new(),
            missing: REQUIRED_MCP_TOOLS.iter().map(|s| (*s).to_owned()).collect(),
            error: Some("missing ACK_TOOLS= output line on captured PTY screen".to_owned()),
        };
    };

    let tokens: Vec<&str> = best_payload
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '`' | '|' | '│'))
        .filter(|tok| !tok.is_empty())
        .collect();

    let missing: Vec<String> = REQUIRED_MCP_TOOLS
        .iter()
        .filter(|tool| !tokens.iter().any(|tok| matches_canonical_tool(tok, tool)))
        .map(|tool| (*tool).to_owned())
        .collect();
    let matched: Vec<String> = REQUIRED_MCP_TOOLS
        .iter()
        .filter(|tool| !missing.iter().any(|m| m == *tool))
        .map(|tool| (*tool).to_owned())
        .collect();

    if !missing.is_empty() {
        return AckToolsCheck {
            ok: false,
            matched,
            error: Some(format!(
                "ACK_TOOLS= output missing required tools: {}",
                missing.join(", ")
            )),
            missing,
        };
    }

    AckToolsCheck {
        ok: true,
        matched,
        missing: Vec::new(),
        error: None,
    }
}

pub(crate) fn check_sentinel_on_screen(screen_text: &str, sentinel: &str) -> Result<(), String> {
    let cleaned = strip_ansi(screen_text);
    if cleaned.lines().any(|line| line.contains(sentinel)) {
        return Ok(());
    }
    if let Some((key, expected_val)) = sentinel.split_once('=') {
        let payloads = extract_prefixed_payloads(screen_text, &format!("{key}="));
        if payloads
            .iter()
            .any(|payload| payload.contains(expected_val))
        {
            return Ok(());
        }
    }
    Err(format!(
        "missing sentinel {sentinel:?} on captured PTY screen"
    ))
}

/// Matches Ink selection items such as `❯ 1. No, exit`, `❯ No, exit`, `> 1. Yes, ...`, `> Yes`.
pub(crate) fn matches_ink_option(screen: &str, option_prefix: &str) -> bool {
    let cleaned = strip_ansi(screen);
    cleaned.lines().any(|line| {
        let trimmed = line.trim_start();
        let Some(after_cursor) = trimmed
            .strip_prefix('❯')
            .or_else(|| trimmed.strip_prefix('>'))
        else {
            return false;
        };
        let mut rest = after_cursor.trim_start();
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 && rest.as_bytes().get(digits_len) == Some(&b'.') {
            rest = rest[digits_len + 1..].trim_start();
        }
        rest.starts_with(option_prefix)
    })
}

pub(crate) fn matches_ink_trust_prompt(screen: &str) -> bool {
    let cleaned = strip_ansi(screen);
    cleaned.contains("trust this folder")
        || cleaned.contains("Yes, proceed")
        || cleaned.contains("trust the contents of this project")
}

pub(crate) fn matches_ink_bypass_prompt(screen: &str) -> bool {
    let cleaned = strip_ansi(screen);
    cleaned.contains("Bypass Permissions mode") || cleaned.contains("Yes, I accept")
}

pub(crate) fn matches_agy_thought_prompt(screen: &str) -> bool {
    let cleaned = strip_ansi(screen);
    if !cleaned.contains("Auto mode:") {
        return false;
    }
    let needle = "Thought for ";
    let mut offset = 0usize;
    while let Some(pos) = cleaned[offset..].find(needle) {
        let digit_idx = offset + pos + needle.len();
        if cleaned
            .as_bytes()
            .get(digit_idx)
            .is_some_and(u8::is_ascii_digit)
        {
            return true;
        }
        offset = digit_idx;
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn check_ack_tools_rejects_prompt_echo_and_incomplete_lists() {
        let prompt_only = concat!(
            "> Inspect every active MCP tool exposed by this session's agentelegraph or broker server ",
            "and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed ",
            "by an equals sign and all callable MCP tool names.\n",
            "(must NOT pass: register, list_sessions, send_message, revoke_message, wait_for_message)\n"
        );
        let r1 = check_ack_tools_screen(prompt_only);
        assert!(!r1.ok);
        assert_eq!(r1.missing.len(), 5);
        assert!(r1.error.unwrap().starts_with("missing ACK_TOOLS="));

        let partial = concat!(
            "ACK_TOOLS=mcp_agentelegraph-e2e_broker_register, ",
            "mcp_agentelegraph-e2e_broker_list_sessions, ",
            "mcp_agentelegraph-e2e_broker_send_message, ",
            "mcp_agentelegraph-e2e_broker_wait_for_message\n"
        );
        let r2 = check_ack_tools_screen(partial);
        assert!(!r2.ok);
        assert_eq!(r2.missing, vec!["revoke_message"]);
        assert!(r2.matched.iter().any(|t| t == "register"));

        let agy_ansi = format!(
            "{prompt_only}\x1b[32mACK_TOOLS=mcp_agentelegraph-e2e_broker_register, \
             mcp_agentelegraph-e2e_broker_list_sessions, \
             mcp_agentelegraph-e2e_broker_send_message, \
             mcp_agentelegraph-e2e_broker_revoke_message, \
             mcp_agentelegraph-e2e_broker_wait_for_message\x1b[0m\n"
        );
        let r3 = check_ack_tools_screen(&agy_ansi);
        assert!(r3.ok && r3.missing.is_empty() && r3.error.is_none() && r3.matched.len() == 5);

        let claude = concat!(
            "ACK_TOOLS=mcp__agentelegraph__register, mcp__agentelegraph__list_sessions, ",
            "mcp__agentelegraph__send_message, mcp__agentelegraph__revoke_message, ",
            "mcp__agentelegraph__wait_for_message\n"
        );
        let r4 = check_ack_tools_screen(claude);
        assert!(r4.ok && r4.missing.is_empty());

        let wrapped_agy = concat!(
            "  ACK_TOOLS=mcp_agentelegraph-e2e_broker_register, mcp_agentelegraph-e2e_broker_list_sessions,\n",
            "  mcp_agentelegraph-e2e_broker_send_message, mcp_agentelegraph-\n",
            "  e2e_broker_revoke_message, mcp_agentelegraph-e2e_broker_wait_for_message\n"
        );
        assert!(check_ack_tools_screen(wrapped_agy).ok);

        let wrapped_claude = concat!(
            "⏺ ACK_TOOLS=mcp__agentelegraph__list_sessions,mcp__agentelegraph__register,",
            "mcp__agentelegraph__revoke_message,mcp__agentelegraph__send_message,mcp__agentelegrap\n",
            "  h__wait_for_message\n"
        );
        assert!(check_ack_tools_screen(wrapped_claude).ok);

        let incomplete_prose = concat!(
            "  ACK_TOOLS=register, list_sessions, send_message\n",
            "  I am missing revoke_message and wait_for_message here.\n"
        );
        let r_prose = check_ack_tools_screen(incomplete_prose);
        assert!(!r_prose.ok);
        assert_eq!(r_prose.missing, vec!["revoke_message", "wait_for_message"]);

        let empty_tools = "ACK_TOOLS=\nI do not have register, list_sessions, send_message, revoke_message, wait_for_message.\n";
        let r_empty = check_ack_tools_screen(empty_tools);
        assert!(!r_empty.ok && r_empty.missing.len() == 5);
    }

    #[test]
    fn check_sentinel_rejects_prompt_echo_and_accepts_wrapped() {
        let nonce = "e2e-nonce-test-99";
        let prompt = format!(
            "> Send a message joining PING with {nonce}. Once received print ROUND_TRIP with _DONE={nonce}.\n"
        );
        let sentinel = format!("ROUND_TRIP_DONE={nonce}");
        assert!(check_sentinel_on_screen(&prompt, &sentinel).is_err());
        assert!(
            check_sentinel_on_screen(&format!("{prompt}\x1b[1m{sentinel}\x1b[0m\n"), &sentinel)
                .is_ok()
        );
        assert!(
            check_sentinel_on_screen("  ROUND_TRIP_DONE=e2e-nonce-\n  test-99\n", &sentinel)
                .is_ok()
        );
        assert!(
            check_sentinel_on_screen(&format!("  ROUND_TRIP_DONE=\n  {nonce}\n"), &sentinel)
                .is_ok()
        );
    }

    #[test]
    fn ink_prompt_matchers_handle_numbered_and_plain_options() {
        assert!(matches_ink_option("❯ 1. No, exit", "No, exit"));
        assert!(matches_ink_option("❯ 1. Yes, I trust this folder", "Yes"));
        assert!(matches_ink_option("> Yes, I trust this folder", "Yes"));
        assert!(!matches_ink_option("1. Yes, I trust this folder", "Yes"));
        assert!(matches_agy_thought_prompt("Auto mode: on\nThought for 3s"));
        assert!(!matches_agy_thought_prompt("Auto mode: on\nThinking..."));
    }
}
