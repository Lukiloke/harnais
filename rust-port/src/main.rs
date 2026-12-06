mod agent;
mod atomic;
mod commands;
mod config;
mod guard;
mod provider;
mod render;
mod sessions;
mod statusbar;
mod subagents;
#[cfg(test)]
mod test_support;
mod tools;
mod ui;
mod width;

use anyhow::{Context, Result};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Instant, SystemTime},
};

use commands::{
    Command, EXPORT_USAGE, HELP, IMPORT_USAGE, PERMISSIONS_USAGE, SESSION_USAGE, SUBAGENTS_USAGE,
    THINK_USAGE,
};
use config::{Config, LEVELS};
use provider::{Message, Provider, SYSTEM};
use render::DIM;
use sessions::{named, SessionSettings, SessionStore, CURRENT};
use subagents::SubagentManager;
use tools::PermissionMode;
use ui::{editor, read_prompt};

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("harness: {error:#}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<i32> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if help_requested(&args) {
        println!("{USAGE}");
        return Ok(0);
    }
    let directory = env::current_dir().context("could not determine current directory")?;
    let config = Config::discover(&directory)?;
    let headless = args.iter().any(|arg| arg == "--headless");
    if headless {
        args.retain(|arg| arg != "--headless");
        run_headless_cli(args, config)
    } else {
        run_interactive(config, directory)
    }
}

const HEADLESS_USAGE: &str =
    "usage: harnais --headless \"task\" [--context file] [--permissions allow|excluded|override]";
const USAGE: &str = "usage: harnais                         start the interactive session\n       harnais --headless \"task\" [--context file] [--permissions allow|excluded|override]";

struct HeadlessArgs {
    permission: PermissionMode,
    context_path: Option<String>,
    task: String,
}

fn wants_help(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--help" || arg == "-h")
}

/// In headless mode every remaining word is task text, so a literal `--help`
/// there must not hijack the run.
fn help_requested(args: &[String]) -> bool {
    !args.iter().any(|arg| arg == "--headless") && wants_help(args)
}

fn parse_headless_args(mut args: Vec<String>) -> Result<HeadlessArgs, String> {
    // The mode flag selects the branch; it is not part of the task text.
    args.retain(|arg| arg != "--headless");
    let mut permission = PermissionMode::Override;
    if let Some(index) = args.iter().position(|arg| arg == "--permissions") {
        let parsed = args
            .get(index + 1)
            .and_then(|value| PermissionMode::parse(value));
        let Some(parsed) = parsed else {
            return Err("--permissions needs one of: allow|excluded|override".into());
        };
        permission = parsed;
        args.drain(index..=index + 1);
    }

    let mut context_path = None;
    if let Some(index) = args.iter().position(|arg| arg == "--context") {
        if index + 1 >= args.len() {
            return Err("--context needs a file argument".into());
        }
        context_path = Some(args.remove(index + 1));
        args.remove(index);
    }
    if args.is_empty() {
        return Err(HEADLESS_USAGE.into());
    }
    Ok(HeadlessArgs {
        permission,
        context_path,
        task: args.join(" "),
    })
}

fn run_headless_cli(args: Vec<String>, config: Config) -> Result<i32> {
    let options = match parse_headless_args(args) {
        Ok(options) => options,
        Err(message) => return usage_error(&message),
    };
    let config = config.with_permissions(options.permission);
    let context = match options.context_path {
        Some(path) => match fs::read_to_string(&path) {
            // Python opens the context in text mode; normalize CRLF/lone CR.
            Ok(text) => Some(text.replace("\r\n", "\n").replace('\r', "\n")),
            Err(error) => return usage_error(&format!("cannot read context file: {error}")),
        },
        None => None,
    };

    let prompt = options.task;
    let provider = Provider::new(config.clone())?;
    let subagents = SubagentManager::new(provider.clone(), config.clone(), true);
    let started = Instant::now();
    let summary = agent::run_headless(&prompt, context.as_deref(), &provider, &config, &subagents)?;
    if subagents.has_agents() {
        eprintln!("waiting for subagents…");
        subagents.wait_all();
    }
    println!();
    println!("{summary}");
    eprintln!(
        "\n[headless: done in {:.0}s]",
        started.elapsed().as_secs_f64()
    );
    Ok(0)
}

