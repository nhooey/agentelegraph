package muxe2e

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

func isExecutableFile(path string) bool {
	info, err := os.Stat(path)
	if err != nil || info.IsDir() {
		return false
	}
	if runtime.GOOS == "windows" {
		return true
	}
	return (info.Mode().Perm() & 0o111) != 0
}

// ResolveBrokerBinOptional resolves --broker-bin or defaults to `agentelegraph` on PATH.
func ResolveBrokerBinOptional(brokerBinOpt string) (string, error) {
	if brokerBinOpt != "" {
		if strings.Contains(brokerBinOpt, string(os.PathSeparator)) || strings.Contains(brokerBinOpt, "/") {
			if isExecutableFile(brokerBinOpt) {
				return CanonicalizeMissing(brokerBinOpt), nil
			}
			return "", RuntimeErr("--broker-bin is not executable: %s", brokerBinOpt)
		}
		found, err := exec.LookPath(brokerBinOpt)
		if err != nil {
			return "", RuntimeErr("--broker-bin not found on PATH: %s", brokerBinOpt)
		}
		return CanonicalizeMissing(found), nil
	}
	if found, err := exec.LookPath("agentelegraph"); err == nil {
		return CanonicalizeMissing(found), nil
	}
	return "agentelegraph", nil
}

// RequireBrokerBinReady verifies that the resolved broker binary exists and is executable.
func RequireBrokerBinReady(resolved string) (string, error) {
	if resolved == "agentelegraph" {
		found, err := exec.LookPath("agentelegraph")
		if err != nil {
			return "", RuntimeErr("agentelegraph binary not found on PATH (pass --broker-bin <path>)")
		}
		return CanonicalizeMissing(found), nil
	}
	if !isExecutableFile(resolved) {
		return "", RuntimeErr("broker binary is not executable: %s", resolved)
	}
	return CanonicalizeMissing(resolved), nil
}

// SendSignalToPID sends SIGTERM (force=false) or SIGKILL (force=true) to pid on Unix.
func SendSignalToPID(pid uint32, force bool) {
	sig := syscall.SIGTERM
	if force {
		sig = syscall.SIGKILL
	}
	_ = syscall.Kill(int(pid), sig)
}

// PIDIsAlive reports whether pid is currently running.
func PIDIsAlive(pid uint32) bool {
	return syscall.Kill(int(pid), 0) == nil
}

// ReadProcessCmdline returns the command line for pid via `ps`.
func ReadProcessCmdline(pid uint32) (string, bool) {
	psBin, err := exec.LookPath("ps")
	if err != nil {
		for _, cand := range []string{"/bin/ps", "/usr/bin/ps"} {
			if isExecutableFile(cand) {
				psBin = cand
				break
			}
		}
	}
	if psBin == "" {
		return "", false
	}
	out, err := exec.Command(psBin, "-o", "command=", "-p", strconv.FormatUint(uint64(pid), 10)).Output()
	if err != nil {
		return "", false
	}
	trimmed := strings.TrimSpace(string(out))
	if trimmed == "" {
		return "", false
	}
	return trimmed, true
}

// ReadPIDFile reads a numeric PID from pidFile.
func ReadPIDFile(pidFile string) (uint32, bool) {
	raw, err := os.ReadFile(pidFile)
	if err != nil {
		return 0, false
	}
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" {
		return 0, false
	}
	v, err := strconv.ParseUint(trimmed, 10, 32)
	if err != nil || v == 0 {
		return 0, false
	}
	return uint32(v), true
}

// ReadPIDState inspects pidFile and checks whether the running command belongs to runID.
func ReadPIDState(pidFile, runID string) ProcessObserved {
	pid, ok := ReadPIDFile(pidFile)
	if !ok {
		return ProcessObserved{}
	}
	p := pid
	if !PIDIsAlive(pid) {
		return ProcessObserved{PID: &p}
	}
	cmdline, hasCmd := ReadProcessCmdline(pid)
	needle := "agentelegraph-e2e-" + runID
	matches := hasCmd && strings.Contains(cmdline, needle)
	var cmdPtr *string
	if hasCmd {
		cmdPtr = &cmdline
	}
	return ProcessObserved{
		PID:           &p,
		PIDAlive:      true,
		PIDMatchesRun: matches,
		Command:       cmdPtr,
	}
}

