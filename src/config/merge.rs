//! Layered YAML parsing, deprecation migrations, deep merge, and dotted-key overrides.

use super::model::{ConfigError, FlagOverrides, PromptNamePolicy};

pub(super) fn migrate_deprecated_keys(
    mapping: &mut serde_yaml_ng::Mapping,
    source_label: &str,
    warnings: &mut Vec<String>,
) {
    let display_key = serde_yaml_ng::Value::String("display".to_owned());
    let Some(serde_yaml_ng::Value::Mapping(display_map)) = mapping.get_mut(&display_key) else {
        return;
    };

    let old_key = serde_yaml_ng::Value::String("body_wrap_width".to_owned());
    let Some(old_val) = display_map.remove(&old_key) else {
        return;
    };

    let new_key = serde_yaml_ng::Value::String("rule_max_width".to_owned());
    if display_map.contains_key(&new_key) {
        warnings.push(format!(
            "deprecated config key \"display.body_wrap_width\" in {source_label} will be removed in v0.2.0; ignoring it because \"display.rule_max_width\" is already set"
        ));
    } else {
        display_map.insert(new_key, old_val);
        warnings.push(format!(
            "deprecated config key \"display.body_wrap_width\" in {source_label} will be removed in v0.2.0; body line wrapping was removed, mapping value to \"display.rule_max_width\" (use \"display.rule_max_width\" and \"display.rule_fallback_width\" instead)"
        ));
    }
}

pub(super) fn parse_yaml_mapping(
    text: &str,
    source_label: &str,
) -> Result<serde_yaml_ng::Mapping, ConfigError> {
    if text.trim().is_empty() {
        return Ok(serde_yaml_ng::Mapping::new());
    }
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|err| ConfigError::Parse {
            source_label: source_label.to_owned(),
            message: err.to_string(),
        })?;
    match value {
        serde_yaml_ng::Value::Null => Ok(serde_yaml_ng::Mapping::new()),
        serde_yaml_ng::Value::Mapping(map) => Ok(map),
        serde_yaml_ng::Value::Bool(_)
        | serde_yaml_ng::Value::Number(_)
        | serde_yaml_ng::Value::String(_)
        | serde_yaml_ng::Value::Sequence(_)
        | serde_yaml_ng::Value::Tagged(_) => Err(ConfigError::Parse {
            source_label: source_label.to_owned(),
            message: "expected a top-level YAML mapping".to_owned(),
        }),
    }
}

pub(super) fn merge_values(
    base: serde_yaml_ng::Value,
    overlay: serde_yaml_ng::Value,
) -> serde_yaml_ng::Value {
    match (base, overlay) {
        (
            serde_yaml_ng::Value::Mapping(mut base_map),
            serde_yaml_ng::Value::Mapping(overlay_map),
        ) => {
            for (k, v) in overlay_map {
                let next = match base_map.remove(&k) {
                    Some(existing) if v.is_null() && existing.is_mapping() => existing,
                    Some(existing) => merge_values(existing, v),
                    None => v,
                };
                base_map.insert(k, next);
            }
            serde_yaml_ng::Value::Mapping(base_map)
        }
        (_, replacement) => replacement,
    }
}

fn build_nested_value(segments: &[&str], value: serde_yaml_ng::Value) -> serde_yaml_ng::Value {
    match segments {
        [] => value,
        [head, rest @ ..] => {
            let mut mapping = serde_yaml_ng::Mapping::new();
            mapping.insert(
                serde_yaml_ng::Value::String((*head).to_owned()),
                build_nested_value(rest, value),
            );
            serde_yaml_ng::Value::Mapping(mapping)
        }
    }
}

pub(super) fn set_dotted_key(
    root: serde_yaml_ng::Value,
    dotted_key: &str,
    value: serde_yaml_ng::Value,
) -> serde_yaml_ng::Value {
    let segments: Vec<&str> = dotted_key.split('.').collect();
    if segments.is_empty() || segments.iter().any(|segment| segment.is_empty()) {
        return root;
    }
    let overlay = build_nested_value(&segments, value);
    merge_values(root, overlay)
}

pub(super) fn collect_flag_overrides(
    flags: &FlagOverrides,
) -> Vec<(String, serde_yaml_ng::Value, String)> {
    let candidates: [Option<(&str, serde_yaml_ng::Value, &str)>; 7] = [
        flags.host.as_ref().map(|v| {
            (
                "server.host",
                serde_yaml_ng::Value::String(v.clone()),
                "--host",
            )
        }),
        flags.port.map(|v| {
            (
                "server.port",
                serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(v)),
                "--port",
            )
        }),
        flags.mcp_path.as_ref().map(|v| {
            (
                "server.mcp_path",
                serde_yaml_ng::Value::String(v.clone()),
                "--mcp-path",
            )
        }),
        flags.db_path.as_ref().map(|v| {
            (
                "storage.db_path",
                serde_yaml_ng::Value::String(v.clone()),
                "--db-path",
            )
        }),
        flags.ttl_seconds.map(|v| {
            (
                "sessions.ttl_seconds",
                serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(v)),
                "--ttl-seconds",
            )
        }),
        flags.log_level.as_ref().map(|v| {
            (
                "logging.level",
                serde_yaml_ng::Value::String(v.clone()),
                "--log-level",
            )
        }),
        flags.prompt_name.map(|policy| {
            let flag = match policy {
                PromptNamePolicy::Always => "--prompt-name",
                PromptNamePolicy::Never => "--no-prompt-name",
                PromptNamePolicy::OnCollision => "--prompt-name=on-collision",
            };
            (
                "launch.prompt_name",
                serde_yaml_ng::Value::String(policy.as_str().to_owned()),
                flag,
            )
        }),
    ];

    candidates
        .into_iter()
        .flatten()
        .map(|(k, v, f)| (k.to_owned(), v, f.to_owned()))
        .collect()
}
