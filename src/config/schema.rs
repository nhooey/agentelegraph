//! JSON Schema (serialized as YAML) embedding and generation helpers.

use serde_json::{Value, json};

use super::model::{AppConfig, ConfigError};

/// Complete JSON Schema for [`AppConfig`] serialized as YAML, embedded at compile time.
///
/// We ship JSON Schema serialized in YAML (`config/schema.yaml`) rather than a dedicated
/// YAML-only schema dialect (such as `yaml-schema` / `ys` in Rust, `Yamale`, or `Kwalify`)
/// because `yaml-language-server` natively supports JSON Schema in `.yaml` files for live
/// editor autocomplete, hover documentation, and validation across VS Code, Neovim, Zed,
/// Helix, and JetBrains IDEs, whereas custom YAML-only schema dialects lack LSP support.
pub const SHIPPED_SCHEMA: &str = include_str!("../../config/schema.yaml");

/// Deep-merged configuration section definitions where any subset of keys is valid in a
/// sparse user or system YAML override file.
const SPARSE_OBJECT_DEFS: &[&str] = &[
    "DisplayFormat",
    "FederationConfig",
    "HooksConfig",
    "LaunchConfig",
    "LoggingConfig",
    "MessagesConfig",
    "MultiplexerPluginDomainConfig",
    "NodeConfig",
    "PluginsConfig",
    "ProxyConfig",
    "ServerConfig",
    "SessionsConfig",
    "SqliteBackendOptions",
    "StorageConfig",
    "StoragePluginDomainConfig",
];

/// Object definitions requiring mutually exclusive `secret_env` or `secret_file` secret sources.
const REQUIRED_SECRET_SOURCE_DEFS: &[&str] = &["FederationPeerConfig", "StaticIdentityConfig"];

/// Tagged plugin union definitions that may be sparsely overridden in user YAML without
/// repeating the `kind` or `command` discriminator from `defaults.yaml` or `--system-config`.
const SPARSE_PLUGIN_UNION_DEFS: &[&str] = &["StorageBackendConfig", "MultiplexerPluginConfig"];

/// Renders the JSON Schema for sparse [`AppConfig`] YAML files, serialized as YAML.
pub fn render_schema_yaml() -> Result<String, ConfigError> {
    let mut schema = schemars::schema_for!(AppConfig);
    adapt_schema_for_sparse_user_config(schema.ensure_object());
    serde_yaml_ng::to_string(&schema).map_err(|err| ConfigError::Schema {
        message: err.to_string(),
    })
}

fn adapt_schema_for_sparse_user_config(root_obj: &mut serde_json::Map<String, Value>) {
    // Top-level sections are all optional in sparse user/system override files.
    root_obj.remove("required");

    let Some(defs) = root_obj.get_mut("$defs").and_then(Value::as_object_mut) else {
        return;
    };

    for &def_name in SPARSE_OBJECT_DEFS {
        if let Some(def_obj) = defs.get_mut(def_name).and_then(Value::as_object_mut) {
            def_obj.remove("required");
        }
    }

    for &union_name in SPARSE_PLUGIN_UNION_DEFS {
        if let Some(def_obj) = defs.get_mut(union_name).and_then(Value::as_object_mut)
            && let Some(Value::Array(mut variants)) = def_obj.remove("oneOf")
        {
            for variant in &mut variants {
                if let Some(variant_obj) = variant.as_object_mut() {
                    variant_obj.remove("required");
                }
            }
            def_obj.insert("anyOf".to_owned(), Value::Array(variants));
        }
    }

    for &def_name in REQUIRED_SECRET_SOURCE_DEFS {
        if let Some(def_obj) = defs.get_mut(def_name).and_then(Value::as_object_mut) {
            def_obj.insert(
                "oneOf".to_owned(),
                json!([
                    {
                        "required": ["secret_env"],
                        "properties": {
                            "secret_env": {
                                "type": "string",
                                "minLength": 1
                            },
                            "secret_file": {
                                "type": "null"
                            }
                        }
                    },
                    {
                        "required": ["secret_file"],
                        "properties": {
                            "secret_file": {
                                "type": "string",
                                "minLength": 1
                            },
                            "secret_env": {
                                "type": "null"
                            }
                        }
                    }
                ]),
            );
        }
    }
}
