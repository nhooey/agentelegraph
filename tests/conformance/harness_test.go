package conformance

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

const (
	envBin       = "AGENTELEGRAPH_BIN"
	envOracleBin = "AGENTELEGRAPH_ORACLE_BIN"

	testAdminTokenEnv  = "AGENTELEGRAPH_TEST_ADMIN_TOKEN"
	testAdminTokenVal  = "conformance-admin-token-001"
	testStaticSecEnv   = "AGENTELEGRAPH_TEST_STATIC_SECRET"
	testStaticSecVal   = "conformance-static-secret-001"
)

// binaryPath returns the executable under test from AGENTELEGRAPH_BIN, skipping when unset
// so plain `go test ./...` without a compiled binary still succeeds cleanly.
func binaryPath(t *testing.T) string {
	t.Helper()
	p := strings.TrimSpace(os.Getenv(envBin))
	if p == "" {
		t.Skip("AGENTELEGRAPH_BIN is not set")
	}
	abs, err := filepath.Abs(p)
	if err != nil {
		t.Fatalf("resolve AGENTELEGRAPH_BIN %q: %v", p, err)
	}
	if _, err := os.Stat(abs); err != nil {
		t.Fatalf("stat AGENTELEGRAPH_BIN %q: %v", abs, err)
	}
	return abs
}

func oracleBinaryPath(t *testing.T) string {
	t.Helper()
	p := strings.TrimSpace(os.Getenv(envOracleBin))
	if p == "" {
		return ""
	}
	abs, err := filepath.Abs(p)
	if err != nil {
		t.Fatalf("resolve AGENTELEGRAPH_ORACLE_BIN %q: %v", p, err)
	}
	if _, err := os.Stat(abs); err != nil {
		t.Fatalf("stat AGENTELEGRAPH_ORACLE_BIN %q: %v", abs, err)
	}
	return abs
}

func isGoBinary(t *testing.T, bin string) bool {
	t.Helper()
	cmd := exec.Command(bin, "--version")
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("%s --version failed: %v (output: %s)", bin, err, string(out))
	}
	return strings.Contains(string(out), "-go")
}

func freeTCPPort(t *testing.T) int {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("allocate ephemeral port: %v", err)
	}
	defer func() { _ = ln.Close() }()
	addr, ok := ln.Addr().(*net.TCPAddr)
	if !ok {
		t.Fatalf("unexpected listener addr type %T", ln.Addr())
	}
	return addr.Port
}

func renderFixture(t *testing.T, fixtureName string, pairs ...string) string {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join("testdata", fixtureName))
	if err != nil {
		t.Fatalf("read testdata/%s: %v", fixtureName, err)
	}
	rendered := strings.NewReplacer(pairs...).Replace(string(raw))
	outPath := filepath.Join(t.TempDir(), fixtureName)
	if err := os.WriteFile(outPath, []byte(rendered), 0o600); err != nil {
		t.Fatalf("write rendered fixture %s: %v", outPath, err)
	}
	return outPath
}

func isolatedEnv(root string, extra map[string]string) []string {
	home := filepath.Join(root, "home")
	xdgConfig := filepath.Join(root, "xdg-config")
	xdgState := filepath.Join(root, "xdg-state")
	xdgData := filepath.Join(root, "xdg-data")
	tmpDir := filepath.Join(root, "tmp")
	for _, dir := range []string{home, xdgConfig, xdgState, xdgData, tmpDir} {
		_ = os.MkdirAll(dir, 0o700)
	}

	envMap := map[string]string{
		"PATH":            os.Getenv("PATH"),
		"HOME":            home,
		"XDG_CONFIG_HOME": xdgConfig,
		"XDG_STATE_HOME":  xdgState,
		"XDG_DATA_HOME":   xdgData,
		"TMPDIR":          tmpDir,
	}
	for k, v := range extra {
		envMap[k] = v
	}
	out := make([]string, 0, len(envMap))
	for k, v := range envMap {
		out = append(out, k+"="+v)
	}
	return out
}

type lockedBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *lockedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

