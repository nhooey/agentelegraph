package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
	"go.yaml.in/yaml/v3"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// AgentRole identifies whether a live agent is the ring initiator or a relay peer.
type AgentRole string

const (
	AgentRoleInitiator AgentRole = "initiator"
	AgentRoleRelay     AgentRole = "relay"
)

// AgentRunOutput captures process exit timing and log paths for one spawned agent CLI.
type AgentRunOutput struct {
	Harness      harness.Harness
	Role         AgentRole
	SpawnEpochMs int64
	ExitEpochMs  int64
	WallMs       uint64
	Success      bool
	ExitCode     *int
	StdoutPath   string
	StderrPath   string
}

// ContinueResumeSupport checks whether h supports `--continue` resume benchmarking.
func ContinueResumeSupport(h harness.Harness) (bool, string) {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return false, fmt.Sprintf("unknown harness %q", h)
	}
	if adapter.SupportsContinueResume {
		return true, ""
	}
	return false, adapter.ContinueUnsupportedReason
}

// BuildHeadlessAgyMCPConfig builds the headless Antigravity mcp_config.json map
// with timeoutSeconds=-1 and eager tools without background="always".
func BuildHeadlessAgyMCPConfig(mcpURL string) map[string]any {
	tools := map[string]any{}
	for _, name := range []string{"register", "query", "send", "revoke", "wait", "ack"} {
		tools[name] = map[string]any{"eager": true}
	}
	return map[string]any{
		"mcpServers": map[string]any{
			"broker": map[string]any{
				"url":            mcpURL,
				"timeoutSeconds": -1,
				"tools":          tools,
			},
		},
	}
}

type headlessInvocation struct {
	Args        []string
	ExtraEnv    map[string]string
	StagedFiles map[string]string
}

func buildHeadlessInvocation(
	h harness.Harness,
	root, workdir, mcpURL, prompt string,
	timeoutSeconds uint64,
	keepUnarchivedForContinue bool,
	resumeContinue bool,
) (headlessInvocation, error) {
	inv := headlessInvocation{
		ExtraEnv:    map[string]string{},
		StagedFiles: map[string]string{},
	}
	switch h {
	case harness.HarnessClaudeCode:
		mcpPath := filepath.Join(root, "claude-mcp.json")
		raw, err := json.MarshalIndent(map[string]any{
			"mcpServers": map[string]any{
				"agentelegraph": map[string]any{
					"type": "http",
					"url":  mcpURL,
				},
			},
		}, "", "  ")
		if err != nil {
			return inv, err
		}
		inv.StagedFiles[mcpPath] = string(raw) + "\n"
		args := []string{
			"--print",
			"--dangerously-skip-permissions",
			"--strict-mcp-config",
			"--mcp-config", mcpPath,
		}
		if resumeContinue {
			args = append(args, "--continue")
		}
		args = append(args, prompt)
		inv.Args = args
		return inv, nil

	case harness.HarnessAntigravity:
		pluginDir := filepath.Join(workdir, ".agents", "plugins", "agentelegraph-live-test")
		manifestBytes, _ := json.MarshalIndent(map[string]any{
			"name":    "agentelegraph-live-test",
			"version": "0.1.0",
		}, "", "  ")
		mcpBytes, _ := json.MarshalIndent(BuildHeadlessAgyMCPConfig(mcpURL), "", "  ")
		inv.StagedFiles[filepath.Join(pluginDir, "plugin.json")] = string(manifestBytes) + "\n"
		inv.StagedFiles[filepath.Join(pluginDir, "mcp_config.json")] = string(mcpBytes) + "\n"
		args := []string{"--dangerously-skip-permissions"}
		if resumeContinue {
			args = append(args, "--continue")
		}
		if !keepUnarchivedForContinue && !resumeContinue {
			args = append(args, "--ephemeral")
		}
		args = append(args, "--prompt", prompt)
		inv.Args = args
		return inv, nil

	case harness.HarnessCodex:
		if resumeContinue {
			return inv, errors.New("codex CLI does not support --continue resume flag")
		}
		quotedURL, _ := json.Marshal(mcpURL)
		inv.Args = []string{
			"exec",
			"--dangerously-bypass-approvals-and-sandbox",
			"-c", fmt.Sprintf("mcp_servers.agentelegraph.url=%s", string(quotedURL)),
			prompt,
		}
		return inv, nil

	case harness.HarnessGrok:
		pluginDir := filepath.Join(workdir, ".grok", "plugins", "agentelegraph-live-test")
		manifestBytes, _ := json.MarshalIndent(map[string]any{
			"name":       "agentelegraph-live-test",
			"version":    "0.1.0",
			"mcpServers": "./mcp.json",
		}, "", "  ")
		mcpBytes, _ := json.MarshalIndent(map[string]any{
			"mcpServers": map[string]any{
				"agentelegraph": map[string]any{
					"type": "streamable-http",
					"url":  mcpURL,
				},
			},
		}, "", "  ")
		inv.StagedFiles[filepath.Join(pluginDir, "plugin.json")] = string(manifestBytes) + "\n"
		inv.StagedFiles[filepath.Join(pluginDir, "mcp.json")] = string(mcpBytes) + "\n"
		inv.StagedFiles[filepath.Join(workdir, ".grok", "config.toml")] = "[plugins]\nenabled = [\"agentelegraph-live-test\"]\n"
		args := []string{"--always-approve"}
		if resumeContinue {
			args = append(args, "--continue")
		}
		args = append(args, "-p", prompt)
		inv.Args = args
		return inv, nil

	case harness.HarnessOpenCode:
		cfgJSON, _ := json.Marshal(map[string]any{
			"mcp": map[string]any{
				"agentelegraph": map[string]any{
					"type":    "remote",
					"url":     mcpURL,
					"enabled": true,
				},
			},
		})
		inv.ExtraEnv["OPENCODE_CONFIG_CONTENT"] = string(cfgJSON)
		args := []string{"run"}
		if resumeContinue {
			args = append(args, "--continue")
		}
		args = append(args, prompt)
		inv.Args = args
		_ = timeoutSeconds
		return inv, nil

	default:
		return inv, fmt.Errorf("unsupported harness %q", h)
	}
}

