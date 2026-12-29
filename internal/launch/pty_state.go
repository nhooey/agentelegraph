package launch

import (
	"net/netip"
	"strings"
	"syscall"
	"time"
)

const (
	// DefaultMCPReadyFallbackTimeout is the default wait after TUI ready before injecting the prompt.
	DefaultMCPReadyFallbackTimeout = 5 * time.Second

	// EnvMCPReadyFallbackMs overrides DefaultMCPReadyFallbackTimeout in milliseconds.
	EnvMCPReadyFallbackMs = "AGENTELEGRAPH_MCP_READY_FALLBACK_MS"

	bracketedPasteStart = "\x1b[200~"
	bracketedPasteEnd   = "\x1b[201~"
)

// PtyCancelContext holds the broker address, workspace, and optional session name needed
// by the PTY proxy to cancel the launched agy session's parked wait listener on exit.
type PtyCancelContext struct {
	BrokerAddr  netip.AddrPort
	Workspace   string
	SessionName string
}

// PromptOrigin distinguishes auto-injected /agentelegraph register prompts from explicit user prompts.
type PromptOrigin int

const (
	PromptOriginAutoRegister PromptOrigin = iota
	PromptOriginExplicitUser
)

// PtyPromptInjection configures deterministic post-tools/list prompt injection into agy's PTY.
type PtyPromptInjection struct {
	Prompt              string
	Origin              PromptOrigin
	BaselineToolsListed uint64
	FallbackTimeout     time.Duration
}

// FormatPtyPromptPayload encodes a prompt for PTY injection, wrapping multi-line prompts
// in ANSI bracketed paste (ESC[200~ ... ESC[201~).
func FormatPtyPromptPayload(prompt string) []byte {
	if strings.Contains(prompt, "\n") {
		out := make([]byte, 0, len(bracketedPasteStart)+len(prompt)+len(bracketedPasteEnd))
		out = append(out, bracketedPasteStart...)
		out = append(out, prompt...)
		out = append(out, bracketedPasteEnd...)
		return out
	}
	return []byte(prompt)
}

type stdinScanState int

const (
	stdinNormal stdinScanState = iota
	stdinEscape
	stdinCSI
	stdinOSC
	stdinOSCEscape
	stdinStringSeq
	stdinStringEscape
	stdinCharset
)

// UserInputWatcher distinguishes intentional user or pasted stdin input from terminal-emulator
// startup protocol responses (DA1/DA2, CPR, DECRQM, OSC 10/11, DCS/APC, focus reports).
type UserInputWatcher struct {
	state         stdinScanState
	csiFirstParam byte
	triggered     bool
}

// NewUserInputWatcher creates a fresh UserInputWatcher.
func NewUserInputWatcher() *UserInputWatcher {
	return &UserInputWatcher{state: stdinNormal}
}

// IsTriggered reports whether intentional user input has been observed.
func (w *UserInputWatcher) IsTriggered() bool { return w.triggered }

// Feed scans raw stdin bytes and returns true once intentional user input is observed.
func (w *UserInputWatcher) Feed(chunk []byte) bool {
	if w.triggered {
		return true
	}
	for _, b := range chunk {
		if w.step(b) {
			w.triggered = true
			return true
		}
	}
	return false
}