type brokerProcess struct {
	bin        string
	port       int
	baseURL    string
	configPath string
	dbPath     string
	bboltPath  string
	rootDir    string
	cmd        *exec.Cmd
	stdout     *lockedBuffer
	stderr     *lockedBuffer
	done       chan error
	stopped    bool
	stopMu     sync.Mutex
}

type startBrokerOptions struct {
	Bin           string
	Fixture       string
	Port          int
	RootDir       string
	DBPath        string
	BboltPath     string
	ExtraPairs    []string
	ExtraEnv      map[string]string
	ReadyTimeout  time.Duration
}

func startBroker(t *testing.T, opts startBrokerOptions) *brokerProcess {
	t.Helper()
	bin := opts.Bin
	if bin == "" {
		bin = binaryPath(t)
	}
	root := opts.RootDir
	if root == "" {
		root = t.TempDir()
	}
	port := opts.Port
	if port == 0 {
		port = freeTCPPort(t)
	}
	dbPath := opts.DBPath
	if dbPath == "" {
		dbPath = filepath.Join(root, "state", "broker.sqlite3")
	}
	bboltPath := opts.BboltPath
	if bboltPath == "" {
		bboltPath = filepath.Join(root, "state", "broker.bbolt")
	}
	archiveDir := filepath.Join(root, "state", "archive")
	_ = os.MkdirAll(filepath.Dir(dbPath), 0o700)
	_ = os.MkdirAll(filepath.Dir(bboltPath), 0o700)

	fixture := opts.Fixture
	if fixture == "" {
		fixture = "basic.yaml"
	}

	pairs := []string{
		"__PORT__", strconv.Itoa(port),
		"__DB_PATH__", dbPath,
		"__BBOLT_PATH__", bboltPath,
		"__ARCHIVE_DIR__", archiveDir,
		"__ADMIN_TOKEN_ENV__", testAdminTokenEnv,
		"__STATIC_SECRET_ENV__", testStaticSecEnv,
	}
	pairs = append(pairs, opts.ExtraPairs...)
	cfgPath := renderFixture(t, fixture, pairs...)

	extraEnv := map[string]string{
		testAdminTokenEnv: testAdminTokenVal,
		testStaticSecEnv:  testStaticSecVal,
	}
	for k, v := range opts.ExtraEnv {
		extraEnv[k] = v
	}

	stdout := &lockedBuffer{}
	stderr := &lockedBuffer{}
	cmd := exec.Command(bin, "serve", "--config", cfgPath)
	cmd.Env = isolatedEnv(root, extraEnv)
	cmd.Stdout = stdout
	cmd.Stderr = stderr

	if err := cmd.Start(); err != nil {
		t.Fatalf("start %s serve: %v", bin, err)
	}

	done := make(chan error, 1)
	go func() {
		done <- cmd.Wait()
	}()

	bp := &brokerProcess{
		bin:        bin,
		port:       port,
		baseURL:    fmt.Sprintf("http://127.0.0.1:%d", port),
		configPath: cfgPath,
		dbPath:     dbPath,
		bboltPath:  bboltPath,
		rootDir:    root,
		cmd:        cmd,
		stdout:     stdout,
		stderr:     stderr,
		done:       done,
	}
	t.Cleanup(func() {
		bp.Stop(t)
	})

	timeout := opts.ReadyTimeout
	if timeout <= 0 {
		timeout = 10 * time.Second
	}
	bp.waitReady(t, timeout)
	return bp
}

