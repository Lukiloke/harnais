//! Session persistence: autosave, resume, export, and import.
//!
//! The live state of an interactive session is the message list plus a few
//! settings. Files are versioned and written atomically, so a crash never
//! leaves a truncated session behind. Loading sanitizes the message tail: an
//! assistant tool call without its tool result is rejected by every
//! OpenAI-compatible API, so incomplete exchanges are repaired or trimmed
//! before the context is sent again.

use anyhow::{bail, Context, Result};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use crate::{
    atomic,
    provider::{FunctionCall, Message, ToolCall, SYSTEM},
};

pub const VERSION: u64 = 1;
/// Autosave target, overwritten after every turn.
pub const CURRENT: &str = "current.json";
/// Autosave file name prefix, followed by timestamp and a slug of first turn.
pub const AUTOSAVE_PREFIX: &str = "autosave-";
/// An import is data, but not that much data.
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// Settings that travel with a session file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `None` means the key was absent; `Some(None)` means thinking was off.
    #[serde(
        default,
        deserialize_with = "deserialize_thinking",
        skip_serializing_if = "Option::is_none"
    )]
    pub thinking_level: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

impl SessionSettings {
    /// Parses settings field by field, so one malformed field cannot discard the others.
    fn from_value(value: &Value) -> Self {
        let Some(fields) = value.as_object() else {
            return Self::default();
        };
        let model = fields
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let thinking_level = match fields.get("thinking_level") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(level)) => Some(Some(level.clone())),
            Some(_) => None,
        };
        let permissions = fields
            .get("permissions")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Self {
            model,
            thinking_level,
            permissions,
            cwd: fields.get("cwd").and_then(Value::as_str).map(str::to_owned),
        }
    }
}

/// Distinguishes an absent `thinking_level` from an explicit `null` (thinking off).
fn deserialize_thinking<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

#[derive(Serialize)]
struct SessionFile<'a> {
    version: u64,
    saved_at: String,
    settings: &'a SessionSettings,
    messages: &'a [Message],
}

/// Reserves the session directory for one process.
///
/// A second instance would autosave over the same files, so it is told to
/// stop instead. The marker is removed on a normal exit; after a crash it
/// stays behind, and the operator removes it once the other process is gone.
pub struct SessionLock {
    path: PathBuf,
}

impl SessionLock {
    pub fn acquire(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
        let path = dir.join(".harnais.lock");
        if path.exists() {
            // A hard kill or `process::exit` skips `Drop`. The PID tells a
            // live owner from a dead one, so the next start can reclaim it.
            if let Some(pid) = lock_pid(&path) {
                if process_alive(pid) {
                    bail!(
                        "another harnais is already using {} (pid {pid}); stop it first",
                        dir.display()
                    );
                }
            }
            let _ = fs::remove_file(&path);
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("could not lock {}", path.display()))?;
        let _ = writeln!(file, "{}", std::process::id());
        Ok(Self { path })
    }
}

fn lock_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// True when `pid` is a running process. A permission error still means the
/// process exists, so only an explicit "no such process" counts as dead.
fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        match kill(Pid::from_raw(pid as i32), None) {
            Ok(()) => true,
            Err(Errno::ESRCH) => false,
            Err(_) => true,
        }
    }
    #[cfg(windows)]
    {
        let Ok(output) = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        else {
            // Without a way to ask, assume the owner is alive: a false "busy"
            // is safer than two writers.
            return true;
        };
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Owns the directory sessions are read from and written to.
#[derive(Clone, Debug)]
pub struct SessionStore {
    dir: PathBuf,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self {
            dir: default_sessions_dir(),
        }
    }
}

impl SessionStore {
    #[cfg(test)]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Creates the sessions directory, keeping the OS error when that fails.
    ///
    /// The error is part of the message on purpose: "could not create" alone
    /// cannot be acted on, while "Access is denied (os error 5)" tells the
    /// user the home directory is read-only, locked, or a file.
    fn ready_dir(&self) -> io::Result<&Path> {
        fs::create_dir_all(&self.dir)?;
        Ok(&self.dir)
    }