func pickEphemeralPort() (uint16, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer func() { _ = ln.Close() }()
	addr, ok := ln.Addr().(*net.TCPAddr)
	if !ok {
		return 0, fmt.Errorf("unexpected tcp addr %T", ln.Addr())
	}
	return uint16(addr.Port), nil
}

func runTest(ctx context.Context, cfg *liveTestConfig, logOut io.Writer) (BenchmarkReport, error) {
	root, err := os.MkdirTemp("", "agentelegraph-live-test-")
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("create temp dir: %w", err)
	}
	report, runErr := runTestInDir(ctx, cfg, root, logOut)
	if cfg.keepTemp || runErr != nil {
		_, _ = fmt.Fprintf(logOut, "Preserved test artifacts at %s\n", root)
	} else {
		_ = os.RemoveAll(root)
	}
	return report, runErr
}

func runTestInDir(ctx context.Context, cfg *liveTestConfig, root string, logOut io.Writer) (BenchmarkReport, error) {
	runStart := time.Now()
	logsDir := filepath.Join(root, "logs")
	if err := os.MkdirAll(logsDir, 0o755); err != nil {
		return BenchmarkReport{}, err
	}

	dbPath := filepath.Join(root, "broker.bbolt")
	port, err := pickEphemeralPort()
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("pick ephemeral port: %w", err)
	}
	baseURL := fmt.Sprintf("http://127.0.0.1:%d", port)
	mcpURL := baseURL + "/mcp"
	nonce := "relay-" + uuid.NewString()[:8]

	agents := cfg.agents
	sessionSecrets := make(map[string]string, len(agents))
	for _, h := range agents {
		sessionSecrets[testSessionID(h)] = "live-sec-" + uuid.NewString()
	}
	brokerConfigPath, err := writeLiveTestBrokerConfig(root, dbPath, sessionSecrets)
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("write broker config: %w", err)
	}

	_, _ = fmt.Fprintf(logOut, "Starting agentelegraph broker at %s (db: %s)\n", mcpURL, dbPath)
	brokerStart := time.Now()
	brokerCmd, err := spawnBroker(ctx, cfg.brokerBin, port, dbPath, brokerConfigPath, logsDir)
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("spawn broker: %w", err)
	}
	var stopBrokerOnce sync.Once
	stopBroker := func() {
		stopBrokerOnce.Do(func() {
			if brokerCmd.Process != nil {
				_ = brokerCmd.Process.Kill()
				_ = brokerCmd.Wait()
			}
		})
	}
	defer stopBroker()

	brokerClient := client.FromBaseURL(baseURL, 2*time.Second)
	if _, err := brokerClient.WaitForHealthz(ctx, 15*time.Second); err != nil {
		return BenchmarkReport{}, fmt.Errorf("broker healthz: %w", err)
	}
	brokerStartupMs := uint64(time.Since(brokerStart).Milliseconds())

	relayPeers := agents[1:]
	initiator := agents[0]
	waitSecs := uint64(30)
	if cfg.timeoutSeconds > 15 && cfg.timeoutSeconds-15 > waitSecs {
		waitSecs = cfg.timeoutSeconds - 15
	}

	// 1. Spawn all relay listeners in parallel.
	peerRegStart := time.Now()
	var wg sync.WaitGroup
	defer wg.Wait()
	agentCtx, cancelAgents := context.WithTimeout(ctx, time.Duration(cfg.timeoutSeconds+30)*time.Second)
	defer cancelAgents()

	var resMu sync.Mutex
	results := make([]AgentRunOutput, 0, len(agents))

	for idx, agent := range relayPeers {
		nextAgent := initiator
		if idx+1 < len(relayPeers) {
			nextAgent = relayPeers[idx+1]
		}
		prompt := buildRelayPrompt(agent, nextAgent, sessionSecrets[testSessionID(agent)], root, waitSecs)
		spawned, err := spawnAgent(agentCtx, agent, root, logsDir, mcpURL, prompt, cfg.timeoutSeconds, cfg.testContinue, false)
		if err != nil {
			return BenchmarkReport{}, fmt.Errorf("spawn relay %s: %w", agent, err)
		}
		wg.Add(1)
		go func(h harness.Harness, sp spawnedAgent) {
			defer wg.Done()
			out := collectAgent(h, AgentRoleRelay, sp, logsDir)
			resMu.Lock()
			results = append(results, out)
			resMu.Unlock()
		}(agent, spawned)
	}

	// 2. Wait until every relay peer registers via HTTP POST /query.
	requiredPeers := make([]string, len(relayPeers))
	for i, a := range relayPeers {
		requiredPeers[i] = testSessionID(a)
	}
	_, _ = fmt.Fprintf(logOut, "Waiting for relay peers to register: %s\n", strings.Join(requiredPeers, ", "))
	if err := waitForSessions(ctx, brokerClient, requiredPeers, time.Duration(cfg.timeoutSeconds)*time.Second, logOut); err != nil {
		return BenchmarkReport{}, err
	}
	peerRegPhaseMs := uint64(time.Since(peerRegStart).Milliseconds())

	// 3. Spawn initiator.
	firstTarget := relayPeers[0]
	initPrompt := buildInitiatorPrompt(initiator, firstTarget, agents, sessionSecrets[testSessionID(initiator)], nonce, root, waitSecs)
	_, _ = fmt.Fprintf(logOut, "Launching initiator %s -> %s (nonce: %s)\n", testSessionID(initiator), testSessionID(firstTarget), nonce)
	initSpawned, err := spawnAgent(agentCtx, initiator, root, logsDir, mcpURL, initPrompt, cfg.timeoutSeconds, cfg.testContinue, false)
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("spawn initiator %s: %w", initiator, err)
	}
	wg.Add(1)
	go func() {
		defer wg.Done()
		out := collectAgent(initiator, AgentRoleInitiator, initSpawned, logsDir)
		resMu.Lock()
		results = append(results, out)
		resMu.Unlock()
	}()

	wg.Wait()

	var failedAgents []string
	for _, res := range results {
		adapter, _ := harness.Lookup(res.Harness)
		_, _ = fmt.Fprintf(logOut, "  [%-8s] exit=%v wall=%dms stdout=%s stderr=%s\n",
			adapter.BinaryName, res.ExitCode, res.WallMs, res.StdoutPath, res.StderrPath)
		if !res.Success {
			failedAgents = append(failedAgents, adapter.BinaryName)
		}
	}
	if len(failedAgents) > 0 {
		return BenchmarkReport{}, fmt.Errorf("one or more agent CLIs exited non-zero: %s", strings.Join(failedAgents, ", "))
	}

	sessions, messages, err := readBrokerTelemetry(ctx, brokerClient, sessionSecrets)
	if err != nil {
		return BenchmarkReport{}, fmt.Errorf("read broker telemetry: %w", err)
	}

	// 4. Optionally benchmark --continue resume.
	var continueRows []ContinueResumeBenchmark
	if cfg.testContinue {
		continueRows, err = runContinueResumePhase(ctx, agents, sessionSecrets, root, logsDir, brokerClient, mcpURL, nonce, cfg.timeoutSeconds, logOut)
		if err != nil {
			return BenchmarkReport{}, err
		}
	}

	stopBroker()
	totalWallMs := uint64(time.Since(runStart).Milliseconds())

	return BuildBenchmarkReport(BenchmarkInputs{
		Nonce:                   nonce,
		AgentsOrder:             agents,
		BrokerStartupMs:         brokerStartupMs,
		PeerRegistrationPhaseMs: peerRegPhaseMs,
		TotalWallMs:             totalWallMs,
		RunOutputs:              results,
		Sessions:                sessions,
		Messages:                messages,
		ContinueResume:          continueRows,
	})
}

