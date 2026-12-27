//! Prompt builders and deterministic session IDs for `agentelegraph-live-test`.

use std::path::Path;

use agentelegraph::core::Harness;

/// Protocol-level live-agent test scenarios beyond the basic ring relay.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolScenario {
    Ack,
    Revoke,
    ToFilter,
    WaitReplySeconds,
    RequireAck,
}

pub(crate) fn test_session_id(harness: Harness) -> &'static str {
    harness.adapter().live_test_session_id()
}

pub(crate) fn build_continue_prompt(
    harness: Harness,
    workspace: &Path,
    continue_nonce: &str,
) -> String {
    let adapter = harness.adapter();
    let sid = adapter.live_test_session_id();
    format!(
        "You are resuming an automated agentelegraph MCP integration test with --continue. \
         Preserve your existing session identity ({sid:?}) and perform these exact steps in order:\n\
         1. Call `register` with session_id={sid:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `query` to confirm you are active on the broker.\n\
         3. Respond with `CONTINUE_OK {continue_nonce}` and stop immediately.",
        adapter.canonical_vendor_label(),
        workspace.display().to_string(),
    )
}

pub(crate) fn build_relay_prompt(
    agent: Harness,
    next_agent: Harness,
    workspace: &Path,
    wait_secs: u64,
) -> String {
    let adapter = agent.adapter();
    let sid = adapter.live_test_session_id();
    let next_sid = next_agent.adapter().live_test_session_id();
    format!(
        "You are running an automated agentelegraph MCP integration test. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={sid:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `wait` with session_id={sid:?} and timeout_seconds={wait_secs}.\n\
         3. Take the `body` of the first message you receive and call `send` with \
            from_session={sid:?}, to_session={next_sid:?}, and body set to `<received_body> -> {sid}`.\n\
         4. Respond with `DONE` and stop immediately.",
        adapter.canonical_vendor_label(),
        workspace.display().to_string(),
    )
}

pub(crate) fn build_initiator_prompt(
    initiator: Harness,
    first_target: Harness,
    all_agents: &[Harness],
    nonce: &str,
    workspace: &Path,
    wait_secs: u64,
) -> String {
    let adapter = initiator.adapter();
    let sid = adapter.live_test_session_id();
    let target_sid = first_target.adapter().live_test_session_id();
    let expected_peers: Vec<&str> = all_agents.iter().copied().map(test_session_id).collect();
    format!(
        "You are running an automated agentelegraph MCP integration test as the ring initiator. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={sid:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `query` to confirm peers ({}) are registered.\n\
         3. Call `send` with from_session={sid:?}, to_session={target_sid:?}, and body={:?}.\n\
         4. Call `wait` with session_id={sid:?} and timeout_seconds={wait_secs} to receive the relayed message back.\n\
         5. Print the final received message body and stop immediately.",
        adapter.canonical_vendor_label(),
        workspace.display().to_string(),
        expected_peers.join(", "),
        format!("RELAY {nonce}: {sid}"),
    )
}

/// Builds a live-agent prompt exercising a specific MCP protocol feature (`ack`, `revoke`,
/// `to_filter`, `wait_reply_seconds`, or `require_ack`).
#[allow(dead_code)]
pub(crate) fn build_protocol_scenario_prompt(
    scenario: ProtocolScenario,
    caller: Harness,
    target: Harness,
    workspace: &Path,
    nonce: &str,
    wait_secs: u64,
) -> String {
    let adapter = caller.adapter();
    let sid = adapter.live_test_session_id();
    let vendor = adapter.canonical_vendor_label();
    let ws = workspace.display().to_string();
    let target_sid = target.adapter().live_test_session_id();

    let steps = match scenario {
        ProtocolScenario::Ack => format!(
            "2. Call `wait` with session_id={sid:?} and timeout_seconds={wait_secs}.\n\
             3. For the first received message ID, call `ack` with status=\"accepted\", then status=\"started\", then status=\"finished\" and note=\"ack-ok {nonce}\".\n\
             4. Respond with `ACK_DONE {nonce}` and stop immediately."
        ),
        ProtocolScenario::Revoke => format!(
            "2. Call `send` with from_session={sid:?}, to_session={target_sid:?}, and body=\"REVOKE {nonce}\".\n\
             3. Immediately call `revoke` with the returned `message_id` before it is delivered.\n\
             4. Respond with `REVOKE_DONE {nonce}` and stop immediately."
        ),
        ProtocolScenario::ToFilter => format!(
            "2. Call `send` with from_session={sid:?}, to_filter={{\"workspace\": \"{ws}\", \"exclude_self\": true}}, max_recipients=4, and body=\"FILTER {nonce}\".\n\
             3. Confirm `recipients_count >= 1` in the response.\n\
             4. Respond with `TO_FILTER_DONE {nonce}` and stop immediately."
        ),
        ProtocolScenario::WaitReplySeconds => format!(
            "2. Call `send` with from_session={sid:?}, to_session={target_sid:?}, thread_id=\"reply-{nonce}\", wait_reply_seconds={wait_secs}, and body=\"PING {nonce}\".\n\
             3. Print the correlated reply body from the `send` response.\n\
             4. Respond with `WAIT_REPLY_DONE {nonce}` and stop immediately."
        ),
        ProtocolScenario::RequireAck => format!(
            "2. Call `send` with from_session={sid:?}, to_session={target_sid:?}, require_ack=true, ack_timeout_seconds=30, and body=\"REQ_ACK {nonce}\".\n\
             3. Call `query` with view=\"messages\" and ack_state=[\"unacked\", \"accepted\", \"started\", \"finished\"] to inspect the message's ack status.\n\
             4. Respond with `REQUIRE_ACK_DONE {nonce}` and stop immediately."
        ),
    };

    format!(
        "You are running an automated agentelegraph MCP protocol test. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={sid:?}, vendor={vendor:?}, workspace={ws:?}.\n\
         {steps}"
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use agentelegraph::core::Harness;

    use super::{ProtocolScenario, build_protocol_scenario_prompt};

    #[test]
    fn protocol_scenario_prompts_cover_ack_revoke_to_filter_wait_reply_and_require_ack() {
        let ws = Path::new("/tmp/live-test-ws");
        let cases = [
            (
                ProtocolScenario::Ack,
                &["`ack`", "status=\"accepted\"", "status=\"finished\""][..],
            ),
            (
                ProtocolScenario::Revoke,
                &["`send`", "`revoke`", "message_id"][..],
            ),
            (
                ProtocolScenario::ToFilter,
                &["to_filter=", "max_recipients=4", "exclude_self"][..],
            ),
            (
                ProtocolScenario::WaitReplySeconds,
                &["wait_reply_seconds=45", "reply-nonce-1"][..],
            ),
            (
                ProtocolScenario::RequireAck,
                &["require_ack=true", "ack_timeout_seconds=30", "ack_state="][..],
            ),
        ];

        for (scenario, expected_tokens) in cases {
            let prompt = build_protocol_scenario_prompt(
                scenario,
                Harness::ClaudeCode,
                Harness::Codex,
                ws,
                "nonce-1",
                45,
            );
            assert!(
                prompt.contains("`register`"),
                "scenario {scenario:?} must register first"
            );
            for token in expected_tokens {
                assert!(
                    prompt.contains(token),
                    "scenario {scenario:?} missing {token:?} in:\n{prompt}"
                );
            }
        }
    }
}
