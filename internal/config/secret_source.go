// Package config provides layered YAML configuration loading over embedded shipped
// defaults and Go coexistence overlays, strict Draft 2020-12 JSON Schema validation,
// legacy key bridging, semantic invariant validation, and non-inline SecretSource resolution.
package config

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/core"
)

// SecretSourceKind distinguishes environment-variable and file-path secret sources.
type SecretSourceKind string

const (
	SecretSourceEnv  SecretSourceKind = "env"
	SecretSourceFile SecretSourceKind = "file"
)

// SecretSource is a validated non-inline secret source referencing either an environment
// variable or a filesystem path (supporting leading "~/" expansion).
// Inline plaintext secrets are intentionally unrepresentable by this type.
type SecretSource struct {
	kind     SecretSourceKind
	envVar   string
	filePath string
}

// SecretSourceValidationCode classifies SecretSource validation failures.
type SecretSourceValidationCode string

const (
	SecretErrMissing           SecretSourceValidationCode = "missing"
	SecretErrConflicting       SecretSourceValidationCode = "conflicting"
	SecretErrEmptyEnvVar       SecretSourceValidationCode = "empty_env_var"
	SecretErrNulInEnvVar       SecretSourceValidationCode = "nul_in_env_var"
	SecretErrInvalidEnvVarName SecretSourceValidationCode = "invalid_env_var_name"
	SecretErrEmptyFilePath     SecretSourceValidationCode = "empty_file_path"
	SecretErrNulInFilePath     SecretSourceValidationCode = "nul_in_file_path"
)

// SecretSourceValidationError is returned when constructing a SecretSource fails validation.
type SecretSourceValidationError struct {
	Code    SecretSourceValidationCode
	Value   string
	Message string
}

func (e *SecretSourceValidationError) Error() string {
	return e.Message
}

// ParseEnvSecretSource validates and constructs an environment-variable SecretSource.
func ParseEnvSecretSource(raw string) (SecretSource, error) {
	if strings.ContainsRune(raw, 0) {
		return SecretSource{}, &SecretSourceValidationError{
			Code:    SecretErrNulInEnvVar,
			Value:   strings.ReplaceAll(raw, "\x00", `\0`),
			Message: "environment variable name must not contain NUL bytes",
		}
	}
	if strings.TrimSpace(raw) == "" {
		return SecretSource{}, &SecretSourceValidationError{
			Code:    SecretErrEmptyEnvVar,
			Value:   raw,
			Message: "environment variable name must not be empty",
		}
	}
	for _, r := range raw {
		if unicode.IsSpace(r) || unicode.IsControl(r) || r == '=' {
			return SecretSource{}, &SecretSourceValidationError{
				Code:    SecretErrInvalidEnvVarName,
				Value:   raw,
				Message: "environment variable name must not contain whitespace, control characters, or `=`",
			}
		}
	}
	return SecretSource{kind: SecretSourceEnv, envVar: raw}, nil
}

// ParseFileSecretSource validates and constructs a file-path SecretSource.
func ParseFileSecretSource(path string) (SecretSource, error) {
	if strings.ContainsRune(path, 0) {
		return SecretSource{}, &SecretSourceValidationError{
			Code:    SecretErrNulInFilePath,
			Value:   strings.ReplaceAll(path, "\x00", `\0`),
			Message: "secret file path must not contain NUL bytes",
		}
	}
	if strings.TrimSpace(path) == "" {
		return SecretSource{}, &SecretSourceValidationError{
			Code:    SecretErrEmptyFilePath,
			Value:   path,
			Message: "secret file path must not be empty",
		}
	}
	return SecretSource{kind: SecretSourceFile, filePath: path}, nil
}

// SecretSourceFromOptionalPair validates an optional mutually exclusive (envVar, filePath) pair.
func SecretSourceFromOptionalPair(envVar, filePath *string) (*SecretSource, error) {
	switch {
	case envVar == nil && filePath == nil:
		return nil, nil
	case envVar != nil && filePath != nil:
		return nil, &SecretSourceValidationError{
			Code:    SecretErrConflicting,
			Message: "conflicting secret sources; must specify only one of env var or file path",
		}
	case envVar != nil:
		src, err := ParseEnvSecretSource(*envVar)
		if err != nil {
			return nil, err
		}
		return &src, nil
	default:
		src, err := ParseFileSecretSource(*filePath)
		if err != nil {
			return nil, err
		}
		return &src, nil
	}
}

// SecretSourceFromRequiredPair validates a required mutually exclusive (envVar, filePath) pair.
func SecretSourceFromRequiredPair(envVar, filePath *string) (SecretSource, error) {
	src, err := SecretSourceFromOptionalPair(envVar, filePath)
	if err != nil {
		return SecretSource{}, err
	}
	if src == nil {
		return SecretSource{}, &SecretSourceValidationError{
			Code:    SecretErrMissing,
			Message: "missing secret source; must specify exactly one of env var or file path",
		}
	}
	return *src, nil
}