fn usage_error(message: &str) -> Result<i32> {
    eprintln!("harness: {message}");
    Ok(2)
}

fn run_interactive(mut config: Config, directory: PathBuf) -> Result<i32> {
    let provider = Provider::new(config.clone())?;
    let subagents = SubagentManager::new(provider.clone(), config.clone(), false);
    if io::stdout().is_terminal() {
        // Windows must enable VT processing before the first styled byte;
        // the cached check also lets the status bar reuse the result.
        statusbar::ensure_ansi();
        print!("\x1b[2J\x1b[H");
        let _ = io::stdout().flush();
    }
    render::show_banner(&config.model);
    statusbar::enable(
        &config.model,
        config.thinking_level.as_deref().unwrap_or("off"),
        config.permissions.as_str(),
    );
    let _statusbar = StatusBarGuard;
    let store = SessionStore::default();
    if let Some((modified, name)) = store.list().first() {
        let minutes = modified
            .elapsed()
            .map(|age| (age.as_secs() as f64 / 60.0).round() as u64)
            .unwrap_or(0);
        println!("{DIM}· saved session available: /resume ({name}, {minutes} min old)\x1b[0m");
    }
    let mut messages = vec![Message::system(SYSTEM)];
    let mut save_warned = false;
    // Chosen once per conversation, like the reference's `_autosave_file`.
    let mut autosave_name: Option<String> = None;
    let mut session = editor().context("could not initialize terminal input")?;

    loop {
        let user = match read_prompt(&mut session) {
            Ok(user) => user,
            Err(
                rustyline::error::ReadlineError::Eof | rustyline::error::ReadlineError::Interrupted,
            ) => break,
            Err(error) => return Err(error).context("terminal input failed"),
        };
        match commands::parse(&user) {
            Command::Exit => break,
            // An empty line has no chat turn; it only gives a waiting
            // subagent a chance to ask for approval.
            Command::Empty => subagents.pump_permissions(&mut session),
            Command::Clear => {
                messages.clear();
                messages.push(Message::system(SYSTEM));
                if io::stdout().is_terminal() {
                    print!("\x1b[2J\x1b[H");
                }
                render::show_banner(&config.model);
                println!("{DIM}context cleared\x1b[0m");
                statusbar::repaint();
            }
            Command::Help => println!("{DIM}{HELP}\x1b[0m"),
            Command::Continue => {
                println!();
                agent::chat(
                    &mut messages,
                    Some("Continue."),
                    &provider,
                    &config,
                    &subagents,
                );
                autosave(
                    &store,
                    &messages,
                    &config,
                    &current_cwd(&directory),
                    &mut save_warned,
                    &mut autosave_name,
                );
                println!();
                println!();
            }
            Command::Think(level) => {
                let Some(level) = level.filter(|level| LEVELS.contains(level)) else {
                    println!("{DIM}{THINK_USAGE}\x1b[0m");
                    continue;
                };
                config.thinking_level = (level != "off").then(|| level.to_owned());
                provider.update_config(config.clone())?;
                subagents.update_config(config.clone());
                println!("{DIM}thinking: {level}\x1b[0m");
                statusbar::set_thinking(level);
            }
            Command::Permissions(mode) => {
                let Some(mode) = mode.and_then(PermissionMode::parse) else {
                    println!(
                        "{DIM}permissions: {} · {PERMISSIONS_USAGE}\x1b[0m",
                        config.permissions
                    );
                    continue;
                };
                let saved = config.save_permissions(mode, &current_cwd(&directory));
                // `save_permissions` applies the mode in memory before writing
                // the file, so the bar must follow even when persisting failed:
                // the message promises "this session only", and the session
                // really does use the new mode.
                statusbar::set_permissions(mode.as_str());
                match saved {
                    Ok(()) => println!("{DIM}permissions: {mode} (saved)\x1b[0m"),
                    Err(error) => println!(
                        "\x1b[31mcannot save permissions: {error}\x1b[0m\n{DIM}permissions: {mode} (this session only)\x1b[0m"
                    ),
                }
            }
            Command::SubagentStatus => {
                let lines = subagents.status_lines();
                if lines.is_empty() {
                    println!("{DIM}no subagents yet\x1b[0m");
                } else {
                    for line in lines {
                        println!("{DIM}{line}\x1b[0m");
                    }
                }
                println!(
                    "{DIM}default permissions: {} · change with /subagents perm allow|excluded|override\x1b[0m",
                    subagents.default_mode()
                );
            }
            Command::SubagentPermissions(mode) => match mode.and_then(PermissionMode::parse) {
                Some(mode) => {
                    config = config.with_subagent_permissions(mode);
                    subagents.update_config(config.clone());
                    println!("{DIM}subagent permissions: {mode}\x1b[0m");
                }
                None => println!("{DIM}{SUBAGENTS_USAGE}\x1b[0m"),
            },
            Command::Save(name) => {
                let name = if name.is_empty() {
                    CURRENT.to_owned()
                } else {
                    named(name)
                };
                match store.save(
                    &messages,
                    &name,
                    &session_settings(&config, &current_cwd(&directory)),
                ) {
                    Ok(_) => println!("{DIM}saved: {name}\x1b[0m"),
                    Err(error) => println!("\x1b[31mcannot save: {error:#}\x1b[0m"),
                }
            }
            Command::Resume(name) => {
                do_resume(
                    &mut messages,
                    &mut config,
                    &provider,
                    &store,
                    &subagents,
                    name,
                    &mut autosave_name,
                )?;
                update_statusbar(&config);
            }
            Command::Sessions => {
                resume_from_list(
                    &mut messages,
                    &mut config,
                    &provider,
                    &store,
                    &subagents,
                    &mut autosave_name,
                )?;
                update_statusbar(&config);
            }
            Command::Session(argument) => {
                let (sub, rest) = match argument.split_once(' ') {
                    Some((sub, rest)) => (sub, rest.trim()),
                    None => (argument, ""),
                };
                match sub {
                    "resume" => {
                        if rest.is_empty() {
                            resume_from_list(
                                &mut messages,
                                &mut config,
                                &provider,
                                &store,
                                &subagents,
                                &mut autosave_name,
                            )?;
                        } else {
                            do_resume(
                                &mut messages,
                                &mut config,
                                &provider,
                                &store,
                                &subagents,
                                rest,
                                &mut autosave_name,
                            )?;
                        }
                    }
                    "export" => {
                        if rest.is_empty() {
                            println!("{DIM}usage: /session export <file>\x1b[0m");
                        } else {
                            do_export(&messages, &config, &current_cwd(&directory), rest);
                        }
                    }
                    "import" => {
                        if rest.is_empty() {
                            println!("{DIM}usage: /session import <file>\x1b[0m");
                        } else {
                            do_import(
                                &mut messages,
                                &mut config,
                                &provider,
                                &subagents,
                                rest,
                                &mut autosave_name,
                            )?;
                        }
                    }
                    _ => println!("{DIM}{SESSION_USAGE}\x1b[0m"),
                }
                update_statusbar(&config);
            }
            Command::Export(path) => {
                if path.is_empty() {
                    println!("{DIM}{EXPORT_USAGE}\x1b[0m");
                } else {
                    do_export(&messages, &config, &current_cwd(&directory), path);
                }
            }
            Command::Import(path) => {
                if path.is_empty() {
                    println!("{DIM}{IMPORT_USAGE}\x1b[0m");
                    continue;
                }
                do_import(
                    &mut messages,
                    &mut config,
                    &provider,
                    &subagents,
                    path,
                    &mut autosave_name,
                )?;
                update_statusbar(&config);
            }
            Command::Chat(text) => {
                subagents.pump_permissions(&mut session);
                println!();
                // A cancelled turn is rolled back inside `agent::chat`; the
                // history before it is untouched and the REPL keeps running.
                if let Some(prompt) =
                    agent::chat(&mut messages, Some(text), &provider, &config, &subagents)
                {
                    println!("{DIM}{prompt}\x1b[0m");
                }
                autosave(
                    &store,
                    &messages,
                    &config,
                    &current_cwd(&directory),
                    &mut save_warned,
                    &mut autosave_name,
                );
                let busy = subagents.busy_names();
                if !busy.is_empty() {
                    println!(
                        "{DIM}· subagents still working: {} — listed by /subagents; ask me to check on them\x1b[0m",
                        busy.join(", ")
                    );
                }
                println!();
                println!();
            }
        }
    }
    Ok(0)
}

