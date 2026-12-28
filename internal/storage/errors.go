// Package storage defines the BrokerStore persistence boundary, typed StorageError
// values, and the pure-core-backed InMemoryStore reference implementation.
package storage

import (
	"errors"
	"fmt"
)

// ErrorKind classifies typed storage failures without string matching.
type ErrorKind string

const (
	ErrKindDomain              ErrorKind = "domain"
	ErrKindSqlite              ErrorKind = "sqlite"
	ErrKindSerialization       ErrorKind = "serialization"
	ErrKindIo                  ErrorKind = "io"
	ErrKindSchemaVersionTooNew ErrorKind = "schema_version_too_new"
	ErrKindUnsupported         ErrorKind = "unsupported"
)

// StorageError is a typed value error returned by BrokerStore implementations.
type StorageError struct {
	Kind             ErrorKind
	Err              error
	Path             string
	FoundVersion     int64
	SupportedVersion int64
	Message          string
}

// Error implements the error interface.
func (e *StorageError) Error() string {
	if e.Message != "" {
		return e.Message
	}
	if e.Err != nil {
		return e.Err.Error()
	}
	return string(e.Kind)
}

// Unwrap returns the wrapped underlying error for errors.Is / errors.As.
func (e *StorageError) Unwrap() error {
	return e.Err
}

// IsStorageErrorKind reports whether err wraps a StorageError with the given ErrorKind.
func IsStorageErrorKind(err error, kind ErrorKind) bool {
	var se *StorageError
	if !errors.As(err, &se) {
		return false
	}
	return se.Kind == kind
}

// NewDomainError wraps a domain or query validation error as ErrKindDomain.
func NewDomainError(err error) *StorageError {
	return &StorageError{
		Kind:    ErrKindDomain,
		Err:     err,
		Message: err.Error(),
	}
}

// NewSqliteError wraps a SQLite driver or SQL execution error as ErrKindSqlite.
func NewSqliteError(err error) *StorageError {
	return &StorageError{
		Kind:    ErrKindSqlite,
		Err:     err,
		Message: fmt.Sprintf("sqlite error: %v", err),
	}
}

// NewSerializationError wraps a JSON serialization/deserialization error as ErrKindSerialization.
func NewSerializationError(err error) *StorageError {
	return &StorageError{
		Kind:    ErrKindSerialization,
		Err:     err,
		Message: fmt.Sprintf("metadata serialization error: %v", err),
	}
}

// NewIoError wraps a filesystem error at path as ErrKindIo.
func NewIoError(path string, err error) *StorageError {
	return &StorageError{
		Kind:    ErrKindIo,
		Err:     err,
		Path:    path,
		Message: fmt.Sprintf("storage I/O error at %s: %v", path, err),
	}
}

// NewSchemaVersionTooNewError constructs a fail-closed schema version mismatch error.
func NewSchemaVersionTooNewError(found, supported int64) *StorageError {
	return &StorageError{
		Kind:             ErrKindSchemaVersionTooNew,
		FoundVersion:     found,
		SupportedVersion: supported,
		Message: fmt.Sprintf(
			"database schema version %d is newer than supported version %d; upgrade agentelegraph before opening this database",
			found,
			supported,
		),
	}
}

// NewUnsupportedError constructs an ErrKindUnsupported error.
func NewUnsupportedError(operation string) *StorageError {
	return &StorageError{
		Kind:    ErrKindUnsupported,
		Message: fmt.Sprintf("unsupported storage operation: %s", operation),
	}
}