// ReadBrokerPort reads the ephemeral port recorded in `<runDir>/broker.port`.
func ReadBrokerPort(runDir string) (uint16, bool) {
	raw, err := os.ReadFile(filepath.Join(runDir, "broker.port"))
	if err != nil {
		return 0, false
	}
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" {
		return 0, false
	}
	v, err := strconv.ParseUint(trimmed, 10, 16)
	if err != nil || v == 0 {
		return 0, false
	}
	return uint16(v), true
}

// QueryActiveSessions fetches active sessions from the running broker via HTTP POST /query.
func QueryActiveSessions(ctx context.Context, c *client.BrokerClient) ([]query.SessionQueryRow, error) {
	resp, err := c.Query(ctx, query.Query{View: query.QueryViewSessions})
	if err != nil {
		return nil, fmt.Errorf("POST /query (sessions) failed: %w", err)
	}
	if !resp.IsSuccess() || resp.Data == nil {
		return nil, fmt.Errorf("POST /query (sessions) returned HTTP %d", resp.StatusCode)
	}
	return resp.Data.Data.Sessions, nil
}

// QueryMessagesMetadata fetches message metadata (without bodies) via HTTP POST /query.
func QueryMessagesMetadata(ctx context.Context, c *client.BrokerClient) ([]query.MessageQueryRow, error) {
	incBody := false
	limit := query.MaxQueryLimit
	sortOrder := query.QuerySortIDAsc
	resp, err := c.Query(ctx, query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: &incBody,
		Limit:       &limit,
		Sort:        &sortOrder,
	})
	if err != nil {
		return nil, fmt.Errorf("POST /query (messages) failed: %w", err)
	}
	if !resp.IsSuccess() || resp.Data == nil {
		return nil, fmt.Errorf("POST /query (messages) returned HTTP %d", resp.StatusCode)
	}
	return resp.Data.Data.Messages, nil
}

func loadMockPeerSecret(runDir, sessionID string) (string, bool) {
	if runDir == "" || sessionID == "" {
		return "", false
	}
	matches, err := filepath.Glob(filepath.Join(runDir, "config", "mock-state-*.json"))
	if err != nil {
		return "", false
	}
	for _, path := range matches {
		raw, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		var saved mockPeerStateFile
		if json.Unmarshal(raw, &saved) == nil && saved.SessionID == sessionID && saved.SessionSecret != "" {
			return saved.SessionSecret, true
		}
	}
	return "", false
}

// QueryMessages fetches messages from the running broker via HTTP POST /query,
// authenticating with the peer's mock state secret to include bodies when available.
func QueryMessages(ctx context.Context, c *client.BrokerClient, runDir, sessionID string) ([]query.MessageQueryRow, error) {
	limit := query.MaxQueryLimit
	sortOrder := query.QuerySortIDAsc
	if secret, ok := loadMockPeerSecret(runDir, sessionID); ok {
		incBody := true
		resp, err := c.QueryWithAuth(ctx, query.Query{
			View:        query.QueryViewMessages,
			IncludeBody: &incBody,
			Limit:       &limit,
			Sort:        &sortOrder,
		}, sessionID, secret)
		if err != nil {
			return nil, fmt.Errorf("POST /query (messages) failed: %w", err)
		}
		if !resp.IsSuccess() || resp.Data == nil {
			return nil, fmt.Errorf("POST /query (messages) returned HTTP %d", resp.StatusCode)
		}
		return resp.Data.Data.Messages, nil
	}
	return QueryMessagesMetadata(ctx, c)
}

// SessionIsRegistered reports whether sessionID is present in sessions.
func SessionIsRegistered(sessions []query.SessionQueryRow, sessionID string) bool {
	for _, s := range sessions {
		if s.SessionID.String() == sessionID {
			return true
		}
	}
	return false
}

// SessionIsListening reports whether sessionID currently reports status == listening.
func SessionIsListening(sessions []query.SessionQueryRow, sessionID string) bool {
	for _, s := range sessions {
		if s.SessionID.String() == sessionID && s.Status == core.RecipientStatusListening {
			return true
		}
	}
	return false
}

