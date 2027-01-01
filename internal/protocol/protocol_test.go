package protocol_test

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

func marshalCompactJSON(v any) ([]byte, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(buf.Bytes(), []byte("\n")), nil
}

func loadGoldenCatalog(t *testing.T) []map[string]any {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join("testdata", "mcp_tool_catalog.json"))
	if err != nil {
		t.Fatalf("read golden mcp_tool_catalog.json: %v", err)
	}
	var expected []map[string]any
	if err := json.Unmarshal(raw, &expected); err != nil {
		t.Fatalf("unmarshal golden mcp_tool_catalog.json: %v", err)
	}
	return expected
}

func TestMCPToolCatalogGoldenParityAndByteCaps(t *testing.T) {
	expected := loadGoldenCatalog(t)
	expectedByName := make(map[string]map[string]any, len(expected))
	for _, item := range expected {
		name, _ := item["name"].(string)
		expectedByName[name] = item
	}

	// 1. Direct ToolDefinitions order & golden parity.
	tools := protocol.ToolDefinitions(display.DefaultDisplayFormat())
	if len(tools) != 6 {
		t.Fatalf("expected 6 tools, got %d", len(tools))
	}
	wantOrder := []string{"register", "query", "send", "revoke", "wait", "ack"}
	for i, want := range wantOrder {
		if tools[i].Name != want {
			t.Fatalf("tool[%d].Name = %q, want %q", i, tools[i].Name, want)
		}
	}

	directJSON, err := json.Marshal(tools)
	if err != nil {
		t.Fatalf("marshal ToolDefinitions: %v", err)
	}
	var directDecoded []map[string]any
	if err := json.Unmarshal(directJSON, &directDecoded); err != nil {
		t.Fatalf("unmarshal direct catalog: %v", err)
	}
	if !reflect.DeepEqual(directDecoded, expected) {
		gotPretty, _ := json.MarshalIndent(directDecoded, "", "  ")
		wantPretty, _ := json.MarshalIndent(expected, "", "  ")
		t.Fatalf("direct ToolDefinitions mismatch against golden snapshot\n--- got ---\n%s\n--- want ---\n%s", gotPretty, wantPretty)
	}

	// 2. Live mcp.Server tools/list round-trip via low-level (*mcp.Server).AddTool.
	srv := mcp.NewServer(&mcp.Implementation{Name: "agentelegraph", Version: "0.7.0"}, nil)
	for _, tool := range tools {
		srv.AddTool(tool, func(context.Context, *mcp.CallToolRequest) (*mcp.CallToolResult, error) {
			return &mcp.CallToolResult{}, nil
		})
	}

	ctx := context.Background()
	clientTransport, serverTransport := mcp.NewInMemoryTransports()
	serverSession, err := srv.Connect(ctx, serverTransport, nil)
	if err != nil {
		t.Fatalf("server connect: %v", err)
	}
	defer func() { _ = serverSession.Close() }()

	client := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "1.0.0"}, nil)
	clientSession, err := client.Connect(ctx, clientTransport, nil)
	if err != nil {
		t.Fatalf("client connect: %v", err)
	}
	defer func() { _ = clientSession.Close() }()

	listRes, err := clientSession.ListTools(ctx, nil)
	if err != nil {
		t.Fatalf("client ListTools: %v", err)
	}
	if len(listRes.Tools) != 6 {
		t.Fatalf("ListTools returned %d tools, want 6", len(listRes.Tools))
	}

	forbidden := []string{
		"$defs",
		"oneOf",
		"anyOf",
		"$ref",
		`"default"`,
		`"format"`,
		`"minimum"`,
		`"title"`,
		`"additionalProperties":false`,
	}

	totalBytes := 0
	for _, listed := range listRes.Tools {
		rawTool, err := marshalCompactJSON(listed)
		if err != nil {
			t.Fatalf("marshal listed tool %q: %v", listed.Name, err)
		}
		totalBytes += len(rawTool)

		capLimit, ok := protocol.MCPToolByteCaps[listed.Name]
		if !ok {
			t.Fatalf("unexpected tool name %q", listed.Name)
		}
		if len(rawTool) > capLimit {
			t.Fatalf("tool %q serialized size %d B exceeds cap %d B: %s", listed.Name, len(rawTool), capLimit, rawTool)
		}

		schemaRaw, err := marshalCompactJSON(listed.InputSchema)
		if err != nil {
			t.Fatalf("marshal schema for %q: %v", listed.Name, err)
		}
		schemaStr := string(schemaRaw)
		for _, bad := range forbidden {
			if strings.Contains(schemaStr, bad) {
				t.Fatalf("tool %q schema unexpectedly contains %s: %s", listed.Name, bad, schemaStr)
			}
		}

		var gotMap map[string]any
		if err := json.Unmarshal(rawTool, &gotMap); err != nil {
			t.Fatalf("unmarshal listed tool %q: %v", listed.Name, err)
		}
		wantMap, ok := expectedByName[listed.Name]
		if !ok {
			t.Fatalf("golden snapshot missing tool %q", listed.Name)
		}
		if !reflect.DeepEqual(gotMap, wantMap) {
			gotPretty, _ := json.MarshalIndent(gotMap, "", "  ")
			wantPretty, _ := json.MarshalIndent(wantMap, "", "  ")
			t.Fatalf("listed tool %q mismatch against golden snapshot\n--- got ---\n%s\n--- want ---\n%s", listed.Name, gotPretty, wantPretty)
		}
	}

	serializedCatalog, err := marshalCompactJSON(listRes.Tools)
	if err != nil {
		t.Fatalf("marshal full listed catalog: %v", err)
	}
	t.Logf("serialized MCP catalog size: %d B (sum of tools: %d B, cap: %d B)", len(serializedCatalog), totalBytes, protocol.MaxMCPCatalogBytes)
	if len(serializedCatalog) > protocol.MaxMCPCatalogBytes || totalBytes > protocol.MaxMCPCatalogBytes {
		t.Fatalf("serialized catalog (%d B) or tool sum (%d B) exceeds %d B cap", len(serializedCatalog), totalBytes, protocol.MaxMCPCatalogBytes)
	}

	// Verify query tool exposes optional boolean include_archive.
	querySchema, ok := expectedByName["query"]["inputSchema"].(map[string]any)
	if !ok {
		t.Fatalf("query tool missing inputSchema")
	}
	queryProps, ok := querySchema["properties"].(map[string]any)
	if !ok {
		t.Fatalf("query inputSchema missing properties")
	}
	incArchiveProp, ok := queryProps["include_archive"].(map[string]any)
	if !ok || incArchiveProp["type"] != "boolean" {
		t.Fatalf("query tool missing boolean include_archive property: %+v", queryProps["include_archive"])
	}
}

