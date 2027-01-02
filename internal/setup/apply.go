package setup

import (
	"errors"
	"os"
	"path/filepath"
	"strings"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// PlanSetupFromDisk reads existing config files for selected merge targets, then delegates to PlanSetup.
func PlanSetupFromDisk(input SetupPlanInput) ([]PlannedFile, error) {
	existing := map[string]string{}
	for _, c := range DeduplicateClients(input.Clients) {
		targetPath, ok := c.MergeTargetPath(input.HomeDir, input.XDGConfigHome)
		if !ok {
			continue
		}
		if _, already := existing[targetPath]; already {
			continue
		}
		raw, err := os.ReadFile(targetPath)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				continue
			}
			return nil, &SetupError{
				Kind:  SetupErrReadIO,
				Path:  targetPath,
				Cause: err,
			}
		}
		existing[targetPath] = string(raw)
	}
	return PlanSetup(input, existing)
}

// ApplyPlan checks every target and its ancestor directories for /nix/store symlinks and writes files unless dryRun is true.
func ApplyPlan(files []PlannedFile, dryRun bool) error {
	for _, f := range files {
		if err := checkNotNixManaged(f.Path); err != nil {
			return err
		}
	}
	if dryRun {
		return nil
	}
	for _, f := range files {
		if err := client.WriteAtomic(f.Path, []byte(f.Contents)); err != nil {
			return &SetupError{
				Kind:   SetupErrWriteIO,
				Path:   f.Path,
				Reason: err.Error(),
				Cause:  err,
			}
		}
	}
	return nil
}

func checkNotNixManaged(path string) error {
	cur := filepath.Clean(path)
	for {
		info, err := os.Lstat(cur)
		if err == nil && info.Mode()&os.ModeSymlink != 0 {
			if target, readErr := os.Readlink(cur); readErr == nil {
				resolved, _ := filepath.EvalSymlinks(cur)
				if strings.HasPrefix(target, "/nix/store") || strings.HasPrefix(resolved, "/nix/store") {
					return &SetupError{
						Kind:   SetupErrNixManagedPath,
						Path:   cur,
						Target: target,
					}
				}
			}
		}
		parent := filepath.Dir(cur)
		if parent == cur {
			break
		}
		cur = parent
	}
	return nil
}

// DetectInstalledClients detects CLI harnesses on PATH and desktop JSON clients whose config dir exists.
func DetectInstalledClients(pathEnv, homeDir, xdgConfigHome string) []ClientKind {
	var detected []ClientKind
	for i := range setupClientRegistry {
		reg := &setupClientRegistry[i]
		if reg.Harness != "" {
			adapter, found := harness.Lookup(reg.Harness)
			if !found {
				continue
			}
			if findExecutableOnPath(adapter.BinaryName, pathEnv) {
				detected = append(detected, reg.Client)
			}
			continue
		}
		if reg.DesktopSpec != nil {
			dir := reg.DesktopSpec.ResolveConfigDir(homeDir, xdgConfigHome)
			if info, err := os.Stat(dir); err == nil && info.IsDir() {
				detected = append(detected, reg.Client)
			}
		}
	}
	return detected
}

func findExecutableOnPath(binaryName, pathEnv string) bool {
	if binaryName == "" || pathEnv == "" {
		return false
	}
	for _, dir := range filepath.SplitList(pathEnv) {
		if dir == "" {
			continue
		}
		candidate := filepath.Join(dir, binaryName)
		info, err := os.Stat(candidate)
		if err == nil && !info.IsDir() && info.Mode()&0o111 != 0 {
			return true
		}
	}
	return false
}
