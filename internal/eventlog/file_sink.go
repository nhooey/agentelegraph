package eventlog

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

const (
	// FileDirPerm is the restrictive permission mode applied to newly created parent directories.
	FileDirPerm os.FileMode = 0o700

	// FileLogPerm is the restrictive permission mode enforced on active and rotated NDJSON log files.
	FileLogPerm os.FileMode = 0o600

	// DefaultFileMaxSizeMB is the default maximum size in MiB before rotating the active log file.
	DefaultFileMaxSizeMB uint64 = 64

	bytesPerMiB int64 = 1024 * 1024
)

// FileSinkOptions configures the rotating 0o600 NDJSON file sink.
type FileSinkOptions struct {
	// Path is the target NDJSON file path (leading "~/" expands via os.UserHomeDir).
	Path string
	// MaxSizeMB is the maximum file size in MiB before rotation (defaults to 64 when both MaxSizeMB and MaxSizeBytes are 0).
	MaxSizeMB uint64
	// MaxSizeBytes overrides MaxSizeMB when > 0.
	MaxSizeBytes int64
	// MaxBackups is the maximum number of rotated backup files to retain (0 retains no backups).
	MaxBackups int
	// MaxAgeDays is the maximum age in days to retain rotated backups (0 disables age pruning).
	MaxAgeDays int
	// MaxAge overrides MaxAgeDays when > 0.
	MaxAge time.Duration
	// SyncWrite fsyncs the log file after each write (used for sync_file durability).
	SyncWrite bool
	// Now provides the current time for rotation timestamps and age-based pruning (nil defaults to time.Now).
	Now func() time.Time
}

// FileSink writes CloudEvents 1.0 NDJSON lines to a rotating 0o600 file,
// creating missing parent directories with 0o700 and tightening looser existing files to 0o600.
type FileSink struct {
	mu           sync.Mutex
	path         string
	maxSizeBytes int64
	maxBackups   int
	maxAge       time.Duration
	syncWrite    bool
	now          func() time.Time
	file         *os.File
	size         int64
	closed       bool
	rotationSeq  uint64
}

// NewFileSink opens or creates the NDJSON log file at opts.Path with 0o700 parent directories
// and 0o600 file permissions.
func NewFileSink(opts FileSinkOptions) (*FileSink, error) {
	resolvedPath, err := expandHomePath(opts.Path)
	if err != nil {
		return nil, err
	}
	if strings.TrimSpace(resolvedPath) == "" {
		return nil, errors.New("eventlog file sink path must be non-empty")
	}

	maxSizeBytes := opts.MaxSizeBytes
	if maxSizeBytes <= 0 {
		maxMB := opts.MaxSizeMB
		if maxMB == 0 {
			maxMB = DefaultFileMaxSizeMB
		}
		maxSizeBytes = int64(maxMB) * bytesPerMiB
	}

	maxBackups := max(opts.MaxBackups, 0)

	maxAge := opts.MaxAge
	if maxAge <= 0 && opts.MaxAgeDays > 0 {
		maxAge = time.Duration(opts.MaxAgeDays) * 24 * time.Hour
	}

	nowFn := opts.Now
	if nowFn == nil {
		nowFn = time.Now
	}

	dir := filepath.Dir(resolvedPath)
	if err := ensurePrivateDir(dir); err != nil {
		return nil, fmt.Errorf("create event log parent directory %q: %w", dir, err)
	}

	f, size, err := openPrivateLogFile(resolvedPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY)
	if err != nil {
		return nil, fmt.Errorf("open event log file %q: %w", resolvedPath, err)
	}

	return &FileSink{
		path:         resolvedPath,
		maxSizeBytes: maxSizeBytes,
		maxBackups:   maxBackups,
		maxAge:       maxAge,
		syncWrite:    opts.SyncWrite,
		now:          nowFn,
		file:         f,
		size:         size,
	}, nil
}

// Name returns the canonical sink identifier.
func (*FileSink) Name() string { return "file" }

// Path returns the resolved filesystem path of the active NDJSON log file.
func (s *FileSink) Path() string { return s.path }

