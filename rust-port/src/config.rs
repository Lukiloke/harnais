use anyhow::{anyhow, Context, Result};
use serde_json::{Map, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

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
    /// Whether `AGENTS.md` / `CLAUDE.md` are added to the system prompt.
    pub load_instructions: bool,
    /// Selected visual theme slug (`orbit`, `atelier`, `flux`).
    pub theme: String,
    /// Directory project instructions are read from. It is the working
    /// directory the config was discovered for, not the process-wide cwd, so
    /// a resumed session and tests cannot pick up an unrelated `AGENTS.md`.
    pub working_dir: PathBuf,
    /// The file this process actually loaded. Runtime settings go back there,
    /// not to a new file in the current directory.
    config_path: Option<PathBuf>,
}

impl Config {
    /// Loads `config.json` and `.env` from exactly `directory`.
    ///
    /// Tests go through it so a real `~/.config/harnais` on the machine cannot
    /// leak into them; the binary itself always uses [`Config::discover`].
    #[cfg(test)]
    pub fn load_from(directory: &Path) -> Result<Self> {
        let path = directory.join("config.json");
        let values = read_values(&path)?;
        Self::build(
            values,
            load_env(&directory.join(".env")),
            directory.to_path_buf(),
            Some(path),
        )
    }

    /// Loads the first `config.json` found in `directory`, next to the running
    /// executable, or in the user-level config directory.
    ///
    /// That directory follows the host convention: `~/Library/Application
    /// Support/harnais` on macOS, `$XDG_CONFIG_HOME/harnais` on Linux and the
    /// BSDs, `~/.config/harnais` on Windows.
    ///
    /// The executable's directory matters on Windows, where double-clicking the
    /// binary makes that directory the working directory. A user-level file is
    /// only a base: a project file overrides the fields it declares.
    pub fn discover(directory: &Path) -> Result<Self> {
        let candidates = config_candidates(directory);
        let (path, values) = discover_values(&candidates)?;
        Self::build(
            values,
            load_discovered_env(&candidates),
            directory.to_path_buf(),
            Some(path),
        )
    }

    fn build(
        values: Map<String, Value>,
        file_env: std::collections::HashMap<String, String>,
        working_dir: PathBuf,
        config_path: Option<PathBuf>,
    ) -> Result<Self> {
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
            load_instructions: true,
            theme: values
                .get("theme")
                .and_then(Value::as_str)
                .and_then(crate::theme::parse)
                .map_or_else(|| "orbit".to_owned(), |theme| theme.slug.to_owned()),
            working_dir,
            values,
            config_path,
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
        self.permissions = mode;
        self.save_field(
            "permissions",
            Value::String(mode.as_str().to_owned()),
            directory,
        )
    }

    /// Persists the active model while preserving fields written by another process.
    pub fn save_model(&mut self, model: &str, directory: &Path) -> Result<()> {
        self.model = model.to_owned();
        self.save_field("model", Value::String(model.to_owned()), directory)
    }

    /// Persists `/theme`, keeping every other config field intact.
    pub fn save_theme(&mut self, theme: &str, directory: &Path) -> Result<()> {
        self.theme = theme.to_owned();
        self.save_field("theme", Value::String(theme.to_owned()), directory)
    }

    /// Persists the reasoning level. `off` is stored as an empty string, the
    /// same shape the loader treats as "no extra field".
    pub fn save_thinking(&mut self, level: &str, directory: &Path) -> Result<()> {
        let stored = if level == "off" {
            String::new()
        } else {
            level.to_owned()
        };
        self.save_field("thinking_level", Value::String(stored), directory)
    }

    /// Writes one field back to the loaded `config.json` atomically, keeping the
    /// other fields. `directory` is only a fallback for a config built without
    /// a path, so a runtime choice never creates a shadow file in a project.
    fn save_field(&mut self, key: &str, value: Value, directory: &Path) -> Result<()> {
        let path = self
            .config_path
            .clone()
            .unwrap_or_else(|| directory.join("config.json"));
        let current = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_object().cloned());
        if let Some(current) = current {
            self.values = current;
        }
        self.values.insert(key.to_owned(), value);
        let mut text = to_indented_json(&Value::Object(self.values.clone()))?;
        text.push('\n');
        atomic::write_atomic(&path, text.as_bytes())
            .with_context(|| format!("could not save {key} to config.json"))
    }

    pub fn with_instructions(&self, enabled: bool) -> Self {
        let mut updated = self.clone();
        updated.load_instructions = enabled;
        updated
    }

    /// Builds the provider-specific extra request field for configured reasoning levels.
    pub fn thinking_body(&self) -> Option<(String, Value)> {
        self.thinking_level
            .as_ref()
            .map(|level| (self.thinking_arg.clone(), Value::String(level.clone())))
    }
}

