//! Per-leaf provenance tracking and annotated YAML rendering.

use std::collections::BTreeMap;

use super::model::{ConfigSource, EffectiveConfig};

impl EffectiveConfig {
    /// Renders the effective configuration as nested YAML with inline provenance comments.
    pub fn render_with_provenance(&self) -> String {
        let Ok(serde_yaml_ng::Value::Mapping(root)) = serde_yaml_ng::to_value(&self.config) else {
            return String::new();
        };

        render_provenance_lines(&root, "", 0, &self.provenance).join("\n")
    }
}

fn render_provenance_lines(
    mapping: &serde_yaml_ng::Mapping,
    prefix: &str,
    depth: usize,
    provenance: &BTreeMap<String, ConfigSource>,
) -> Vec<String> {
    let indent = "  ".repeat(depth);
    mapping
        .iter()
        .filter_map(|(key, value)| key.as_str().map(|key_str| (key_str, value)))
        .flat_map(|(key_str, value)| {
            let dotted = if prefix.is_empty() {
                key_str.to_owned()
            } else {
                format!("{prefix}.{key_str}")
            };
            match value {
                serde_yaml_ng::Value::Mapping(sub) if sub.is_empty() => {
                    vec![format!("{indent}{key_str}: {{}}")]
                }
                serde_yaml_ng::Value::Mapping(sub) => {
                    let mut section_lines = vec![format!("{indent}{key_str}:")];
                    section_lines.extend(render_provenance_lines(
                        sub,
                        &dotted,
                        depth + 1,
                        provenance,
                    ));
                    section_lines
                }
                serde_yaml_ng::Value::String(_)
                | serde_yaml_ng::Value::Number(_)
                | serde_yaml_ng::Value::Bool(_)
                | serde_yaml_ng::Value::Null
                | serde_yaml_ng::Value::Sequence(_)
                | serde_yaml_ng::Value::Tagged(_) => {
                    let rendered = render_yaml_leaf(value);
                    let source = provenance
                        .get(&dotted)
                        .map_or_else(|| "defaults".to_owned(), ToString::to_string)
                        .replace(['\r', '\n'], " ");
                    vec![format!("{indent}{key_str}: {rendered}  # {source}")]
                }
            }
        })
        .collect()
}

fn render_yaml_leaf(value: &serde_yaml_ng::Value) -> String {
    match value {
        serde_yaml_ng::Value::String(s) => {
            serde_json::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
        }
        serde_yaml_ng::Value::Number(n) => n.to_string(),
        serde_yaml_ng::Value::Bool(b) => b.to_string(),
        serde_yaml_ng::Value::Null => "null".to_owned(),
        serde_yaml_ng::Value::Sequence(_) => serde_json::to_string(value).unwrap_or_else(|_| {
            serde_yaml_ng::to_string(value)
                .unwrap_or_default()
                .trim()
                .to_owned()
        }),
        serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Tagged(_) => {
            serde_yaml_ng::to_string(value)
                .unwrap_or_default()
                .trim()
                .to_owned()
        }
    }
}

pub(super) fn record_leaf_sources(
    mapping: &serde_yaml_ng::Mapping,
    prefix: &str,
    source: &ConfigSource,
    out: &mut BTreeMap<String, ConfigSource>,
) {
    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            continue;
        };
        let dotted = if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            serde_yaml_ng::Value::Mapping(sub) => record_leaf_sources(sub, &dotted, source, out),
            serde_yaml_ng::Value::Null if prefix.is_empty() => {}
            serde_yaml_ng::Value::Null
            | serde_yaml_ng::Value::String(_)
            | serde_yaml_ng::Value::Number(_)
            | serde_yaml_ng::Value::Bool(_)
            | serde_yaml_ng::Value::Sequence(_)
            | serde_yaml_ng::Value::Tagged(_) => {
                out.insert(dotted, source.clone());
            }
        }
    }
}