func writeLiveTestBrokerConfig(root, dbPath string, sessionSecrets map[string]string) (string, error) {
	secretsDir := filepath.Join(root, "secrets")
	if err := os.MkdirAll(secretsDir, 0o700); err != nil {
		return "", err
	}
	sids := make([]string, 0, len(sessionSecrets))
	for sid := range sessionSecrets {
		sids = append(sids, sid)
	}
	sort.Strings(sids)

	identities := make(map[string]map[string]any, len(sids))
	for _, sid := range sids {
		secretPath := filepath.Join(secretsDir, sid+".secret")
		if err := os.WriteFile(secretPath, []byte(sessionSecrets[sid]+"\n"), 0o600); err != nil {
			return "", err
		}
		identities[sid] = map[string]any{
			"secret_file":    secretPath,
			"allow_takeover": true,
		}
	}
	doc := map[string]any{
		"storage": map[string]any{
			"bbolt_path": dbPath,
		},
		"sessions": map[string]any{
			"identities": identities,
		},
	}
	encoded, err := yaml.Marshal(doc)
	if err != nil {
		return "", err
	}
	cfgPath := filepath.Join(root, "broker.yaml")
	if err := os.WriteFile(cfgPath, encoded, 0o600); err != nil {
		return "", err
	}
	return cfgPath, nil
}

