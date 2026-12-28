//! Shared validation and injectable resolution for non-inline environment-variable and file secret sources.

use std::path::{Path, PathBuf};

use crate::core::{DomainError, SessionSecret};

/// Validated non-inline secret source referencing either an environment variable
/// or a filesystem path (supporting leading `~/` expansion).
///
/// Inline plaintext secrets are intentionally unrepresentable by this type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SecretSource {
    /// Read the secret from the named process environment variable.
    Env(String),
    /// Read the secret from the specified filesystem path.
    File(PathBuf),
}

/// Typed validation error returned when constructing a [`SecretSource`] from
/// configuration fields.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretSourceValidationError {
    /// Neither an environment variable nor a file path was configured for a required secret.
    #[error("missing secret source; must specify exactly one of env var or file path")]
    Missing,
    /// Both an environment variable and a file path were configured simultaneously.
    #[error("conflicting secret sources; must specify only one of env var or file path")]
    Conflicting,
    /// Environment variable name was empty or whitespace-only.
    #[error("environment variable name must not be empty")]
    EmptyEnvVar { value: String },
    /// Environment variable name contained NUL bytes.
    #[error("environment variable name must not contain NUL bytes")]
    NulInEnvVar { sanitized_value: String },
    /// Environment variable name contained whitespace, control characters, or `=`.
    #[error("environment variable name must not contain whitespace, control characters, or `=`")]
    InvalidEnvVarName { value: String },
    /// Secret file path was empty or whitespace-only.
    #[error("secret file path must not be empty")]
    EmptyFilePath { value: String },
    /// Secret file path contained NUL bytes.
    #[error("secret file path must not contain NUL bytes")]
    NulInFilePath { sanitized_value: String },
}

/// Typed resolution error returned when reading or parsing a [`SecretSource`].
///
/// Error messages never include raw secret values.
#[derive(Debug, thiserror::Error)]
pub enum SecretResolveError {
    /// The configured environment variable is not set.
    #[error("missing environment variable {env_var:?}")]
    MissingEnvVar { env_var: String },
    /// Reading the configured secret file failed.
    #[error("failed to read secret file {path}: {source}")]
    FileIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The resolved secret failed [`SessionSecret::parse`] validation.
    #[error("invalid secret from {source_desc}: {source}")]
    InvalidSecret {
        source_desc: String,
        #[source]
        source: DomainError,
    },
}