func (bp *brokerProcess) waitReady(t *testing.T, timeout time.Duration) {
	t.Helper()
	client := &http.Client{Timeout: 500 * time.Millisecond}
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		select {
		case err := <-bp.done:
			bp.stopMu.Lock()
			bp.stopped = true
			bp.stopMu.Unlock()
			t.Fatalf("broker exited prematurely before /healthz ready: err=%v\nstdout:\n%s\nstderr:\n%s",
				err, bp.stdout.String(), bp.stderr.String())
		default:
		}
		resp, err := client.Get(bp.baseURL + "/healthz")
		if err == nil {
			_ = resp.Body.Close()
			if resp.StatusCode == http.StatusOK {
				return
			}
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("broker at %s did not become ready within %s\nstdout:\n%s\nstderr:\n%s",
		bp.baseURL, timeout, bp.stdout.String(), bp.stderr.String())
}

func (bp *brokerProcess) Stop(t *testing.T) {
	t.Helper()
	bp.stopMu.Lock()
	if bp.stopped {
		bp.stopMu.Unlock()
		return
	}
	bp.stopped = true
	bp.stopMu.Unlock()

	if bp.cmd.Process == nil {
		return
	}
	_ = bp.cmd.Process.Signal(syscall.SIGTERM)
	select {
	case <-bp.done:
		return
	case <-time.After(5 * time.Second):
		_ = bp.cmd.Process.Kill()
		<-bp.done
	}
}

func doJSON(
	t *testing.T,
	method string,
	url string,
	body any,
	headers map[string]string,
) (int, []byte, http.Header) {
	t.Helper()
	var bodyReader io.Reader
	if body != nil {
		raw, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("marshal request body: %v", err)
		}
		bodyReader = bytes.NewReader(raw)
	}
	req, err := http.NewRequestWithContext(context.Background(), method, url, bodyReader)
	if err != nil {
		t.Fatalf("new request %s %s: %v", method, url, err)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	client := &http.Client{Timeout: 10 * time.Second}
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("http %s %s: %v", method, url, err)
	}
	defer func() { _ = resp.Body.Close() }()
	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatalf("read response body %s %s: %v", method, url, err)
	}
	return resp.StatusCode, respBody, resp.Header
}

func decodeJSONMap(t *testing.T, raw []byte) map[string]any {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal(raw, &m); err != nil {
		t.Fatalf("decode JSON object: %v (raw=%q)", err, string(raw))
	}
	return m
}

func registerSessionREST(t *testing.T, baseURL, sessionID, mode string, secret string) (string, string) {
	t.Helper()
	req := map[string]any{
		"vendor":     "conformance",
		"workspace":  "/tmp/conformance-ws",
		"session_id": sessionID,
		"mode":       mode,
	}
	if secret != "" {
		req["session_secret"] = secret
	}
	status, body, _ := doJSON(t, http.MethodPost, baseURL+"/sessions/register", req, nil)
	if status != http.StatusOK {
		t.Fatalf("register %q failed: status=%d body=%s", sessionID, status, string(body))
	}
	resp := decodeJSONMap(t, body)
	sessObj, _ := resp["session"].(map[string]any)
	sid, _ := sessObj["session_id"].(string)
	sec, _ := resp["session_secret"].(string)
	if sid == "" || sec == "" {
		t.Fatalf("register %q returned empty session_id or session_secret: %s", sessionID, string(body))
	}
	return sid, sec
}

func extractMessageObj(t *testing.T, resp map[string]any) map[string]any {
	t.Helper()
	msg, ok := resp["message"].(map[string]any)
	if !ok {
		t.Fatalf("expected nested message object in response, got: %v", resp)
	}
	return msg
}

func extractSentMessageID(t *testing.T, resp map[string]any) int64 {
	t.Helper()
	msg := extractMessageObj(t, resp)
	id, ok := msg["id"].(float64)
	if !ok || id <= 0 {
		t.Fatalf("expected positive message.id in response, got: %v", resp)
	}
	return int64(id)
}

// mcpClient speaks Streamable HTTP MCP JSON-RPC 2.0 against /mcp.
type mcpClient struct {
	endpoint  string
	sessionID string
	nextID    int
	http      *http.Client
}

func newMCPClient(baseURL string) *mcpClient {
	return &mcpClient{
		endpoint: baseURL + "/mcp",
		nextID:   1,
		http:     &http.Client{Timeout: 15 * time.Second},
	}
}

func (c *mcpClient) postRaw(t *testing.T, payload any) (int, []byte, http.Header) {
	t.Helper()
	raw, err := json.Marshal(payload)
	if err != nil {
		t.Fatalf("marshal MCP request: %v", err)
	}
	req, err := http.NewRequestWithContext(context.Background(), http.MethodPost, c.endpoint, bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("new MCP request: %v", err)
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	if c.sessionID != "" {
		req.Header.Set("Mcp-Session-Id", c.sessionID)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		t.Fatalf("POST %s: %v", c.endpoint, err)
	}
	defer func() { _ = resp.Body.Close() }()
	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatalf("read MCP response: %v", err)
	}
	if sid := strings.TrimSpace(resp.Header.Get("Mcp-Session-Id")); sid != "" {
		c.sessionID = sid
	}
	return resp.StatusCode, respBody, resp.Header
}

