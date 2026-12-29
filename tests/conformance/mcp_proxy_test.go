package conformance

import (
	"bufio"
	"encoding/json"
	"io"
	"os/exec"
	"strconv"
	"testing"
	"time"
)

type stdioMCPClient struct {
	cmd    *exec.Cmd
	stdin  io.WriteCloser
	lines  chan string
	errs   chan error
	nextID int
}

func startMCPProxy(t *testing.T, bin string, root string, port int) *stdioMCPClient {
	t.Helper()
	cmd := exec.Command(
		bin,
		"mcp-proxy",
		"--host", "127.0.0.1",
		"--port", strconv.Itoa(port),
		"--reconnect-timeout-seconds", "10",
	)
	cmd.Env = isolatedEnv(root, nil)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("mcp-proxy stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("mcp-proxy stdout pipe: %v", err)
	}
	stderrBuf := &lockedBuffer{}
	cmd.Stderr = stderrBuf

	if err := cmd.Start(); err != nil {
		t.Fatalf("start mcp-proxy: %v", err)
	}

	lines := make(chan string, 32)
	errs := make(chan error, 1)
	go func() {
		scanner := bufio.NewScanner(stdout)
		scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)
		for scanner.Scan() {
			lines <- scanner.Text()
		}
		if scanErr := scanner.Err(); scanErr != nil {
			errs <- scanErr
		}
		close(lines)
	}()

	c := &stdioMCPClient{
		cmd:    cmd,
		stdin:  stdin,
		lines:  lines,
		errs:   errs,
		nextID: 1,
	}
	t.Cleanup(func() {
		_ = stdin.Close()
		done := make(chan error, 1)
		go func() { done <- cmd.Wait() }()
		select {
		case err := <-done:
			_ = err
		case <-time.After(3 * time.Second):
			_ = cmd.Process.Kill()
			err := <-done
			_ = err
		}
	})
	return c
}

func (c *stdioMCPClient) send(t *testing.T, msg map[string]any) {
	t.Helper()
	raw, err := json.Marshal(msg)
	if err != nil {
		t.Fatalf("marshal stdio MCP message: %v", err)
	}
	if _, err := c.stdin.Write(append(raw, '\n')); err != nil {
		t.Fatalf("write to mcp-proxy stdin: %v", err)
	}
}

func (c *stdioMCPClient) call(t *testing.T, method string, params any) map[string]any {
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
	c.send(t, req)

	deadline := time.After(15 * time.Second)
	for {
		select {
		case line, ok := <-c.lines:
			if !ok {
				t.Fatalf("mcp-proxy stdout closed while waiting for %s response (id=%d)", method, id)
			}
			var msg map[string]any
			if err := json.Unmarshal([]byte(line), &msg); err != nil {
				continue
			}
			if respID, hasID := msg["id"].(float64); hasID && int(respID) == id {
				return msg
			}
		case err := <-c.errs:
			t.Fatalf("mcp-proxy stdout scan error: %v", err)
		case <-deadline:
			t.Fatalf("timed out waiting for mcp-proxy %s response (id=%d)", method, id)
		}
	}
}

func TestMCPProxyBrokerRestartSurvival(t *testing.T) {
	bin := binaryPath(t)
	root := t.TempDir()
	port := freeTCPPort(t)

	bp1 := startBroker(t, startBrokerOptions{
		Bin:     bin,
		RootDir: root,
		Port:    port,
	})

	proxy := startMCPProxy(t, bin, root, port)

	initResp := proxy.call(t, "initialize", map[string]any{
		"protocolVersion": "2025-03-26",
		"capabilities":    map[string]any{},
		"clientInfo": map[string]any{
			"name":    "proxy-conformance",
			"version": "1.0.0",
		},
	})
	if initResp["error"] != nil {
		t.Fatalf("mcp-proxy initialize error: %v", initResp)
	}
	proxy.send(t, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	regResp := proxy.call(t, "tools/call", map[string]any{
		"name": "register",
		"arguments": map[string]any{
			"vendor":     "claude-code",
			"workspace":  "/tmp/proxy-ws",
			"session_id": "proxy-survivor",
			"mode":       "on-demand",
		},
	})
	if regResp["error"] != nil {
		t.Fatalf("mcp-proxy register error: %v", regResp)
	}

	// Restart the broker on the exact same port and state directory while mcp-proxy stays alive.
	bp1.Stop(t)
	bp2 := startBroker(t, startBrokerOptions{
		Bin:       bin,
		RootDir:   root,
		Port:      port,
		DBPath:    bp1.dbPath,
		BboltPath: bp1.bboltPath,
	})
	_ = bp2

	// Call tools/call query over the SAME stdio mcp-proxy pipe after broker restart.
	qResp := proxy.call(t, "tools/call", map[string]any{
		"name": "query",
		"arguments": map[string]any{
			"view": "sessions",
		},
	})
	if qResp["error"] != nil {
		t.Fatalf("mcp-proxy query after broker restart failed: %v", qResp)
	}
	result, _ := qResp["result"].(map[string]any)
	if isErr, _ := result["isError"].(bool); isErr {
		t.Fatalf("mcp-proxy query after broker restart returned isError=true: %v", result)
	}
}
