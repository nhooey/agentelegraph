package muxe2e

import (
	"context"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

func sendLineForScenario(cfg *RunConfig, role, text string) error {
	delay := time.Duration(0)
	if cfg.Scenario == ScenarioLive {
		delay = 50 * time.Millisecond
	}
	return SendTmuxLine(cfg.RunID, role, text, delay)
}

func waitScreenContainsAll(cfg *RunConfig, role string, needles []string, deadline time.Time) error {
	pollDelay := 15 * time.Millisecond
	for {
		screen, _ := CaptureTmuxScreen(cfg.RunID, role)
		allFound := true
		for _, n := range needles {
			if !strings.Contains(screen, n) {
				allFound = false
				break
			}
		}
		if allFound {
			return nil
		}
		if time.Now().After(deadline) {
			_, _ = fmt.Fprintf(cfg.Stderr, "--- captured screen (%s) ---\n%s\n", role, screen)
			return TimeoutErr("timed out waiting for '%s' in pane %s", strings.Join(needles, "' and '"), role)
		}
		time.Sleep(pollDelay)
		pollDelay = min(pollDelay*2, 200*time.Millisecond)
	}
}

func waitSessionListening(ctx context.Context, c *client.BrokerClient, sessionID string, deadline time.Time) error {
	pollDelay := 15 * time.Millisecond
	for {
		if sessions, err := QueryActiveSessions(ctx, c); err == nil && SessionIsListening(sessions, sessionID) {
			return nil
		}
		if time.Now().After(deadline) {
			return TimeoutErr("timed out waiting for session %s to report status=listening", sessionID)
		}
		time.Sleep(pollDelay)
		pollDelay = min(pollDelay*2, 200*time.Millisecond)
	}
}

// VerifyCheckpointPass executes all enabled verification workflows for one checkpoint pass.
func VerifyCheckpointPass(
	ctx context.Context,
	cfg *RunConfig,
	desired DesiredSpec,
	checkpointLabel string,
	checkpointIndex, totalCheckpoints int,
	elapsed time.Duration,
) (VerifyPassReport, error) {
	verifyStarted := time.Now()
	obs := ObserveState(ctx, cfg, desired)
	port, hasPort := ReadBrokerPort(cfg.RunDir)
	nonce := fmt.Sprintf("e2e-nonce-%s-cp%d-%d-%d", cfg.RunID, checkpointIndex, time.Now().Unix(), os.Getpid())

	if !hasPort || !obs.Broker.HealthzOK {
		return VerifyPassReport{}, RuntimeErr("broker is not healthy for run %s at checkpoint t+%s", cfg.RunID, checkpointLabel)
	}

	baseURL := fmt.Sprintf("http://127.0.0.1:%d", port)
	mcpURL := baseURL + "/mcp"
	c := client.FromBaseURL(baseURL, 2*time.Second)

	probeStarted := time.Now()
	probe := ProbeMCPEndpoint(ctx, mcpURL, 15*time.Second)
	mcpProbeMs := uint64(time.Since(probeStarted).Milliseconds())
	if !probe.OK {
		return VerifyPassReport{}, RuntimeErr("MCP endpoint verification failed at checkpoint t+%s: %s", checkpointLabel, probe.Error)
	}

	peerCount := len(desired.Peers)
	pairCount := peerCount
	if peerCount == 2 {
		pairCount = 1
	}

	for _, peer := range desired.Peers {
		paneAlive := false
		for _, po := range obs.Peers {
			if po.Role == peer.Role && po.PaneAlive {
				paneAlive = true
				break
			}
		}
		if !paneAlive {
			return VerifyPassReport{}, RuntimeErr("pane for role %s is not alive at checkpoint t+%s", peer.Role, checkpointLabel)
		}
		if !SessionIsRegistered(obs.Broker.Sessions, peer.SessionID) {
			return VerifyPassReport{}, RuntimeErr("session %s missing from POST /query (sessions) at checkpoint t+%s", peer.SessionID, checkpointLabel)
		}
	}

	toolsAuditMs := map[string]uint64{}
	roundTrips := make([]RoundTripTiming, 0)
	var revokeMs *uint64
	if cfg.Workflows.Has(WorkflowCore) {
		coreDeadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
		var err error
		toolsAuditMs, roundTrips, revokeMs, err = runCoreWorkflow(ctx, cfg, desired, c, nonce, pairCount, coreDeadline)
		if err != nil {
			return VerifyPassReport{}, err
		}
	}

	var syncReply *SyncReplyTiming
	if cfg.Workflows.Has(WorkflowSyncReply) {
		syncDeadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
		sr, err := runSyncReplyWorkflow(ctx, cfg, desired, c, nonce, syncDeadline)
		if err != nil {
			return VerifyPassReport{}, err
		}
		syncReply = &sr
	}

	var brokerRestart *BrokerRestartTiming
	if cfg.Workflows.Has(WorkflowRestart) {
		restartDeadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
		br, err := runBrokerRestartWorkflow(ctx, cfg, desired, c, nonce, restartDeadline)
		if err != nil {
			return VerifyPassReport{}, err
		}
		brokerRestart = &br
	}

	continueResume := make([]ContinueResumeTiming, 0)
	if cfg.Workflows.Has(WorkflowContinue) {
		continueDeadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
		cr, err := runContinueResumeWorkflow(ctx, cfg, desired, port, c, nonce, continueDeadline)
		if err != nil {
			return VerifyPassReport{}, err
		}
		continueResume = cr
	}

	totalVerifyMs := uint64(time.Since(verifyStarted).Milliseconds())
	finalObs := ObserveState(ctx, cfg, desired)

	return VerifyPassReport{
		OK:             true,
		RunID:          cfg.RunID,
		Backend:        cfg.Backend,
		Scenario:       cfg.Scenario,
		Transport:      cfg.Transport,
		Workflows:      cfg.Workflows.Kinds(),
		Nonce:          nonce,
		Checkpoint:     checkpointLabel,
		Index:          checkpointIndex,
		Total:          totalCheckpoints,
		ElapsedSeconds: uint64(elapsed / time.Second),
		ElapsedMillis:  uint64(elapsed / time.Millisecond),
		PeersVerified:  peerCount,
		PairsVerified:  len(roundTrips),
		MCPTools:       probe.Tools,
		SessionsCount:  len(finalObs.SQLite.Sessions),
		MessageCounts:  finalObs.SQLite.MessageCounts,
		Timings: VerifyTimings{
			MCPProbeMs:     mcpProbeMs,
			ToolsAuditMs:   toolsAuditMs,
			RoundTrips:     roundTrips,
			RevokeMs:       revokeMs,
			SyncReply:      syncReply,
			BrokerRestart:  brokerRestart,
			ContinueResume: continueResume,
			TotalVerifyMs:  totalVerifyMs,
		},
	}, nil
}

func runMockRoundTripHop(
	ctx context.Context,
	cfg *RunConfig,
	c *client.BrokerClient,
	sender, receiver DesiredPeerSpec,
	hopNonce, pingWord, pongWord string,
	receiverAlreadyBgListening bool,
	deadline time.Time,
) (RoundTripTiming, error) {
	hopStarted := time.Now()
	if !receiverAlreadyBgListening {
		if err := sendLineForScenario(cfg, receiver.Role, fmt.Sprintf("wait %d %s", cfg.TimeoutSeconds, hopNonce)); err != nil {
			return RoundTripTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, receiver.Role, []string{
			fmt.Sprintf("[WAIT_BEGIN] session_id=%s timeout=%d tag=%s", receiver.SessionID, cfg.TimeoutSeconds, hopNonce),
		}, deadline); err != nil {
			return RoundTripTiming{}, err
		}
	}

	if err := sendLineForScenario(cfg, sender.Role, "list"); err != nil {
		return RoundTripTiming{}, err
	}
	if err := waitScreenContainsAll(cfg, sender.Role, []string{"[SESSIONS]"}, deadline); err != nil {
		return RoundTripTiming{}, err
	}

	if err := sendLineForScenario(cfg, sender.Role, fmt.Sprintf("send %s %s %s", receiver.SessionID, pingWord, hopNonce)); err != nil {
		return RoundTripTiming{}, err
	}
	recvMarker := "[RECV]"
	if receiverAlreadyBgListening {
		recvMarker = "[BG_RECV]"
	}
	pingSubstr := pingWord + " " + hopNonce
	if err := waitScreenContainsAll(cfg, receiver.Role, []string{recvMarker, pingSubstr}, deadline); err != nil {
		return RoundTripTiming{}, err
	}

	if err := sendLineForScenario(cfg, sender.Role, fmt.Sprintf("wait %d %s", cfg.TimeoutSeconds, hopNonce)); err != nil {
		return RoundTripTiming{}, err
	}
	if err := waitScreenContainsAll(cfg, sender.Role, []string{
		fmt.Sprintf("[WAIT_BEGIN] session_id=%s timeout=%d tag=%s", sender.SessionID, cfg.TimeoutSeconds, hopNonce),
	}, deadline); err != nil {
		return RoundTripTiming{}, err
	}

	if err := sendLineForScenario(cfg, receiver.Role, fmt.Sprintf("send %s %s %s", sender.SessionID, pongWord, hopNonce)); err != nil {
		return RoundTripTiming{}, err
	}
	pongSubstr := pongWord + " " + hopNonce
	if err := waitScreenContainsAll(cfg, sender.Role, []string{"[RECV]", pongSubstr}, deadline); err != nil {
		return RoundTripTiming{}, err
	}

	pingCount, err := CountMatchingMessages(ctx, c, cfg.RunDir, sender.SessionID, receiver.SessionID, "delivered", pingSubstr)
	if err != nil {
		return RoundTripTiming{}, RuntimeErr("query delivered ping: %v", err)
	}
	pongCount, err := CountMatchingMessages(ctx, c, cfg.RunDir, receiver.SessionID, sender.SessionID, "delivered", pongSubstr)
	if err != nil {
		return RoundTripTiming{}, RuntimeErr("query delivered pong: %v", err)
	}
	if pingCount < 1 || pongCount < 1 {
		return RoundTripTiming{}, RuntimeErr("broker verification failed for hop (%s<->%s): ping=%d pong=%d", sender.Role, receiver.Role, pingCount, pongCount)
	}

	pingDel, pongDel, turnAround := ExtractRoundTripTimings(ctx, c, cfg.RunDir, sender.SessionID, receiver.SessionID, pingSubstr, pongSubstr)
	return RoundTripTiming{
		FromRole:             sender.Role,
		ToRole:               receiver.Role,
		TotalMs:              uint64(time.Since(hopStarted).Milliseconds()),
		PingBrokerDeliveryMs: pingDel,
		PongBrokerDeliveryMs: pongDel,
		TurnAroundMs:         turnAround,
	}, nil
}

func runLiveRoundTripHop(
	ctx context.Context,
	cfg *RunConfig,
	c *client.BrokerClient,
	sender, receiver DesiredPeerSpec,
	hopNonce, pingWord, pongWord string,
	deadline time.Time,
) (RoundTripTiming, error) {
	hopStarted := time.Now()
	recvPrompt := fmt.Sprintf("Listen for an inbound message from %s carrying token %s (via your wait tool or channel notification), then reply to %s with the two-part payload built by joining the uppercase word %s, one space, and %s.", sender.SessionID, hopNonce, sender.SessionID, pongWord, hopNonce)
	sendPrompt := fmt.Sprintf("Send a message to %s whose body joins the uppercase word %s, one space, and %s. Then await the reply from %s carrying %s and %s, and once received print one plain line joining ROUND_TRIP with _DONE=%s.", receiver.SessionID, pingWord, hopNonce, receiver.SessionID, pongWord, hopNonce, hopNonce)
	if err := sendLineForScenario(cfg, receiver.Role, recvPrompt); err != nil {
		return RoundTripTiming{}, err
	}
	if err := sendLineForScenario(cfg, sender.Role, sendPrompt); err != nil {
		return RoundTripTiming{}, err
	}
	sentinel := "ROUND_TRIP_DONE=" + hopNonce
	pingSubstr := pingWord + " " + hopNonce
	pongSubstr := pongWord + " " + hopNonce
	for {
		pingCount, _ := CountMatchingMessages(ctx, c, cfg.RunDir, sender.SessionID, receiver.SessionID, "delivered", pingSubstr)
		pongCount, _ := CountMatchingMessages(ctx, c, cfg.RunDir, receiver.SessionID, sender.SessionID, "delivered", pongSubstr)
		if pingCount >= 1 && pongCount >= 1 {
			screen, _ := CaptureTmuxScreen(cfg.RunID, sender.Role)
			if CheckSentinelOnScreen(screen, sentinel) == nil {
				break
			}
		}
		if time.Now().After(deadline) {
			return RoundTripTiming{}, TimeoutErr("timed out waiting for live round-trip nonce %s (%s<->%s)", hopNonce, sender.Role, receiver.Role)
		}
		time.Sleep(time.Second)
	}
	pingDel, pongDel, turnAround := ExtractRoundTripTimings(ctx, c, cfg.RunDir, sender.SessionID, receiver.SessionID, pingSubstr, pongSubstr)
	return RoundTripTiming{
		FromRole:             sender.Role,
		ToRole:               receiver.Role,
		TotalMs:              uint64(time.Since(hopStarted).Milliseconds()),
		PingBrokerDeliveryMs: pingDel,
		PongBrokerDeliveryMs: pongDel,
		TurnAroundMs:         turnAround,
	}, nil
}

func runCoreWorkflow(
	ctx context.Context,
	cfg *RunConfig,
	desired DesiredSpec,
	c *client.BrokerClient,
	nonce string,
	pairCount int,
	deadline time.Time,
) (map[string]uint64, []RoundTripTiming, *uint64, error) {
	toolsAuditMs := map[string]uint64{}
	roundTrips := make([]RoundTripTiming, 0, pairCount)
	peerCount := len(desired.Peers)

	if cfg.Scenario == ScenarioMock {
		for _, peer := range desired.Peers {
			auditStart := time.Now()
			screen, err := CaptureTmuxScreen(cfg.RunID, peer.Role)
			if err != nil {
				return nil, nil, nil, err
			}
			expectedBanner := fmt.Sprintf("[BANNER] agentelegraph-e2e=%s role=%s", cfg.RunID, peer.Role)
			if !strings.Contains(screen, expectedBanner) {
				return nil, nil, nil, RuntimeErr("missing descriptive banner in pane %s", peer.Role)
			}
			for _, tool := range ExpectedMCPTools {
				if !strings.Contains(screen, tool) {
					return nil, nil, nil, RuntimeErr("missing MCP tool %q in captured pane %s", tool, peer.Role)
				}
			}
			toolsAuditMs[peer.Role] = uint64(time.Since(auditStart).Milliseconds())
		}

		for i := range pairCount {
			sender := desired.Peers[i]
			receiver := desired.Peers[(i+1)%peerCount]
			rt, err := runMockRoundTripHop(ctx, cfg, c, sender, receiver, fmt.Sprintf("%s-h%d", nonce, i), "PING", "PONG", false, deadline)
			if err != nil {
				return nil, nil, nil, err
			}
			roundTrips = append(roundTrips, rt)
		}

		revokeStarted := time.Now()
		alpha, beta := desired.Peers[0], desired.Peers[1]
		if err := sendLineForScenario(cfg, alpha.Role, fmt.Sprintf("send %s REVOKE_PROBE %s", beta.SessionID, nonce)); err != nil {
			return nil, nil, nil, err
		}
		if err := waitScreenContainsAll(cfg, alpha.Role, []string{fmt.Sprintf("to=%s state=pending status=idle", beta.SessionID)}, deadline); err != nil {
			return nil, nil, nil, err
		}
		if err := sendLineForScenario(cfg, alpha.Role, "revoke last"); err != nil {
			return nil, nil, nil, err
		}
		if err := waitScreenContainsAll(cfg, alpha.Role, []string{"[REVOKED]"}, deadline); err != nil {
			return nil, nil, nil, err
		}
		revokedCount, err := CountMatchingMessages(ctx, c, cfg.RunDir, alpha.SessionID, beta.SessionID, "revoked", "REVOKE_PROBE "+nonce)
		if err != nil {
			return nil, nil, nil, RuntimeErr("query revoked message: %v", err)
		}
		if revokedCount < 1 {
			return nil, nil, nil, RuntimeErr("broker verification failed: revoked=%d", revokedCount)
		}
		revMs := uint64(time.Since(revokeStarted).Milliseconds())
		return toolsAuditMs, roundTrips, &revMs, nil
	}

	// Live scenario.
	auditPrompt := "Inspect every active MCP tool exposed by this session's agentelegraph or broker server and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed by an equals sign and all callable MCP tool names separated by commas."
	for _, peer := range desired.Peers {
		auditStart := time.Now()
		if err := sendLineForScenario(cfg, peer.Role, auditPrompt); err != nil {
			return nil, nil, nil, err
		}
		var phase AckWaitPhase
		for {
			screen, _ := CaptureTmuxScreen(cfg.RunID, peer.Role)
			step := StepAckWait(phase, ClassifyAckScreen(CheckAckToolsScreen(screen)), time.Now(), deadline, 8*time.Second)
			switch step.Kind {
			case AckWaitVerified:
				goto verified
			case AckWaitFailed:
				return nil, nil, nil, RuntimeErr("live peer %s: %s", peer.Role, step.Error)
			case AckWaitTimedOut:
				return nil, nil, nil, TimeoutErr("timed out waiting for live tool audit output in pane %s", peer.Role)
			case AckWaitContinue:
				phase = step.NextPhase
				time.Sleep(250 * time.Millisecond)
			}
		}
	verified:
		toolsAuditMs[peer.Role] = uint64(time.Since(auditStart).Milliseconds())
	}

	for i := range pairCount {
		sender := desired.Peers[i]
		receiver := desired.Peers[(i+1)%peerCount]
		rt, err := runLiveRoundTripHop(ctx, cfg, c, sender, receiver, fmt.Sprintf("%s-h%d", nonce, i), "PING", "PONG", deadline)
		if err != nil {
			return nil, nil, nil, err
		}
		roundTrips = append(roundTrips, rt)
	}
	return toolsAuditMs, roundTrips, nil, nil
}

func runSyncReplyWorkflow(
	ctx context.Context,
	cfg *RunConfig,
	desired DesiredSpec,
	c *client.BrokerClient,
	nonce string,
	deadline time.Time,
) (SyncReplyTiming, error) {
	alpha, beta := desired.Peers[0], desired.Peers[1]
	syncNonce := nonce + "-sync"
	waitReplySecs := min(max(cfg.TimeoutSeconds, 5), 30)

	if cfg.Scenario == ScenarioMock {
		if err := sendLineForScenario(cfg, alpha.Role, fmt.Sprintf("bg-wait %d sync-park-%s", cfg.TimeoutSeconds, syncNonce)); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, alpha.Role, []string{
			fmt.Sprintf("[BG_WAIT_BEGIN] session_id=%s timeout=%d tag=sync-park-%s", alpha.SessionID, cfg.TimeoutSeconds, syncNonce),
		}, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitSessionListening(ctx, c, alpha.SessionID, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := sendLineForScenario(cfg, beta.Role, fmt.Sprintf("wait %d sync-req-%s", cfg.TimeoutSeconds, syncNonce)); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, beta.Role, []string{
			fmt.Sprintf("[WAIT_BEGIN] session_id=%s timeout=%d tag=sync-req-%s", beta.SessionID, cfg.TimeoutSeconds, syncNonce),
		}, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		syncStarted := time.Now()
		if err := sendLineForScenario(cfg, alpha.Role, fmt.Sprintf("send-sync %s %d SYNC_PING %s", beta.SessionID, waitReplySecs, syncNonce)); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, beta.Role, []string{"[RECV]", "SYNC_PING " + syncNonce}, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := sendLineForScenario(cfg, beta.Role, fmt.Sprintf("send %s SYNC_PONG %s", alpha.SessionID, syncNonce)); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, alpha.Role, []string{"[SYNC_REPLY]", "SYNC_PONG " + syncNonce}, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		totalMs := uint64(time.Since(syncStarted).Milliseconds())
		sessions, err := QueryActiveSessions(ctx, c)
		if err != nil {
			return SyncReplyTiming{}, RuntimeErr("query sessions after sync-reply: %v", err)
		}
		stillListening := SessionIsListening(sessions, alpha.SessionID)
		alphaScreen, _ := CaptureTmuxScreen(cfg.RunID, alpha.Role)
		if !stillListening || strings.Contains(alphaScreen, "[BG_WAIT_CANCELLED]") {
			return SyncReplyTiming{}, RuntimeErr("sync-reply superseded or cancelled requester %s's parked listener", alpha.SessionID)
		}
		if err := sendLineForScenario(cfg, beta.Role, fmt.Sprintf("send %s AFTER_SYNC %s", alpha.SessionID, syncNonce)); err != nil {
			return SyncReplyTiming{}, err
		}
		if err := waitScreenContainsAll(cfg, alpha.Role, []string{"[BG_RECV]", "AFTER_SYNC " + syncNonce}, deadline); err != nil {
			return SyncReplyTiming{}, err
		}
		pingDel, pongDel, _ := ExtractRoundTripTimings(ctx, c, cfg.RunDir, alpha.SessionID, beta.SessionID, "SYNC_PING "+syncNonce, "SYNC_PONG "+syncNonce)
		return SyncReplyTiming{
			FromRole:             alpha.Role,
			ToRole:               beta.Role,
			TotalMs:              totalMs,
			PingBrokerDeliveryMs: pingDel,
			PongBrokerDeliveryMs: pongDel,
			ListenerPreserved:    true,
		}, nil
	}

	// Live scenario sync-reply.
	wasListening := false
	if sessions, err := QueryActiveSessions(ctx, c); err == nil {
		wasListening = SessionIsListening(sessions, alpha.SessionID)
	}
	responderPrompt := fmt.Sprintf("Listen for an inbound message from %s carrying token %s (via your wait tool or channel notification), then reply to %s with the two-part payload built by joining the uppercase word SYNC_PONG, one space, and %s.", alpha.SessionID, syncNonce, alpha.SessionID, syncNonce)
	requesterPrompt := fmt.Sprintf("Use your outbound messaging tool in a single call targeting %s with wait_reply_seconds set to %d and body joining the uppercase word SYNC_PING, one space, and %s. Do not call a separate wait tool. Once the reply carrying SYNC_PONG and %s returns from that single call, print one plain line joining SYNC_REPLY with _DONE=%s.", beta.SessionID, waitReplySecs, syncNonce, syncNonce, syncNonce)
	if err := sendLineForScenario(cfg, beta.Role, responderPrompt); err != nil {
		return SyncReplyTiming{}, err
	}
	syncStarted := time.Now()
	if err := sendLineForScenario(cfg, alpha.Role, requesterPrompt); err != nil {
		return SyncReplyTiming{}, err
	}
	expectedSentinel := "SYNC_REPLY_DONE=" + syncNonce
	pingSubstr := "SYNC_PING " + syncNonce
	pongSubstr := "SYNC_PONG " + syncNonce
	for {
		pingCount, _ := CountMatchingMessages(ctx, c, cfg.RunDir, alpha.SessionID, beta.SessionID, "delivered", pingSubstr)
		pongCount, _ := CountMatchingMessages(ctx, c, cfg.RunDir, beta.SessionID, alpha.SessionID, "delivered", pongSubstr)
		if pingCount >= 1 && pongCount >= 1 {
			screen, _ := CaptureTmuxScreen(cfg.RunID, alpha.Role)
			if CheckSentinelOnScreen(screen, expectedSentinel) == nil {
				break
			}
		}
		if time.Now().After(deadline) {
			return SyncReplyTiming{}, TimeoutErr("timed out waiting for live sync-reply nonce %s (%s<->%s)", syncNonce, alpha.Role, beta.Role)
		}
		time.Sleep(time.Second)
	}
	totalMs := uint64(time.Since(syncStarted).Milliseconds())
	stillListening := false
	if sessions, err := QueryActiveSessions(ctx, c); err == nil {
		stillListening = SessionIsListening(sessions, alpha.SessionID)
	}
	if wasListening && !stillListening {
		return SyncReplyTiming{}, RuntimeErr("live sync-reply superseded requester %s's parked listener", alpha.SessionID)
	}
	pingDel, pongDel, _ := ExtractRoundTripTimings(ctx, c, cfg.RunDir, alpha.SessionID, beta.SessionID, pingSubstr, pongSubstr)
	return SyncReplyTiming{
		FromRole:             alpha.Role,
		ToRole:               beta.Role,
		TotalMs:              totalMs,
		PingBrokerDeliveryMs: pingDel,
		PongBrokerDeliveryMs: pongDel,
		ListenerPreserved:    !wasListening || stillListening,
	}, nil
}

func runBrokerRestartWorkflow(
	ctx context.Context,
	cfg *RunConfig,
	desired DesiredSpec,
	c *client.BrokerClient,
	nonce string,
	deadline time.Time,
) (BrokerRestartTiming, error) {
	alpha, beta := desired.Peers[0], desired.Peers[1]
	restartNonce := nonce + "-restart"
	oldPID, ok := ReadPIDFile(desired.Broker.PIDFile)
	if !ok {
		return BrokerRestartTiming{}, RuntimeErr("broker PID file missing before restart: %s", desired.Broker.PIDFile)
	}
	cfg.LogInfo(fmt.Sprintf("[verify] restarting test broker (pid=%d) in-place on same port and store", oldPID))
	restartStarted := time.Now()
	SendSignalToPID(oldPID, false)
	stopDeadline := time.Now().Add(5 * time.Second)
	for PIDIsAlive(oldPID) && time.Now().Before(stopDeadline) {
		time.Sleep(25 * time.Millisecond)
	}
	if PIDIsAlive(oldPID) {
		SendSignalToPID(oldPID, true)
		time.Sleep(200 * time.Millisecond)
	}
	_ = os.Remove(desired.Broker.PIDFile)
	if err := OpEnsurePaneBroker(cfg, desired); err != nil {
		return BrokerRestartTiming{}, err
	}
	if err := OpEnsureBrokerReady(ctx, cfg, desired); err != nil {
		return BrokerRestartTiming{}, err
	}
	restartMs := uint64(time.Since(restartStarted).Milliseconds())

	sessions, err := QueryActiveSessions(ctx, c)
	if err != nil {
		return BrokerRestartTiming{}, RuntimeErr("POST /query after restart: %v", err)
	}
	preserved := 0
	for _, p := range desired.Peers {
		if SessionIsRegistered(sessions, p.SessionID) {
			preserved++
		}
	}
	if preserved < len(desired.Peers) {
		return BrokerRestartTiming{}, RuntimeErr("broker restart lost sessions: preserved %d/%d", preserved, len(desired.Peers))
	}

	var postRT RoundTripTiming
	if cfg.Scenario == ScenarioMock {
		postRT, err = runMockRoundTripHop(ctx, cfg, c, alpha, beta, restartNonce, "RESTART_PING", "RESTART_PONG", false, deadline)
	} else {
		postRT, err = runLiveRoundTripHop(ctx, cfg, c, alpha, beta, restartNonce, "RESTART_PING", "RESTART_PONG", deadline)
	}
	if err != nil {
		return BrokerRestartTiming{}, err
	}
	return BrokerRestartTiming{
		BrokerRestartMs:        restartMs,
		PostRestartRoundTripMs: postRT.TotalMs,
		SessionsPreserved:      preserved,
		PingBrokerDeliveryMs:   postRT.PingBrokerDeliveryMs,
		PongBrokerDeliveryMs:   postRT.PongBrokerDeliveryMs,
	}, nil
}

func runContinueResumeWorkflow(
	ctx context.Context,
	cfg *RunConfig,
	desired DesiredSpec,
	port uint16,
	c *client.BrokerClient,
	nonce string,
	deadline time.Time,
) ([]ContinueResumeTiming, error) {
	results := make([]ContinueResumeTiming, 0, len(desired.Peers))
	for idx, peer := range desired.Peers {
		if h, ok := peer.Harness.LiveHarness(); ok {
			if adapter, found := harness.Lookup(h); found && !adapter.SupportsContinueResume {
				reason := adapter.ContinueUnsupportedReason
				results = append(results, ContinueResumeTiming{
					Role:          peer.Role,
					Harness:       peer.Harness,
					SessionID:     peer.SessionID,
					SkippedReason: &reason,
				})
				continue
			}
		}
		exitStarted := time.Now()
		exitCmd := "/exit"
		if cfg.Scenario == ScenarioMock {
			exitCmd = "quit"
		}
		if err := sendLineForScenario(cfg, peer.Role, exitCmd); err != nil {
			return nil, err
		}
		oldPID, hasOldPID := ReadPIDFile(peer.PIDFile)
		exited := false
		for time.Now().Before(deadline) {
			if !hasOldPID || !PIDIsAlive(oldPID) {
				exited = true
				break
			}
			time.Sleep(100 * time.Millisecond)
		}
		if !exited {
			return nil, TimeoutErr("timed out waiting for peer %s (%s) to exit for --continue resume", peer.Role, peer.SessionID)
		}
		exitMs := uint64(time.Since(exitStarted).Milliseconds())
		_ = os.Remove(peer.PIDFile)

		relaunchStarted := time.Now()
		cmd, err := BuildPeerCommand(cfg, peer, desired.BrokerBin, port, true)
		if err != nil {
			return nil, err
		}
		if err := EnsureTmuxPane(cfg.RunID, peer.Role, peer.WorkDir, cmd); err != nil {
			return nil, err
		}
		reRegistered := false
		var promptState LivePromptState
		for time.Now().Before(deadline) {
			maybeHandleLiveStartupPrompts(cfg, peer, &promptState, true)
			if sessions, qerr := QueryActiveSessions(ctx, c); qerr == nil && SessionIsRegistered(sessions, peer.SessionID) {
				reRegistered = true
				break
			}
			time.Sleep(100 * time.Millisecond)
		}
		if !reRegistered {
			return nil, TimeoutErr("timed out waiting for resumed peer %s (%s) to re-register via POST /query", peer.Role, peer.SessionID)
		}
		relaunchMs := uint64(time.Since(relaunchStarted).Milliseconds())
		preserved := true
		partner := desired.Peers[(idx+1)%len(desired.Peers)]
		var rt RoundTripTiming
		if cfg.Scenario == ScenarioMock {
			rt, err = runMockRoundTripHop(ctx, cfg, c, partner, peer, fmt.Sprintf("%s-cont-%d", nonce, idx), "CONT_PING", "CONT_PONG", false, deadline)
		} else {
			rt, err = runLiveRoundTripHop(ctx, cfg, c, partner, peer, fmt.Sprintf("%s-cont-%d", nonce, idx), "CONT_PING", "CONT_PONG", deadline)
		}
		if err != nil {
			return nil, err
		}
		postRTMs := rt.TotalMs
		results = append(results, ContinueResumeTiming{
			Role:                  peer.Role,
			Harness:               peer.Harness,
			SessionID:             peer.SessionID,
			ExitMs:                &exitMs,
			RelaunchRegisteredMs:  &relaunchMs,
			SessionIDPreserved:    &preserved,
			PostResumeRoundTripMs: &postRTMs,
			PingBrokerDeliveryMs:  rt.PingBrokerDeliveryMs,
			PongBrokerDeliveryMs:  rt.PongBrokerDeliveryMs,
		})
	}
	return results, nil
}

// RunVerifyWithCheckpoints runs the initial t+0s pass and, when cfg.Checkpoints is non-empty,
// iterates through each soak checkpoint with progress events and a soak summary.
func RunVerifyWithCheckpoints(ctx context.Context, cfg *RunConfig, desired DesiredSpec) (int, error) {
	if len(cfg.Checkpoints) == 0 {
		report, err := VerifyCheckpointPass(ctx, cfg, desired, "0s", 0, 0, 0)
		if err != nil {
			return ExitCodeOf(err), err
		}
		if cfg.JSON {
			s, jerr := ToPrettyJSON(report)
			if jerr != nil {
				return ExitFail, jerr
			}
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		} else {
			_, _ = fmt.Fprintf(cfg.Stdout, "PASS: verified agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s, transport: %s, nonce: %s)\n",
				cfg.RunID, cfg.Backend, cfg.Scenario, cfg.Transport, report.Nonce)
		}
		return ExitOK, nil
	}

	totalCP := len(cfg.Checkpoints)
	totalPasses := totalCP + 1
	passed := 0

	initialReport, err := VerifyCheckpointPass(ctx, cfg, desired, "0s", 0, totalCP, 0)
	if err != nil {
		code := ExitCodeOf(err)
		_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", err)
		emitCheckpointFailEvent(cfg, "0s", 0, totalCP, 0, code)
		EmitSoakSummary(cfg, false, passed, totalPasses, 0, code)
		return code, nil
	}
	passed = 1
	emitCheckpointPassEvent(cfg, initialReport)

	t0 := time.Now()
	for idx, cp := range cfg.Checkpoints {
		displayIdx := idx + 1
		if waitErr := waitUntilCheckpoint(ctx, t0, cp.Duration()); waitErr != nil {
			elapsed := time.Since(t0)
			code := ExitCodeOf(waitErr)
			_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", waitErr)
			emitCheckpointFailEvent(cfg, cp.Label, displayIdx, totalCP, elapsed, code)
			EmitSoakSummary(cfg, false, passed, totalPasses, elapsed, code)
			return code, nil
		}
		elapsed := time.Since(t0)
		rep, verr := VerifyCheckpointPass(ctx, cfg, desired, cp.Label, displayIdx, totalCP, elapsed)
		if verr != nil {
			elapsedAfter := time.Since(t0)
			code := ExitCodeOf(verr)
			_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", verr)
			emitCheckpointFailEvent(cfg, cp.Label, displayIdx, totalCP, elapsedAfter, code)
			EmitSoakSummary(cfg, false, passed, totalPasses, elapsedAfter, code)
			return code, nil
		}
		passed++
		emitCheckpointPassEvent(cfg, rep)
	}

	EmitSoakSummary(cfg, true, passed, totalPasses, time.Since(t0), ExitOK)
	return ExitOK, nil
}

func waitUntilCheckpoint(ctx context.Context, start time.Time, targetOffset time.Duration) error {
	remaining := time.Until(start.Add(targetOffset))
	if remaining <= 0 {
		return nil
	}
	timer := time.NewTimer(remaining)
	defer timer.Stop()
	select {
	case <-timer.C:
		return nil
	case <-ctx.Done():
		return RuntimeErr("interrupted while waiting for soak checkpoint: %v", ctx.Err())
	}
}

func emitCheckpointPassEvent(cfg *RunConfig, report VerifyPassReport) {
	if cfg.JSON {
		if s, err := ToCompactJSON(map[string]any{
			"event":           "checkpoint",
			"status":          "pass",
			"ok":              report.OK,
			"run_id":          report.RunID,
			"backend":         report.Backend,
			"scenario":        report.Scenario,
			"checkpoint":      report.Checkpoint,
			"index":           report.Index,
			"total":           report.Total,
			"elapsed_seconds": report.ElapsedSeconds,
			"elapsed_millis":  report.ElapsedMillis,
			"nonce":           report.Nonce,
			"peers_verified":  report.PeersVerified,
			"pairs_verified":  report.PairsVerified,
		}); err == nil {
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		}
		return
	}
	_, _ = fmt.Fprintf(cfg.Stdout, "[PASS t+%s] checkpoint %d/%d (elapsed=%ds): nonce=%s peers=%d pairs=%d verify_ms=%d\n",
		report.Checkpoint, report.Index, report.Total, report.ElapsedSeconds,
		report.Nonce, report.PeersVerified, report.PairsVerified, report.Timings.TotalVerifyMs)
}

func emitCheckpointFailEvent(cfg *RunConfig, label string, idx, total int, elapsed time.Duration, exitCode int) {
	if cfg.JSON {
		if s, err := ToCompactJSON(map[string]any{
			"event":           "checkpoint",
			"status":          "fail",
			"ok":              false,
			"run_id":          cfg.RunID,
			"backend":         cfg.Backend,
			"scenario":        cfg.Scenario,
			"checkpoint":      label,
			"index":           idx,
			"total":           total,
			"elapsed_seconds": uint64(elapsed / time.Second),
			"elapsed_millis":  uint64(elapsed / time.Millisecond),
			"exit_code":       exitCode,
		}); err == nil {
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		}
		return
	}
	_, _ = fmt.Fprintf(cfg.Stdout, "[FAIL t+%s] checkpoint %d/%d (elapsed=%ds): exit_code=%d\n",
		label, idx, total, uint64(elapsed/time.Second), exitCode)
}

// EmitSoakSummary emits the final soak checkpoint summary line (JSONL or human).
func EmitSoakSummary(cfg *RunConfig, passed bool, passedCount, totalCount int, elapsed time.Duration, exitCode int) {
	status := "fail"
	if passed {
		status = "pass"
	}
	if cfg.JSON {
		if s, err := ToCompactJSON(map[string]any{
			"event":              "summary",
			"status":             status,
			"ok":                 exitCode == ExitOK,
			"exit_code":          exitCode,
			"run_id":             cfg.RunID,
			"backend":            cfg.Backend,
			"scenario":           cfg.Scenario,
			"checkpoints_passed": passedCount,
			"checkpoints_total":  totalCount,
			"elapsed_seconds":    uint64(elapsed / time.Second),
			"elapsed_millis":     uint64(elapsed / time.Millisecond),
		}); err == nil {
			_, _ = fmt.Fprintln(cfg.Stdout, s)
		}
		return
	}
	if passed {
		_, _ = fmt.Fprintf(cfg.Stdout, "PASS: verified agentelegraph-e2e soak (run-id: %s, backend: %s, scenario: %s, checkpoints: %d/%d, elapsed: %ds)\n",
			cfg.RunID, cfg.Backend, cfg.Scenario, passedCount, totalCount, uint64(elapsed/time.Second))
	} else {
		_, _ = fmt.Fprintf(cfg.Stdout, "FAIL: agentelegraph-e2e soak failed (run-id: %s, checkpoints_passed: %d/%d, elapsed: %ds, exit_code: %d)\n",
			cfg.RunID, passedCount, totalCount, uint64(elapsed/time.Second), exitCode)
	}
}