/// Releases the scroll region on every exit path, including errors.
struct StatusBarGuard;

impl Drop for StatusBarGuard {
    fn drop(&mut self) {
        statusbar::disable();
    }
}

/// The process working directory, which a resumed session may have changed.
fn current_cwd(fallback: &Path) -> PathBuf {
    env::current_dir().unwrap_or_else(|_| fallback.to_path_buf())
}

fn update_statusbar(config: &Config) {
    statusbar::set_thinking(config.thinking_level.as_deref().unwrap_or("off"));
    statusbar::set_permissions(config.permissions.as_str());
}

fn session_settings(config: &Config, cwd: &Path) -> SessionSettings {
    SessionSettings {
        model: Some(config.model.clone()),
        thinking_level: Some(config.thinking_level.clone()),
        permissions: Some(config.permissions.as_str().to_owned()),
        cwd: Some(cwd.to_string_lossy().into_owned()),
    }
}

/// Applies settings stored with a resumed or imported session.
fn apply_session_settings(
    config: &mut Config,
    provider: &Provider,
    settings: &SessionSettings,
) -> Result<()> {
    if let Some(level) = &settings.thinking_level {
        if level.as_deref().is_none_or(|level| LEVELS.contains(&level)) {
            config.thinking_level = level.clone();
        }
    }
    if let Some(mode) = settings
        .permissions
        .as_deref()
        .and_then(PermissionMode::parse)
    {
        config.permissions = mode;
    }
    if let Some(directory) = settings.cwd.as_deref() {
        if std::path::Path::new(directory).is_dir() {
            std::env::set_current_dir(directory)
                .with_context(|| format!("could not restore session directory {directory}"))?;
        }
    }
    provider.update_config(config.clone())
}

