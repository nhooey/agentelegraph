package broker

import (
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
)

// ResolvedStaticIdentity holds a startup-resolved permanent bot identity.
// Secrets are stored as core.SessionSecret (redacted in String/GoString).
type ResolvedStaticIdentity struct {
	Secret        core.SessionSecret
	SecretEnv     *string
	AllowTakeover bool
	Description   *string
	Roles         map[string]struct{}
	Wake          *ResolvedWakeConfig
}

// Policy projects this resolved identity into the pure registration policy enforced by core.
func (id ResolvedStaticIdentity) Policy() core.StaticIdentityPolicy {
	return core.StaticIdentityPolicy{
		Secret:        id.Secret,
		AllowTakeover: id.AllowTakeover,
		DormantSeed:   false,
	}
}

// DormantSeedPolicy projects this resolved identity into a cold-start dormant-seed policy
// (epoch 0) used when a direct send wakes an unregistered identity configured with wake_command.
func (id ResolvedStaticIdentity) DormantSeedPolicy() core.StaticIdentityPolicy {
	return core.StaticIdentityPolicy{
		Secret:        id.Secret,
		AllowTakeover: id.AllowTakeover,
		DormantSeed:   true,
	}
}

// StaticIdentityErrorCode classifies startup static identity resolution errors.
type StaticIdentityErrorCode string

const (
	StaticIdentityErrInvalidSessionID    StaticIdentityErrorCode = "invalid_session_id"
	StaticIdentityErrInvalidSecretSource StaticIdentityErrorCode = "invalid_secret_source"
	StaticIdentityErrMissingEnvVar       StaticIdentityErrorCode = "missing_env_var"
	StaticIdentityErrSecretFileIO        StaticIdentityErrorCode = "secret_file_io"
	StaticIdentityErrInvalidSecret       StaticIdentityErrorCode = "invalid_secret"
	StaticIdentityErrInvalidRole         StaticIdentityErrorCode = "invalid_role"
	StaticIdentityErrInvalidWakeConfig   StaticIdentityErrorCode = "invalid_wake_config"
)

// StaticIdentityResolutionError is a typed startup error returned when resolving sessions.identities.
// Error messages never include raw secret values.
type StaticIdentityResolutionError struct {
	Code       StaticIdentityErrorCode
	SessionID  string
	EnvVar     string
	Path       string
	Role       string
	SourceDesc string
	Reason     string
	Cause      error
}

func (e *StaticIdentityResolutionError) Error() string {
	switch e.Code {
	case StaticIdentityErrInvalidSessionID:
		return fmt.Sprintf("static identity %q has invalid session_id: %s", e.SessionID, e.Reason)
	case StaticIdentityErrInvalidSecretSource:
		return fmt.Sprintf("static identity %q must specify exactly one of `secret_env` or `secret_file`", e.SessionID)
	case StaticIdentityErrMissingEnvVar:
		return fmt.Sprintf("static identity %q references missing environment variable %q", e.SessionID, e.EnvVar)
	case StaticIdentityErrSecretFileIO:
		return fmt.Sprintf("static identity %q failed to read secret file %s: %v", e.SessionID, e.Path, e.Cause)
	case StaticIdentityErrInvalidSecret:
		return fmt.Sprintf("static identity %q resolved an invalid secret from %s: %v", e.SessionID, e.SourceDesc, e.Cause)
	case StaticIdentityErrInvalidRole:
		return fmt.Sprintf("static identity %q has invalid role %q: %s", e.SessionID, e.Role, e.Reason)
	case StaticIdentityErrInvalidWakeConfig:
		return fmt.Sprintf("static identity %q has invalid wake configuration: %s", e.SessionID, e.Reason)
	default:
		return fmt.Sprintf("static identity %q resolution failed: %s", e.SessionID, e.Reason)
	}
}

func (e *StaticIdentityResolutionError) Unwrap() error {
	return e.Cause
}

// HasStaticIdentityErrorCode reports whether err wraps a StaticIdentityResolutionError with code.
func HasStaticIdentityErrorCode(err error, code StaticIdentityErrorCode) bool {
	var sie *StaticIdentityResolutionError
	if !errors.As(err, &sie) {
		return false
	}
	return sie.Code == code
}

// ResolveStaticIdentitiesWith resolves configured sessions.identities using injectable
// environment and file readers so unit tests run without mutating process state.
func ResolveStaticIdentitiesWith(
	configured map[string]config.StaticIdentityConfig,
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (map[core.SessionId]ResolvedStaticIdentity, error) {
	resolved := make(map[core.SessionId]ResolvedStaticIdentity, len(configured))
	for rawID, entry := range configured {
		sessionID, err := parseIdentityKey(rawID)
		if err != nil {
			return nil, err
		}
		secret, err := resolveEntrySecret(rawID, entry, homeDir, readEnv, readFile)
		if err != nil {
			return nil, err
		}
		description := core.NormalizeOptionalText(entry.Description)
		roles := make(map[string]struct{}, len(entry.Roles))
		for _, role := range entry.Roles {
			if err := core.ValidateRoleName(role); err != nil {
				return nil, &StaticIdentityResolutionError{
					Code:      StaticIdentityErrInvalidRole,
					SessionID: rawID,
					Role:      role,
					Reason:    err.Error(),
					Cause:     err,
				}
			}
			roles[role] = struct{}{}
		}
		wakeCfg, err := resolveEntryWake(rawID, entry, homeDir)
		if err != nil {
			return nil, err
		}
		resolved[sessionID] = ResolvedStaticIdentity{
			Secret:        secret,
			SecretEnv:     cloneStrPtr(entry.SecretEnv),
			AllowTakeover: entry.EffectiveAllowTakeover(),
			Description:   description,
			Roles:         roles,
			Wake:          wakeCfg,
		}
	}
	return resolved, nil
}

// ResolveStaticIdentities resolves configured sessions.identities from the live process
// environment and filesystem at broker startup.
func ResolveStaticIdentities(
	configured map[string]config.StaticIdentityConfig,
	homeDir string,
) (map[core.SessionId]ResolvedStaticIdentity, error) {
	return ResolveStaticIdentitiesWith(
		configured,
		homeDir,
		os.LookupEnv,
		func(path string) (string, error) {
			data, err := os.ReadFile(path)
			if err != nil {
				return "", err
			}
			return string(data), nil
		},
	)
}

func parseIdentityKey(rawID string) (core.SessionId, error) {
	parsed, err := core.ParseSessionId(rawID)
	if err != nil {
		return core.SessionId{}, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidSessionID,
			SessionID: rawID,
			Reason:    err.Error(),
			Cause:     err,
		}
	}
	if parsed.String() != rawID {
		return core.SessionId{}, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidSessionID,
			SessionID: rawID,
			Reason:    "session_id key must not have leading or trailing whitespace",
		}
	}
	if parsed.String() == core.BrokerSystemSessionID {
		return core.SessionId{}, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidSessionID,
			SessionID: rawID,
			Reason:    fmt.Sprintf("session ID %q is reserved for broker system notifications", core.BrokerSystemSessionID),
		}
	}
	return parsed, nil
}

