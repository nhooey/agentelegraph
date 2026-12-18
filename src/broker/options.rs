//! Consolidated configuration options for constructing a [`super::BrokerService`].

use std::path::PathBuf;
use std::sync::Arc;

use crate::config::SessionsConfig;
use crate::core::DisplayFormat;
use crate::hooks::timing::default_register_timing_dir;

use super::clock::{Clock, SystemClock};

/// Configuration options controlling [`super::BrokerService`] behavior.
#[derive(Clone, Debug)]
pub struct BrokerOptions {
    pub sessions_config: SessionsConfig,
    pub display: DisplayFormat,
    pub clock: Arc<dyn Clock>,
    pub timing_dir: Option<PathBuf>,
    pub antigravity_user_markdown_safe: bool,
}

impl BrokerOptions {
    /// Builds broker options with production defaults (`SystemClock`, default timing directory,
    /// and `antigravity_user_markdown_safe = true`).
    #[must_use]
    pub fn new(sessions_config: SessionsConfig, display: DisplayFormat) -> Self {
        Self {
            sessions_config,
            display,
            clock: Arc::new(SystemClock),
            timing_dir: default_register_timing_dir(),
            antigravity_user_markdown_safe: true,
        }
    }

    /// Overrides the [`Clock`] used to read timestamps across broker operations.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Overrides the directory used to look up and consume prompt-submit registration timestamps.
    #[must_use]
    pub fn with_timing_dir(mut self, timing_dir: Option<PathBuf>) -> Self {
        self.timing_dir = timing_dir;
        self
    }

    /// Overrides whether the local Antigravity CLI supports inline `metadata.user_markdown`.
    #[must_use]
    pub const fn with_antigravity_user_markdown_safe(mut self, safe: bool) -> Self {
        self.antigravity_user_markdown_safe = safe;
        self
    }

    /// Overrides the [`SessionsConfig`] liveness and wait limits.
    #[must_use]
    pub const fn with_sessions_config(mut self, sessions_config: SessionsConfig) -> Self {
        self.sessions_config = sessions_config;
        self
    }

    /// Overrides the [`DisplayFormat`] rendering settings.
    #[must_use]
    pub fn with_display(mut self, display: DisplayFormat) -> Self {
        self.display = display;
        self
    }
}
