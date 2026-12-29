package main

import (
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// ProtocolScenario selects a protocol-level live-agent test prompt beyond the basic ring relay.
type ProtocolScenario string

const (
	ScenarioAck              ProtocolScenario = "ack"
	ScenarioRevoke           ProtocolScenario = "revoke"
	ScenarioToFilter         ProtocolScenario = "to_filter"
	ScenarioWaitReplySeconds ProtocolScenario = "wait_reply_seconds"
	ScenarioRequireAck       ProtocolScenario = "require_ack"
)

func testSessionID(h harness.Harness) string {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return string(h) + "-test"
	}
	return adapter.LiveTestSessionID
}

func buildContinuePrompt(h harness.Harness, workspace, continueNonce string) string {
	adapter, _ := harness.Lookup(h)
	sid := adapter.LiveTestSessionID
	return fmt.Sprintf(
		"You are resuming an automated agentelegraph MCP integration test with --continue. "+
			"Preserve your existing session identity (%q) and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `query` to confirm you are active on the broker.\n"+
			"3. Respond with `CONTINUE_OK %s` and stop immediately.",
		sid, sid, adapter.CanonicalVendorLabel, workspace, continueNonce,
	)
}

func buildRelayPrompt(agent, nextAgent harness.Harness, workspace string, waitSecs uint64) string {
	adapter, _ := harness.Lookup(agent)
	nextAdapter, _ := harness.Lookup(nextAgent)
	sid := adapter.LiveTestSessionID
	nextSID := nextAdapter.LiveTestSessionID
	return fmt.Sprintf(
		"You are running an automated agentelegraph MCP integration test. "+
			"Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `wait` with session_id=%q and timeout_seconds=%d.\n"+
			"3. Take the `body` of the first message you receive and call `send` with "+
			"from_session=%q, to_session=%q, and body set to `<received_body> -> %s`.\n"+
			"4. Respond with `DONE` and stop immediately.",
		sid, adapter.CanonicalVendorLabel, workspace, sid, waitSecs, sid, nextSID, sid,
	)
}

func buildInitiatorPrompt(
	initiator, firstTarget harness.Harness,
	allAgents []harness.Harness,
	nonce, workspace string,
	waitSecs uint64,
) string {
	adapter, _ := harness.Lookup(initiator)
	targetAdapter, _ := harness.Lookup(firstTarget)
	sid := adapter.LiveTestSessionID
	targetSID := targetAdapter.LiveTestSessionID
	peers := make([]string, len(allAgents))
	for i, a := range allAgents {
		peers[i] = testSessionID(a)
	}
	body := fmt.Sprintf("RELAY %s: %s", nonce, sid)
	return fmt.Sprintf(
		"You are running an automated agentelegraph MCP integration test as the ring initiator. "+
			"Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `query` to confirm peers (%s) are registered.\n"+
			"3. Call `send` with from_session=%q, to_session=%q, and body=%q.\n"+
			"4. Call `wait` with session_id=%q and timeout_seconds=%d to receive the relayed message back.\n"+
			"5. Print the final received message body and stop immediately.",
		sid, adapter.CanonicalVendorLabel, workspace, strings.Join(peers, ", "), sid, targetSID, body, sid, waitSecs,
	)
}

func buildProtocolScenarioPrompt(
	scenario ProtocolScenario,
	caller, target harness.Harness,
	workspace, nonce string,
	waitSecs uint64,
) string {
	adapter, _ := harness.Lookup(caller)
	targetAdapter, _ := harness.Lookup(target)
	sid := adapter.LiveTestSessionID
	targetSID := targetAdapter.LiveTestSessionID

	var steps string
	switch scenario {
	case ScenarioAck:
		steps = fmt.Sprintf(
			"2. Call `wait` with session_id=%q and timeout_seconds=%d.\n"+
				"3. For the first received message ID, call `ack` with status=\"accepted\", then status=\"started\", then status=\"finished\" and note=\"ack-ok %s\".\n"+
				"4. Respond with `ACK_DONE %s` and stop immediately.",
			sid, waitSecs, nonce, nonce,
		)
	case ScenarioRevoke:
		steps = fmt.Sprintf(
			"2. Call `send` with from_session=%q, to_session=%q, and body=\"REVOKE %s\".\n"+
				"3. Immediately call `revoke` with the returned `message_id` before it is delivered.\n"+
				"4. Respond with `REVOKE_DONE %s` and stop immediately.",
			sid, targetSID, nonce, nonce,
		)
	case ScenarioToFilter:
		steps = fmt.Sprintf(
			"2. Call `send` with from_session=%q, to_filter={\"workspace\": %q, \"exclude_self\": true}, max_recipients=4, and body=\"FILTER %s\".\n"+
				"3. Confirm `recipients_count >= 1` in the response.\n"+
				"4. Respond with `TO_FILTER_DONE %s` and stop immediately.",
			sid, workspace, nonce, nonce,
		)
	case ScenarioWaitReplySeconds:
		steps = fmt.Sprintf(
			"2. Call `send` with from_session=%q, to_session=%q, thread_id=\"reply-%s\", wait_reply_seconds=%d, and body=\"PING %s\".\n"+
				"3. Print the correlated reply body from the `send` response.\n"+
				"4. Respond with `WAIT_REPLY_DONE %s` and stop immediately.",
			sid, targetSID, nonce, waitSecs, nonce, nonce,
		)
	case ScenarioRequireAck:
		steps = fmt.Sprintf(
			"2. Call `send` with from_session=%q, to_session=%q, require_ack=true, ack_timeout_seconds=30, and body=\"REQ_ACK %s\".\n"+
				"3. Call `query` with view=\"messages\" and ack_state=[\"unacked\", \"accepted\", \"started\", \"finished\"] to inspect the message's ack status.\n"+
				"4. Respond with `REQUIRE_ACK_DONE %s` and stop immediately.",
			sid, targetSID, nonce, nonce,
		)
	}

	return fmt.Sprintf(
		"You are running an automated agentelegraph MCP protocol test. "+
			"Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, vendor=%q, workspace=%q.\n"+
			"%s",
		sid, adapter.CanonicalVendorLabel, workspace, steps,
	)
}