/// Finds the config to use and lays the user-level file underneath it.
///
/// A missing user-level file is normal, but one that exists and does not parse
/// is an error: the reference refuses to start on a broken config, and
/// silently dropping half the settings hides the mistake until a field is
/// missing at request time.
fn discover_values(candidates: &[PathBuf]) -> Result<(PathBuf, Map<String, Value>)> {
    let Some(path) = first_existing(candidates, "config.json") else {
        return Err(missing_config_error(candidates));
    };
    let global = candidates
        .last()
        .map(|directory| directory.join("config.json"))
        .filter(|global| global != &path && global.is_file());
    let base = match global.as_deref() {
        Some(global) => read_values(global)?,
        None => Map::new(),
    };
    let values = merge_config(base, read_values(&path)?);
    Ok((path, values))
}

/// Reads one `config.json`, keeping the reference's wording on failure.
fn read_values(path: &Path) -> Result<Map<String, Value>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("config.json is missing or invalid: {}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("config.json is missing or invalid: {}", path.display()))?;
    value
        .as_object()
        .cloned()
        .context("config.json must contain a JSON object")
}

/// Directories searched for `config.json` and `.env`, in order.
fn config_candidates(directory: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![directory.to_path_buf()];
    if let Some(exe_dir) = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        if !candidates.contains(&exe_dir) {
            candidates.push(exe_dir);
        }
    }
    let home = crate::sessions::home_dir();
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    for global in global_config_dirs(
        home.as_deref(),
        xdg.as_deref(),
        cfg!(target_os = "macos"),
        cfg!(windows),
    ) {
        if !candidates.contains(&global) {
            candidates.push(global);
        }
    }
    candidates
}

/// User-level config directories, most standard first.
///
/// macOS uses Application Support; Linux and the BSDs follow XDG. The old
/// `~/.config/harnais` is no longer read on macOS or Linux, so one location
/// wins and a stale file cannot override the native one. Windows keeps its
/// existing path.
fn global_config_dirs(
    home: Option<&Path>,
    xdg: Option<&Path>,
    macos: bool,
    windows: bool,
) -> Vec<PathBuf> {
    if macos {
        return home
            .map(|home| {
                vec![home
                    .join("Library")
                    .join("Application Support")
                    .join("harnais")]
            })
            .unwrap_or_default();
    }
    if windows {
        return home
            .map(|home| vec![home.join(".config").join("harnais")])
            .unwrap_or_default();
    }
    match (xdg, home) {
        (Some(xdg), _) => vec![xdg.join("harnais")],
        (None, Some(home)) => vec![home.join(".config").join("harnais")],
        (None, None) => Vec::new(),
    }
}

fn first_existing(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
    directories
        .iter()
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
}

/// Field-by-field overlay: the project file wins without dropping the rest of
/// the user-level settings.
fn merge_config(mut base: Map<String, Value>, local: Map<String, Value>) -> Map<String, Value> {
    base.extend(local);
    base
}

