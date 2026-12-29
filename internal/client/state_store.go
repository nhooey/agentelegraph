package client

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// StateRecordSchemaVersion is the current schema version written into SessionCredentialRecord JSON files.
	StateRecordSchemaVersion uint32 = 1

	locksSubdir               = ".locks"
	maxLegacyFallbackStemLen  = 240
	maxSanitizedStemPrefixLen = 128
)

// NonEmptyTrimmed returns the trimmed string and true when non-empty.
func NonEmptyTrimmed(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", false
	}
	return trimmed, true
}

// NonEmptyTrimmedPtr returns the trimmed string and true when ptr is non-nil and non-empty.
func NonEmptyTrimmedPtr(raw *string) (string, bool) {
	if raw == nil {
		return "", false
	}
	return NonEmptyTrimmed(*raw)
}

// ReadNonEmptyEnv reads key from the process environment and trims whitespace.
func ReadNonEmptyEnv(key string) string {
	v, ok := os.LookupEnv(key)
	if !ok {
		return ""
	}
	return strings.TrimSpace(v)
}

// AppStateDir resolves $XDG_STATE_HOME/agentelegraph or $HOME/.local/state/agentelegraph.
func AppStateDir() string {
	return AppStateDirWith(os.LookupEnv)
}

// AppStateDirWith resolves the app state directory using an injectable env lookup.
func AppStateDirWith(lookup func(string) (string, bool)) string {
	if xdg, ok := lookup("XDG_STATE_HOME"); ok {
		if trimmed := strings.TrimSpace(xdg); trimmed != "" {
			return filepath.Join(trimmed, "agentelegraph")
		}
	}
	if home, ok := lookup("HOME"); ok {
		if trimmed := strings.TrimSpace(home); trimmed != "" {
			return filepath.Join(trimmed, ".local", "state", "agentelegraph")
		}
	}
	return ""
}

// AppCacheDir resolves $XDG_CACHE_HOME/agentelegraph or $HOME/.cache/agentelegraph.
func AppCacheDir() string {
	return AppCacheDirWith(os.LookupEnv)
}

// AppCacheDirWith resolves the app cache directory using an injectable env lookup.
func AppCacheDirWith(lookup func(string) (string, bool)) string {
	if xdg, ok := lookup("XDG_CACHE_HOME"); ok {
		if trimmed := strings.TrimSpace(xdg); trimmed != "" {
			return filepath.Join(trimmed, "agentelegraph")
		}
	}
	if home, ok := lookup("HOME"); ok {
		if trimmed := strings.TrimSpace(home); trimmed != "" {
			return filepath.Join(trimmed, ".cache", "agentelegraph")
		}
	}
	return ""
}

// HarnessStateSubdir returns the state subdirectory name under $XDG_STATE_HOME/agentelegraph/ for h.
func HarnessStateSubdir(h harness.Harness) string {
	if adapter, ok := harness.Lookup(h); ok {
		return adapter.StateSubdir
	}
	return string(h)
}

// HarnessStateDir resolves <stateRoot>/<harnessSubdir>.
func HarnessStateDir(stateRoot string, h harness.Harness) string {
	return filepath.Join(stateRoot, HarnessStateSubdir(h))
}

// DefaultHarnessStateDir resolves $XDG_STATE_HOME/agentelegraph/<harnessSubdir>.
func DefaultHarnessStateDir(h harness.Harness) string {
	root := AppStateDir()
	if root == "" {
		return ""
	}
	return HarnessStateDir(root, h)
}

// VendorLookupOrder builds the full-harness lookup priority order, placing preferred first when non-empty.
func VendorLookupOrder(preferred harness.Harness) []harness.Harness {
	all := harness.All()
	order := make([]harness.Harness, 0, len(all))
	if preferred != "" {
		order = append(order, preferred)
	}
	for _, a := range all {
		if a.Harness != preferred {
			order = append(order, a.Harness)
		}
	}
	return order
}

// FNV1a64 computes a deterministic 64-bit FNV-1a hash over parts (separated by 0x00).
func FNV1a64(parts ...[]byte) uint64 {
	const (
		offset64 uint64 = 0xcbf29ce484222325
		prime64  uint64 = 0x100000001b3
	)
	h := offset64
	for idx, part := range parts {
		if idx > 0 {
			h ^= 0
			h *= prime64
		}
		for _, b := range part {
			h ^= uint64(b)
			h *= prime64
		}
	}
	return h
}