func spawnBroker(ctx context.Context, brokerBin string, port uint16, dbPath, brokerConfigPath, logsDir string) (*exec.Cmd, error) {
	stdoutFile, err := os.Create(filepath.Join(logsDir, "broker.stdout.log"))
	if err != nil {
		return nil, err
	}
	stderrFile, err := os.Create(filepath.Join(logsDir, "broker.stderr.log"))
	if err != nil {
		_ = stdoutFile.Close()
		return nil, err
	}
	cmd := exec.CommandContext(ctx, brokerBin,
		"serve",
		"--config", brokerConfigPath,
		"--host", "127.0.0.1",
		"--port", strconv.Itoa(int(port)),
		"--log-level", "info",
	)
	cmd.Env = append(os.Environ(), "AGENTELEGRAPH__STORAGE__BBOLT_PATH="+dbPath)
	cmd.Stdout = stdoutFile
	cmd.Stderr = stderrFile
	if err := cmd.Start(); err != nil {
		_ = stdoutFile.Close()
		_ = stderrFile.Close()
		return nil, err
	}
	_ = stdoutFile.Close()
	_ = stderrFile.Close()
	return cmd, nil
}

func waitForSessions(
	ctx context.Context,
	brokerClient *client.BrokerClient,
	required []string,
	timeout time.Duration,
	logOut io.Writer,
) error {
	deadline := time.Now().Add(timeout)
	lastPresent := ""
	for {
		resp, err := brokerClient.Query(ctx, query.Query{View: query.QueryViewSessions})
		present := map[string]bool{}
		if err == nil && resp.IsSuccess() && resp.Data != nil {
			ids := make([]string, 0, len(resp.Data.Data.Sessions))
			for _, s := range resp.Data.Data.Sessions {
				sid := s.SessionID.String()
				present[sid] = true
				ids = append(ids, sid)
			}
			sort.Strings(ids)
			joined := strings.Join(ids, ", ")
			if joined != lastPresent {
				_, _ = fmt.Fprintf(logOut, "  registered so far: [%s]\n", joined)
				lastPresent = joined
			}
			allFound := true
			for _, req := range required {
				if !present[req] {
					allFound = false
					break
				}
			}
			if allFound {
				return nil
			}
		}
		if time.Now().After(deadline) {
			var missing []string
			for _, req := range required {
				if !present[req] {
					missing = append(missing, req)
				}
			}
			return fmt.Errorf("timed out waiting for relay peers to register; missing: [%s], registered: [%s]",
				strings.Join(missing, ", "), lastPresent)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(250 * time.Millisecond):
		}
	}
}