fn missing_config_error(candidates: &[PathBuf]) -> anyhow::Error {
    let looked = candidates
        .iter()
        .map(|directory| directory.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    anyhow!("config.json not found (looked in: {looked})")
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

/// Finds the first `.env` in the same search path as `config.json`, then fills
/// unset process variables so commands run by the agent inherit them.
///
/// The reference looks for `.env` independently of where `config.json` was
/// found and uses `os.environ.setdefault` for every entry. Doing the lookup
/// from the config's directory instead would ignore a project `.env` whenever
/// `config.json` came from the executable's directory or `~/.config/harnais`,
/// and leaving the values only in a map would hide them from child processes.
fn load_discovered_env(candidates: &[PathBuf]) -> std::collections::HashMap<String, String> {
    let Some(path) = first_existing(candidates, ".env") else {
        return std::collections::HashMap::new();
    };
    let variables = load_env(&path);
    for (key, value) in &variables {
        if env::var_os(key).is_none() {
            env::set_var(key, value);
        }
    }
    variables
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
    fn the_working_directory_is_searched_before_the_user_config() {
        let dir = temp_dir();
        let candidates = config_candidates(&dir);
        assert_eq!(candidates[0], dir);
        // Anything after the working directory exists only as a fallback: the
        // executable's own directory, then the user-level configuration.
        assert!(candidates
            .last()
            .is_some_and(|last| last.ends_with("harnais")));
        assert!(candidates.len() >= 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_project_config_overrides_the_user_level_fields_it_declares() {
        let global = serde_json::json!({
            "base_url": "http://user/v1",
            "model": "user-model",
            "permissions": "override",
            "custom": 7
        });
        let local = serde_json::json!({"model": "project-model"});
        let merged = merge_config(
            global.as_object().cloned().unwrap(),
            local.as_object().cloned().unwrap(),
        );
        assert_eq!(merged["model"], "project-model");
        assert_eq!(merged["base_url"], "http://user/v1");
        assert_eq!(merged["permissions"], "override");
        assert_eq!(merged["custom"], 7);
    }

    #[test]
    fn the_user_config_dir_follows_the_host_convention() {
        let home = Path::new("/home/ada");
        let xdg = Path::new("/xdg/config");
        let legacy = home.join(".config").join("harnais");

        let mac = global_config_dirs(Some(home), Some(xdg), true, false);
        assert_eq!(
            mac,
            vec![home
                .join("Library")
                .join("Application Support")
                .join("harnais")]
        );
        assert!(!mac.contains(&legacy), "the old config path is retired");

        let linux = global_config_dirs(Some(home), Some(xdg), false, false);
        assert_eq!(linux, vec![xdg.join("harnais")]);
        assert!(!linux.contains(&legacy));

        assert_eq!(
            global_config_dirs(Some(home), None, false, false),
            vec![legacy.clone()]
        );
        assert_eq!(
            global_config_dirs(Some(home), Some(xdg), false, true),
            vec![legacy]
        );
        assert!(global_config_dirs(None, None, false, false).is_empty());
        assert!(global_config_dirs(None, None, true, false).is_empty());
    }

    #[test]
    fn a_missing_config_lists_every_directory_that_was_searched() {
        let dir = temp_dir();
        let error = missing_config_error(&config_candidates(&dir)).to_string();
        assert!(
            error.starts_with("config.json not found (looked in: "),
            "{error}"
        );
        assert!(error.contains(&dir.display().to_string()), "{error}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_broken_user_level_config_is_reported_instead_of_ignored() {
        let root = temp_dir();
        let project = root.join("project");
        let global = root.join("home").join(".config").join("harnais");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&global).unwrap();
        fs::write(project.join("config.json"), r#"{"model":"local"}"#).unwrap();
        fs::write(global.join("config.json"), "{ not json").unwrap();
        let error = discover_values(&[project, global]).unwrap_err().to_string();
        assert!(
            error.contains("config.json is missing or invalid"),
            "{error}"
        );
        let _ = fs::remove_dir_all(root);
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

    fn unique_key() -> String {
        format!(
            "HARNAIS_TEST_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    #[test]
    fn dot_env_is_found_in_a_fallback_directory_and_exported() {
        let root = temp_dir();
        let project = root.join("project");
        let user = root.join("user");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&user).unwrap();
        let key = unique_key();
        env::remove_var(&key);
        fs::write(user.join(".env"), format!("{key}=from-file\n")).unwrap();

        let variables = load_discovered_env(&[project, user]);

        assert_eq!(variables.get(&key).map(String::as_str), Some("from-file"));
        assert_eq!(env::var(&key).ok().as_deref(), Some("from-file"));
        env::remove_var(&key);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dot_env_does_not_replace_an_existing_environment_value() {
        let root = temp_dir();
        let key = unique_key();
        env::set_var(&key, "already-set");
        fs::write(root.join(".env"), format!("{key}=from-file\n")).unwrap();

        let variables = load_discovered_env(std::slice::from_ref(&root));

        assert!(!variables.contains_key(&key));
        assert_eq!(env::var(&key).ok().as_deref(), Some("already-set"));
        env::remove_var(&key);
        let _ = fs::remove_dir_all(root);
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
    fn saves_the_model_without_discarding_other_fields() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"old","api_key":"secret","custom":7}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        config.save_model("new-model", &dir).unwrap();
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["model"], "new-model");
        assert_eq!(saved["custom"], 7);
        assert_eq!(config.model, "new-model");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_the_theme_and_reloads_it() {
        let dir = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","api_key":"secret"}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        assert_eq!(config.theme, "orbit");
        config.save_theme("flux", &dir).unwrap();
        assert_eq!(Config::load_from(&dir).unwrap().theme, "flux");
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["theme"], "flux");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_runtime_setting_returns_to_the_loaded_config_file() {
        let dir = temp_dir();
        let elsewhere = temp_dir();
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://localhost/v1","model":"test","api_key":"secret"}"#,
        )
        .unwrap();
        let mut config = Config::load_from(&dir).unwrap();
        config.save_theme("flux", &elsewhere).unwrap();
        assert!(
            !elsewhere.join("config.json").exists(),
            "a runtime setting created a shadow config file in another directory"
        );
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["theme"], "flux");
        assert_eq!(saved["api_key"], "secret");
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(elsewhere);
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