impl SecretSource {
    /// Validates and constructs an environment-variable [`SecretSource`].
    ///
    /// # Errors
    ///
    /// Returns [`SecretSourceValidationError::NulInEnvVar`] if `raw` contains a NUL byte,
    /// [`SecretSourceValidationError::EmptyEnvVar`] if `raw` is empty or whitespace-only, or
    /// [`SecretSourceValidationError::InvalidEnvVarName`] if `raw` contains whitespace, control
    /// characters, or `=`.
    pub fn parse_env(raw: &str) -> Result<Self, SecretSourceValidationError> {
        if raw.contains('\0') {
            return Err(SecretSourceValidationError::NulInEnvVar {
                sanitized_value: raw.replace('\0', "\\0"),
            });
        }
        if raw.trim().is_empty() {
            return Err(SecretSourceValidationError::EmptyEnvVar {
                value: raw.to_owned(),
            });
        }
        if raw
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '=')
        {
            return Err(SecretSourceValidationError::InvalidEnvVarName {
                value: raw.to_owned(),
            });
        }
        Ok(Self::Env(raw.to_owned()))
    }

    /// Validates and constructs a file-path [`SecretSource`].
    ///
    /// # Errors
    ///
    /// Returns [`SecretSourceValidationError::NulInFilePath`] if `path` contains a NUL byte, or
    /// [`SecretSourceValidationError::EmptyFilePath`] if `path` is empty or whitespace-only.
    pub fn parse_file(path: &Path) -> Result<Self, SecretSourceValidationError> {
        if path.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(SecretSourceValidationError::NulInFilePath {
                sanitized_value: path.display().to_string().replace('\0', "\\0"),
            });
        }
        if path.as_os_str().is_empty() || path.to_str().is_some_and(|raw| raw.trim().is_empty()) {
            return Err(SecretSourceValidationError::EmptyFilePath {
                value: path.display().to_string(),
            });
        }
        Ok(Self::File(path.to_path_buf()))
    }

    /// Validates an optional mutually exclusive `(env_var, file_path)` configuration pair.
    ///
    /// # Errors
    ///
    /// Returns [`SecretSourceValidationError::Conflicting`] when both fields are present, or any
    /// validation error from [`Self::parse_env`] / [`Self::parse_file`].
    pub fn from_optional_pair(
        env_var: Option<&str>,
        file_path: Option<&Path>,
    ) -> Result<Option<Self>, SecretSourceValidationError> {
        match (env_var, file_path) {
            (None, None) => Ok(None),
            (Some(_), Some(_)) => Err(SecretSourceValidationError::Conflicting),
            (Some(env_name), None) => Self::parse_env(env_name).map(Some),
            (None, Some(path)) => Self::parse_file(path).map(Some),
        }
    }

    /// Validates a required mutually exclusive `(env_var, file_path)` configuration pair.
    ///
    /// # Errors
    ///
    /// Returns [`SecretSourceValidationError::Missing`] when both fields are absent,
    /// [`SecretSourceValidationError::Conflicting`] when both are present, or any validation
    /// error from [`Self::parse_env`] / [`Self::parse_file`].
    pub fn from_required_pair(
        env_var: Option<&str>,
        file_path: Option<&Path>,
    ) -> Result<Self, SecretSourceValidationError> {
        match Self::from_optional_pair(env_var, file_path)? {
            Some(source) => Ok(source),
            None => Err(SecretSourceValidationError::Missing),
        }
    }

    /// Returns the environment variable name if this source is [`Self::Env`].
    #[must_use]
    pub fn env_var(&self) -> Option<&str> {
        match self {
            Self::Env(name) => Some(name.as_str()),
            Self::File(_) => None,
        }
    }

    /// Returns the configured file path if this source is [`Self::File`].
    #[must_use]
    pub fn file_path(&self) -> Option<&Path> {
        match self {
            Self::Env(_) => None,
            Self::File(path) => Some(path.as_path()),
        }
    }

    /// Resolves this secret source using injectable environment and file readers.
    ///
    /// # Errors
    ///
    /// See [`resolve_secret_with`].
    pub fn resolve_with<EnvFn, FileFn>(
        &self,
        home_dir: Option<&Path>,
        read_env: EnvFn,
        read_file: FileFn,
    ) -> Result<SessionSecret, SecretResolveError>
    where
        EnvFn: FnOnce(&str) -> Option<String>,
        FileFn: FnOnce(&Path) -> Result<String, std::io::Error>,
    {
        resolve_secret_with(self, home_dir, read_env, read_file)
    }

    /// Resolves this secret source from the live process environment and filesystem.
    ///
    /// # Errors
    ///
    /// See [`resolve_secret`].
    pub fn resolve(&self, home_dir: Option<&Path>) -> Result<SessionSecret, SecretResolveError> {
        resolve_secret(self, home_dir)
    }
}

/// Expands a leading `~/` on `path` against `home_dir` while preserving non-UTF-8 paths verbatim.
#[must_use]
pub fn expand_tilde_path(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    path.to_str().map_or_else(
        || path.to_path_buf(),
        |raw| cli_plugin_config::expand_tilde(raw, home_dir),
    )
}