func storedMessageRowFromQuery(m query.MessageQueryRow) StoredMessageRow {
	body := ""
	if m.Body != nil {
		body = *m.Body
	}
	var delivered *int64
	if m.DeliveredAt != nil {
		v := m.DeliveredAt.Int64()
		delivered = &v
	}
	return StoredMessageRow{
		ID:            m.ID.Int64(),
		FromSession:   m.FromSession.String(),
		ToSession:     m.ToSession.String(),
		Body:          body,
		DeliveryState: string(m.State),
		CreatedAtMs:   m.CreatedAt.Int64(),
		DeliveredAtMs: delivered,
	}
}

func readBrokerSessions(ctx context.Context, brokerClient *client.BrokerClient) ([]StoredSessionRow, error) {
	sessResp, err := brokerClient.Query(ctx, query.Query{View: query.QueryViewSessions})
	if err != nil {
		return nil, fmt.Errorf("query sessions: %w", err)
	}
	if !sessResp.IsSuccess() || sessResp.Data == nil {
		return nil, fmt.Errorf("query sessions returned HTTP %d", sessResp.StatusCode)
	}
	sessions := make([]StoredSessionRow, 0, len(sessResp.Data.Data.Sessions))
	for _, s := range sessResp.Data.Data.Sessions {
		sessions = append(sessions, StoredSessionRow{
			SessionID:      s.SessionID.String(),
			Vendor:         s.Vendor.String(),
			RegisteredAtMs: s.RegisteredAt.Int64(),
			LastSeenAtMs:   s.LastSeenAt.Int64(),
		})
	}
	sort.Slice(sessions, func(i, j int) bool { return sessions[i].SessionID < sessions[j].SessionID })
	return sessions, nil
}

