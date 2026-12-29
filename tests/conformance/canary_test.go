package conformance

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	natsserver "github.com/nats-io/nats-server/v2/server"
	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

func TestGoSecretCanaryEventLog(t *testing.T) {
	goBin := binaryPath(t)
	if !isGoBinary(t, goBin) {
		t.Skip("AGENTELEGRAPH_BIN is not the Go binary; secret-canary event-log test runs under the Go binary pass")
	}

	// Synthetic non-matching sentinel values (no vendor token prefixes or high-entropy keys).
	const (
		sentinelStatic = "canary-static-001"
		sentinelAdmin  = "canary-admin-001"
		sentinelFed    = "canary-peer-001"
		sentinelWrong  = "canary-wrong-001"
		sentinelTSAuth = "example-tailscale-auth-001"
		sentinelBody   = "canary-body-001"
		sentinelNote   = "canary-note-001"

		envFedPeerSecret = "AGENTELEGRAPH_CANARY_PEER_SECRET"
		envTSAuthKey     = "AGENTELEGRAPH_CANARY_TS_AUTH_KEY"
	)

	root := t.TempDir()
	eventsFile := filepath.Join(root, "state", "events.ndjson")
	natsStoreDir := filepath.Join(root, "state", "nats")
	tsStateDir := filepath.Join(root, "state", "tsnet")
	leafPort := freeTCPPort(t)
	remotePeerPort := freeTCPPort(t)

	extraEnv := map[string]string{
		testAdminTokenEnv: sentinelAdmin,
		testStaticSecEnv:  sentinelStatic,
		envFedPeerSecret:  sentinelFed,
		envTSAuthKey:      sentinelTSAuth,
	}
	extraPairs := []string{
		"__LEAF_PORT__", strconv.Itoa(leafPort),
		"__REMOTE_PEER_PORT__", strconv.Itoa(remotePeerPort),
		"__NATS_STORE_DIR__", natsStoreDir,
		"__TS_STATE_DIR__", tsStateDir,
		"__EVENTS_FILE__", eventsFile,
		"__PEER_SECRET_ENV__", envFedPeerSecret,
		"__TS_AUTH_KEY_ENV__", envTSAuthKey,
	}

	bp := startBroker(t, startBrokerOptions{
		Bin:        goBin,
		Fixture:    "go_canary.yaml",
		RootDir:    root,
		ExtraPairs: extraPairs,
		ExtraEnv:   extraEnv,
	})

	sentinels := []string{
		sentinelStatic,
		sentinelAdmin,
		sentinelFed,
		sentinelWrong,
		sentinelTSAuth,
		sentinelBody,
		sentinelNote,
	}

	// 1. Register static identity + dynamic target + dynamic outsider (capture dynamic secrets as sentinels too)
	botID, botSec := registerSessionREST(t, bp.baseURL, "canary-bot", "on-demand", sentinelStatic)
	targetID, targetSec := registerSessionREST(t, bp.baseURL, "target-canary", "listen", "")
	outsiderID, outsiderSec := registerSessionREST(t, bp.baseURL, "outsider-canary", "on-demand", "")
	sentinels = append(sentinels, targetSec, outsiderSec)

	// 2. Send (authorized) with sentinel body
	status, body, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   botID,
		"session_secret": botSec,
		"to_session":     targetID,
		"body":           sentinelBody,
		"thread_id":      "canary-thread",
		"require_ack":    true,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("canary send1 failed: status=%d body=%s", status, string(body))
	}
	msg1ID := extractSentMessageID(t, decodeJSONMap(t, body))

	// 3. Wait + Ack with sentinel note
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
		"session_id":      targetID,
		"session_secret":  targetSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("canary wait failed: status=%d body=%s", status, string(body))
	}

	status, body, _ = doJSON(t, http.MethodPost, fmt.Sprintf("%s/messages/%d/status", bp.baseURL, msg1ID), map[string]any{
		"session_id":     targetID,
		"session_secret": targetSec,
		"status":         "finished",
		"note":           sentinelNote,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("canary ack failed: status=%d body=%s", status, string(body))
	}

	// 4. Send + Revoke
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   botID,
		"session_secret": botSec,
		"to_session":     targetID,
		"body":           sentinelBody + "-revoked",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("canary send2 failed: status=%d body=%s", status, string(body))
	}
	msg2ID := extractSentMessageID(t, decodeJSONMap(t, body))

	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/revoke", map[string]any{
		"from_session":   botID,
		"session_secret": botSec,
		"message_id":     msg2ID,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("canary revoke failed: status=%d body=%s", status, string(body))
	}

	// 5. Admin cancel-waiter with sentinel admin token
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/waiters/cancel", map[string]any{
		"all": true,
	}, map[string]string{
		"X-Agentelegraph-Admin-Token": sentinelAdmin,
	})
	if status != http.StatusOK {
		t.Fatalf("canary cancel-waiter failed: status=%d body=%s", status, string(body))
	}

	// 6. policy.denied event
	status, _, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   outsiderID,
		"session_secret": outsiderSec,
		"to_session":     targetID,
		"body":           sentinelBody + "-denied",
	}, nil)
	if status != http.StatusForbidden {
		t.Fatalf("canary policy.denied: want 403, got %d", status)
	}

	// 7. Federation auth rejection against embedded NATS leaf_port with sentinel wrong password
	conn, err := net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", leafPort), 3*time.Second)
	if err != nil {
		t.Fatalf("dial federation leaf_port %d: %v", leafPort, err)
	}
	_ = conn.SetDeadline(time.Now().Add(3 * time.Second))
	reader := bufio.NewReader(conn)
	// Read INFO banner
	_, _ = reader.ReadString('\n')
	connectLine := fmt.Sprintf("CONNECT {\"user\":\"peer-b\",\"pass\":%q,\"verbose\":false,\"pedantic\":false,\"protocol\":1}\r\nPING\r\n", sentinelWrong)
	_, _ = conn.Write([]byte(connectLine))
	reply, _ := reader.ReadString('\n')
	_ = conn.Close()
	if !strings.HasPrefix(reply, "-ERR") {
		t.Fatalf("expected NATS -ERR on wrong federation leaf credentials, got %q", reply)
	}

	// 8. Verify config show with tsnet auth_key_env never prints resolved secret
	cfgShowOut, cfgShowErr, code := runCLI(t, goBin, root, extraEnv, "", "config", "show", "--config", bp.configPath)
	if code != 0 {
		t.Fatalf("config show failed: code=%d stderr=%q", code, cfgShowErr)
	}
	assertNoSentinels(t, "config show stdout", cfgShowOut, sentinels)

	// Allow async sinks a brief moment to flush, then stop cleanly.
	time.Sleep(150 * time.Millisecond)
	bp.Stop(t)

	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("load embedded event schema catalog: %v", err)
	}

	// Sink 1: Rotating 0o600 NDJSON file
	fi, err := os.Stat(eventsFile)
	if err != nil {
		t.Fatalf("stat events file %s: %v", eventsFile, err)
	}
	if perm := fi.Mode().Perm(); perm != 0o600 {
		t.Fatalf("events file %s mode = %#o, want 0o600", eventsFile, perm)
	}
	fileBytes, err := os.ReadFile(eventsFile)
	if err != nil {
		t.Fatalf("read events file: %v", err)
	}
	assertNoSentinels(t, "events.ndjson file", string(fileBytes), sentinels)
	fileCount := validateNDJSONEvents(t, catalog, "events.ndjson", string(fileBytes))
	if fileCount < 5 {
		t.Fatalf("expected at least 5 events in events.ndjson, got %d", fileCount)
	}

	// Sink 2: Daemon stdout + stderr
	stdoutStr := bp.stdout.String()
	stderrStr := bp.stderr.String()
	assertNoSentinels(t, "daemon stdout", stdoutStr, sentinels)
	assertNoSentinels(t, "daemon stderr", stderrStr, sentinels)
	stdoutCount := validateNDJSONEvents(t, catalog, "daemon stdout", stdoutStr)
	if stdoutCount < 5 {
		t.Fatalf("expected at least 5 events on daemon stdout, got %d", stdoutCount)
	}

	// Sink 3: AG_EVENTS JetStream stream persisted under natsStoreDir
	ns, err := natsserver.NewServer(&natsserver.Options{
		ServerName:      "node-canary",
		DontListen:      true,
		JetStream:       true,
		StoreDir:        natsStoreDir,
		JetStreamDomain: "node-canary",
		NoSigs:          true,
		NoLog:           true,
	})
	if err != nil {
		t.Fatalf("open offline NATS server on %s: %v", natsStoreDir, err)
	}
	go ns.Start()
	if !ns.ReadyForConnections(5 * time.Second) {
		ns.Shutdown()
		t.Fatalf("offline NATS server did not become ready")
	}
	defer ns.Shutdown()

	nc, err := nats.Connect(ns.ClientURL(), nats.InProcessServer(ns))
	if err != nil {
		t.Fatalf("in-process NATS connect: %v", err)
	}
	defer nc.Close()

	js, err := jetstream.New(nc)
	if err != nil {
		t.Fatalf("jetstream.New: %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	stream, err := js.Stream(ctx, eventlog.DefaultNATSStream)
	if err != nil {
		t.Fatalf("open AG_EVENTS stream: %v", err)
	}
	info, err := stream.Info(ctx)
	if err != nil {
		t.Fatalf("AG_EVENTS stream info: %v", err)
	}
	if info.State.Msgs < 5 {
		t.Fatalf("expected at least 5 messages in AG_EVENTS JetStream stream, got %d", info.State.Msgs)
	}
	for seq := info.State.FirstSeq; seq <= info.State.LastSeq; seq++ {
		rawMsg, err := stream.GetMsg(ctx, seq)
		if err != nil {
			t.Fatalf("AG_EVENTS GetMsg(%d): %v", seq, err)
		}
		assertNoSentinels(t, fmt.Sprintf("AG_EVENTS seq %d", seq), string(rawMsg.Data), sentinels)
		var env eventlog.Envelope
		if err := json.Unmarshal(rawMsg.Data, &env); err != nil {
			t.Fatalf("AG_EVENTS seq %d invalid JSON: %v", seq, err)
		}
		if err := catalog.ValidateEnvelope(env); err != nil {
			t.Fatalf("AG_EVENTS seq %d failed schema validation: %v (raw=%s)", seq, err, string(rawMsg.Data))
		}
	}
}

func assertNoSentinels(t *testing.T, location, content string, sentinels []string) {
	t.Helper()
	for _, s := range sentinels {
		if s == "" {
			continue
		}
		if strings.Contains(content, s) {
			t.Fatalf("SECRET LEAK in %s: sentinel %q appeared in output", location, s)
		}
	}
}

func validateNDJSONEvents(t *testing.T, catalog *eventlog.SchemaCatalog, source, raw string) int {
	t.Helper()
	count := 0
	scanner := bufio.NewScanner(strings.NewReader(raw))
	scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var env eventlog.Envelope
		if err := json.Unmarshal([]byte(line), &env); err != nil {
			t.Fatalf("%s line %d is not valid CloudEvents JSON: %v (line=%q)", source, count+1, err, line)
		}
		if err := catalog.ValidateEnvelope(env); err != nil {
			t.Fatalf("%s line %d failed schema validation: %v (line=%q)", source, count+1, err, line)
		}
		count++
	}
	if err := scanner.Err(); err != nil {
		t.Fatalf("scan %s: %v", source, err)
	}
	return count
}
