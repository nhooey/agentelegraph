//! Prompt builders and deterministic session IDs for `agentelegraph-live-test`.

use std::path::Path;

use agentelegraph::core::Harness;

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
         2. Call `list_sessions` to confirm you are active on the broker.\n\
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
         2. Call `wait_for_message` with session_id={sid:?} and timeout_seconds={wait_secs}.\n\
         3. Take the `body` of the first message you receive and call `send_message` with \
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
         2. Call `list_sessions` to confirm peers ({}) are registered.\n\
         3. Call `send_message` with from_session={sid:?}, to_session={target_sid:?}, and body={:?}.\n\
         4. Call `wait_for_message` with session_id={sid:?} and timeout_seconds={wait_secs} to receive the relayed message back.\n\
         5. Print the final received message body and stop immediately.",
        adapter.canonical_vendor_label(),
        workspace.display().to_string(),
        expected_peers.join(", "),
        format!("RELAY {nonce}: {sid}"),
    )
}