// Write serializes event as a single NDJSON line, rotating before writing when the active file
// would exceed the configured size limit.
func (s *FileSink) Write(ctx context.Context, event Envelope) error {
	if ctx != nil {
		if err := ctx.Err(); err != nil {
			return err
		}
	}

	raw, err := event.MarshalNDJSON()
	if err != nil {
		return err
	}
	line := make([]byte, len(raw)+1)
	copy(line, raw)
	line[len(raw)] = '\n'

	s.mu.Lock()
	defer s.mu.Unlock()

	if s.closed {
		return ErrSinkClosed
	}

	if s.file == nil {
		if err := s.reopenLocked(); err != nil {
			return err
		}
	}

	if s.size > 0 && s.size+int64(len(line)) > s.maxSizeBytes {
		if err := s.rotateLocked(); err != nil {
			return err
		}
	}

	n, err := s.file.Write(line)
	s.size += int64(n)
	if err != nil {
		return fmt.Errorf("write event log file %q: %w", s.path, err)
	}
	if s.syncWrite {
		if err := s.file.Sync(); err != nil {
			return fmt.Errorf("sync event log file %q: %w", s.path, err)
		}
	}
	return nil
}

// Close flushes (when sync_file durability is enabled) and closes the active log file.
func (s *FileSink) Close(_ context.Context) error {
	s.mu.Lock()
	defer s.mu.Unlock()

	if s.closed {
		return nil
	}
	s.closed = true
	if s.file == nil {
		return nil
	}
	var errs []error
	if s.syncWrite {
		if err := s.file.Sync(); err != nil {
			errs = append(errs, fmt.Errorf("sync event log file %q on close: %w", s.path, err))
		}
	}
	if err := s.file.Close(); err != nil {
		errs = append(errs, fmt.Errorf("close event log file %q: %w", s.path, err))
	}
	s.file = nil
	return errors.Join(errs...)
}

func (s *FileSink) reopenLocked() error {
	dir := filepath.Dir(s.path)
	if err := ensurePrivateDir(dir); err != nil {
		return fmt.Errorf("ensure event log parent directory %q: %w", dir, err)
	}
	f, size, err := openPrivateLogFile(s.path, os.O_CREATE|os.O_APPEND|os.O_WRONLY)
	if err != nil {
		return fmt.Errorf("reopen event log file %q: %w", s.path, err)
	}
	s.file = f
	s.size = size
	return nil
}

func (s *FileSink) rotateLocked() error {
	if s.file != nil {
		f := s.file
		if s.syncWrite {
			if err := f.Sync(); err != nil {
				return fmt.Errorf("sync event log file %q before rotation: %w", s.path, err)
			}
		}
		s.file = nil
		if err := f.Close(); err != nil {
			return fmt.Errorf("close event log file %q before rotation: %w", s.path, err)
		}
	}

	var postRotateErrs []error
	if s.maxBackups == 0 {
		if err := os.Remove(s.path); err != nil && !errors.Is(err, os.ErrNotExist) {
			return fmt.Errorf("remove rotated event log %q: %w", s.path, err)
		}
		s.size = 0
	} else {
		s.rotationSeq++
		backupPath := backupFilePath(s.path, s.now().UTC(), s.rotationSeq)
		if err := os.Chmod(s.path, FileLogPerm); err != nil && !errors.Is(err, os.ErrNotExist) {
			return fmt.Errorf("enforce 0600 before rotation on %q: %w", s.path, err)
		}
		renameErr := os.Rename(s.path, backupPath)
		if renameErr != nil && !errors.Is(renameErr, os.ErrNotExist) {
			return fmt.Errorf("rename rotated event log %q -> %q: %w", s.path, backupPath, renameErr)
		}
		// Active path is no longer present on disk; clear size immediately so a
		// subsequent reopen failure cannot loop on ENOENT or nil-deref s.file.
		s.size = 0
		if renameErr == nil {
			if err := os.Chmod(backupPath, FileLogPerm); err != nil {
				postRotateErrs = append(postRotateErrs, fmt.Errorf("enforce 0600 on rotated backup %q: %w", backupPath, err))
			}
			if err := s.pruneBackupsLocked(); err != nil {
				postRotateErrs = append(postRotateErrs, err)
			}
		}
	}

	dir := filepath.Dir(s.path)
	if err := ensurePrivateDir(dir); err != nil {
		postRotateErrs = append(postRotateErrs, fmt.Errorf("ensure event log parent directory %q: %w", dir, err))
		return errors.Join(postRotateErrs...)
	}

	f, size, err := openPrivateLogFile(s.path, os.O_CREATE|os.O_WRONLY|os.O_TRUNC)
	if err != nil {
		postRotateErrs = append(postRotateErrs, fmt.Errorf("reopen rotated event log %q: %w", s.path, err))
		return errors.Join(postRotateErrs...)
	}
	s.file = f
	s.size = size
	return errors.Join(postRotateErrs...)
}

type backupEntry struct {
	path    string
	name    string
	modTime time.Time
}

