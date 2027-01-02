package broker

import (
	"errors"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// ErrorKind classifies typed broker operation failures.
type ErrorKind string

const (
	ErrKindDomain               ErrorKind = "domain"
	ErrKindQuery                ErrorKind = "query"
	ErrKindStorage              ErrorKind = "storage"
	ErrKindInvalidTimeout       ErrorKind = "invalid_timeout"
	ErrKindUnknownTargetSession ErrorKind = "unknown_target_session"
	ErrKindInvalidSendTarget    ErrorKind = "invalid_send_target"
	ErrKindRecipientCountGuard  ErrorKind = "recipient_count_guard"
	ErrKindInvalidWaitReply     ErrorKind = "invalid_wait_reply"
	ErrKindFederationDisabled   ErrorKind = "federation_disabled"
	ErrKindSessionNotBound      ErrorKind = "session_not_bound"
	ErrKindForbiddenBodyScope   ErrorKind = "forbidden_message_body_scope"
)

// BrokerError is a typed value error returned by BrokerService operations.
type BrokerError struct {
	Kind           ErrorKind
	Err            error
	Message        string
	TimeoutValue   int64
	Target         core.SessionId
	ActiveSessions []core.SessionId
	SessionID      core.SessionId
	MatchedCount   int
	MinRecipients  int
	MaxRecipients  int
}

// Error implements the error interface.
func (e *BrokerError) Error() string {
	if e.Message != "" {
		return e.Message
	}
	if e.Err != nil {
		return e.Err.Error()
	}
	return string(e.Kind)
}

// Unwrap returns the underlying error for errors.Is / errors.As.
func (e *BrokerError) Unwrap() error {
	return e.Err
}

// HasBrokerErrorKind reports whether err wraps a BrokerError with kind.
func HasBrokerErrorKind(err error, kind ErrorKind) bool {
	var be *BrokerError
	if !errors.As(err, &be) {
		return false
	}
	return be.Kind == kind
}

func wrapError(err error) error {
	if err == nil {
		return nil
	}
	var be *BrokerError
	if errors.As(err, &be) {
		return err
	}
	var qe *query.QueryError
	if errors.As(err, &qe) {
		return &BrokerError{Kind: ErrKindQuery, Err: err, Message: err.Error()}
	}
	var de *core.DomainError
	if errors.As(err, &de) {
		return &BrokerError{Kind: ErrKindDomain, Err: err, Message: err.Error()}
	}
	var se *storage.StorageError
	if errors.As(err, &se) {
		if se.Kind == storage.ErrKindDomain && se.Err != nil {
			if errors.As(se.Err, &de) {
				return &BrokerError{Kind: ErrKindDomain, Err: se.Err, Message: se.Err.Error()}
			}
			if errors.As(se.Err, &qe) {
				return &BrokerError{Kind: ErrKindQuery, Err: se.Err, Message: se.Err.Error()}
			}
		}
		return &BrokerError{Kind: ErrKindStorage, Err: err, Message: err.Error()}
	}
	return &BrokerError{Kind: ErrKindStorage, Err: err, Message: err.Error()}
}

func newInvalidTimeoutError(val int64) *BrokerError {
	return &BrokerError{
		Kind:         ErrKindInvalidTimeout,
		TimeoutValue: val,
		Message:      fmt.Sprintf("invalid timeout_seconds (%d): must be -1 or >= 0", val),
	}
}

func newUnknownTargetError(target core.SessionId, active []core.SessionId) *BrokerError {
	var msg string
	if len(active) == 0 {
		msg = fmt.Sprintf("target session %q is not registered; no active sessions are registered", target)
	} else {
		quoted := make([]string, len(active))
		for i, id := range active {
			quoted[i] = fmt.Sprintf("%q", id.String())
		}
		msg = fmt.Sprintf("target session %q is not registered; active sessions: %s", target, strings.Join(quoted, ", "))
	}
	cp := make([]core.SessionId, len(active))
	copy(cp, active)
	return &BrokerError{
		Kind:           ErrKindUnknownTargetSession,
		Target:         target,
		ActiveSessions: cp,
		Message:        msg,
	}
}

func newSessionNotBoundError() *BrokerError {
	return &BrokerError{
		Kind:    ErrKindSessionNotBound,
		Message: "session is not bound; call register first or supply session_id and session_secret",
	}
}

func newUnauthorizedSessionError(sessionID core.SessionId) *BrokerError {
	de := &core.DomainError{
		Code:      core.ErrCodeUnauthorizedSession,
		SessionID: sessionID,
		Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", sessionID),
	}
	return &BrokerError{
		Kind:      ErrKindDomain,
		Err:       de,
		SessionID: sessionID,
		Message:   de.Error(),
	}
}

func newForbiddenBodyScopeError(sessionID core.SessionId, cause error) *BrokerError {
	return &BrokerError{
		Kind:      ErrKindForbiddenBodyScope,
		Err:       cause,
		SessionID: sessionID,
		Message:   fmt.Sprintf("forbidden message body scope for session %q: caller must be included in from_session or to_session when include_body is true", sessionID),
	}
}