// Kind returns SecretSourceEnv or SecretSourceFile.
func (s SecretSource) Kind() SecretSourceKind { return s.kind }

// EnvVar returns the environment variable name if Kind == SecretSourceEnv.
func (s SecretSource) EnvVar() (string, bool) {
	if s.kind != SecretSourceEnv {
		return "", false
	}
	return s.envVar, true
}

// FilePath returns the file path if Kind == SecretSourceFile.
func (s SecretSource) FilePath() (string, bool) {
	if s.kind != SecretSourceFile {
		return "", false
	}
	return s.filePath, true
}

// SecretResolveErrorCode classifies runtime SecretSource resolution errors.
type SecretResolveErrorCode string

const (
	SecretResolveMissingEnvVar SecretResolveErrorCode = "missing_env_var"
	SecretResolveFileIO        SecretResolveErrorCode = "file_io"
	SecretResolveInvalidSecret SecretResolveErrorCode = "invalid_secret"
)

// SecretResolveError is returned when reading or parsing a SecretSource fails.
// Error messages never include raw secret values.
type SecretResolveError struct {
	Code       SecretResolveErrorCode
	EnvVar     string
	Path       string
	SourceDesc string
	Cause      error
}

func (e *SecretResolveError) Error() string {
	switch e.Code {
	case SecretResolveMissingEnvVar:
		return fmt.Sprintf("missing environment variable %q", e.EnvVar)
	case SecretResolveFileIO:
		return fmt.Sprintf("failed to read secret file %s: %v", e.Path, e.Cause)
	case SecretResolveInvalidSecret:
		return fmt.Sprintf("invalid secret from %s: %v", e.SourceDesc, e.Cause)
	default:
		return fmt.Sprintf("secret resolution error: %v", e.Cause)
	}
}

func (e *SecretResolveError) Unwrap() error {
	return e.Cause
}

// HasSecretResolveCode reports whether err wraps a SecretResolveError with code.
func HasSecretResolveCode(err error, code SecretResolveErrorCode) bool {
	var sre *SecretResolveError
	if !errors.As(err, &sre) {
		return false
	}
	return sre.Code == code
}

// ExpandTildePath expands a leading "~" or "~/" against homeDir when homeDir is non-empty.
func ExpandTildePath(path, homeDir string) string {
	if homeDir == "" {
		return path
	}
	if path == "~" {
		return homeDir
	}
	if rest, ok := strings.CutPrefix(path, "~/"); ok {
		return filepath.Join(homeDir, rest)
	}
	return path
}

// ResolveWith resolves this SecretSource into a redacted core.SessionSecret using injectable
// environment and file readers (never logging or exposing raw secret bytes on error).
func (s SecretSource) ResolveWith(
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (core.SessionSecret, error) {
	switch s.kind {
	case SecretSourceEnv:
		raw, ok := readEnv(s.envVar)
		if !ok {
			return core.SessionSecret{}, &SecretResolveError{
				Code:   SecretResolveMissingEnvVar,
				EnvVar: s.envVar,
			}
		}
		secret, err := core.ParseSessionSecret(strings.TrimSpace(raw))
		if err != nil {
			return core.SessionSecret{}, &SecretResolveError{
				Code:       SecretResolveInvalidSecret,
				SourceDesc: fmt.Sprintf("env var %q", s.envVar),
				Cause:      err,
			}
		}
		return secret, nil

	case SecretSourceFile:
		resolvedPath := ExpandTildePath(s.filePath, homeDir)
		raw, err := readFile(resolvedPath)
		if err != nil {
			return core.SessionSecret{}, &SecretResolveError{
				Code:  SecretResolveFileIO,
				Path:  resolvedPath,
				Cause: err,
			}
		}
		secret, err := core.ParseSessionSecret(strings.TrimSpace(raw))
		if err != nil {
			return core.SessionSecret{}, &SecretResolveError{
				Code:       SecretResolveInvalidSecret,
				SourceDesc: fmt.Sprintf("secret file %s", resolvedPath),
				Cause:      err,
			}
		}
		return secret, nil

	default:
		return core.SessionSecret{}, &SecretResolveError{
			Code:  SecretResolveInvalidSecret,
			Cause: fmt.Errorf("uninitialized secret source"),
		}
	}
}

// Resolve resolves this SecretSource from the live process environment and filesystem.
func (s SecretSource) Resolve(homeDir string) (core.SessionSecret, error) {
	return s.ResolveWith(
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