/// Autosaves the current context, warning at most once when persistence is unavailable.
fn autosave(
    store: &SessionStore,
    messages: &[Message],
    config: &Config,
    cwd: &Path,
    warned: &mut bool,
    name: &mut Option<String>,
) {
    let settings = session_settings(config, cwd);
    let result = if messages
        .iter()
        .any(|message| matches!(message, Message::User { .. }))
    {
        // One name per conversation; deriving it per turn scattered a
        // single conversation across one timestamped file per turn.
        store.autosave_into(name, messages, &settings)
    } else {
        store.save(messages, CURRENT, &settings)
    };
    if let Err(error) = result {
        if !*warned {
            println!("{DIM}· session persistence unavailable: {error:#}\x1b[0m");
            *warned = true;
        }
    }
}

fn confirm(message: &str) -> bool {
    print!("{message} [y/N] ");
    if io::stdout().flush().is_err() {
        return false;
    }
    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(_) => matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        Err(_) => false,
    }
}

/// Lists saved sessions and resumes the one selected by number; used by both
/// `/sessions` and `/session resume` without a name.
fn resume_from_list(
    messages: &mut Vec<Message>,
    config: &mut Config,
    provider: &Provider,
    store: &SessionStore,
    subagents: &SubagentManager,
    autosave_name: &mut Option<String>,
) -> Result<()> {
    let found = store.list();
    print_sessions(&found);
    if found.is_empty() {
        return Ok(());
    }
    print!("resume number [Enter to cancel] ");
    let _ = io::stdout().flush();
    let mut selection = String::new();
    let selected = match io::stdin().read_line(&mut selection) {
        Ok(_) => selection
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|index| (1..=found.len().min(15)).contains(index))
            .and_then(|index| found.get(index - 1)),
        Err(_) => None,
    };
    if let Some((_, name)) = selected {
        do_resume(
            messages,
            config,
            provider,
            store,
            subagents,
            name.strip_suffix(".json").unwrap_or(name),
            autosave_name,
        )?;
    } else {
        println!("{DIM}cancelled\x1b[0m");
    }
    Ok(())
}