// FNV1a128 computes a deterministic 128-bit FNV-1a hash returned as a 32-char lowercase hex string,
// matching Rust's fnv1a_128 over slices separated by 0x00.
func FNV1a128Hex(parts ...[]byte) string {
	// 128-bit FNV-1a offset basis = 0x6c62272e07bb0142_62b821756295c58d
	// 128-bit FNV-1a prime        = 0x0000000001000000_000000000000013b
	hi := uint64(0x6c62272e07bb0142)
	lo := uint64(0x62b821756295c58d)
	mulPrime := func(h, l uint64) (uint64, uint64) {
		// Multiply 128-bit (h, l) by 2^88 + 0x13b mod 2^128.
		// Term 1: (h, l) * 0x13b
		// Split l into 32-bit halves to avoid overflow.
		const pLow uint64 = 0x13b
		l0 := (l & 0xffffffff) * pLow
		l1 := (l>>32)*pLow + (l0 >> 32)
		newLo := (l1 << 32) | (l0 & 0xffffffff)
		carry := l1 >> 32
		newHi := h*pLow + carry
		// Term 2: (h, l) << 88 -> contributes (l << 24) to high 64 bits.
		newHi += l << 24
		return newHi, newLo
	}
	for idx, part := range parts {
		if idx > 0 {
			lo ^= 0
			hi, lo = mulPrime(hi, lo)
		}
		for _, b := range part {
			lo ^= uint64(b)
			hi, lo = mulPrime(hi, lo)
		}
	}
	return fmt.Sprintf("%016x%016x", hi, lo)
}

func isSafeFilenameByte(b byte) bool {
	return (b >= 'a' && b <= 'z') ||
		(b >= 'A' && b <= 'Z') ||
		(b >= '0' && b <= '9') ||
		b == '-' || b == '_' || b == '.'
}

// LegacySanitizeFilenameComponent replaces unsafe characters with '_' without hash disambiguation.
func LegacySanitizeFilenameComponent(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", false
	}
	var b strings.Builder
	b.Grow(len(trimmed))
	for i := 0; i < len(trimmed); i++ {
		ch := trimmed[i]
		if isSafeFilenameByte(ch) {
			b.WriteByte(ch)
		} else {
			b.WriteByte('_')
		}
	}
	out := b.String()
	if out == "." || out == ".." || strings.Trim(out, ".") == "" {
		return "", false
	}
	return out, true
}

// SanitizeFilenameComponent produces a collision-resistant, path-traversal-safe filename stem
// matching Rust's util::xdg::sanitize_filename_component.
func SanitizeFilenameComponent(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", false
	}
	var b strings.Builder
	b.Grow(len(trimmed))
	lossy := false
	for i := 0; i < len(trimmed); i++ {
		ch := trimmed[i]
		if isSafeFilenameByte(ch) {
			b.WriteByte(ch)
		} else {
			b.WriteByte('_')
			lossy = true
		}
	}
	sanitized := b.String()
	if sanitized == "." || sanitized == ".." || strings.Trim(sanitized, ".") == "" {
		lossy = true
		sanitized = "entry"
	}
	if !lossy && len(sanitized) <= maxSanitizedStemPrefixLen {
		return sanitized, true
	}
	prefix := sanitized
	if len(prefix) > maxSanitizedStemPrefixLen {
		prefix = prefix[:maxSanitizedStemPrefixLen]
	}
	digest := FNV1a64([]byte(trimmed))
	return fmt.Sprintf("%s-%016x", prefix, digest), true
}

// EnsureOwnerOnlyDir creates dir (and parents) and enforces 0o700 permissions on dir.
func EnsureOwnerOnlyDir(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	return os.Chmod(dir, 0o700)
}

func randomHex(nBytes int) string {
	buf := make([]byte, nBytes)
	if _, err := rand.Read(buf); err != nil {
		return fmt.Sprintf("%d", time.Now().UnixNano())
	}
	return hex.EncodeToString(buf)
}

// WriteAtomic writes data to path via a sibling temp file and atomic rename.
func WriteAtomic(path string, data []byte) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	tmp := filepath.Join(dir, fmt.Sprintf(".%s.%s.tmp", filepath.Base(path), randomHex(6)))
	if err := os.WriteFile(tmp, data, 0o644); err != nil {
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	return nil
}

// WriteOwnerOnlyAtomic writes data to path with 0o600 permissions inside a 0o700 directory atomically.
func WriteOwnerOnlyAtomic(path string, data []byte) error {
	dir := filepath.Dir(path)
	if err := EnsureOwnerOnlyDir(dir); err != nil {
		return err
	}
	tmp := filepath.Join(dir, fmt.Sprintf(".%s.%s.tmp", filepath.Base(path), randomHex(6)))
	f, err := os.OpenFile(tmp, os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		_ = os.Remove(tmp)
		return err
	}
	if _, err := f.Write(data); err != nil {
		_ = f.Close()
		_ = os.Remove(tmp)
		return err
	}
	if err := f.Close(); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		_ = os.Remove(tmp)
		return err
	}
	return nil
}

