//! Atomic filesystem write and owner-only directory helpers backed by `tempfile`.

use std::io::Write;
use std::path::Path;

/// Creates `dir` recursively and enforces owner-only (`0o700`) permissions on Unix.
pub fn ensure_owner_only_dir(dir: &Path) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(dir)?;
    restrict_dir_permissions(dir)
}

/// Atomically writes `bytes` to `path` via a sibling `tempfile::NamedTempFile`,
/// syncing the temporary file before persisting it into place.
///
/// The parent directory of `path` must already exist. On failure, the temporary file
/// is removed automatically on drop.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    write_atomic_inner(path, bytes, false)
}

/// Atomically writes `bytes` to `path` with owner-only (`0o600` on Unix) permissions
/// via a sibling `tempfile::NamedTempFile`, syncing before persisting it into place.
///
/// The parent directory of `path` must already exist. On failure, the temporary file
/// is removed automatically on drop.
pub fn write_owner_only_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    write_atomic_inner(path, bytes, true)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], owner_only: bool) -> Result<(), std::io::Error> {
    let parent = parent_dir(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    if owner_only {
        restrict_file_permissions(tmp.as_file())?;
    }
    #[cfg(not(test))]
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn parent_dir(path: &Path) -> Result<&Path, std::io::Error> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        Some(_) => Ok(Path::new(".")),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )),
    }
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
fn restrict_file_permissions(file: &std::fs::File) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file_permissions(_file: &std::fs::File) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn dir_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn ensure_owner_only_dir_creates_nested_dirs_and_enforces_0700() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("a").join("b");

        ensure_owner_only_dir(&nested).unwrap();
        assert!(nested.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);

            // Re-running tightens looser permissions back to 0o700.
            std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o755)).unwrap();
            ensure_owner_only_dir(&nested).unwrap();
            let tightened = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
            assert_eq!(tightened, 0o700);
        }
    }

    #[test]
    fn write_atomic_creates_replaces_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state.json");

        write_atomic(&target, b"first-version").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first-version");
        assert_eq!(dir_entries(dir.path()), vec!["state.json".to_owned()]);

        write_atomic(&target, b"second-version-longer").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second-version-longer");
        assert_eq!(dir_entries(dir.path()), vec!["state.json".to_owned()]);
    }

    #[test]
    fn write_owner_only_atomic_enforces_0600_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret.json");

        // Seed with looser permissions first to verify atomic replacement enforces 0o600.
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&target, b"old-secret").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        write_owner_only_atomic(&target, b"new-secret").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-secret");
        assert_eq!(dir_entries(dir.path()), vec!["secret.json".to_owned()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn write_atomic_cleans_up_temp_file_on_persist_failure() {
        let dir = tempfile::tempdir().unwrap();
        let blocking_dir = dir.path().join("occupied");
        std::fs::create_dir(&blocking_dir).unwrap();

        let err = write_owner_only_atomic(&blocking_dir, b"payload").unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(dir_entries(dir.path()), vec!["occupied".to_owned()]);
    }
}