fn do_resume(
    messages: &mut Vec<Message>,
    config: &mut Config,
    provider: &Provider,
    store: &SessionStore,
    subagents: &SubagentManager,
    name: &str,
    autosave_name: &mut Option<String>,
) -> Result<()> {
    let path = if name.is_empty() {
        match store.list().first() {
            Some((_, latest)) => store.dir().join(latest),
            None => {
                println!("{DIM}nothing to resume\x1b[0m");
                return Ok(());
            }
        }
    } else {
        match store.find(name) {
            Some(path) => path,
            None => {
                println!("{DIM}no session matching '{name}'\x1b[0m");
                return Ok(());
            }
        }
    };
    let interesting = messages
        .iter()
        .filter(|message| !matches!(message, Message::System { .. }))
        .count();
    if interesting > 0
        && !confirm(&format!(
            "replace current context ({interesting} messages)?"
        ))
    {
        return Ok(());
    }
    let mut settings = SessionSettings::default();
    let loaded = match store.load(&path, Some(&mut settings)) {
        Ok(loaded) => loaded,
        Err(error) => {
            println!("\x1b[31mcannot resume: {error:#}\x1b[0m");
            return Ok(());
        }
    };
    *messages = loaded;
    apply_session_settings(config, provider, &settings)?;
    subagents.update_config(config.clone());
    // The resumed file becomes the autosave target, so later turns update it
    // in place instead of overwriting an unrelated conversation's file.
    *autosave_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    println!(
        "{DIM}resumed: {} ({} messages)\x1b[0m",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        messages.len()
    );
    Ok(())
}

fn do_export(messages: &[Message], config: &Config, cwd: &Path, path: &str) {
    // `std::path::absolute` is Python's `os.path.abspath`: it anchors a
    // relative path at the working directory and normalizes `.` and `..`
    // without resolving symlinks.
    let target = match std::path::absolute(sessions::expand_user(path)) {
        Ok(target) => target,
        Err(error) => {
            println!("\x1b[31mcannot export: {error:#}\x1b[0m");
            return;
        }
    };
    if let Err(error) = sessions::export(messages, &session_settings(config, cwd), &target) {
        println!("\x1b[31mcannot export: {error:#}\x1b[0m");
        return;
    }
    println!("{DIM}exported: {}\x1b[0m", target.display());
}

fn do_import(
    messages: &mut Vec<Message>,
    config: &mut Config,
    provider: &Provider,
    subagents: &SubagentManager,
    path: &str,
    autosave_name: &mut Option<String>,
) -> Result<()> {
    let source = match std::path::absolute(sessions::expand_user(path)) {
        Ok(source) => source,
        Err(error) => {
            println!("\x1b[31mcannot import: {error:#}\x1b[0m");
            return Ok(());
        }
    };
    let mut settings = SessionSettings::default();
    let loaded = match SessionStore::default().load(&source, Some(&mut settings)) {
        Ok(loaded) => loaded,
        Err(error) => {
            println!("\x1b[31mcannot import: {error:#}\x1b[0m");
            return Ok(());
        }
    };
    if !confirm("replace current context?") {
        return Ok(());
    }
    *messages = loaded;
    apply_session_settings(config, provider, &settings)?;
    subagents.update_config(config.clone());
    // An import starts a new conversation: never overwrite the imported file.
    *autosave_name = None;
    println!(
        "{DIM}imported: {} ({} messages)\x1b[0m",
        source.display(),
        messages.len()
    );
    Ok(())
}

fn print_sessions(found: &[(SystemTime, String)]) {
    if found.is_empty() {
        println!("{DIM}no saved sessions\x1b[0m");
        return;
    }
    for (index, (_, name)) in found.iter().take(15).enumerate() {
        println!("{DIM}{:>2}. {name}\x1b[0m", index + 1);
    }
}