    /// Autosaves under one name per conversation.
    ///
    /// The reference keeps `_autosave_file` for the run: the name — a
    /// timestamp plus a slug of the first prompt — is chosen once, so every
    /// turn of one conversation overwrites the same file. Deriving it per turn
    /// scattered a conversation across one timestamped file per turn.
    /// `target` holds the chosen name and is filled on the first call.
    pub fn autosave_into(
        &self,
        target: &mut Option<String>,
        messages: &[Message],
        settings: &SessionSettings,
    ) -> Result<PathBuf> {
        let name = target.get_or_insert_with(|| autosave_name(messages));
        self.save(messages, name.as_str(), settings)
    }

    /// Atomically writes `messages` to `dir/name`, replacing any previous file.
    pub fn save(
        &self,
        messages: &[Message],
        name: &str,
        settings: &SessionSettings,
    ) -> Result<PathBuf> {
        self.ready_dir()
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let target = self.dir.join(name);
        let payload = SessionFile {
            version: VERSION,
            saved_at: timestamp("%Y-%m-%dT%H:%M:%S"),
            settings,
            messages,
        };
        let bytes = serde_json::to_vec(&payload).context("could not encode session")?;
        atomic::write_atomic(&target, &bytes)?;
        Ok(target)
    }

    /// Loads and sanitizes a session. The stored system prompt is always replaced.
    pub fn load(
        &self,
        path: &Path,
        settings_out: Option<&mut SessionSettings>,
    ) -> Result<Vec<Message>> {
        let raw = read_limited(path)?;
        let data = validate(&raw)?;
        if let Some(settings_out) = settings_out {
            if let Some(settings) = data.get("settings") {
                *settings_out = SessionSettings::from_value(settings);
            }
        }
        let messages = data
            .get("messages")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |messages| sanitize(messages));
        let mut clean = Vec::with_capacity(messages.len() + 1);
        clean.push(Message::system(SYSTEM));
        clean.extend(messages);
        Ok(clean)
    }

    /// Resolves an exact saved session name or a unique substring of its filename.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        let stem = named(name).strip_suffix(".json")?.to_owned();
        let exact = self.dir.join(format!("{stem}.json"));
        if exact.is_file() {
            return Some(exact);
        }
        let mut matches = self
            .list()
            .into_iter()
            .map(|(_, filename)| filename)
            .filter(|filename| filename.contains(&stem));
        let path = self.dir.join(matches.next()?);
        matches.next().is_none().then_some(path)
    }

    /// Deletes one saved file by its exact filename.
    pub fn remove(&self, name: &str) -> Result<()> {
        let path = self.dir.join(name);
        if path.parent() != Some(self.dir.as_path()) || !path.is_file() {
            bail!("no saved session named '{name}'");
        }
        fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))
    }

    /// Renames a saved session, refusing to replace another one.
    pub fn rename(&self, from: &str, to: &str) -> Result<PathBuf> {
        let source = self.dir.join(from);
        if !source.is_file() {
            bail!("no saved session named '{from}'");
        }
        let target = self.dir.join(named(to));
        if target.exists() && target != source {
            bail!("a saved session named '{}' already exists", named(to));
        }
        fs::rename(&source, &target)
            .with_context(|| format!("cannot rename {}", source.display()))?;
        Ok(target)
    }

    /// Removes old timestamped autosaves, keeping the newest `keep`.
    /// Returns how many files were deleted.
    pub fn prune_autosaves(&self, keep: usize) -> usize {
        self.prune_autosaves_except(keep, None)
    }

    /// Like [`Self::prune_autosaves`], but never deletes `protected`.
    ///
    /// The active conversation can be older than `keep` newer autosaves; the
    /// startup resume path passes its filename so pruning cannot delete the
    /// session the user just asked to continue.
    pub fn prune_autosaves_except(&self, keep: usize, protected: Option<&str>) -> usize {
        let autosaves: Vec<String> = self
            .list()
            .into_iter()
            .map(|(_, name)| name)
            .filter(|name| name.starts_with(AUTOSAVE_PREFIX))
            .collect();
        let mut removed = 0;
        for (index, name) in autosaves.into_iter().enumerate() {
            if index < keep || protected == Some(name.as_str()) {
                continue;
            }
            if fs::remove_file(self.dir.join(&name)).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// Saved sessions newest-first: `(modified, filename)`. Tolerates a missing directory.
    pub fn list(&self) -> Vec<(SystemTime, String)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut sessions = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name.starts_with(".tmp-") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            sessions.push((modified, name));
        }
        sessions.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
        sessions
    }
}