/// Resolves a validated [`SecretSource`] into a redacted [`SessionSecret`] using
/// injectable environment and file readers (expanding leading `~/` against `home_dir`
/// for file sources and trimming surrounding whitespace before validation).
///
/// # Errors
///
/// Returns [`SecretResolveError::MissingEnvVar`] if the environment variable is unset,
/// [`SecretResolveError::FileIo`] if reading the secret file fails, or
/// [`SecretResolveError::InvalidSecret`] if the trimmed secret fails [`SessionSecret::parse`].
pub fn resolve_secret_with<EnvFn, FileFn>(
    source: &SecretSource,
    home_dir: Option<&Path>,
    read_env: EnvFn,
    read_file: FileFn,
) -> Result<SessionSecret, SecretResolveError>
where
    EnvFn: FnOnce(&str) -> Option<String>,
    FileFn: FnOnce(&Path) -> Result<String, std::io::Error>,
{
    match source {
        SecretSource::Env(env_var) => {
            let raw = read_env(env_var).ok_or_else(|| SecretResolveError::MissingEnvVar {
                env_var: env_var.clone(),
            })?;
            SessionSecret::parse(raw.trim()).map_err(|source| SecretResolveError::InvalidSecret {
                source_desc: format!("env var {env_var:?}"),
                source,
            })
        }
        SecretSource::File(path) => {
            let resolved_path = expand_tilde_path(path, home_dir);
            let raw = read_file(&resolved_path).map_err(|source| SecretResolveError::FileIo {
                path: resolved_path.clone(),
                source,
            })?;
            SessionSecret::parse(raw.trim()).map_err(|source| SecretResolveError::InvalidSecret {
                source_desc: format!("secret file {}", resolved_path.display()),
                source,
            })
        }
    }
}

