package bbolt

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"runtime"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/storage"
)

// Compact rewrites active pages into a 0o600 temporary file via bbolt.Compact, fsyncs the
// compacted file, atomically swaps it into place under an exclusive store lock, and reopens
// the database cleanly with zero state loss.
func (s *BboltStore) Compact(txMaxSize int64) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.db == nil {
		return storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}

	dir := filepath.Dir(s.path)
	tmpFile, err := os.CreateTemp(dir, ".bbolt-compact-*.tmp")
	if err != nil {
		return storage.NewIoError(dir, err)
	}
	tmpPath := tmpFile.Name()
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			_ = os.Remove(tmpPath)
		}
	}()

	if err := tmpFile.Close(); err != nil {
		return storage.NewIoError(tmpPath, err)
	}
	if err := restrictFilePermissions(tmpPath); err != nil {
		return err
	}

	dst, err := bolt.Open(tmpPath, 0o600, s.opts)
	if err != nil {
		return storage.NewIoError(tmpPath, err)
	}
	if err := bolt.Compact(dst, s.db, txMaxSize); err != nil {
		_ = dst.Close()
		return storage.NewIoError(tmpPath, err)
	}
	if err := dst.Close(); err != nil {
		return storage.NewIoError(tmpPath, err)
	}

	if err := fsyncFile(tmpPath); err != nil {
		return storage.NewIoError(tmpPath, err)
	}
	if err := restrictFilePermissions(tmpPath); err != nil {
		return err
	}

	if err := s.db.Close(); err != nil {
		return storage.NewIoError(s.path, err)
	}
	s.db = nil

	if err := os.Rename(tmpPath, s.path); err != nil {
		// Best-effort reopen of the original file so the store remains usable if rename failed.
		if reopened, reopenErr := bolt.Open(s.path, 0o600, s.opts); reopenErr == nil {
			s.db = reopened
		}
		return storage.NewIoError(s.path, err)
	}
	cleanupTmp = false

	_ = fsyncDir(dir)

	reopened, err := bolt.Open(s.path, 0o600, s.opts)
	if err != nil {
		return storage.NewIoError(s.path, err)
	}
	if err := restrictFilePermissions(s.path); err != nil {
		_ = reopened.Close()
		return err
	}
	s.db = reopened
	return nil
}

// WriteSnapshot streams a consistent online backup of the bbolt database to w using a
// read-only transaction.
func (s *BboltStore) WriteSnapshot(w io.Writer) (int64, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.db == nil {
		return 0, storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}
	var written int64
	if err := s.db.View(func(tx *bolt.Tx) error {
		n, err := tx.WriteTo(w)
		written = n
		return err
	}); err != nil {
		return written, storage.NewIoError(s.path, err)
	}
	return written, nil
}

func fsyncFile(path string) error {
	f, err := os.OpenFile(path, os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	syncErr := f.Sync()
	closeErr := f.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}

func fsyncDir(dir string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	syncErr := f.Sync()
	closeErr := f.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}