/// Turns arbitrary parsed JSON into a valid OpenAI message list.
///
/// - drops anything that is not an object or has no usable role/content
/// - keeps an assistant message with tool_calls only when every call is
///   answered by a following tool message; otherwise its text (if any) is
///   kept as a plain assistant message and the orphans are dropped
/// - always returns at least one message
pub fn sanitize(messages: &[Value]) -> Vec<Message> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let Some(message) = messages[index].as_object() else {
            index += 1;
            continue;
        };
        let role = message.get("role").and_then(Value::as_str);
        if role == Some("assistant") && message.get("tool_calls").is_some_and(Value::is_array) {
            let (calls, call_ids) = parse_tool_calls(message.get("tool_calls"));
            let mut following = index + 1;
            let mut tool_messages = Vec::new();
            let mut answered = std::collections::HashSet::new();
            let mut duplicate_answer = false;
            while following < messages.len() {
                let Some(candidate) = messages[following].as_object() else {
                    break;
                };
                if candidate.get("role").and_then(Value::as_str) != Some("tool") {
                    break;
                }
                if let (Some(id), Some(content)) = (
                    candidate.get("tool_call_id").and_then(Value::as_str),
                    candidate.get("content").and_then(Value::as_str),
                ) {
                    if !answered.insert(id.to_owned()) {
                        duplicate_answer = true;
                    }
                    tool_messages.push(Message::tool(id, content));
                }
                following += 1;
            }
            if !call_ids.is_empty()
                && !duplicate_answer
                && call_ids
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == call_ids.len()
                && call_ids.iter().all(|id| answered.contains(id))
            {
                let content = message
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                out.push(Message::assistant(content, calls));
                // Only the answers to *this* message's calls: a stray tool
                // message sitting in the same block would be an orphan, and
                // the provider rejects a tool result nobody asked for.
                out.extend(tool_messages.into_iter().filter(|message| match message {
                    Message::Tool { tool_call_id, .. } => {
                        call_ids.iter().any(|id| id == tool_call_id)
                    }
                    _ => false,
                }));
            } else if let Some(content) = message.get("content").and_then(Value::as_str) {
                if !content.trim().is_empty() {
                    out.push(Message::assistant(Some(content.to_owned()), Vec::new()));
                }
            }
            index = following;
            continue;
        }
        if matches!(role, Some("user" | "assistant")) {
            if let Some(content) = message.get("content").and_then(Value::as_str) {
                if !content.is_empty() {
                    out.push(if role == Some("user") {
                        Message::user(content)
                    } else {
                        Message::assistant(Some(content.to_owned()), Vec::new())
                    });
                }
            }
        }
        index += 1;
    }
    if out.is_empty() {
        out.push(Message::user("(restored session)"));
    }
    out
}

fn parse_tool_calls(value: Option<&Value>) -> (Vec<ToolCall>, Vec<String>) {
    let mut calls = Vec::new();
    let mut ids = Vec::new();
    let Some(entries) = value.and_then(Value::as_array) else {
        return (calls, ids);
    };
    for entry in entries {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(function) = entry.get("function").and_then(Value::as_object) else {
            continue;
        };
        let (Some(name), Some(arguments)) = (
            function.get("name").and_then(Value::as_str),
            function.get("arguments").and_then(Value::as_str),
        ) else {
            continue;
        };
        let kind = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("function")
            .to_owned();
        ids.push(id.to_owned());
        calls.push(ToolCall {
            id: id.to_owned(),
            kind,
            function: FunctionCall {
                name: name.to_owned(),
                arguments: arguments.to_owned(),
            },
        });
    }
    (calls, ids)
}

fn read_limited(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).map_err(|error| anyhow::anyhow!("cannot read file: {error}"))?;
    let mut raw = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|error| anyhow::anyhow!("cannot read file: {error}"))?;
    if raw.len() as u64 > MAX_FILE_BYTES {
        bail!("file too large to be a session");
    }
    Ok(raw)
}