// SessionCredentialRecord is the schema-versioned local session credential record shared across harnesses.
type SessionCredentialRecord struct {
	SchemaVersion uint32  `json:"schema_version"`
	SessionID     *string `json:"session_id,omitempty"`
	SessionSecret *string `json:"session_secret,omitempty"`
	Vendor        *string `json:"vendor,omitempty"`
	Mode          *string `json:"mode,omitempty"`
	Workspace     *string `json:"workspace,omitempty"`
	UpdatedAtMs   int64   `json:"updated_at_ms"`
}

// UnmarshalJSON defaults missing schema_version to StateRecordSchemaVersion for legacy JSON compatibility.
func (r *SessionCredentialRecord) UnmarshalJSON(data []byte) error {
	type alias SessionCredentialRecord
	var aux alias
	if err := json.Unmarshal(data, &aux); err != nil {
		return err
	}
	if aux.SchemaVersion == 0 {
		aux.SchemaVersion = StateRecordSchemaVersion
	}
	*r = SessionCredentialRecord(aux)
	return nil
}

// CredentialUpdate is a partial update merged into an existing SessionCredentialRecord.
type CredentialUpdate struct {
	SessionID     string
	SessionSecret string
	Vendor        string
	Mode          string
	Workspace     string
}

// MergeCredentialRecord purely merges update into an optional existing SessionCredentialRecord.
func MergeCredentialRecord(
	existing *SessionCredentialRecord,
	h harness.Harness,
	update CredentialUpdate,
	nowMs int64,
) SessionCredentialRecord {
	pickStr := func(incoming string, prev *string) *string {
		if trimmed, ok := NonEmptyTrimmed(incoming); ok {
			return &trimmed
		}
		if prev != nil {
			cp := *prev
			return &cp
		}
		return nil
	}

	var prevID, prevSecret, prevVendor, prevMode, prevWS *string
	if existing != nil {
		prevID = existing.SessionID
		prevSecret = existing.SessionSecret
		prevVendor = existing.Vendor
		prevMode = existing.Mode
		prevWS = existing.Workspace
	}

	vendor := pickStr(update.Vendor, prevVendor)
	if vendor == nil {
		if adapter, ok := harness.Lookup(h); ok {
			v := adapter.CanonicalVendorLabel
			vendor = &v
		}
	}

	var mode *string
	if trimmed, ok := NonEmptyTrimmed(update.Mode); ok {
		if parsed, err := core.ParseRegisterMode(trimmed); err == nil {
			s := string(parsed)
			mode = &s
		} else {
			mode = &trimmed
		}
	} else if prevMode != nil {
		cp := *prevMode
		mode = &cp
	}

	return SessionCredentialRecord{
		SchemaVersion: StateRecordSchemaVersion,
		SessionID:     pickStr(update.SessionID, prevID),
		SessionSecret: pickStr(update.SessionSecret, prevSecret),
		Vendor:        vendor,
		Mode:          mode,
		Workspace:     pickStr(update.Workspace, prevWS),
		UpdatedAtMs:   nowMs,
	}
}

// EntryPath resolves the canonical sanitized JSON entry path <dir>/<stem>.json for key.
func EntryPath(dir, key string) (string, bool) {
	stem, ok := SanitizeFilenameComponent(key)
	if !ok {
		return "", false
	}
	return filepath.Join(dir, stem+".json"), true
}

// LegacyEntryPath resolves the legacy unsuffixed JSON path <dir>/<legacyStem>.json when different.
func LegacyEntryPath(dir, key string) (string, bool) {
	primary, ok := SanitizeFilenameComponent(key)
	if !ok {
		return "", false
	}
	legacy, ok := LegacySanitizeFilenameComponent(key)
	if !ok || legacy == primary || len(legacy) > maxLegacyFallbackStemLen {
		return "", false
	}
	return filepath.Join(dir, legacy+".json"), true
}

func lockFilePath(dir, stem string) string {
	return filepath.Join(dir, locksSubdir, stem+".lock")
}

type fileLock struct {
	file *os.File
}

