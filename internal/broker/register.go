package broker

import (
	"context"
	"strings"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

// Register registers or refreshes a session without an MCP session owner.
func (s *BrokerService) Register(
	ctx context.Context,
	params RegisterParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
) (query.CommandEnvelope[RegisterResponse], error) {
	return s.RegisterWithMCPSession(ctx, params, bound, notifier, nil)
}

// RegisterWithMCPSession registers or refreshes a session with an optional owning Mcp-Session-Id.
func (s *BrokerService) RegisterWithMCPSession(
	ctx context.Context,
	params RegisterParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
	mcpSessionID *string,
) (query.CommandEnvelope[RegisterResponse], error) {
	return s.RegisterWithAwarenessMode(ctx, params, bound, notifier, mcpSessionID, true)
}

// RegisterWithAwarenessMode registers or refreshes a session with explicit awareness consumption control.
func (s *BrokerService) RegisterWithAwarenessMode(
	ctx context.Context,
	params RegisterParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
	mcpSessionID *string,
	consumeAwareness bool,
) (query.CommandEnvelope[RegisterResponse], error) {
	var rawID string
	if params.SessionID != nil && strings.TrimSpace(*params.SessionID) != "" {
		rawID = *params.SessionID
	} else {
		rawID = "session-" + uuid.NewString()
	}
	sessionID, err := core.ParseSessionId(rawID)
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}
	if err := core.ValidateLocalSessionId(sessionID, s.federationEnabled()); err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}
	vendor, err := core.ParseClientVendor(params.Vendor)
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}
	workspace, err := core.ParseWorkspace(params.Workspace)
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	var supportsClaudeChannel bool
	if params.SupportsClaudeChannel != nil {
		supportsClaudeChannel = *params.SupportsClaudeChannel
	} else if adapter, ok := harness.LookupByAlias(vendor.String()); ok {
		supportsClaudeChannel = adapter.DefaultSupportsClaudeChannel
	}

	var providedSecret *core.SessionSecret
	if params.SessionSecret != nil {
		parsedSec, secErr := core.ParseSessionSecret(*params.SessionSecret)
		if secErr != nil {
			return query.CommandEnvelope[RegisterResponse]{}, wrapError(secErr)
		}
		providedSecret = &parsedSec
	}
	generatedSecret, err := core.ParseSessionSecret(uuid.NewString())
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	resolvedIdentity, isStatic := s.staticIdentities[sessionID]
	var staticPolicy *core.StaticIdentityPolicy
	if isStatic {
		p := resolvedIdentity.Policy()
		staticPolicy = &p
	}

	description := core.NormalizeOptionalText(params.Description)
	if description == nil && isStatic {
		description = cloneStrPtr(resolvedIdentity.Description)
	}
	conversationID, err := core.ValidateConversationId(params.ConversationID)
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}
	metadata, err := core.ValidateSessionMetadata(params.Metadata)
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	var includeRecentLimit int
	if params.IncludeRecentMessages != nil && *params.IncludeRecentMessages > 0 {
		includeRecentLimit = min(*params.IncludeRecentMessages, MaxRegisterRecentMessages)
	}

	mode := core.RegisterModeListen
	if params.Mode != nil && *params.Mode != "" {
		parsedMode, modeErr := core.ParseRegisterMode(string(*params.Mode))
		if modeErr != nil {
			return query.CommandEnvelope[RegisterResponse]{}, wrapError(modeErr)
		}
		mode = parsedMode
	}

	now, err := s.clock.NowMs()
	if err != nil {
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	s.storeMu.Lock()
	var prevEpoch uint64
	if existingRec, getErr := s.store.GetSession(sessionID); getErr == nil && existingRec != nil {
		prevEpoch = existingRec.SessionEpoch
	}

	callerAlreadyBound := false
	if bound != nil && bound.SessionID == sessionID {
		rec, getErr := s.store.GetSession(sessionID)
		if getErr != nil {
			s.storeMu.Unlock()
			return query.CommandEnvelope[RegisterResponse]{}, wrapError(getErr)
		}
		if rec != nil && rec.SessionEpoch == bound.SessionEpoch {
			callerAlreadyBound = true
		} else {
			s.storeMu.Unlock()
			return query.CommandEnvelope[RegisterResponse]{}, newUnauthorizedSessionError(sessionID)
		}
	}

	hasActiveListener := s.HasActiveListener(sessionID)
	stored, err := s.store.Register(core.RegisterInput{
		SessionID:             sessionID,
		Vendor:                vendor,
		Workspace:             workspace.String(),
		Description:           description,
		ConversationID:        conversationID,
		Metadata:              metadata,
		SupportsClaudeChannel: supportsClaudeChannel,
		Mode:                  mode,
		CallerAlreadyBound:    callerAlreadyBound,
		ProvidedSecret:        providedSecret,
		GeneratedSecret:       generatedSecret,
		HasActiveListener:     hasActiveListener,
		SessionTTLSeconds:     s.sessionsConfig.TTLSeconds,
		StaticIdentity:        staticPolicy,
		Now:                   now,
	})
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	if stored.SupersededExisting {
		s.hub.CancelWaiter(sessionID)
		s.channels.Unregister(sessionID)
	}
	if supportsClaudeChannel {
		if notifier != nil {
			s.channels.RegisterWithOwner(sessionID, mcpSessionID, channels.ClaudeMcpChannel(notifier))
		}
	} else {
		s.channels.UnregisterIfKind(sessionID, channels.DriverClaudeMcpChannel)
	}

	activePeers, err := s.store.ListSessions(now, s.sessionsConfig.TTLSeconds)
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[RegisterResponse]{}, wrapError(err)
	}

	var recentMessages []core.MessageRecord
	if includeRecentLimit > 0 {
		msgs, listErr := s.store.ListMessages(core.MessageHistoryQuery{
			CallerSession: stored.Session.SessionID,
			Limit:         includeRecentLimit,
		})
		if listErr != nil {
			s.storeMu.Unlock()
			return query.CommandEnvelope[RegisterResponse]{}, wrapError(listErr)
		}
		recentMessages = make([]core.MessageRecord, len(msgs))
		for i, m := range msgs {
			recentMessages[i] = m.WithAckExpired(now)
		}
	}

	activeListeners := s.ActiveListeners()
	var awareness *query.CallerAwareness
	var mut awarenessMutationEvents
	if consumeAwareness {
		awareness, mut, err = s.takeCallerAwarenessLocked(stored.Session.SessionID, now, activeListeners, true)
	} else {
		awareness, err = s.computeCallerAwarenessLocked(stored.Session.SessionID, now, activeListeners)
	}
	if err != nil {
		s.storeMu.Unlock()
		return query.CommandEnvelope[RegisterResponse]{}, err
	}
	s.storeMu.Unlock()

	// Dispatch CloudEvents after commit.
	if stored.SupersededExisting {
		supEnv, supErr := s.eventBuilder.SessionSuperseded(eventlog.SessionSupersededData{
			SessionID:     stored.Session.SessionID.String(),
			PreviousEpoch: prevEpoch,
			NewEpoch:      stored.Session.SessionEpoch,
			Reason:        "taken_over",
			Vendor:        stored.Session.Vendor.String(),
			Workspace:     stored.Session.Workspace,
			Mode:          string(stored.Session.Mode),
		})
		s.emitEnvelope(ctx, supEnv, supErr)
	}
	regEnv, regErr := s.eventBuilder.SessionRegistered(eventlog.SessionRegisteredData{
		SessionID:        stored.Session.SessionID.String(),
		Vendor:           stored.Session.Vendor.String(),
		Workspace:        stored.Session.Workspace,
		Mode:             string(stored.Session.Mode),
		SessionEpoch:     stored.Session.SessionEpoch,
		IsStaticIdentity: isStatic,
		Refreshed:        !stored.Created,
		Description:      cloneStrPtr(stored.Session.Description),
		ConversationID:   cloneStrPtr(stored.Session.ConversationID),
	})
	s.emitEnvelope(ctx, regEnv, regErr)
	s.emitAwarenessEvents(ctx, stored.Session.SessionID, mut)

	echoRendered := s.shouldEchoRenderedForVendor(stored.Session.Vendor)
	var rendered *string
	if echoRendered {
		card := display.BuildRegistrationCard(stored.Session.SessionID.String(), mode, nil, s.display)
		r := display.RenderMarkdown(card, s.display, nil)
		rendered = &r
	}
	rendered = s.attachAwarenessFooter(rendered, awareness)

	unreadCount := 0
	for _, peer := range activePeers {
		if peer.SessionID == stored.Session.SessionID {
			unreadCount = peer.UnreadCount
			break
		}
	}

	return query.NewCommandEnvelopeWithAwareness(
		RegisterResponse{
			Session:             stored.Session,
			SessionSecret:       stored.SessionSecret.Expose(),
			Created:             stored.Created,
			Mode:                mode,
			EchoRendered:        echoRendered,
			Rendered:            rendered,
			EchoInboundRendered: echoRendered,
			UnreadCount:         unreadCount,
			ActivePeers:         activePeers,
			RecentMessages:      recentMessages,
		},
		awareness,
	), nil
}
