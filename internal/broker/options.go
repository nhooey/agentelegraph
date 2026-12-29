package broker

import (
	"context"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

// DisplayFormatFromConfig projects a config.DisplayConfig into display.DisplayFormat.
func DisplayFormatFromConfig(cfg config.DisplayConfig) display.DisplayFormat {
	out := display.DefaultDisplayFormat()
	if cfg.RegisterPrefix != "" {
		out.RegisterPrefix = cfg.RegisterPrefix
	}
	if cfg.InboundPrefix != "" {
		out.InboundPrefix = cfg.InboundPrefix
	}
	if cfg.OutboundPrefix != "" {
		out.OutboundPrefix = cfg.OutboundPrefix
	}
	if cfg.SessionsPrefix != "" {
		out.SessionsPrefix = cfg.SessionsPrefix
	}
	if cfg.UnreadAlertPrefix != "" {
		out.UnreadAlertPrefix = cfg.UnreadAlertPrefix
	}
	if cfg.SessionEmoji != "" {
		out.SessionEmoji = cfg.SessionEmoji
	}
	if cfg.ThreadEmoji != "" {
		out.ThreadEmoji = cfg.ThreadEmoji
	}
	if cfg.SequenceEmoji != "" {
		out.SequenceEmoji = cfg.SequenceEmoji
	}
	if cfg.FieldConnector != "" {
		out.FieldConnector = cfg.FieldConnector
	}
	if cfg.GroupSeparator != "" {
		out.GroupSeparator = cfg.GroupSeparator
	}
	out.QuoteThread = cfg.QuoteThread
	out.UnderlineHeaders = cfg.UnderlineHeaders
	if cfg.UnderlineChar != "" {
		out.UnderlineChar = cfg.UnderlineChar
	}
	out.FrameBody = cfg.FrameBody
	if cfg.RuleMaxWidth > 0 {
		out.RuleMaxWidth = cfg.RuleMaxWidth
	}
	if cfg.RuleFallbackWidth > 0 {
		out.RuleFallbackWidth = cfg.RuleFallbackWidth
	}
	if cfg.ProgrammaticRender != "" {
		out.ProgrammaticRender = display.ProgrammaticRenderPolicy(cfg.ProgrammaticRender)
	}
	out.OutboundUnreadFooter = cfg.OutboundUnreadFooter
	out.OutboundUnreadMinAgeSeconds = cfg.OutboundUnreadMinAgeSeconds
	if cfg.OutboundUnreadMaxItems > 0 {
		out.OutboundUnreadMaxItems = int(cfg.OutboundUnreadMaxItems)
	}
	out.InboundUnreadFooter = cfg.InboundUnreadFooter
	return out
}

// BrokerOptions consolidates configuration and injectable dependencies for BrokerService.
type BrokerOptions struct {
	SessionsConfig              config.SessionsConfig
	MessagesConfig              config.MessagesConfig
	Display                     display.DisplayFormat
	Clock                       Clock
	AntigravityUserMarkdownSafe bool
	StaticIdentities            map[core.SessionId]ResolvedStaticIdentity
	Policy                      core.PolicyConfig
	NodeID                      string
	EventDispatcher             eventlog.EventDispatcher
	EventLogIncludeBody         bool
	WakeExecutor                WakeExecutor
	WakeEndpoint                *WakeEndpoint
	ShutdownContext             context.Context
	Federation                  FederationTransport
}

// DefaultBrokerOptions returns BrokerOptions populated with production defaults.
func DefaultBrokerOptions() BrokerOptions {
	return BrokerOptions{
		SessionsConfig: config.SessionsConfig{
			TTLSeconds:     300,
			MaxWaitSeconds: 0,
		},
		MessagesConfig: config.MessagesConfig{
			DefaultAckTimeoutSeconds:       60,
			RedeliverOnAckTimeout:          false,
			MaxDeliveryAttempts:            3,
			DefaultUnreadAlertAfterSeconds: 0,
			UnreadAlertPollIntervalMs:      1000,
		},
		Display:                     display.DefaultDisplayFormat(),
		Clock:                       SystemClock{},
		AntigravityUserMarkdownSafe: true,
		StaticIdentities:            map[core.SessionId]ResolvedStaticIdentity{},
		EventDispatcher:             eventlog.NoopDispatcher{},
	}
}
