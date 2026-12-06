use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::{env, fs, path::Path};

use crate::{atomic, tools::PermissionMode};

/// Thinking levels accepted by `/think` and stored in session files.
pub const LEVELS: [&str; 4] = ["off", "low", "medium", "high"];

/// Mirrors Python's `os.environ.get("HARNESS_API_KEY") or cfg["api_key"]`: an empty value falls back.
fn resolve_api_key(environment: Option<String>, configured: &str) -> String {
    environment
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| configured.to_owned())
}

/// Serializes JSON with four-space indentation, like Python's `json.dump(indent=4)`.
fn to_indented_json(value: &Value) -> Result<String> {
    let mut buffer = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, formatter);
    serde::Serialize::serialize(value, &mut serializer)?;
    Ok(String::from_utf8(buffer)?)
}

/// Runtime settings loaded from `config.json` and the optional `.env` file.
#[derive(Clone)]
pub struct Config {
    values: Map<String, Value>,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub thinking_arg: String,
    pub thinking_level: Option<String>,
    pub max_tool_rounds: usize,
    pub headless_max_rounds: usize,
    pub permissions: PermissionMode,
    pub subagent_permissions: PermissionMode,
}

impl Config {
    /// Loads `.env` and `config.json` from `directory` (the current directory in normal use).
    pub fn load_from(directory: &Path) -> Result<Self> {
        let file_env = load_env(&directory.join(".env"));
        let path = directory.join("config.json");
        // Same wording as Python's `sys.exit(f"config.json is missing or invalid: {e}")`.
        let text = fs::read_to_string(&path)
            .with_context(|| "config.json is missing or invalid".to_owned())?;
        let value: Value = serde_json::from_str(&text)
            .with_context(|| "config.json is missing or invalid".to_owned())?;
        let values = value
            .as_object()
            .cloned()
            .context("config.json must contain a JSON object")?;

        let required = |key: &str| -> Result<String> {
            values
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .with_context(|| format!("config.json must define string field '{key}'"))
        };
        let configured_key = values
            .get("api_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let api_key = resolve_api_key(
            env::var("HARNESS_API_KEY")
                .ok()
                .or_else(|| file_env.get("HARNESS_API_KEY").cloned()),
            configured_key,
        );
        let permission = values
            .get("permissions")
            .and_then(Value::as_str)
            .and_then(PermissionMode::parse)
            .unwrap_or(PermissionMode::Allow);
        let subagent_permission = values
            .get("subagent_permissions")
            .and_then(Value::as_str)
            .and_then(PermissionMode::parse)
            .unwrap_or(PermissionMode::Excluded);

        Ok(Self {
            base_url: required("base_url")?.trim_end_matches('/').to_owned(),
            model: required("model")?,
            api_key,
            thinking_arg: values
                .get("thinking_arg")
                .and_then(Value::as_str)
                .unwrap_or("reasoning_effort")
                .to_owned(),
            thinking_level: values
                .get("thinking_level")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            max_tool_rounds: positive_usize(&values, "max_tool_rounds", 30),
            headless_max_rounds: positive_usize(&values, "headless_max_rounds", 40),
            permissions: permission,
            subagent_permissions: subagent_permission,
            values,
        })
    }

    pub fn with_permissions(&self, mode: PermissionMode) -> Self {
        let mut updated = self.clone();
        updated.permissions = mode;
        updated
    }

    /// Returns a copy with a different default subagent permission mode.
    pub fn with_subagent_permissions(&self, mode: PermissionMode) -> Self {
        let mut updated = self.clone();
        updated.subagent_permissions = mode;
        updated
    }

    /// Persists the interactive `/permissions` setting while preserving other JSON fields.
    ///
    /// The file is re-read first so fields added by another process are kept, and the
    /// replacement is atomic so a crash cannot leave an unparsable `config.json`.
    pub fn save_permissions(&mut self, mode: PermissionMode, directory: &Path) -> Result<()> {
        let path = directory.join("config.json");
        let current = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_object().cloned());
        if let Some(current) = current {
            self.values = current;
        }
        self.permissions = mode;
        self.values.insert(
            "permissions".to_owned(),
            Value::String(mode.as_str().to_owned()),
        );
        let mut text = to_indented_json(&Value::Object(self.values.clone()))?;
        text.push('\n');
        atomic::write_atomic(&path, text.as_bytes())
            .context("could not save permissions to config.json")
    }

    /// Builds the provider-specific extra request field for configured reasoning levels.
    pub fn thinking_body(&self) -> Option<(String, Value)> {
        self.thinking_level
            .as_ref()
            .map(|level| (self.thinking_arg.clone(), Value::String(level.clone())))
    }
}