func acquireExclusiveLock(dir, stem string) (*fileLock, error) {
	if err := EnsureOwnerOnlyDir(dir); err != nil {
		return nil, err
	}
	locksDir := filepath.Join(dir, locksSubdir)
	if err := EnsureOwnerOnlyDir(locksDir); err != nil {
		return nil, err
	}
	path := lockFilePath(dir, stem)
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		return nil, err
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX); err != nil {
		_ = f.Close()
		return nil, err
	}
	return &fileLock{file: f}, nil
}

func acquireSharedLockIfExists(dir, stem string) *fileLock {
	path := lockFilePath(dir, stem)
	f, err := os.Open(path)
	if err != nil {
		return nil
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_SH); err != nil {
		_ = f.Close()
		return nil
	}
	return &fileLock{file: f}
}

func (l *fileLock) unlock() {
	if l == nil || l.file == nil {
		return
	}
	_ = syscall.Flock(int(l.file.Fd()), syscall.LOCK_UN)
	_ = l.file.Close()
}

func readJSONWithLegacyFallback[T any](dir, stem, key string) (T, bool) {
	var zero T
	primary := filepath.Join(dir, stem+".json")
	if raw, err := os.ReadFile(primary); err == nil {
		var parsed T
		if json.Unmarshal(raw, &parsed) == nil {
			return parsed, true
		}
		return zero, false
	}
	if legacy, ok := LegacyEntryPath(dir, key); ok {
		if raw, err := os.ReadFile(legacy); err == nil {
			var parsed T
			if json.Unmarshal(raw, &parsed) == nil {
				return parsed, true
			}
		}
	}
	return zero, false
}

// ReadLockedJSON reads a JSON state entry for key under dir with a shared advisory lock
// and legacy unsuffixed filename fallback.
func ReadLockedJSON[T any](dir, key string) (T, bool) {
	var zero T
	stem, ok := SanitizeFilenameComponent(key)
	if !ok {
		return zero, false
	}
	lock := acquireSharedLockIfExists(dir, stem)
	defer lock.unlock()
	return readJSONWithLegacyFallback[T](dir, stem, key)
}

// WriteLockedJSON atomically writes value as pretty JSON (0o600 in 0o700 dir) under an exclusive lock.
func WriteLockedJSON[T any](dir, key string, value T) (string, error) {
	stem, ok := SanitizeFilenameComponent(key)
	if !ok {
		return "", nil
	}
	lock, err := acquireExclusiveLock(dir, stem)
	if err != nil {
		return "", err
	}
	defer lock.unlock()

	payload, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return "", err
	}
	path := filepath.Join(dir, stem+".json")
	if err := WriteOwnerOnlyAtomic(path, payload); err != nil {
		return "", err
	}
	return path, nil
}

// UpdateLockedJSON performs an exclusively locked read-modify-write transaction on <dir>/<stem>.json.
func UpdateLockedJSON[T any](dir, key string, mutate func(existing *T) *T) (*T, error) {
	stem, ok := SanitizeFilenameComponent(key)
	if !ok {
		return nil, nil
	}
	lock, err := acquireExclusiveLock(dir, stem)
	if err != nil {
		return nil, err
	}
	defer lock.unlock()

	var existingPtr *T
	if existing, found := readJSONWithLegacyFallback[T](dir, stem, key); found {
		existingPtr = &existing
	}
	updated := mutate(existingPtr)
	if updated == nil {
		return nil, nil
	}
	payload, err := json.MarshalIndent(updated, "", "  ")
	if err != nil {
		return nil, err
	}
	path := filepath.Join(dir, stem+".json")
	if err := WriteOwnerOnlyAtomic(path, payload); err != nil {
		return nil, err
	}
	return updated, nil
}

// ScannedJSONEntry pairs a scanned JSON file path, mtime, and decoded value.
type ScannedJSONEntry[T any] struct {
	Path  string
	Mtime time.Time
	Value T
}

// ScanLockedJSONDir scans dir/*.json and returns all successfully decoded entries.
func ScanLockedJSONDir[T any](dir string) []ScannedJSONEntry[T] {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil
	}
	results := make([]ScannedJSONEntry[T], 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		path := filepath.Join(dir, entry.Name())
		stem := strings.TrimSuffix(entry.Name(), ".json")
		lock := acquireSharedLockIfExists(dir, stem)
		raw, readErr := os.ReadFile(path)
		lock.unlock()
		if readErr != nil {
			continue
		}
		var parsed T
		if json.Unmarshal(raw, &parsed) != nil {
			continue
		}
		var mtime time.Time
		if info, statErr := entry.Info(); statErr == nil {
			mtime = info.ModTime()
		}
		results = append(results, ScannedJSONEntry[T]{
			Path:  path,
			Mtime: mtime,
			Value: parsed,
		})
	}
	return results
}