func readBrokerTelemetry(
	ctx context.Context,
	brokerClient *client.BrokerClient,
	sessionSecrets map[string]string,
) ([]StoredSessionRow, []StoredMessageRow, error) {
	sessions, err := readBrokerSessions(ctx, brokerClient)
	if err != nil {
		return nil, nil, err
	}

	limit := query.MaxQueryLimit
	sortOrder := query.QuerySortIDAsc
	noBody := false
	metaResp, err := brokerClient.Query(ctx, query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: &noBody,
		Limit:       &limit,
		Sort:        &sortOrder,
	})
	if err != nil {
		return nil, nil, fmt.Errorf("query messages metadata: %w", err)
	}
	if !metaResp.IsSuccess() || metaResp.Data == nil {
		return nil, nil, fmt.Errorf("query messages metadata returned HTTP %d", metaResp.StatusCode)
	}

	byID := make(map[int64]StoredMessageRow, len(metaResp.Data.Data.Messages))
	for _, m := range metaResp.Data.Data.Messages {
		row := storedMessageRowFromQuery(m)
		byID[row.ID] = row
	}

	sids := make([]string, 0, len(sessionSecrets))
	for sid, secret := range sessionSecrets {
		if strings.TrimSpace(sid) != "" && strings.TrimSpace(secret) != "" {
			sids = append(sids, sid)
		}
	}
	sort.Strings(sids)

	incBody := true
	for _, sid := range sids {
		msgResp, err := brokerClient.QueryWithAuth(ctx, query.Query{
			View:        query.QueryViewMessages,
			IncludeBody: &incBody,
			Limit:       &limit,
			Sort:        &sortOrder,
		}, sid, sessionSecrets[sid])
		if err != nil {
			return nil, nil, fmt.Errorf("query messages for session %q: %w", sid, err)
		}
		if !msgResp.IsSuccess() || msgResp.Data == nil {
			return nil, nil, fmt.Errorf("query messages for session %q returned HTTP %d", sid, msgResp.StatusCode)
		}
		for _, m := range msgResp.Data.Data.Messages {
			row := storedMessageRowFromQuery(m)
			if existing, exists := byID[row.ID]; exists && row.Body == "" {
				row.Body = existing.Body
			}
			byID[row.ID] = row
		}
	}

	messages := make([]StoredMessageRow, 0, len(byID))
	for _, row := range byID {
		messages = append(messages, row)
	}
	sort.Slice(messages, func(i, j int) bool { return messages[i].ID < messages[j].ID })
	return sessions, messages, nil
}

type spawnedAgent struct {
	cmd          *exec.Cmd
	spawnEpochMs int64
	spawnStart   time.Time
}

func spawnAgent(
	ctx context.Context,
	h harness.Harness,
	root, logsDir, mcpURL, prompt string,
	timeoutSeconds uint64,
	keepUnarchivedForContinue bool,
	resumeContinue bool,
) (spawnedAgent, error) {
	adapter, _ := harness.Lookup(h)
	binary := adapter.BinaryName
	workdir := filepath.Join(root, "work-"+binary)
	xdgState := filepath.Join(root, "xdg-state-"+binary)
	xdgCache := filepath.Join(root, "xdg-cache-"+binary)

	if !resumeContinue {
		for _, dir := range []string{workdir, xdgState, xdgCache} {
			if err := os.MkdirAll(dir, 0o755); err != nil {
				return spawnedAgent{}, err
			}
		}
		if err := exec.Command("git", "-C", workdir, "init", "--quiet").Run(); err != nil {
			return spawnedAgent{}, fmt.Errorf("git init in %s: %w", workdir, err)
		}
	}

	inv, err := buildHeadlessInvocation(h, root, workdir, mcpURL, prompt, timeoutSeconds, keepUnarchivedForContinue, resumeContinue)
	if err != nil {
		return spawnedAgent{}, err
	}
	for path, content := range inv.StagedFiles {
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			return spawnedAgent{}, err
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			return spawnedAgent{}, err
		}
	}

	cmd := exec.CommandContext(ctx, binary, inv.Args...)
	cmd.Dir = workdir
	env := append(os.Environ(),
		"XDG_STATE_HOME="+xdgState,
		"XDG_CACHE_HOME="+xdgCache,
	)
	for k, v := range inv.ExtraEnv {
		env = append(env, k+"="+v)
	}
	cmd.Env = env

	suffix := ""
	if resumeContinue {
		suffix = ".continue"
	}
	stdoutFile, err := os.Create(filepath.Join(logsDir, binary+suffix+".stdout.log"))
	if err != nil {
		return spawnedAgent{}, err
	}
	stderrFile, err := os.Create(filepath.Join(logsDir, binary+suffix+".stderr.log"))
	if err != nil {
		_ = stdoutFile.Close()
		return spawnedAgent{}, err
	}
	cmd.Stdout = stdoutFile
	cmd.Stderr = stderrFile

	spawnEpochMs := time.Now().UnixMilli()
	spawnStart := time.Now()
	if err := cmd.Start(); err != nil {
		_ = stdoutFile.Close()
		_ = stderrFile.Close()
		return spawnedAgent{}, err
	}
	_ = stdoutFile.Close()
	_ = stderrFile.Close()

	return spawnedAgent{
		cmd:          cmd,
		spawnEpochMs: spawnEpochMs,
		spawnStart:   spawnStart,
	}, nil
}