// CountMatchingMessages counts messages matching from/to/state/substring via HTTP POST /query.
func CountMatchingMessages(
	ctx context.Context,
	c *client.BrokerClient,
	runDir, fromSession, toSession, deliveryState, bodySubstring string,
) (int, error) {
	msgs, err := QueryMessages(ctx, c, runDir, fromSession)
	if err != nil {
		return 0, err
	}
	count := 0
	for _, m := range msgs {
		if m.FromSession.String() != fromSession || m.ToSession.String() != toSession {
			continue
		}
		if string(m.State) != deliveryState {
			continue
		}
		if bodySubstring != "" && m.Body != nil && !strings.Contains(*m.Body, bodySubstring) {
			continue
		}
		count++
	}
	return count, nil
}

// ExtractRoundTripTimings computes ping delivery, pong delivery, and turn-around latencies
// from broker messages queried over HTTP POST /query.
func ExtractRoundTripTimings(
	ctx context.Context,
	c *client.BrokerClient,
	runDir, senderSID, receiverSID, pingSubstr, pongSubstr string,
) (pingDeliveryMs, pongDeliveryMs, turnAroundMs *int64) {
	msgs, err := QueryMessages(ctx, c, runDir, senderSID)
	if err != nil {
		return nil, nil, nil
	}
	var pingMsg, pongMsg *query.MessageQueryRow
	for i := len(msgs) - 1; i >= 0; i-- {
		m := &msgs[i]
		if m.State != core.DeliveryStateDelivered || m.DeliveredAt == nil {
			continue
		}
		if pingMsg == nil && m.FromSession.String() == senderSID && m.ToSession.String() == receiverSID && (m.Body == nil || strings.Contains(*m.Body, pingSubstr)) {
			pingMsg = m
		}
		if pongMsg == nil && m.FromSession.String() == receiverSID && m.ToSession.String() == senderSID && (m.Body == nil || strings.Contains(*m.Body, pongSubstr)) {
			pongMsg = m
		}
		if pingMsg != nil && pongMsg != nil {
			break
		}
	}
	if pingMsg != nil {
		d := max(pingMsg.DeliveredAt.Int64()-pingMsg.CreatedAt.Int64(), 0)
		pingDeliveryMs = &d
	}
	if pongMsg != nil {
		d := max(pongMsg.DeliveredAt.Int64()-pongMsg.CreatedAt.Int64(), 0)
		pongDeliveryMs = &d
	}
	if pingMsg != nil && pongMsg != nil {
		ta := max(pongMsg.CreatedAt.Int64()-pingMsg.DeliveredAt.Int64(), 0)
		turnAroundMs = &ta
	}
	return pingDeliveryMs, pongDeliveryMs, turnAroundMs
}