fn positive_usize(values: &Map<String, Value>, key: &str, default: usize) -> usize {
    let Some(number) = values.get(key).and_then(Value::as_number) else {
        return default;
    };
    let limit = match (number.as_u64(), number.as_f64()) {
        (Some(count), _) => usize::try_from(count).ok(),
        // A negative or fractional limit truncates toward zero here and is
        // then floored at 1 below: `saturating` a float→int cast gives 0.
        (None, Some(value)) if value.is_finite() => Some(value.trunc() as usize),
        _ => None,
    };
    limit.map_or(default, |limit| limit.max(1))
}

/// Reads simple `KEY=value` entries, filling only variables not already set.
fn load_env(path: &Path) -> std::collections::HashMap<String, String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return std::collections::HashMap::new();
    };
    let mut variables = std::collections::HashMap::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        // `std::env::set_var` panics on an embedded NUL. A corrupt
        // .env file must not be able to abort startup.
        // Like `os.environ.setdefault`, the first occurrence of a duplicate
        // key wins, whether it is already in the environment or earlier in
        // the same file.
        if key.is_empty()
            || key.contains('\0')
            || env::var_os(key).is_some()
            || variables.contains_key(key)
        {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if !value.contains('\0') {
            variables.insert(key.to_owned(), value.to_owned());
        }
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_dir() -> std::path::PathBuf {
        crate::test_support::temp_dir("config")
    }

    #[test]
    fn loads_provider_and_uses_original_defaults() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1/","model":"test","api_key":"secret"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        assert_eq!(config.base_url, "http://localhost/v1");
        assert_eq!(config.thinking_arg, "reasoning_effort");
        assert_eq!(config.max_tool_rounds, 30);
        assert_eq!(config.headless_max_rounds, 40);
        assert_eq!(config.permissions, PermissionMode::Allow);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clamps_numeric_round_limits_to_at_least_one() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","max_tool_rounds":0,"headless_max_rounds":-5}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        assert_eq!(config.max_tool_rounds, 1);
        assert_eq!(config.headless_max_rounds, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_environment_values_without_overwriting_existing_or_earlier_ones() {
        let dir = temp_dir();
        let key = format!(
            "HARNAIS_TEST_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        fs::write(
            dir.join(".env"),
            format!("# comment\n{key}=\"quoted value\"\n{key}=second\nBROKEN\n"),
        )
        .unwrap();
        let variables = load_env(&dir.join(".env"));
        assert_eq!(variables.get(&key).unwrap(), "quoted value");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn skips_environment_entries_with_embedded_nuls() {
        let dir = temp_dir();
        fs::write(
            dir.join(".env"),
            "HARNAIS\0KEY=value\nKEY=val\0ue\nHARNESS_API_KEY=valid\n",
        )
        .unwrap();
        let variables = load_env(&dir.join(".env"));
        assert_eq!(
            variables.get("HARNESS_API_KEY").map(String::as_str),
            Some("valid")
        );
        assert!(!variables.contains_key("HARNAIS"));
        assert!(!variables.contains_key("KEY"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_environment_api_key_falls_back_to_config() {
        assert_eq!(resolve_api_key(None, "cfg"), "cfg");
        assert_eq!(resolve_api_key(Some(String::new()), "cfg"), "cfg");
        assert_eq!(resolve_api_key(Some("env".into()), "cfg"), "env");
    }

    #[test]
    fn saves_permission_mode_with_four_space_indent() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","api_key":"secret"}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        config
            .save_permissions(PermissionMode::Excluded, &dir)
            .unwrap();
        let text = fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(text.contains("\n    \"permissions\": \"excluded\""));
        assert!(text.ends_with("}\n"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_permission_mode_without_discarding_other_fields() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","api_key":"secret","custom":42}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        config
            .save_permissions(PermissionMode::Override, &dir)
            .unwrap();
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["permissions"], "override");
        assert_eq!(saved["custom"], 42);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn permission_save_merges_a_concurrent_edit_and_leaves_no_temp_file() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","api_key":"secret"}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        let mut current: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        current["added_later"] = Value::Bool(true);
        fs::write(
            dir.join("config.json"),
            serde_json::to_string(&current).unwrap(),
        )
        .unwrap();
        config
            .save_permissions(PermissionMode::Allow, &dir)
            .unwrap();
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["permissions"], "allow");
        assert_eq!(saved["added_later"], true);
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".tmp-config-")
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(dir);
    }
}
