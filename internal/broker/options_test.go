package broker_test

import (
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core/display"
)

func TestDisplayFormatFromConfigHonorsEmptyStringOverrides(t *testing.T) {
	userYAML := &config.NamedYAML{
		Label: "empty-display-overrides.yaml",
		YAML: `
display:
  session_emoji: ""
  thread_emoji: ""
  sequence_emoji: ""
  field_connector: ""
  group_separator: ""
  underline_headers: false
  frame_body: false
  underline_char: ""
`,
	}
	effective, err := config.LoadConfig(userYAML, nil, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("LoadConfig failed: %v", err)
	}

	got := broker.DisplayFormatFromConfig(effective.Config.Display)
	if got.SessionEmoji != "" {
		t.Fatalf("SessionEmoji = %q, want empty string", got.SessionEmoji)
	}
	if got.ThreadEmoji != "" {
		t.Fatalf("ThreadEmoji = %q, want empty string", got.ThreadEmoji)
	}
	if got.SequenceEmoji != "" {
		t.Fatalf("SequenceEmoji = %q, want empty string", got.SequenceEmoji)
	}
	if got.FieldConnector != "" {
		t.Fatalf("FieldConnector = %q, want empty string", got.FieldConnector)
	}
	if got.GroupSeparator != "" {
		t.Fatalf("GroupSeparator = %q, want empty string", got.GroupSeparator)
	}
	if got.UnderlineChar != "" {
		t.Fatalf("UnderlineChar = %q, want empty string", got.UnderlineChar)
	}

	// Render a card to confirm default emojis/connector/separator do not reappear.
	thread := "design"
	rendered := display.FormatMessageCard(display.MessageCard{
		Prefix:      got.InboundPrefix,
		PeerSession: "alice",
		ThreadID:    &thread,
		ID:          7,
		Body:        "hello",
	}, display.CardRenderContext{
		Fmt:    got,
		Target: display.PlainTarget(),
	})
	for _, unwanted := range []string{"🤖", "🧵", "🔖", "·"} {
		if strings.Contains(rendered, unwanted) {
			t.Fatalf("rendered card unexpectedly contained %q:\n%s", unwanted, rendered)
		}
	}
	if !strings.Contains(rendered, `alice"design"7`) {
		t.Fatalf("expected empty group_separator to join fields without default spacing, got:\n%s", rendered)
	}
}

func TestDisplayFormatFromConfigHonorsEmptyEnvOverrides(t *testing.T) {
	effective, err := config.LoadConfig(nil, map[string]string{
		"AGENTELEGRAPH__DISPLAY__SESSION_EMOJI":   "",
		"AGENTELEGRAPH__DISPLAY__THREAD_EMOJI":    "",
		"AGENTELEGRAPH__DISPLAY__SEQUENCE_EMOJI":  "",
		"AGENTELEGRAPH__DISPLAY__FIELD_CONNECTOR": "",
		"AGENTELEGRAPH__DISPLAY__GROUP_SEPARATOR": "",
	}, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("LoadConfig with empty env overrides failed: %v", err)
	}

	got := broker.DisplayFormatFromConfig(effective.Config.Display)
	if got.SessionEmoji != "" || got.ThreadEmoji != "" || got.SequenceEmoji != "" ||
		got.FieldConnector != "" || got.GroupSeparator != "" {
		t.Fatalf("expected all empty display env overrides preserved, got %+v", got)
	}
}

func TestDisplayFormatFromConfigMatchesShippedDefaultsAndProtectsZeroPrefixes(t *testing.T) {
	shipped, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	gotShipped := broker.DisplayFormatFromConfig(shipped.Config.Display)
	wantDefault := display.DefaultDisplayFormat()
	if gotShipped != wantDefault {
		t.Fatalf("DisplayFormatFromConfig(shipped) = %+v, want %+v", gotShipped, wantDefault)
	}

	// Zero-value config retains required non-empty prefixes while preserving emptyable fields.
	gotZero := broker.DisplayFormatFromConfig(config.DisplayConfig{})
	if gotZero.RegisterPrefix != wantDefault.RegisterPrefix ||
		gotZero.InboundPrefix != wantDefault.InboundPrefix ||
		gotZero.OutboundPrefix != wantDefault.OutboundPrefix ||
		gotZero.SessionsPrefix != wantDefault.SessionsPrefix ||
		gotZero.UnreadAlertPrefix != wantDefault.UnreadAlertPrefix {
		t.Fatalf("expected non-empty default prefixes on zero DisplayConfig, got %+v", gotZero)
	}
	if gotZero.SessionEmoji != "" || gotZero.FieldConnector != "" || gotZero.GroupSeparator != "" {
		t.Fatalf("expected emptyable fields to remain empty on zero DisplayConfig, got %+v", gotZero)
	}
}
