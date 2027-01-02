package main

import (
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

func testSessionID(h harness.Harness) string {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return string(h) + "-test"
	}
	return adapter.LiveTestSessionID
}

func buildContinuePrompt(h harness.Harness, sessionSecret, workspace, continueNonce string) string {
	adapter, _ := harness.Lookup(h)
	sid := adapter.LiveTestSessionID
	return fmt.Sprintf(
		"You are resuming an automated agentelegraph MCP integration test with --continue. "+
			"Preserve your existing session identity (%q) and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, session_secret=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `query` to confirm you are active on the broker.\n"+
			"3. Respond with `CONTINUE_OK %s` and stop immediately.",
		sid, sid, sessionSecret, adapter.CanonicalVendorLabel, workspace, continueNonce,
	)
}

func buildRelayPrompt(agent, nextAgent harness.Harness, sessionSecret, workspace string, waitSecs uint64) string {
	adapter, _ := harness.Lookup(agent)
	nextAdapter, _ := harness.Lookup(nextAgent)
	sid := adapter.LiveTestSessionID
	nextSID := nextAdapter.LiveTestSessionID
	return fmt.Sprintf(
		"You are running an automated agentelegraph MCP integration test. "+
			"Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n"+
			"1. Call `register` with session_id=%q, session_secret=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `wait` with session_id=%q and timeout_seconds=%d.\n"+
			"3. Take the `body` of the first message you receive and call `send` with "+
			"from_session=%q, to_session=%q, and body set to `<received_body> -> %s`.\n"+
			"4. Respond with `DONE` and stop immediately.",
		sid, sessionSecret, adapter.CanonicalVendorLabel, workspace, sid, waitSecs, sid, nextSID, sid,
	)
}

func buildInitiatorPrompt(
	initiator, firstTarget harness.Harness,
	allAgents []harness.Harness,
	sessionSecret, nonce, workspace string,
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
			"1. Call `register` with session_id=%q, session_secret=%q, vendor=%q, workspace=%q.\n"+
			"2. Call `query` to confirm peers (%s) are registered.\n"+
			"3. Call `send` with from_session=%q, to_session=%q, and body=%q.\n"+
			"4. Call `wait` with session_id=%q and timeout_seconds=%d to receive the relayed message back.\n"+
			"5. Print the final received message body and stop immediately.",
		sid, sessionSecret, adapter.CanonicalVendorLabel, workspace, strings.Join(peers, ", "), sid, targetSID, body, sid, waitSecs,
	)
}