func (s *FileSink) pruneBackupsLocked() error {
	dir := filepath.Dir(s.path)
	entries, err := os.ReadDir(dir)
	if err != nil {
		return fmt.Errorf("read event log dir %q for backup pruning: %w", dir, err)
	}

	base, ext := splitLogName(filepath.Base(s.path))
	var backups []backupEntry
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		name := entry.Name()
		if !isBackupFilename(name, base, ext) {
			continue
		}
		info, err := entry.Info()
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				continue
			}
			return fmt.Errorf("stat backup %q: %w", name, err)
		}
		backups = append(backups, backupEntry{
			path:    filepath.Join(dir, name),
			name:    name,
			modTime: info.ModTime(),
		})
	}

	// Sort newest-first using the embedded UTC timestamp + sequence in the filename.
	sort.Slice(backups, func(i, j int) bool {
		if backups[i].name != backups[j].name {
			return backups[i].name > backups[j].name
		}
		return backups[i].modTime.After(backups[j].modTime)
	})

	now := s.now().UTC()
	kept := make([]backupEntry, 0, len(backups))
	var errs []error
	for _, b := range backups {
		if s.maxAge > 0 && now.Sub(b.modTime) > s.maxAge {
			if err := os.Remove(b.path); err != nil && !errors.Is(err, os.ErrNotExist) {
				errs = append(errs, fmt.Errorf("remove expired backup %q: %w", b.path, err))
			}
			continue
		}
		kept = append(kept, b)
	}

	if len(kept) > s.maxBackups {
		for _, b := range kept[s.maxBackups:] {
			if err := os.Remove(b.path); err != nil && !errors.Is(err, os.ErrNotExist) {
				errs = append(errs, fmt.Errorf("remove excess backup %q: %w", b.path, err))
			}
		}
	}

	return errors.Join(errs...)
}

func expandHomePath(p string) (string, error) {
	trimmed := strings.TrimSpace(p)
	if trimmed == "" {
		return "", nil
	}
	if trimmed == "~" || strings.HasPrefix(trimmed, "~/") {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", fmt.Errorf("resolve home directory for %q: %w", trimmed, err)
		}
		if trimmed == "~" {
			return home, nil
		}
		return filepath.Join(home, trimmed[2:]), nil
	}
	return filepath.Clean(trimmed), nil
}

// ensurePrivateDir creates any missing parent directories with 0o700 permissions
// without altering permissions on already-existing ancestor directories.
func ensurePrivateDir(dir string) error {
	cleaned := filepath.Clean(dir)
	var missing []string
	cur := cleaned
	for {
		info, err := os.Stat(cur)
		if err == nil {
			if !info.IsDir() {
				return fmt.Errorf("%q exists and is not a directory", cur)
			}
			break
		}
		if !errors.Is(err, os.ErrNotExist) {
			return err
		}
		missing = append(missing, cur)
		parent := filepath.Dir(cur)
		if parent == cur {
			break
		}
		cur = parent
	}

	for i := len(missing) - 1; i >= 0; i-- {
		target := missing[i]
		if err := os.Mkdir(target, FileDirPerm); err != nil && !errors.Is(err, os.ErrExist) {
			return err
		}
		if err := os.Chmod(target, FileDirPerm); err != nil {
			return err
		}
	}
	return nil
}

func openPrivateLogFile(path string, flags int) (*os.File, int64, error) {
	f, err := os.OpenFile(path, flags, FileLogPerm)
	if err != nil {
		return nil, 0, err
	}
	info, err := f.Stat()
	if err != nil {
		_ = f.Close()
		return nil, 0, err
	}
	if info.Mode().Perm() != FileLogPerm {
		if err := f.Chmod(FileLogPerm); err != nil {
			_ = f.Close()
			return nil, 0, fmt.Errorf("tighten mode on %q to %04o: %w", path, FileLogPerm, err)
		}
	}
	return f, info.Size(), nil
}

func splitLogName(filename string) (base, ext string) {
	ext = filepath.Ext(filename)
	base = strings.TrimSuffix(filename, ext)
	return base, ext
}

func backupFilePath(activePath string, ts time.Time, seq uint64) string {
	dir := filepath.Dir(activePath)
	base, ext := splitLogName(filepath.Base(activePath))
	stamp := ts.UTC().Format("20060102T150405.000000000Z")
	return filepath.Join(dir, fmt.Sprintf("%s.%s.%06d%s", base, stamp, seq, ext))
}

func isBackupFilename(name, base, ext string) bool {
	if name == base+ext {
		return false
	}
	return strings.HasPrefix(name, base+".") && strings.HasSuffix(name, ext)
}