func (w *UserInputWatcher) step(b byte) bool {
	switch w.state {
	case stdinNormal:
		if b == 0x1b {
			w.state = stdinEscape
			return false
		}
		if b >= 0x20 || b == '\r' || b == '\n' || b == '\t' || b == 0x03 || b == 0x04 || b == 0x08 || b == 0x15 || b == 0x17 {
			return true
		}
		return false
	case stdinEscape:
		switch b {
		case '[':
			w.state = stdinCSI
			w.csiFirstParam = 0
		case ']':
			w.state = stdinOSC
		case 'P', '_', '^', 'X':
			w.state = stdinStringSeq
		case '(', ')', '*', '+', 'O':
			w.state = stdinCharset
		default:
			w.state = stdinNormal
		}
		return false
	case stdinCSI:
		switch {
		case b >= 0x20 && b <= 0x3f:
			if w.csiFirstParam == 0 {
				w.csiFirstParam = b
			}
			return false
		case b >= 0x40 && b <= 0x7e:
			first := w.csiFirstParam
			w.state = stdinNormal
			w.csiFirstParam = 0
			return b == 'u' && first >= '0' && first <= '9'
		case b == 0x1b:
			w.state = stdinEscape
			w.csiFirstParam = 0
			return false
		default:
			w.state = stdinNormal
			w.csiFirstParam = 0
			return false
		}
	case stdinOSC:
		if b == 0x07 {
			w.state = stdinNormal
		} else if b == 0x1b {
			w.state = stdinOSCEscape
		}
		return false
	case stdinOSCEscape:
		switch b {
		case '\\':
			w.state = stdinNormal
		case 0x1b:
			w.state = stdinOSCEscape
		default:
			w.state = stdinOSC
		}
		return false
	case stdinStringSeq:
		if b == 0x1b {
			w.state = stdinStringEscape
		}
		return false
	case stdinStringEscape:
		switch b {
		case '\\':
			w.state = stdinNormal
		case 0x1b:
			w.state = stdinStringEscape
		default:
			w.state = stdinStringSeq
		}
		return false
	case stdinCharset:
		w.state = stdinNormal
		return false
	default:
		w.state = stdinNormal
		return false
	}
}

type pendingPrompt struct {
	prompt string
	origin PromptOrigin
}

type promptPhaseKind int

const (
	promptPhaseDisabled promptPhaseKind = iota
	promptPhaseWaitingBoth
	promptPhaseWaitingMCP
	promptPhaseWaitingTUI
	promptPhaseDone
)

// PromptPhase represents the pure prompt-injection lifecycle state.
type PromptPhase struct {
	kind    promptPhaseKind
	pending pendingPrompt
}

// PromptPhaseFromInjection initializes PromptPhase from an optional PtyPromptInjection.
func PromptPhaseFromInjection(inj *PtyPromptInjection) PromptPhase {
	if inj == nil {
		return PromptPhase{kind: promptPhaseDisabled}
	}
	return PromptPhase{
		kind: promptPhaseWaitingBoth,
		pending: pendingPrompt{
			prompt: inj.Prompt,
			origin: inj.Origin,
		},
	}
}

func (p PromptPhase) wantsTUIReady() bool {
	return p.kind == promptPhaseWaitingBoth || p.kind == promptPhaseWaitingTUI
}

func (p PromptPhase) wantsMCPReady() bool {
	return p.kind == promptPhaseWaitingBoth || p.kind == promptPhaseWaitingMCP
}

func (p PromptPhase) cancelsOnUserInput() bool {
	return (p.kind == promptPhaseWaitingBoth || p.kind == promptPhaseWaitingMCP || p.kind == promptPhaseWaitingTUI) &&
		p.pending.origin == PromptOriginAutoRegister
}

// CancelPhase tracks signal forwarding, waiter cancellation, and surface recording.
type CancelPhase struct {
	HasSessionName   bool
	SignalForwarded  bool
	CancelledSession bool
	RecordedSurface  bool
}

// NewCancelPhase initializes CancelPhase.
func NewCancelPhase(hasSessionName bool) CancelPhase {
	return CancelPhase{HasSessionName: hasSessionName}
}

func (c CancelPhase) isExiting() bool {
	return c.SignalForwarded || c.CancelledSession
}

type ptyEventKind int

const (
	ptyEventTUIReady ptyEventKind = iota
	ptyEventMCPReady
	ptyEventFallbackExpired
	ptyEventUserInput
	ptyEventExitBanner
	ptyEventSigTerm
	ptyEventSigHup
	ptyEventSigWinch
)

type ptyEvent struct {
	kind           ptyEventKind
	conversationID string
}

type ptyEffectKind int

const (
	ptyEffectStartFallbackTimer ptyEffectKind = iota
	ptyEffectCancelFallbackTimer
	ptyEffectAbortMCPPoller
	ptyEffectInjectPrompt
	ptyEffectTriggerCancel
	ptyEffectForwardSignal
	ptyEffectResizePty
)

type ptyEffect struct {
	kind           ptyEffectKind
	prompt         string
	origin         PromptOrigin
	conversationID string
	signal         syscall.Signal
}