// ObserveState gathers a fresh read-only snapshot of workspace, tmux, broker HTTP, and peers.
// All session and message telemetry is queried via HTTP POST /query (native bbolt compatibility).
func ObserveState(ctx context.Context, cfg *RunConfig, desired DesiredSpec) ObservedState {
	runDirInfo, err := os.Stat(cfg.RunDir)
	runDirExists := err == nil && runDirInfo.IsDir()

	dbInfo, dbErr := os.Stat(desired.DBPath)
	dbExists := dbErr == nil && !dbInfo.IsDir()

	launcherExists := false
	if linfo, lerr := os.Lstat(desired.Broker.LauncherPath); lerr == nil {
		launcherExists = (linfo.Mode()&os.ModeSymlink) != 0 || isExecutableFile(desired.Broker.LauncherPath)
	}

	var portPtr *uint16
	if port, ok := ReadBrokerPort(cfg.RunDir); ok {
		p := port
		portPtr = &p
	}

	ws := WorkspaceObserved{
		RunDirExists:         runDirExists,
		DBExists:             dbExists,
		BrokerLauncherExists: launcherExists,
		BrokerPort:           portPtr,
	}

	mux := ObserveTmux(cfg.RunID)
	brokerProc := ReadPIDState(desired.Broker.PIDFile, cfg.RunID)

	healthzOK := false
	var healthzBody *protocol.HealthResponse
	var httpSessions []query.SessionQueryRow
	storeSummary := StoreSummary{Sessions: []StoreSessionRow{}}

	if portPtr != nil {
		c := client.FromBaseURL(fmt.Sprintf("http://127.0.0.1:%d", *portPtr), 2*time.Second)
		if reply, herr := c.Healthz(ctx); herr == nil && reply.IsHealthy() {
			healthzOK = true
			body := reply.Body
			healthzBody = &body
			if sessions, qerr := QueryActiveSessions(ctx, c); qerr == nil {
				httpSessions = sessions
				storeRows := make([]StoreSessionRow, len(sessions))
				for i, s := range sessions {
					storeRows[i] = StoreSessionRow{
						SessionID:      s.SessionID.String(),
						Vendor:         s.Vendor.String(),
						Workspace:      s.Workspace,
						RegisteredAtMs: s.RegisteredAt.Int64(),
						LastSeenAtMs:   s.LastSeenAt.Int64(),
					}
				}
				sort.Slice(storeRows, func(i, j int) bool { return storeRows[i].SessionID < storeRows[j].SessionID })
				storeSummary.Sessions = storeRows
			}
			if msgs, merr := QueryMessagesMetadata(ctx, c); merr == nil {
				var counts MessageCounts
				for _, m := range msgs {
					switch m.State {
					case core.DeliveryStatePending:
						counts.Pending++
					case core.DeliveryStateDelivered:
						counts.Delivered++
					case core.DeliveryStateRevoked:
						counts.Revoked++
					}
				}
				storeSummary.MessageCounts = counts
			}
		}
	}
	if httpSessions == nil {
		httpSessions = []query.SessionQueryRow{}
	}

	brokerObs := BrokerObserved{
		PID:           brokerProc.PID,
		PIDAlive:      brokerProc.PIDAlive,
		PIDMatchesRun: brokerProc.PIDMatchesRun,
		Command:       brokerProc.Command,
		HealthzOK:     healthzOK,
		Healthz:       healthzBody,
		Sessions:      httpSessions,
	}

	peers := make([]PeerObserved, len(desired.Peers))
	for i, p := range desired.Peers {
		wdInfo, wdErr := os.Stat(p.WorkDir)
		cmInfo, cmErr := os.Stat(p.ConfigMarker)
		proc := ReadPIDState(p.PIDFile, cfg.RunID)

		paneExists := false
		paneAlive := false
		for _, pane := range mux.Panes {
			if pane.Role == p.Role {
				paneExists = true
				paneAlive = pane.Alive
				break
			}
		}
		regHTTP := SessionIsRegistered(httpSessions, p.SessionID)
		listenHTTP := SessionIsListening(httpSessions, p.SessionID)

		peers[i] = PeerObserved{
			Role:               p.Role,
			SessionID:          p.SessionID,
			WorkDirExists:      wdErr == nil && wdInfo.IsDir(),
			ConfigReady:        cmErr == nil && !cmInfo.IsDir(),
			PaneExists:         paneExists,
			PaneAlive:          paneAlive,
			PID:                proc.PID,
			PIDAlive:           proc.PIDAlive,
			PIDMatchesRun:      proc.PIDMatchesRun,
			RegisteredInHTTP:   regHTTP,
			ListeningInHTTP:    listenHTTP,
			RegisteredInSQLite: regHTTP,
		}
	}

	return ObservedState{
		RunID:     desired.RunID,
		Backend:   desired.Backend,
		Scenario:  desired.Scenario,
		RunDir:    desired.RunDir,
		Workspace: ws,
		Mux:       mux,
		Broker:    brokerObs,
		SQLite:    storeSummary,
		Peers:     peers,
	}
}

// ToPrettyJSON formats v as indented JSON.
func ToPrettyJSON(v any) (string, error) {
	raw, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return "", RuntimeErr("JSON serialization failed: %v", err)
	}
	return string(raw), nil
}

// ToCompactJSON formats v as single-line JSON.
func ToCompactJSON(v any) (string, error) {
	raw, err := json.Marshal(v)
	if err != nil {
		return "", RuntimeErr("JSON serialization failed: %v", err)
	}
	return string(raw), nil
}