func resolveEntrySecret(
	rawID string,
	entry config.StaticIdentityConfig,
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (core.SessionSecret, error) {
	src, err := entry.SecretSource()
	if err != nil {
		return core.SessionSecret{}, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidSecretSource,
			SessionID: rawID,
			Cause:     err,
		}
	}
	secret, err := src.ResolveWith(homeDir, readEnv, readFile)
	if err != nil {
		var sre *config.SecretResolveError
		if errors.As(err, &sre) {
			switch sre.Code {
			case config.SecretResolveMissingEnvVar:
				return core.SessionSecret{}, &StaticIdentityResolutionError{
					Code:      StaticIdentityErrMissingEnvVar,
					SessionID: rawID,
					EnvVar:    sre.EnvVar,
					Cause:     err,
				}
			case config.SecretResolveFileIO:
				return core.SessionSecret{}, &StaticIdentityResolutionError{
					Code:      StaticIdentityErrSecretFileIO,
					SessionID: rawID,
					Path:      sre.Path,
					Cause:     sre.Cause,
				}
			case config.SecretResolveInvalidSecret:
				return core.SessionSecret{}, &StaticIdentityResolutionError{
					Code:       StaticIdentityErrInvalidSecret,
					SessionID:  rawID,
					SourceDesc: sre.SourceDesc,
					Cause:      sre.Cause,
				}
			}
		}
		return core.SessionSecret{}, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidSecret,
			SessionID: rawID,
			Cause:     err,
		}
	}
	return secret, nil
}

func resolveEntryWake(rawID string, entry config.StaticIdentityConfig, homeDir string) (*ResolvedWakeConfig, error) {
	cooldown := entry.EffectiveWakeCooldownSeconds()
	timeout := entry.EffectiveWakeTimeoutSeconds()

	if cooldown > config.MaxWakeCooldownSeconds {
		return nil, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidWakeConfig,
			SessionID: rawID,
			Reason:    fmt.Sprintf("wake_cooldown_seconds: must be <= %d", config.MaxWakeCooldownSeconds),
		}
	}
	if timeout == 0 || timeout > config.MaxWakeTimeoutSeconds {
		return nil, &StaticIdentityResolutionError{
			Code:      StaticIdentityErrInvalidWakeConfig,
			SessionID: rawID,
			Reason:    fmt.Sprintf("wake_timeout_seconds: must be in 1..=%d", config.MaxWakeTimeoutSeconds),
		}
	}
	if entry.WakeWorkingDir != nil {
		wd := *entry.WakeWorkingDir
		if strings.ContainsRune(wd, 0) {
			return nil, &StaticIdentityResolutionError{
				Code:      StaticIdentityErrInvalidWakeConfig,
				SessionID: rawID,
				Reason:    "wake_working_dir: must not contain NUL bytes",
			}
		}
		if strings.TrimSpace(wd) == "" {
			return nil, &StaticIdentityResolutionError{
				Code:      StaticIdentityErrInvalidWakeConfig,
				SessionID: rawID,
				Reason:    "wake_working_dir: must not be empty",
			}
		}
	}
	if len(entry.WakeCommand) == 0 {
		return nil, nil
	}
	for i, arg := range entry.WakeCommand {
		if strings.ContainsRune(arg, 0) {
			return nil, &StaticIdentityResolutionError{
				Code:      StaticIdentityErrInvalidWakeConfig,
				SessionID: rawID,
				Reason:    fmt.Sprintf("wake_command[%d]: must not contain NUL bytes", i),
			}
		}
		if i == 0 && strings.TrimSpace(arg) == "" {
			return nil, &StaticIdentityResolutionError{
				Code:      StaticIdentityErrInvalidWakeConfig,
				SessionID: rawID,
				Reason:    "wake_command[0]: program name must not be empty",
			}
		}
	}

	cmdCopy := make([]string, len(entry.WakeCommand))
	copy(cmdCopy, entry.WakeCommand)

	var workingDir *string
	if entry.WakeWorkingDir != nil {
		expanded := config.ExpandTildePath(strings.TrimSpace(*entry.WakeWorkingDir), homeDir)
		workingDir = &expanded
	}

	return &ResolvedWakeConfig{
		Command:         cmdCopy,
		CooldownSeconds: cooldown,
		TimeoutSeconds:  timeout,
		WorkingDir:      workingDir,
	}, nil
}