func TestToolDescriptionsReflectCustomDisplayPrefixes(t *testing.T) {
	custom := display.DisplayFormat{
		RegisterPrefix: "REG >",
		InboundPrefix:  "IN <",
		OutboundPrefix: "OUT >",
		SessionsPrefix: "LIST >",
	}
	tools := protocol.ToolDefinitions(custom)
	byName := make(map[string]*mcp.Tool, len(tools))
	for _, tool := range tools {
		byName[tool.Name] = tool
	}
	if !strings.Contains(byName["register"].Description, "REG > agentelegraph:") {
		t.Fatalf("register description missing custom prefix: %s", byName["register"].Description)
	}
	if !strings.Contains(byName["query"].Description, "LIST > agentelegraph:") {
		t.Fatalf("query description missing custom prefix: %s", byName["query"].Description)
	}
	if !strings.Contains(byName["send"].Description, "OUT > agentelegraph:") {
		t.Fatalf("send description missing custom prefix: %s", byName["send"].Description)
	}
	if !strings.Contains(byName["wait"].Description, "REG > agentelegraph:") || !strings.Contains(byName["wait"].Description, "IN < agentelegraph:") {
		t.Fatalf("wait description missing custom prefixes: %s", byName["wait"].Description)
	}
}

func TestCancelWaitersRequestValidation(t *testing.T) {
	target, err := (protocol.CancelWaitersRequest{}).IntoTarget()
	if err != nil || target.Kind != protocol.CancelTargetAll {
		t.Fatalf("empty request = (%+v, %v), want All", target, err)
	}

	sid := "agy-main"
	trueVal := true
	falseVal := false

	target, err = (protocol.CancelWaitersRequest{SessionID: &sid}).IntoTarget()
	if err != nil || target.Kind != protocol.CancelTargetSession || target.SessionID.String() != "agy-main" {
		t.Fatalf("session request = (%+v, %v)", target, err)
	}

	if _, err := (protocol.CancelWaitersRequest{SessionID: &sid, All: &trueVal}).IntoTarget(); !protocol.HasCancelTargetErrorKind(err, protocol.CancelErrConflictingTarget) {
		t.Fatalf("expected conflicting target error, got %v", err)
	}
	if _, err := (protocol.CancelWaitersRequest{All: &falseVal}).IntoTarget(); !protocol.HasCancelTargetErrorKind(err, protocol.CancelErrMissingTarget) {
		t.Fatalf("expected missing target error, got %v", err)
	}
	if _, err := (protocol.CancelWaitersRequest{All: &trueVal, CleanExit: true}).IntoTarget(); !protocol.HasCancelTargetErrorKind(err, protocol.CancelErrCleanExitRequiresSession) {
		t.Fatalf("expected clean_exit error, got %v", err)
	}
	blank := "   "
	if _, err := (protocol.CancelWaitersRequest{SessionID: &blank}).IntoTarget(); !protocol.HasCancelTargetErrorKind(err, protocol.CancelErrInvalidSessionID) {
		t.Fatalf("expected invalid session_id error, got %v", err)
	}
}

