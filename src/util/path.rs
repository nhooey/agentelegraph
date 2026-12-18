//! Executable file validation and `PATH` lookup helpers backed by `which`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Returns `true` when `path` resolves to an existing regular executable file.
///
/// Follows symlinks via `std::fs::metadata` so symlinked binaries (such as Nix store links)
/// are accepted while directories and non-executable files are rejected.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolves `binary` against the current process `PATH`.
#[must_use]
pub fn find_on_path(binary: &str) -> Option<PathBuf> {
    which::which(binary).ok()
}

/// Resolves `binary` against an explicit `path_var` and working directory `cwd`.
///
/// Prefer this entry point in tests to keep `PATH` resolution deterministic without mutating
/// process environment variables.
#[must_use]
pub fn find_on_path_in(binary: &str, path_var: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    which::which_in(binary, path_var, cwd).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn write_file_with_mode(path: &Path, executable: bool) {
        crate::util::fs::write_atomic(path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    #[test]
    fn is_executable_file_distinguishes_executables_non_executables_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let exec_file = dir.path().join("tool-exec");
        let plain_file = dir.path().join("tool-plain");
        let subdir = dir.path().join("tool-dir");
        let missing = dir.path().join("tool-missing");

        write_file_with_mode(&exec_file, true);
        write_file_with_mode(&plain_file, false);
        std::fs::create_dir(&subdir).unwrap();

        assert!(is_executable_file(&exec_file));
        #[cfg(unix)]
        assert!(!is_executable_file(&plain_file));
        assert!(!is_executable_file(&subdir));
        assert!(!is_executable_file(&missing));

        #[cfg(unix)]
        {
            let link = dir.path().join("tool-link");
            std::os::unix::fs::symlink(&exec_file, &link).unwrap();
            assert!(is_executable_file(&link));
        }
    }

    #[test]
    fn find_on_path_in_skips_non_executables_and_dirs_and_respects_precedence() {
        let root = tempfile::tempdir().unwrap();
        let first_dir = root.path().join("first");
        let second_dir = root.path().join("second");
        let third_dir = root.path().join("third");
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();
        std::fs::create_dir_all(&third_dir).unwrap();

        // In `first`, `demo` is a directory and `skip-plain` is non-executable.
        std::fs::create_dir(first_dir.join("demo")).unwrap();
        write_file_with_mode(&first_dir.join("skip-plain"), false);

        // In `second`, `demo`, `skip-plain`, and `winner` are executable.
        let second_demo = second_dir.join("demo");
        let second_skip_plain = second_dir.join("skip-plain");
        let second_winner = second_dir.join("winner");
        write_file_with_mode(&second_demo, true);
        write_file_with_mode(&second_skip_plain, true);
        write_file_with_mode(&second_winner, true);

        // In `third`, `winner` is also executable, so `second` must take precedence.
        let third_winner = third_dir.join("winner");
        write_file_with_mode(&third_winner, true);

        let path_var = std::env::join_paths([&first_dir, &second_dir, &third_dir]).unwrap();

        assert_eq!(
            find_on_path_in("demo", Some(path_var.as_os_str()), root.path()),
            Some(second_demo)
        );
        #[cfg(unix)]
        assert_eq!(
            find_on_path_in("skip-plain", Some(path_var.as_os_str()), root.path()),
            Some(second_skip_plain)
        );
        assert_eq!(
            find_on_path_in("winner", Some(path_var.as_os_str()), root.path()),
            Some(second_winner)
        );
        assert_eq!(
            find_on_path_in("absent-bin", Some(path_var.as_os_str()), root.path()),
            None
        );
        assert_eq!(find_on_path_in("winner", None, root.path()), None);
    }

    #[test]
    fn find_on_path_returns_none_for_missing_binary() {
        assert_eq!(
            find_on_path("agentelegraph-definitely-nonexistent-binary-9f8e7d6c"),
            None
        );
    }
}