// LoadCredentialInDir loads a SessionCredentialRecord for key from dir.
func LoadCredentialInDir(dir, key string) (*SessionCredentialRecord, bool) {
	rec, ok := ReadLockedJSON[SessionCredentialRecord](dir, key)
	if !ok {
		return nil, false
	}
	return &rec, true
}

// LoadCredential loads a SessionCredentialRecord for key under <stateRoot>/<harnessSubdir>.
func LoadCredential(stateRoot string, h harness.Harness, key string) (*SessionCredentialRecord, bool) {
	return LoadCredentialInDir(HarnessStateDir(stateRoot, h), key)
}

// SaveCredentialInDir atomically merges update into <dir>/<key>.json with 0o600 permissions.
func SaveCredentialInDir(
	dir string,
	h harness.Harness,
	key string,
	update CredentialUpdate,
	nowMs int64,
) (*SessionCredentialRecord, error) {
	return UpdateLockedJSON(dir, key, func(existing *SessionCredentialRecord) *SessionCredentialRecord {
		merged := MergeCredentialRecord(existing, h, update, nowMs)
		return &merged
	})
}

// SaveCredential atomically merges update into <stateRoot>/<harnessSubdir>/<key>.json.
func SaveCredential(
	stateRoot string,
	h harness.Harness,
	key string,
	update CredentialUpdate,
	nowMs int64,
) (*SessionCredentialRecord, error) {
	return SaveCredentialInDir(HarnessStateDir(stateRoot, h), h, key, update, nowMs)
}

func effectiveTimestampMs(rec SessionCredentialRecord, mtime time.Time) int64 {
	if rec.UpdatedAtMs > 0 {
		return rec.UpdatedAtMs
	}
	if !mtime.IsZero() {
		return mtime.UnixMilli()
	}
	return 0
}

// FindCredentialInDirBySessionID scans dir for the most recently updated SessionCredentialRecord
// matching sessionID with a non-empty session_secret.
func FindCredentialInDirBySessionID(dir string, h harness.Harness, sessionID string) (*SessionCredentialRecord, bool) {
	target, ok := NonEmptyTrimmed(sessionID)
	if !ok {
		return nil, false
	}
	var best *SessionCredentialRecord
	var bestTS int64
	for _, entry := range ScanLockedJSONDir[SessionCredentialRecord](dir) {
		rec := entry.Value
		recID, hasID := NonEmptyTrimmedPtr(rec.SessionID)
		_, hasSecret := NonEmptyTrimmedPtr(rec.SessionSecret)
		if !hasID || !hasSecret || recID != target {
			continue
		}
		if rec.Vendor == nil {
			if adapter, found := harness.Lookup(h); found {
				v := adapter.CanonicalVendorLabel
				rec.Vendor = &v
			}
		}
		ts := effectiveTimestampMs(rec, entry.Mtime)
		if best == nil || ts >= bestTS {
			cp := rec
			best = &cp
			bestTS = ts
		}
	}
	return best, best != nil
}

// HarnessDir pairs a Harness with its state directory path.
type HarnessDir struct {
	Harness harness.Harness
	Dir     string
}

// FindCredentialAcrossDirsBySessionID resolves a credential matching sessionID across explicit directories in order.
func FindCredentialAcrossDirsBySessionID(dirs []HarnessDir, sessionID string) (*SessionCredentialRecord, bool) {
	target, ok := NonEmptyTrimmed(sessionID)
	if !ok {
		return nil, false
	}
	for _, hd := range dirs {
		if rec, found := FindCredentialInDirBySessionID(hd.Dir, hd.Harness, target); found {
			return rec, true
		}
	}
	return nil, false
}

// FindCredentialBySessionID resolves a credential matching sessionID across harness state subdirs under stateRoot.
func FindCredentialBySessionID(stateRoot, sessionID string, vendorPriority []harness.Harness) (*SessionCredentialRecord, bool) {
	target, ok := NonEmptyTrimmed(sessionID)
	if !ok {
		return nil, false
	}
	order := vendorPriority
	if len(order) == 0 {
		order = VendorLookupOrder("")
	}
	dirs := make([]HarnessDir, 0, len(order))
	for _, h := range order {
		dirs = append(dirs, HarnessDir{
			Harness: h,
			Dir:     HarnessStateDir(stateRoot, h),
		})
	}
	return FindCredentialAcrossDirsBySessionID(dirs, target)
}

// ErrInvalidSurfacePath is unused placeholder avoided; ensure errors import is used cleanly.
var _ = errors.Is