func collectAgent(h harness.Harness, role AgentRole, sp spawnedAgent, logsDir string) AgentRunOutput {
	adapter, _ := harness.Lookup(h)
	stdoutPath := filepath.Join(logsDir, adapter.BinaryName+".stdout.log")
	stderrPath := filepath.Join(logsDir, adapter.BinaryName+".stderr.log")
	err := sp.cmd.Wait()
	exitEpochMs := time.Now().UnixMilli()
	wallMs := uint64(time.Since(sp.spawnStart).Milliseconds())
	var exitCode *int
	success := err == nil
	if sp.cmd.ProcessState != nil {
		c := sp.cmd.ProcessState.ExitCode()
		exitCode = &c
	}
	return AgentRunOutput{
		Harness:      h,
		Role:         role,
		SpawnEpochMs: sp.spawnEpochMs,
		ExitEpochMs:  exitEpochMs,
		WallMs:       wallMs,
		Success:      success,
		ExitCode:     exitCode,
		StdoutPath:   stdoutPath,
		StderrPath:   stderrPath,
	}
}

func runContinueResumePhase(
	ctx context.Context,
	agents []harness.Harness,
	sessionSecrets map[string]string,
	root, logsDir string,
	brokerClient *client.BrokerClient,
	mcpURL, nonce string,
	timeoutSeconds uint64,
	logOut io.Writer,
) ([]ContinueResumeBenchmark, error) {
	rows := make([]ContinueResumeBenchmark, 0, len(agents))
	for _, h := range agents {
		adapter, _ := harness.Lookup(h)
		sid := testSessionID(h)
		if ok, reason := ContinueResumeSupport(h); !ok {
			_, _ = fmt.Fprintf(logOut, "  [continue:%-8s] skipped (%s)\n", adapter.BinaryName, reason)
			r := reason
			rows = append(rows, ContinueResumeBenchmark{
				Agent:         adapter.BinaryName,
				SessionID:     sid,
				Supported:     false,
				SkippedReason: &r,
				Success:       true,
			})
			continue
		}

		contNonce := fmt.Sprintf("%s-cont-%s", nonce, adapter.BinaryName)
		prompt := buildContinuePrompt(h, sessionSecrets[sid], root, contNonce)
		_, _ = fmt.Fprintf(logOut, "  [continue:%-8s] resuming session %s via --continue\n", adapter.BinaryName, sid)

		contCtx, cancel := context.WithTimeout(ctx, time.Duration(timeoutSeconds+30)*time.Second)
		sp, err := spawnAgent(contCtx, h, root, logsDir, mcpURL, prompt, timeoutSeconds, true, true)
		if err != nil {
			cancel()
			return nil, fmt.Errorf("spawn continue %s: %w", adapter.BinaryName, err)
		}
		waitErr := sp.cmd.Wait()
		cancel()
		wallMs := uint64(time.Since(sp.spawnStart).Milliseconds())
		var exitCode *int
		if sp.cmd.ProcessState != nil {
			c := sp.cmd.ProcessState.ExitCode()
			exitCode = &c
		}

		postSessions, err := readBrokerSessions(ctx, brokerClient)
		if err != nil {
			return nil, err
		}
		preserved := false
		var relaunchRegMs *int64
		for _, s := range postSessions {
			if s.SessionID == sid && s.LastSeenAtMs >= sp.spawnEpochMs {
				preserved = true
				v := saturatingSubI64(s.LastSeenAtMs, sp.spawnEpochMs)
				relaunchRegMs = &v
				break
			}
		}
		success := waitErr == nil && preserved
		rows = append(rows, ContinueResumeBenchmark{
			Agent:              adapter.BinaryName,
			SessionID:          sid,
			Supported:          true,
			RelaunchRegisterMs: relaunchRegMs,
			WallMs:             &wallMs,
			SessionIDPreserved: &preserved,
			ExitCode:           exitCode,
			Success:            success,
		})
		if !success {
			return nil, fmt.Errorf("--continue resume failed for %s (exit=%v, session_id_preserved=%v)", adapter.BinaryName, exitCode, preserved)
		}
	}
	return rows, nil
}
