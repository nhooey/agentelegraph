//! JSON Schema (serialized as YAML) embedding and generation helpers.

use super::model::{AppConfig, ConfigError};

/// Complete JSON Schema for [`AppConfig`] serialized as YAML, embedded at compile time.
///
/// We ship JSON Schema serialized in YAML (`config/schema.yaml`) rather than a dedicated
/// YAML-only schema dialect (such as `yaml-schema` / `ys` in Rust, `Yamale`, or `Kwalify`)
/// because `yaml-language-server` natively supports JSON Schema in `.yaml` files for live
/// editor autocomplete, hover documentation, and validation across VS Code, Neovim, Zed,
/// Helix, and JetBrains IDEs, whereas custom YAML-only schema dialects lack LSP support.
pub const SHIPPED_SCHEMA: &str = include_str!("../../config/schema.yaml");

/// Renders the JSON Schema for [`AppConfig`] serialized as YAML.
pub fn render_schema_yaml() -> Result<String, ConfigError> {
    let schema = schemars::schema_for!(AppConfig);
    serde_yaml_ng::to_string(&schema).map_err(|err| ConfigError::Schema {
        message: err.to_string(),
    })
}