fn validate(raw: &[u8]) -> Result<Value> {
    let data: Value =
        serde_json::from_slice(raw).map_err(|error| anyhow::anyhow!("not valid JSON: {error}"))?;
    let Some(object) = data.as_object() else {
        bail!("unknown or missing session version");
    };
    if object.get("version").and_then(Value::as_u64) != Some(VERSION) {
        bail!("unknown or missing session version");
    }
    if !object.get("messages").is_some_and(Value::is_array) {
        bail!("'messages' is not a list");
    }
    Ok(data)
}

/// Writes an explicit export file (not an autosave slot).
/// Numbered session list shared by `/sessions`, the resume picker and the rail.
pub fn numbered(found: &[(SystemTime, String)]) -> Vec<String> {
    if found.is_empty() {
        return vec!["no saved sessions".to_owned()];
    }
    found
        .iter()
        .take(15)
        .enumerate()
        .map(|(index, (_, name))| format!("{:>2}. {name}", index + 1))
        .collect()
}

pub fn export(messages: &[Message], settings: &SessionSettings, path: &Path) -> Result<()> {
    let payload = SessionFile {
        version: VERSION,
        saved_at: timestamp("%Y-%m-%dT%H:%M:%S"),
        settings,
        messages,
    };
    let bytes = serde_json::to_vec(&payload).context("could not encode session")?;
    atomic::write_atomic(path, &bytes).with_context(|| format!("cannot write {}", path.display()))
}

/// Expands a leading `~` (the only form used by the interactive commands).
pub fn expand_user(path: &str) -> PathBuf {
    if path == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }
    let rest = path.strip_prefix("~/").or_else(|| {
        #[cfg(windows)]
        {
            path.strip_prefix("~\\")
        }
        #[cfg(not(windows))]
        {
            None
        }
    });
    if let (Some(rest), Some(home)) = (rest, home_dir()) {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// Creates the timestamp-prefixed autosave file name from the first user turn.
pub fn autosave_name(messages: &[Message]) -> String {
    let first = messages.iter().find_map(|message| match message {
        Message::User { content } if !content.trim().is_empty() => Some(content.trim()),
        _ => None,
    });
    let line = first
        .and_then(|text| text.lines().next())
        .unwrap_or_default();
    let slug = slugify(line, 40);
    let stamp = timestamp("%Y%m%d-%H%M%S");
    if slug.is_empty() {
        format!("{AUTOSAVE_PREFIX}{stamp}.json")
    } else {
        format!("{AUTOSAVE_PREFIX}{stamp}-{slug}.json")
    }
}

fn slugify(name: &str, max_chars: usize) -> String {
    let mut slug = String::new();
    let mut separator = false;
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            if separator && !slug.is_empty() {
                slug.push('-');
            }
            separator = false;
            slug.push(character.to_ascii_lowercase());
        } else {
            separator = true;
        }
        if slug.len() >= max_chars {
            break;
        }
    }
    slug.trim_matches('-').to_owned()
}

/// Turns user input into a safe session filename.
pub fn named(name: &str) -> String {
    let slug = slugify(name, usize::MAX);
    if slug.is_empty() {
        format!("{}.json", timestamp("%Y%m%d-%H%M%S"))
    } else {
        format!("{slug}.json")
    }
}

fn timestamp(format: &str) -> String {
    Local::now().format(format).to_string()
}

fn default_sessions_dir() -> PathBuf {
    state_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("sessions")
}

/// Overrides the state root (sessions and user skills). Tests and portable
/// installs use it to keep everything under one directory.
pub const STATE_DIR_ENV: &str = "HARNATS_STATE_DIR";