func cancelPromptPhase(p PromptPhase) (PromptPhase, []ptyEffect) {
	switch p.kind {
	case promptPhaseDisabled, promptPhaseDone:
		return p, nil
	case promptPhaseWaitingBoth:
		return PromptPhase{kind: promptPhaseDone}, []ptyEffect{{kind: ptyEffectAbortMCPPoller}}
	case promptPhaseWaitingMCP:
		return PromptPhase{kind: promptPhaseDone}, []ptyEffect{
			{kind: ptyEffectCancelFallbackTimer},
			{kind: ptyEffectAbortMCPPoller},
		}
	case promptPhaseWaitingTUI:
		return PromptPhase{kind: promptPhaseDone}, nil
	default:
		return PromptPhase{kind: promptPhaseDone}, nil
	}
}

func stepCancel(p PromptPhase, c CancelPhase, convID string, fwdSig syscall.Signal) (PromptPhase, CancelPhase, []ptyEffect) {
	nextP, effects := cancelPromptPhase(p)
	if fwdSig != 0 {
		c.SignalForwarded = true
	}
	hasTarget := convID != "" || c.HasSessionName
	if !c.CancelledSession && hasTarget {
		c.CancelledSession = true
		if convID != "" {
			c.RecordedSurface = true
		}
		effects = append(effects, ptyEffect{
			kind:           ptyEffectTriggerCancel,
			conversationID: convID,
		})
	}
	if fwdSig != 0 {
		effects = append(effects, ptyEffect{
			kind:   ptyEffectForwardSignal,
			signal: fwdSig,
		})
	}
	return nextP, c, effects
}

func stepPty(p PromptPhase, c CancelPhase, ev ptyEvent) (PromptPhase, CancelPhase, []ptyEffect) {
	switch ev.kind {
	case ptyEventSigWinch:
		return p, c, []ptyEffect{{kind: ptyEffectResizePty}}
	case ptyEventUserInput:
		if p.cancelsOnUserInput() {
			nextP, effects := cancelPromptPhase(p)
			return nextP, c, effects
		}
		return p, c, nil
	case ptyEventExitBanner:
		return stepCancel(p, c, ev.conversationID, 0)
	case ptyEventSigTerm:
		return stepCancel(p, c, "", syscall.SIGTERM)
	case ptyEventSigHup:
		return stepCancel(p, c, "", syscall.SIGHUP)
	case ptyEventTUIReady:
		if c.isExiting() {
			nextP, effects := cancelPromptPhase(p)
			return nextP, c, effects
		}
		switch p.kind {
		case promptPhaseWaitingBoth:
			return PromptPhase{kind: promptPhaseWaitingMCP, pending: p.pending}, c, []ptyEffect{{kind: ptyEffectStartFallbackTimer}}
		case promptPhaseWaitingTUI:
			return PromptPhase{kind: promptPhaseDone}, c, []ptyEffect{{
				kind:   ptyEffectInjectPrompt,
				prompt: p.pending.prompt,
				origin: p.pending.origin,
			}}
		default:
			return p, c, nil
		}
	case ptyEventMCPReady:
		if c.isExiting() {
			nextP, effects := cancelPromptPhase(p)
			return nextP, c, effects
		}
		switch p.kind {
		case promptPhaseWaitingBoth:
			return PromptPhase{kind: promptPhaseWaitingTUI, pending: p.pending}, c, []ptyEffect{{kind: ptyEffectAbortMCPPoller}}
		case promptPhaseWaitingMCP:
			return PromptPhase{kind: promptPhaseDone}, c, []ptyEffect{
				{kind: ptyEffectCancelFallbackTimer},
				{kind: ptyEffectAbortMCPPoller},
				{kind: ptyEffectInjectPrompt, prompt: p.pending.prompt, origin: p.pending.origin},
			}
		default:
			return p, c, nil
		}
	case ptyEventFallbackExpired:
		if c.isExiting() {
			nextP, effects := cancelPromptPhase(p)
			return nextP, c, effects
		}
		if p.kind == promptPhaseWaitingMCP {
			return PromptPhase{kind: promptPhaseDone}, c, []ptyEffect{
				{kind: ptyEffectCancelFallbackTimer},
				{kind: ptyEffectAbortMCPPoller},
				{kind: ptyEffectInjectPrompt, prompt: p.pending.prompt, origin: p.pending.origin},
			}
		}
		return p, c, nil
	default:
		return p, c, nil
	}
}
