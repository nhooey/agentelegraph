package pushbridge

import (
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

type conversationTarget struct {
	conversationID string
	sessionSecret  string
	hostRuntime    string
	appDataDir     string
	updatedAtMs    int64
}

type bridgeTarget struct {
	sessionID      core.SessionId
	conversationID string
	sessionSecret  string
	updatedAtMs    int64
}

// DetectAntigravityHostRuntimeFromEnv inspects the process environment to determine whether
// the bridge itself is running inside an Antigravity CLI runtime rather than Antigravity.app.
func DetectAntigravityHostRuntimeFromEnv() string {
	return DetectAntigravityHostRuntime(os.LookupEnv)
}

// DetectAntigravityHostRuntime detects non-App Antigravity runtimes using an injectable env lookup.
func DetectAntigravityHostRuntime(lookup func(string) (string, bool)) string {
	readEnv := func(key string) string {
		v, ok := lookup(key)
		if !ok {
			return ""
		}
		return strings.TrimSpace(v)
	}
	appData := strings.ToLower(readEnv(client.EnvAntigravityAppDataDir))
	if strings.Contains(appData, "antigravity-cli") {
		return "cli"
	}
	if readEnv(workarounds.EnvAntigravityLSVersion) != "" && readEnv("ANTIGRAVITY_IDE_VERSION") == "" && strings.Contains(appData, "cli") {
		return "cli"
	}
	return ""
}

func loadAntigravitySessionMappings(stateDir string) map[string]conversationTarget {
	mappings := make(map[string]conversationTarget)
	for _, scanned := range client.ScanLockedJSONDir[client.AntigravityConversationState](stateDir) {
		state := scanned.Value
		sid, ok1 := client.NonEmptyTrimmedPtr(state.SessionID)
		sec, ok2 := client.NonEmptyTrimmedPtr(state.SessionSecret)
		if !ok1 || !ok2 || strings.TrimSpace(state.ConversationID) == "" {
			continue
		}
		hostRT, _ := client.NonEmptyTrimmedPtr(state.HostRuntime)
		appDir, _ := client.NonEmptyTrimmedPtr(state.AppDataDir)
		if prev, exists := mappings[sid]; !exists || state.UpdatedAtMs >= prev.updatedAtMs {
			mappings[sid] = conversationTarget{
				conversationID: state.ConversationID,
				sessionSecret:  sec,
				hostRuntime:    hostRT,
				appDataDir:     appDir,
				updatedAtMs:    state.UpdatedAtMs,
			}
		}
	}
	return mappings
}

// IsSessionEligibleForDrain reports whether row is an idle Antigravity listen session with unread mail.
func IsSessionEligibleForDrain(row query.SessionQueryRow) bool {
	return row.Vendor.String() == "antigravity" &&
		row.UnreadCount > 0 &&
		row.Mode == core.RegisterModeListen &&
		row.Status != core.RecipientStatusListening
}

func matchAntigravityTargets(
	sessions []query.SessionQueryRow,
	mappings map[string]conversationTarget,
	bridgeAppDataDir string,
) []bridgeTarget {
	cleanBridgeDir, hasBridgeDir := client.NonEmptyTrimmed(bridgeAppDataDir)
	var out []bridgeTarget
	for _, row := range sessions {
		if !IsSessionEligibleForDrain(row) {
			continue
		}
		sidStr := row.SessionID.String()
		target, ok := mappings[sidStr]
		if !ok {
			continue
		}
		if target.hostRuntime == "cli" || target.hostRuntime == "ide" {
			continue
		}
		if hasBridgeDir && target.appDataDir != "" && cleanBridgeDir != target.appDataDir {
			continue
		}
		out = append(out, bridgeTarget{
			sessionID:      row.SessionID,
			conversationID: target.conversationID,
			sessionSecret:  target.sessionSecret,
			updatedAtMs:    target.updatedAtMs,
		})
	}
	return out
}

// FormatPayload renders a broker wait response envelope into the plain text payload sent via agentapi.
func FormatPayload(env query.CommandEnvelope[broker.WaitForMessageResponse], fmtCfg display.DisplayFormat) (string, bool) {
	resp := env.Data
	if resp.Rendered != nil {
		if trimmed := strings.TrimSpace(*resp.Rendered); trimmed != "" {
			return trimmed, true
		}
	}
	if len(resp.Messages) == 0 {
		return "", false
	}

	ctx := display.CardRenderContext{Fmt: fmtCfg, Target: display.PlainTarget()}
	cards := make([]string, 0, len(resp.Messages))
	for _, msg := range resp.Messages {
		body := ""
		if msg.Body != nil {
			body = *msg.Body
		}
		from := msg.FromSession.String()
		if from == core.BrokerSystemSessionID && alerts.IsBrokerAlertMetadata(msg.Metadata) {
			card := display.BuildBrokerAlertCardParts(msg.ID.Int64(), msg.ThreadID, body, msg.Metadata, fmtCfg)
			cards = append(cards, display.RenderCard(card, ctx))
			continue
		}
		if from == "" {
			from = "unknown"
		}
		cards = append(cards, display.FormatMessageCard(display.MessageCard{
			Prefix:      fmtCfg.InboundPrefix,
			PeerSession: from,
			ThreadID:    msg.ThreadID,
			ID:          msg.ID.Int64(),
			Body:        body,
		}, ctx))
	}
	if len(cards) == 0 {
		return "", false
	}
	joined := strings.Join(cards, "\n\n")
	return display.AppendAwarenessFooter(joined, env.CallerAwareness, fmtCfg), true
}