/// Root for state: sessions and user skills. macOS uses Application Support,
/// Linux and the BSDs follow `XDG_STATE_HOME` (default `~/.local/state`), and
/// Windows keeps `~/.harnais` so an existing install does not move.
pub(crate) fn state_dir() -> Option<PathBuf> {
    let home = home_dir();
    let xdg = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let overridden = env::var_os(STATE_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    state_dir_for(
        home.as_deref(),
        xdg.as_deref(),
        overridden.as_deref(),
        cfg!(target_os = "macos"),
        cfg!(windows),
    )
}

fn state_dir_for(
    home: Option<&Path>,
    xdg_state: Option<&Path>,
    override_dir: Option<&Path>,
    macos: bool,
    windows: bool,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir {
        return Some(dir.to_path_buf());
    }
    let home = home?;
    if macos {
        return Some(
            home.join("Library")
                .join("Application Support")
                .join("harnais"),
        );
    }
    if windows {
        return Some(home.join(".harnais"));
    }
    Some(match xdg_state {
        Some(xdg) => xdg.join("harnais"),
        None => home.join(".local").join("state").join("harnais"),
    })
}

/// Copies the old `~/.harnais` sessions and skills into the native state root
/// once. Nothing is deleted, and an existing file in the new root wins.
pub fn migrate_legacy_state() {
    let Some(home) = home_dir() else {
        return;
    };
    let legacy = home.join(".harnais");
    let Some(state) = state_dir() else {
        return;
    };
    if state == legacy {
        return;
    }
    for part in ["sessions", "skills"] {
        let _ = copy_missing(&legacy.join(part), &state.join(part));
    }
}

fn copy_missing(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_missing(&entry.path(), &target)?;
        } else if kind.is_file() && !target.exists() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let drive = env::var_os("HOMEDRIVE")?;
                let path = env::var_os("HOMEPATH")?;
                Some(PathBuf::from(drive).join(path))
            })
            .or_else(|| env::var_os("HOME").map(PathBuf::from))
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;
    use serde_json::json;

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    fn store() -> (SessionStore, PathBuf) {
        let path = temp_dir("sessions");
        (SessionStore::new(&path), path)
    }

    #[test]
    fn one_process_holds_the_session_directory() {
        let dir = temp_dir("session-lock");
        let lock = SessionLock::acquire(&dir).unwrap();
        let error = SessionLock::acquire(&dir)
            .err()
            .expect("a second instance must be refused")
            .to_string();
        assert!(
            error.contains("another harnais is already using"),
            "{error}"
        );
        drop(lock);
        assert!(
            SessionLock::acquire(&dir).is_ok(),
            "a normal exit must release the directory"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lock_from_a_dead_process_is_reclaimed() {
        use std::process::Command;
        let dir = temp_dir("dead-lock");
        fs::create_dir_all(&dir).unwrap();
        let mut command = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            command.args(["/C", "exit"]);
        }
        let mut child = command.spawn().expect("spawn a short-lived process");
        let pid = child.id();
        child.wait().unwrap();
        fs::write(dir.join(".harnais.lock"), pid.to_string()).unwrap();
        assert!(
            SessionLock::acquire(&dir).is_ok(),
            "a killed process must not block the next start"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unreadable_lock_is_treated_as_stale() {
        let dir = temp_dir("broken-lock");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".harnais.lock"), "not a pid").unwrap();
        assert!(SessionLock::acquire(&dir).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_state_dir_follows_the_host_convention() {
        let home = Path::new("/home/ada");
        let xdg = Path::new("/xdg/state");
        let override_dir = Path::new("/opt/harnais");

        assert_eq!(
            state_dir_for(Some(home), Some(xdg), None, true, false),
            Some(
                home.join("Library")
                    .join("Application Support")
                    .join("harnais")
            )
        );
        assert_eq!(
            state_dir_for(Some(home), Some(xdg), None, false, false),
            Some(xdg.join("harnais"))
        );
        assert_eq!(
            state_dir_for(Some(home), None, None, false, false),
            Some(home.join(".local").join("state").join("harnais"))
        );
        assert_eq!(
            state_dir_for(Some(home), Some(xdg), None, false, true),
            Some(home.join(".harnais"))
        );
        assert_eq!(
            state_dir_for(Some(home), Some(xdg), Some(override_dir), true, false),
            Some(override_dir.to_path_buf())
        );
        assert_eq!(state_dir_for(None, None, None, false, false), None);
    }

    #[test]
    fn legacy_sessions_are_copied_without_overwriting() {
        let root = temp_dir("state-migration");
        let legacy = root.join("legacy");
        let state = root.join("state");
        fs::create_dir_all(legacy.join("sessions")).unwrap();
        fs::create_dir_all(legacy.join("skills").join("review")).unwrap();
        fs::write(legacy.join("sessions").join("old.json"), "old").unwrap();
        fs::write(legacy.join("sessions").join("kept.json"), "legacy").unwrap();
        fs::write(
            legacy.join("skills").join("review").join("SKILL.md"),
            "skill",
        )
        .unwrap();
        fs::create_dir_all(state.join("sessions")).unwrap();
        fs::write(state.join("sessions").join("kept.json"), "native").unwrap();

        for part in ["sessions", "skills"] {
            copy_missing(&legacy.join(part), &state.join(part)).unwrap();
        }

        assert_eq!(
            fs::read_to_string(state.join("sessions").join("old.json")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(state.join("sessions").join("kept.json")).unwrap(),
            "native"
        );
        assert_eq!(
            fs::read_to_string(state.join("skills").join("review").join("SKILL.md")).unwrap(),
            "skill"
        );
        assert!(legacy.join("sessions").join("old.json").is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sanitize_drops_unanswered_tool_calls() {
        let messages = vec![
            user("hi"),
            json!({"role": "assistant", "content": "thinking", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}
            ]}),
        ];
        let clean = sanitize(&messages);
        assert_eq!(
            clean,
            vec![
                Message::user("hi"),
                Message::assistant(Some("thinking".into()), Vec::new()),
            ]
        );
    }

    #[test]
    fn sanitize_keeps_complete_tool_exchange() {
        let messages = vec![
            user("hi"),
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
                {"id": "c2", "type": "function", "function": {"name": "bash", "arguments": "{}"}}
            ]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "one"}),
            json!({"role": "tool", "tool_call_id": "c2", "content": "two"}),
        ];
        let clean = sanitize(&messages);
        assert_eq!(clean.len(), 4);
        assert!(
            matches!(&clean[1], Message::Assistant { content: None, tool_calls } if tool_calls.len() == 2)
        );
        assert_eq!(clean[2], Message::tool("c1", "one"));
        assert_eq!(clean[3], Message::tool("c2", "two"));
    }

    #[test]
    fn sanitize_duplicate_call_ids_do_not_validate_exchange() {
        let messages = vec![
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}
            ]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "one"}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "duplicate"}),
        ];
        assert_eq!(
            sanitize(&messages),
            vec![Message::user("(restored session)")]
        );
    }

    #[test]
    fn sanitize_partial_results_keeps_answered_drops_orphans() {
        let messages = vec![
            json!({"role": "assistant", "content": "partial", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}},
                {"id": "c2", "type": "function", "function": {"name": "bash", "arguments": "{}"}}
            ]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "one"}),
            user("next"),
        ];
        assert_eq!(
            sanitize(&messages),
            vec![
                Message::assistant(Some("partial".into()), Vec::new()),
                Message::user("next")
            ]
        );
    }

    #[test]
    fn sanitize_drops_garbage_and_orphan_tool_message() {
        let messages = vec![
            json!("nope"),
            json!(42),
            json!({"role": "tool", "tool_call_id": "x", "content": "orphan"}),
            json!({"role": "assistant"}),
            json!({"content": "no role"}),
            user("real"),
        ];
        assert_eq!(sanitize(&messages), vec![Message::user("real")]);
    }

    #[test]
    fn sanitize_always_returns_something() {
        let restored = vec![Message::user("(restored session)")];
        assert_eq!(sanitize(&[]), restored);
        assert_eq!(sanitize(&[Value::Null, json!({}), json!([])]), restored);
    }

    #[test]
    fn save_load_roundtrip_with_settings() {
        let (store, dir) = store();
        let messages = vec![Message::system("old-system"), Message::user("hi")];
        let settings = SessionSettings {
            model: Some("test-model".into()),
            thinking_level: Some(Some("low".into())),
            permissions: Some("excluded".into()),
            cwd: None,
        };
        let path = store.save(&messages, "t.json", &settings).expect("save");
        let mut loaded_settings = SessionSettings::default();
        let loaded = store.load(&path, Some(&mut loaded_settings)).expect("load");
        assert_eq!(loaded[0], Message::system(SYSTEM));
        assert_eq!(&loaded[1..], &messages[1..]);
        assert_eq!(loaded_settings, settings);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn thinking_off_roundtrips_as_null_not_missing() {
        let (store, dir) = store();
        let settings = SessionSettings {
            model: Some("m".into()),
            thinking_level: Some(None),
            permissions: Some("allow".into()),
            cwd: None,
        };
        let path = store
            .save(&[Message::user("hi")], "off.json", &settings)
            .expect("save");
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["settings"]["thinking_level"], Value::Null);
        assert!(raw["settings"].get("cwd").is_none());
        let mut loaded = SessionSettings::default();
        store.load(&path, Some(&mut loaded)).unwrap();
        assert_eq!(loaded.thinking_level, Some(None));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_settings_field_does_not_discard_valid_ones() {
        let settings = SessionSettings::from_value(&json!({
            "model": ["not", "a", "string"],
            "thinking_level": "low",
            "permissions": 42
        }));
        assert_eq!(settings.model, None);
        assert_eq!(settings.thinking_level, Some(Some("low".to_owned())));
        assert_eq!(settings.permissions, None);
        assert_eq!(
            SessionSettings::from_value(&json!(null)),
            SessionSettings::default()
        );
    }

    #[test]
    fn load_rejects_bad_files() {
        let (store, dir) = store();
        let cases = [
            ("broken.json", b"{not json".to_vec()),
            (
                "wrongversion.json",
                br#"{"version": 99, "messages": []}"#.to_vec(),
            ),
            ("noversion.json", b"{}".to_vec()),
            ("nomessages.json", br#"{"version": 1}"#.to_vec()),
        ];
        for (name, raw) in cases {
            let path = dir.join(name);
            fs::write(&path, raw).unwrap();
            assert!(
                store.load(&path, None).is_err(),
                "{name} should have failed"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn load_rejects_a_session_larger_than_the_import_limit() {
        let (store, dir) = store();
        let path = dir.join("oversized.json");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(
            store.load(&path, None).unwrap_err().to_string(),
            "file too large to be a session"
        );
    }

    #[test]
    fn save_is_atomic_and_cleans_temp() {
        let (store, dir) = store();
        store
            .save(&[Message::user("a")], "t.json", &SessionSettings::default())
            .unwrap();
        store
            .save(&[Message::user("b")], "t.json", &SessionSettings::default())
            .unwrap();
        let raw: Value = serde_json::from_slice(&fs::read(dir.join("t.json")).unwrap()).unwrap();
        assert_eq!(raw["messages"].as_array().unwrap()[0]["content"], "b");
        assert!(!fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".tmp-")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn list_sessions_is_newest_first_and_named_slugs_input() {
        let (store, dir) = store();
        assert!(store.list().is_empty());
        store
            .save(&[], "a.json", &SessionSettings::default())
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        store
            .save(&[], "b.json", &SessionSettings::default())
            .unwrap();
        let names: Vec<String> = store.list().into_iter().map(|(_, name)| name).collect();
        assert_eq!(names, vec!["b.json", "a.json"]);
        let _ = fs::remove_dir_all(dir);
        assert_eq!(named("My Cool Session!!"), "my-cool-session.json");
        assert!(named("///").ends_with(".json"));
        assert_eq!(named("  a__b  "), "a__b.json");
        assert_eq!(named("--edge--"), "edge.json");
        assert!(!named("---").starts_with('-'));
    }

    #[test]
    fn every_save_gets_a_fresh_temp_file() {
        let (store, dir) = store();
        // Back-to-back autosaves used to collide on one temp name and fail.
        for round in 0..250 {
            store
                .save(
                    &[Message::user(round.to_string())],
                    CURRENT,
                    &SessionSettings::default(),
                )
                .expect("autosave");
        }
        let raw: Value = serde_json::from_slice(&fs::read(dir.join(CURRENT)).unwrap()).unwrap();
        assert_eq!(raw["messages"][0]["content"], "249");
        assert!(!fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".tmp-")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_directory_lists_nothing() {
        let path = temp_dir("sessions").join("absent");
        let store = SessionStore::new(&path);
        assert!(store.list().is_empty());
        assert!(store.find("anything").is_none());
    }

    #[test]
    fn autosaves_first_turn_to_a_timestamped_conversation_file() {
        let (store, dir) = store();
        let mut target = None;
        let path = store
            .autosave_into(
                &mut target,
                &[Message::user("fix window resize")],
                &SessionSettings::default(),
            )
            .unwrap();
        let filename = path.file_name().unwrap().to_string_lossy();
        assert!(filename.starts_with(AUTOSAVE_PREFIX));
        assert!(filename.ends_with("-fix-window-resize.json"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn every_turn_of_one_conversation_overwrites_the_same_autosave() {
        let (store, dir) = store();
        let mut target = None;
        let mut messages = vec![Message::user("fix window resize")];
        let first = store
            .autosave_into(&mut target, &messages, &SessionSettings::default())
            .unwrap();
        // A later turn used to mint a new timestamped file every time.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        messages.push(Message::assistant(Some("done".into()), Vec::new()));
        messages.push(Message::user("and the status bar"));
        let second = store
            .autosave_into(&mut target, &messages, &SessionSettings::default())
            .unwrap();
        assert_eq!(first, second, "one conversation must keep one autosave");
        assert_eq!(store.list().len(), 1);
        let raw: Value = serde_json::from_slice(&fs::read(&second).unwrap()).unwrap();
        assert_eq!(raw["messages"].as_array().unwrap().len(), 3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_unique_partial_names_but_rejects_ambiguous_names() {
        let (store, dir) = store();
        store
            .save(
                &[],
                "20261205-fix-provider.json",
                &SessionSettings::default(),
            )
            .unwrap();
        store
            .save(&[], "20261205-fix-ui.json", &SessionSettings::default())
            .unwrap();

        assert_eq!(
            store.find("fix-provider"),
            Some(dir.join("20261205-fix-provider.json"))
        );
        assert!(store.find("fix").is_none());
        assert!(store.find("missing").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn numbered_list_marks_choices_and_handles_an_empty_list() {
        let found = vec![(SystemTime::now(), "autosave-one.json".to_owned())];
        assert_eq!(numbered(&found), vec![" 1. autosave-one.json"]);
        assert_eq!(numbered(&[]), vec!["no saved sessions"]);
    }

    #[test]
    fn prunes_old_autosaves_but_keeps_named_sessions() {
        let (store, dir) = store();
        for name in [
            "autosave-1.json",
            "autosave-2.json",
            "autosave-3.json",
            "named.json",
        ] {
            store
                .save(&[Message::user(name)], name, &SessionSettings::default())
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(store.prune_autosaves(2), 1);
        let names: Vec<String> = store.list().into_iter().map(|(_, name)| name).collect();
        assert_eq!(
            names,
            vec!["named.json", "autosave-3.json", "autosave-2.json"]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pruning_never_deletes_the_protected_active_autosave() {
        let (store, dir) = store();
        let active = "autosave-active.json";
        store
            .save(
                &[Message::user("active")],
                active,
                &SessionSettings::default(),
            )
            .unwrap();
        // The active conversation is now the oldest of four autosaves. A plain
        // keep-one prune would delete the file the user just resumed.
        for name in ["autosave-new-1.json", "autosave-new-2.json"] {
            std::thread::sleep(std::time::Duration::from_millis(20));
            store
                .save(&[Message::user(name)], name, &SessionSettings::default())
                .unwrap();
        }
        assert_eq!(store.prune_autosaves_except(1, Some(active)), 1);
        assert!(dir.join(active).is_file(), "the active session was pruned");
        assert!(dir.join("autosave-new-2.json").is_file());
        assert!(!dir.join("autosave-new-1.json").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn renames_and_removes_saved_sessions() {
        let (store, dir) = store();
        store
            .save(
                &[Message::user("hi")],
                "old.json",
                &SessionSettings::default(),
            )
            .unwrap();
        let renamed = store.rename("old.json", "new name").unwrap();
        assert_eq!(renamed.file_name().unwrap(), "new-name.json");
        assert!(store.find("old").is_none());
        assert!(store.find("new-name").is_some());
        store.remove("new-name.json").unwrap();
        assert!(store.find("new-name").is_none());
        assert!(store.remove("missing.json").is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