#[cfg(test)]
fn session_list_lines(found: &[(SystemTime, String)]) -> Vec<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sessions_list_numbers_choices_and_handles_empty_list() {
        let found = vec![(SystemTime::now(), "autosave-one.json".to_owned())];
        assert_eq!(session_list_lines(&found), vec![" 1. autosave-one.json"]);
        assert_eq!(session_list_lines(&[]), vec!["no saved sessions"]);
    }

    #[test]
    fn resumed_settings_apply_thinking_and_permissions_but_not_model() {
        let (mut config, dir) =
            crate::test_support::make_config("http://127.0.0.1:1/v1", json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let settings = SessionSettings {
            model: Some("another-model".to_owned()),
            thinking_level: Some(None),
            permissions: Some("override".to_owned()),
            cwd: None,
        };
        apply_session_settings(&mut config, &provider, &settings).unwrap();
        assert_eq!(config.thinking_level, None);
        assert_eq!(config.permissions, PermissionMode::Override);
        // Python keeps the active model rather than switching it per session.
        assert_eq!(config.model, "test-model");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn applies_saved_working_directory_when_it_exists() {
        let (mut config, root) =
            crate::test_support::make_config("http://127.0.0.1:1/v1", json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let previous = std::env::current_dir().unwrap();
        let target = root.join("session-cwd");
        std::fs::create_dir(&target).unwrap();
        let saved = session_settings(&config, &target);
        assert_eq!(
            saved.cwd.as_deref(),
            Some(target.to_string_lossy().as_ref())
        );
        let result = apply_session_settings(&mut config, &provider, &saved);
        let actual = std::env::current_dir().unwrap();
        // Saves and autosaves must record the directory the session moved to,
        // not the one the REPL started in.
        let stored = session_settings(&config, &current_cwd(&root));
        std::env::set_current_dir(previous).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        result.unwrap();
        assert_eq!(actual, target);
        assert_eq!(
            stored.cwd.as_deref(),
            Some(actual.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn ignores_missing_or_absent_saved_working_directory() {
        let (mut config, root) =
            crate::test_support::make_config("http://127.0.0.1:1/v1", json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let previous = std::env::current_dir().unwrap();
        let settings = SessionSettings {
            cwd: Some(root.join("missing").to_string_lossy().into_owned()),
            ..SessionSettings::default()
        };

        apply_session_settings(&mut config, &provider, &settings).unwrap();
        assert_eq!(std::env::current_dir().unwrap(), previous);
        apply_session_settings(&mut config, &provider, &SessionSettings::default()).unwrap();
        assert_eq!(std::env::current_dir().unwrap(), previous);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_stored_settings_are_ignored() {
        let (mut config, dir) =
            crate::test_support::make_config("http://127.0.0.1:1/v1", json!({}));
        config.thinking_level = Some("high".to_owned());
        let provider = Provider::new(config.clone()).unwrap();
        let settings = SessionSettings {
            model: None,
            thinking_level: Some(Some("bogus".to_owned())),
            permissions: Some("bogus".to_owned()),
            cwd: None,
        };
        apply_session_settings(&mut config, &provider, &settings).unwrap();
        assert_eq!(config.thinking_level.as_deref(), Some("high"));
        assert_eq!(config.permissions, PermissionMode::Allow);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn help_is_recognized_before_loading_config() {
        assert!(wants_help(&args(&["--help"])));
        assert!(wants_help(&args(&["-h"])));
        assert!(!wants_help(&args(&["--headless", "task"])));
        let headless_task = args(&["--headless", "fix", "the", "--help", "flag"]);
        assert!(!help_requested(&headless_task));
        assert!(help_requested(&args(&["--help"])));
    }

    #[test]
    fn headless_flag_is_not_part_of_the_task() {
        let parsed = parse_headless_args(args(&["--headless", "fix", "the", "bug"]))
            .expect("valid arguments");
        assert_eq!(parsed.task, "fix the bug");
    }

    #[test]
    fn headless_task_joins_words_and_takes_options_anywhere() {
        let parsed = parse_headless_args(args(&[
            "--permissions",
            "allow",
            "fix",
            "the",
            "--context",
            "notes.md",
            "bug",
        ]))
        .expect("valid arguments");
        assert_eq!(parsed.permission, PermissionMode::Allow);
        assert_eq!(parsed.context_path.as_deref(), Some("notes.md"));
        assert_eq!(parsed.task, "fix the bug");
    }

    #[test]
    fn headless_defaults_to_override_without_context() {
        let parsed = parse_headless_args(args(&["task"])).expect("valid arguments");
        assert_eq!(parsed.permission, PermissionMode::Override);
        assert!(parsed.context_path.is_none());
    }

    #[test]
    fn headless_rejects_invalid_or_missing_option_values() {
        let message = "--permissions needs one of: allow|excluded|override";
        assert_eq!(
            parse_headless_args(args(&["--permissions", "bogus", "task"])).err(),
            Some(message.to_string())
        );
        assert_eq!(
            parse_headless_args(args(&["task", "--permissions"])).err(),
            Some(message.to_string())
        );
        assert_eq!(
            parse_headless_args(args(&["task", "--context"])).err(),
            Some("--context needs a file argument".to_string())
        );
    }

    #[test]
    fn headless_requires_a_task() {
        assert_eq!(
            parse_headless_args(args(&["--permissions", "excluded"])).err(),
            Some(HEADLESS_USAGE.to_string())
        );
    }
}