func TestHealthResponseRoundTrip(t *testing.T) {
	okResp := protocol.NewHealthResponseOK("0.7.0", 2, 3, 1, 7)
	if !okResp.IsOK() {
		t.Fatalf("expected okResp.IsOK() == true")
	}
	raw, err := json.Marshal(okResp)
	if err != nil {
		t.Fatalf("marshal ok health: %v", err)
	}
	var decoded protocol.HealthResponse
	if err := json.Unmarshal(raw, &decoded); err != nil {
		t.Fatalf("unmarshal ok health: %v", err)
	}
	if !reflect.DeepEqual(decoded, okResp) {
		t.Fatalf("health roundtrip mismatch: got %+v, want %+v", decoded, okResp)
	}

	deg := protocol.NewHealthResponseDegraded("bbolt closed")
	if deg.IsOK() {
		t.Fatalf("expected degraded.IsOK() == false")
	}
}

func TestQueryParamsTryIntoQuery(t *testing.T) {
	q, err := (protocol.QueryParams{}).TryIntoQuery()
	if err != nil {
		t.Fatalf("empty QueryParams failed: %v", err)
	}
	if q.View != query.QueryViewSessions {
		t.Fatalf("default view = %q, want sessions", q.View)
	}

	view := "messages"
	from := "coord*"
	to := "worker-*"
	incBody := false
	incArchive := true
	minAge := uint64(10)
	maxAge := uint64(300)
	limit := 25
	sortVal := "age_desc"
	msgParams := protocol.QueryParams{
		View:           &view,
		FromSession:    &from,
		ToSession:      &to,
		State:          []string{"pending", "delivered"},
		AckState:       []string{"unacked", "started"},
		MinAgeSeconds:  &minAge,
		MaxAgeSeconds:  &maxAge,
		Sort:           &sortVal,
		Limit:          &limit,
		IncludeBody:    &incBody,
		IncludeArchive: &incArchive,
	}
	mq, err := msgParams.TryIntoQuery()
	if err != nil {
		t.Fatalf("messages QueryParams failed: %v", err)
	}
	if mq.View != query.QueryViewMessages || mq.EffectiveIncludeBody() {
		t.Fatalf("unexpected messages query: %+v", mq)
	}
	if mq.IncludeArchive == nil || !*mq.IncludeArchive {
		t.Fatalf("expected IncludeArchive=true")
	}
	if mq.Messages == nil || len(mq.Messages.State) != 2 || mq.Messages.State[0] != core.DeliveryStatePending {
		t.Fatalf("unexpected message filter: %+v", mq.Messages)
	}

	badView := "bogus"
	if _, err := (protocol.QueryParams{View: &badView}).TryIntoQuery(); !protocol.HasQueryParamsErrorCode(err, protocol.QueryParamErrInvalidView) {
		t.Fatalf("expected invalid view error, got %v", err)
	}
	badSort := "random"
	if _, err := (protocol.QueryParams{Sort: &badSort}).TryIntoQuery(); !protocol.HasQueryParamsErrorCode(err, protocol.QueryParamErrInvalidSort) {
		t.Fatalf("expected invalid sort error, got %v", err)
	}
	badGroup := "by_moon"
	summaryView := "summary"
	if _, err := (protocol.QueryParams{View: &summaryView, GroupBy: &badGroup}).TryIntoQuery(); !protocol.HasQueryParamsErrorCode(err, protocol.QueryParamErrInvalidGroupBy) {
		t.Fatalf("expected invalid group_by error, got %v", err)
	}
}