func extractJSONRPCFromHTTP(t *testing.T, ct string, body []byte) map[string]any {
	t.Helper()
	if strings.Contains(strings.ToLower(ct), "text/event-stream") {
		scanner := bufio.NewScanner(bytes.NewReader(body))
		scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)
		var lastData string
		for scanner.Scan() {
			line := scanner.Text()
			if strings.HasPrefix(line, "data:") {
				data := strings.TrimSpace(strings.TrimPrefix(line, "data:"))
				if data != "" {
					lastData = data
				}
			}
		}
		if lastData == "" {
			t.Fatalf("no SSE data frame found in MCP response: %q", string(body))
		}
		return decodeJSONMap(t, []byte(lastData))
	}
	return decodeJSONMap(t, body)
}

func (c *mcpClient) call(t *testing.T, method string, params any) map[string]any {
	t.Helper()
	id := c.nextID
	c.nextID++
	req := map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"method":  method,
	}
	if params != nil {
		req["params"] = params
	}
	status, body, hdr := c.postRaw(t, req)
	if status != http.StatusOK {
		t.Fatalf("MCP %s failed: status=%d body=%s", method, status, string(body))
	}
	return extractJSONRPCFromHTTP(t, hdr.Get("Content-Type"), body)
}

func (c *mcpClient) notify(t *testing.T, method string, params any) {
	t.Helper()
	req := map[string]any{
		"jsonrpc": "2.0",
		"method":  method,
	}
	if params != nil {
		req["params"] = params
	}
	status, body, _ := c.postRaw(t, req)
	if status != http.StatusOK && status != http.StatusAccepted && status != http.StatusNoContent {
		t.Fatalf("MCP notify %s failed: status=%d body=%s", method, status, string(body))
	}
}

func (c *mcpClient) initialize(t *testing.T) map[string]any {
	t.Helper()
	resp := c.call(t, "initialize", map[string]any{
		"protocolVersion": "2025-03-26",
		"capabilities":    map[string]any{},
		"clientInfo": map[string]any{
			"name":    "conformance-client",
			"version": "1.0.0",
		},
	})
	if c.sessionID == "" {
		t.Fatalf("MCP initialize did not return Mcp-Session-Id header")
	}
	c.notify(t, "notifications/initialized", nil)
	return resp
}

func (c *mcpClient) callTool(t *testing.T, name string, args map[string]any) map[string]any {
	t.Helper()
	resp := c.call(t, "tools/call", map[string]any{
		"name":      name,
		"arguments": args,
	})
	if errObj, hasErr := resp["error"]; hasErr && errObj != nil {
		t.Fatalf("MCP tools/call %s returned JSON-RPC error: %v", name, errObj)
	}
	result, ok := resp["result"].(map[string]any)
	if !ok {
		t.Fatalf("MCP tools/call %s missing result object: %v", name, resp)
	}
	if isErr, _ := result["isError"].(bool); isErr {
		t.Fatalf("MCP tools/call %s returned isError=true: %v", name, result)
	}
	content, ok := result["content"].([]any)
	if !ok || len(content) == 0 {
		t.Fatalf("MCP tools/call %s missing content array: %v", name, result)
	}
	first, ok := content[0].(map[string]any)
	if !ok {
		t.Fatalf("MCP tools/call %s invalid content[0]: %v", name, content[0])
	}
	text, _ := first["text"].(string)
	return decodeJSONMap(t, []byte(text))
}

func runCLI(t *testing.T, bin string, root string, extraEnv map[string]string, stdin string, args ...string) (string, string, int) {
	t.Helper()
	cmd := exec.Command(bin, args...)
	cmd.Env = isolatedEnv(root, extraEnv)
	if stdin != "" {
		cmd.Stdin = strings.NewReader(stdin)
	}
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	code := 0
	if err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) {
			code = exitErr.ExitCode()
		} else {
			t.Fatalf("exec %s %v failed: %v", bin, args, err)
		}
	}
	return stdout.String(), stderr.String(), code
}
