//! Command-level operations shared by the full-screen shell and the classic
//! REPL: session settings, autosave, compaction, export and import.
//!
//! Both front ends used to carry their own copy of this logic. The copies
//! drifted (silent directory failures, different messages), so the operations
//! live here and return plain results; each UI decides how to show them.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::{
    config::Config,
    provider::{Message, Provider, SYSTEM},
    sessions::{self, SessionSettings, SessionStore, CURRENT},
};

/// The process working directory, which a resumed session may have changed.
pub fn current_cwd(fallback: &Path) -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| fallback.to_path_buf())
}

/// The settings stored with a saved session.
pub fn session_settings(config: &Config, cwd: &Path) -> SessionSettings {
    SessionSettings {
        model: Some(config.model.clone()),
        thinking_level: Some(config.thinking_level.clone()),
        permissions: Some(config.permissions.as_str().to_owned()),
        cwd: Some(cwd.to_string_lossy().into_owned()),
    }
}

/// Saves the conversation into its autosave slot, or into `current.json` before
/// the first user turn. One name per conversation: deriving it per turn would
/// scatter a single conversation across one file per turn.
pub fn autosave(
    store: &SessionStore,
    messages: &[Message],
    settings: &SessionSettings,
    name: &mut Option<String>,
) -> Result<()> {
    if messages
        .iter()
        .any(|message| matches!(message, Message::User { .. }))
    {
        store.autosave_into(name, messages, settings).map(|_| ())
    } else {
        store.save(messages, CURRENT, settings).map(|_| ())
    }
}

/// `/compact`: replaces the history with a model-written summary so a long
/// session can continue instead of hitting a context error.
///
/// Keeps the latest user turn verbatim: summarizing it away made the model
/// forget the request it had just answered.
pub fn compact(messages: &mut Vec<Message>, provider: &Provider) -> Result<String, String> {
    let Some(last_user) = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
    else {
        return Err("nothing to compact".to_owned());
    };
    if last_user <= 1 {
        return Err("nothing to compact".to_owned());
    }
    let tail = messages[last_user..].to_vec();
    let mut request = vec![messages[0].clone()];
    request.extend_from_slice(&messages[1..last_user]);
    request.push(Message::system(
        "Summarize the conversation above for your own future use. Keep the user's goal, decisions, files touched, commands and their results, and what remains to do. Be concise but complete.",
    ));
    match provider.complete(&request, &[], false, |_| {}) {
        Ok(response) if !response.content.trim().is_empty() => {
            let summary = response.content.trim().to_owned();
            messages.clear();
            messages.push(Message::system(SYSTEM));
            messages.push(Message::system(format!(
                "Summary of the earlier conversation:\n\n{summary}"
            )));
            messages.extend(tail);
            Ok(format!(
                "compacted into a {} character summary",
                summary.len()
            ))
        }
        Ok(_) => Err("compact returned an empty summary; context unchanged".to_owned()),
        Err(error) => Err(format!("cannot compact: {error}")),
    }
}

/// `/export <file>` and `/session export <file>`.
pub fn export(
    messages: &[Message],
    settings: &SessionSettings,
    path: &str,
) -> Result<PathBuf, String> {
    // `std::path::absolute` is Python's `os.path.abspath`: it anchors a
    // relative path at the working directory and normalizes `.` and `..`
    // without resolving symlinks.
    let target = std::path::absolute(sessions::expand_user(path))
        .map_err(|error| format!("cannot export: {error:#}"))?;
    sessions::export(messages, settings, &target)
        .map_err(|error| format!("cannot export: {error:#}"))?;
    Ok(target)
}

/// Reads a session file without touching the live conversation.
pub fn load_session(
    store: &SessionStore,
    path: &str,
) -> Result<(Vec<Message>, SessionSettings, PathBuf), String> {
    let source = std::path::absolute(sessions::expand_user(path))
        .map_err(|error| format!("cannot import: {error:#}"))?;
    let mut settings = SessionSettings::default();
    let messages = store
        .load(&source, Some(&mut settings))
        .map_err(|error| format!("cannot import: {error:#}"))?;
    Ok((messages, settings, source))
}

/// Applies settings stored with a resumed or imported session.
///
/// `restore_model` is false for the classic REPL, which deliberately keeps the
/// active model, and true for the full-screen shell, which owns its rail.
pub fn apply_session_settings(
    config: &mut Config,
    provider: &Provider,
    settings: &SessionSettings,
    restore_model: bool,
) -> Result<()> {
    if restore_model {
        if let Some(model) = settings.model.as_deref() {
            config.model = model.to_owned();
        }
    }
    if let Some(level) = &settings.thinking_level {
        if level
            .as_deref()
            .is_none_or(|level| crate::config::LEVELS.contains(&level))
        {
            config.thinking_level = level.clone();
        }
    }
    if let Some(mode) = settings
        .permissions
        .as_deref()
        .and_then(crate::tools::PermissionMode::parse)
    {
        config.permissions = mode;
    }
    if let Some(directory) = settings.cwd.as_deref() {
        let path = Path::new(directory);
        if path.is_dir() {
            std::env::set_current_dir(path)
                .with_context(|| format!("could not restore session directory {directory}"))?;
            // Project instructions follow the session's directory, not the
            // one the process happened to start in.
            config.working_dir = path.to_path_buf();
        }
    }
    provider.update_config(config.clone())
}