/// Resolves a validated [`SecretSource`] from the live process environment and filesystem.
///
/// # Errors
///
/// See [`resolve_secret_with`].
pub fn resolve_secret(
    source: &SecretSource,
    home_dir: Option<&Path>,
) -> Result<SessionSecret, SecretResolveError> {
    resolve_secret_with(
        source,
        home_dir,
        |var| std::env::var(var).ok(),
        |path| std::fs::read_to_string(path),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;

    use super::*;

    fn env_reader(vars: BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> {
        move |key| vars.get(key).cloned()
    }

    fn file_reader(
        files: BTreeMap<PathBuf, String>,
    ) -> impl Fn(&Path) -> Result<String, io::Error> {
        move |path| {
            files
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing test file"))
        }
    }

    #[test]
    fn validates_optional_and_required_secret_source_pairs() {
        assert_eq!(SecretSource::from_optional_pair(None, None), Ok(None));
        assert_eq!(
            SecretSource::from_required_pair(None, None),
            Err(SecretSourceValidationError::Missing)
        );
        assert_eq!(
            SecretSource::from_optional_pair(Some("PEER_SECRET"), Some(Path::new("/etc/peer"))),
            Err(SecretSourceValidationError::Conflicting)
        );
        assert_eq!(
            SecretSource::from_required_pair(Some("PEER_SECRET"), Some(Path::new("/etc/peer"))),
            Err(SecretSourceValidationError::Conflicting)
        );

        let env = SecretSource::from_required_pair(Some("PEER_SECRET"), None).unwrap();
        assert_eq!(env, SecretSource::Env("PEER_SECRET".to_owned()));
        assert_eq!(env.env_var(), Some("PEER_SECRET"));
        assert_eq!(env.file_path(), None);

        let file = SecretSource::from_optional_pair(None, Some(Path::new("~/.config/peer.secret")))
            .unwrap()
            .unwrap();
        assert_eq!(
            file,
            SecretSource::File(PathBuf::from("~/.config/peer.secret"))
        );
        assert_eq!(file.env_var(), None);
        assert_eq!(file.file_path(), Some(Path::new("~/.config/peer.secret")));
    }

    #[test]
    fn rejects_blank_equals_whitespace_control_and_nul_secret_sources() {
        for blank in ["", "   ", "\t\n"] {
            assert_eq!(
                SecretSource::parse_env(blank),
                Err(SecretSourceValidationError::EmptyEnvVar {
                    value: blank.to_owned(),
                })
            );
        }

        for nul_env in ["\0", " \0 ", "PEER\0SECRET"] {
            assert_eq!(
                SecretSource::parse_env(nul_env),
                Err(SecretSourceValidationError::NulInEnvVar {
                    sanitized_value: nul_env.replace('\0', "\\0"),
                })
            );
        }

        for invalid_env in [
            "PEER=SECRET",
            "=PEER",
            "PEER=",
            "PEER SECRET",
            " PEER",
            "PEER\tNAME",
            "PEER\x07NAME",
        ] {
            assert_eq!(
                SecretSource::parse_env(invalid_env),
                Err(SecretSourceValidationError::InvalidEnvVarName {
                    value: invalid_env.to_owned(),
                })
            );
        }

        for blank_path in ["", "   ", "\t"] {
            assert_eq!(
                SecretSource::parse_file(Path::new(blank_path)),
                Err(SecretSourceValidationError::EmptyFilePath {
                    value: blank_path.to_owned(),
                })
            );
        }

        for nul_path in ["\0", "/etc/secrets/peer\0.key"] {
            assert_eq!(
                SecretSource::parse_file(Path::new(nul_path)),
                Err(SecretSourceValidationError::NulInFilePath {
                    sanitized_value: nul_path.replace('\0', "\\0"),
                })
            );
        }
    }

    #[test]
    fn resolves_env_and_tilde_expanded_file_secrets_and_redacts_errors() {
        let env_source = SecretSource::parse_env("PEER_TOKEN").unwrap();
        let resolved_env = resolve_secret_with(
            &env_source,
            None,
            env_reader(BTreeMap::from([(
                "PEER_TOKEN".to_owned(),
                "  env-token-value\r\n".to_owned(),
            )])),
            file_reader(BTreeMap::new()),
        )
        .unwrap();
        assert_eq!(resolved_env.as_str(), "env-token-value");
        assert!(!format!("{resolved_env:?}").contains("env-token-value"));

        let file_source = SecretSource::parse_file(Path::new("~/.config/peer.token")).unwrap();
        let resolved_file = file_source
            .resolve_with(
                Some(Path::new("/home/tester")),
                env_reader(BTreeMap::new()),
                file_reader(BTreeMap::from([(
                    PathBuf::from("/home/tester/.config/peer.token"),
                    "file-token-value\n".to_owned(),
                )])),
            )
            .unwrap();
        assert_eq!(resolved_file.as_str(), "file-token-value");
        assert!(!format!("{resolved_file:?}").contains("file-token-value"));

        let missing_env = resolve_secret_with(
            &env_source,
            None,
            env_reader(BTreeMap::new()),
            file_reader(BTreeMap::new()),
        )
        .unwrap_err();
        assert!(matches!(
            missing_env,
            SecretResolveError::MissingEnvVar { ref env_var } if env_var == "PEER_TOKEN"
        ));

        let missing_file = resolve_secret_with(
            &file_source,
            Some(Path::new("/home/tester")),
            env_reader(BTreeMap::new()),
            file_reader(BTreeMap::new()),
        )
        .unwrap_err();
        assert!(matches!(
            missing_file,
            SecretResolveError::FileIo { ref path, .. }
                if path == Path::new("/home/tester/.config/peer.token")
        ));

        let bad_env_secret = resolve_secret_with(
            &env_source,
            None,
            env_reader(BTreeMap::from([(
                "PEER_TOKEN".to_owned(),
                "   \n".to_owned(),
            )])),
            file_reader(BTreeMap::new()),
        )
        .unwrap_err();
        assert!(matches!(
            bad_env_secret,
            SecretResolveError::InvalidSecret {
                ref source_desc,
                source: DomainError::InvalidSessionSecret { .. },
            } if source_desc == "env var \"PEER_TOKEN\""
        ));

        let leaky_bad_file = resolve_secret_with(
            &file_source,
            Some(Path::new("/home/tester")),
            env_reader(BTreeMap::new()),
            file_reader(BTreeMap::from([(
                PathBuf::from("/home/tester/.config/peer.token"),
                "topsecret-prefix\x07topsecret-suffix".to_owned(),
            )])),
        )
        .unwrap_err();
        assert!(matches!(
            leaky_bad_file,
            SecretResolveError::InvalidSecret {
                ref source_desc,
                source: DomainError::InvalidSessionSecret { .. },
            } if source_desc == "secret file /home/tester/.config/peer.token"
        ));
        let rendered = leaky_bad_file.to_string();
        assert!(!rendered.contains("topsecret-prefix"));
        assert!(!rendered.contains("topsecret-suffix"));
    }
}
