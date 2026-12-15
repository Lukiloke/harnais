mod agent;
mod atomic;
mod commands;
mod config;
#[cfg(test)]
mod e2e;
mod guard;
mod ops;
mod provider;
mod render;
mod sessions;
mod skills;
mod statusbar;
mod subagents;
#[cfg(test)]
mod test_support;
mod theme;
mod tools;
mod tui;
mod ui;
mod web;
mod web_assets;
mod width;
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
mod window;

use anyhow::{Context, Result};
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Instant, SystemTime},
};

use commands::{
    Command, EXPORT_USAGE, HELP, IMPORT_USAGE, MODEL_USAGE, PERMISSIONS_USAGE, SESSION_USAGE,
    SKILLS_USAGE, SKILL_USAGE, SUBAGENTS_USAGE, THEME_USAGE, THINK_USAGE,
};
use config::{Config, LEVELS};
use provider::{Message, Provider, SYSTEM};
use render::DIM;
use sessions::{named, SessionSettings, SessionStore, CURRENT};
use skills::{Skill, SkillStore};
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
    if version_requested(&args) {
        println!("harnais {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let directory = env::current_dir().context("could not determine current directory")?;
    sessions::migrate_legacy_state();
    // One process per session directory: two autosavers would overwrite each
    // other. The guard lives until `run` returns.
    let _session_lock = sessions::SessionLock::acquire(SessionStore::default().dir())
        .context("could not lock the session directory")?;
    let mut config = Config::discover(&directory)?;
    let headless = args.iter().any(|arg| arg == "--headless");
    if args.iter().any(|arg| arg == "--no-instructions") {
        args.retain(|arg| arg != "--no-instructions");
        config = config.with_instructions(false);
    }
    if let Some(model) = take_option(&mut args, "--model") {
        config.model = model;
    } else if args.iter().any(|arg| arg == "--model") {
        return usage_error(MODEL_USAGE);
    }
    if headless {
        let yes = args.iter().any(|arg| arg == "--yes");
        let json = args.iter().any(|arg| arg == "--json");
        args.retain(|arg| arg != "--headless" && arg != "--yes");
        if yes {
            config = config.with_permissions(PermissionMode::Override);
        }
        return match run_headless_cli(args, config, json) {
            Ok(code) => Ok(code),
            // Machine callers get one JSON object on stdout and a stable
            // status, not the human error banner.
            Err(error) if json => {
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "error": format!("{error:#}")})
                );
                Ok(1)
            }
            Err(error) => Err(error),
        };
    }
    if args.iter().any(|arg| arg == "--json") {
        return usage_error(&format!("--json needs --headless\n{USAGE}"));
    }
    let tui = args.iter().any(|arg| arg == "--tui" || arg == "--classic");
    if args.iter().any(|arg| arg == "--web") && tui {
        return usage_error(USAGE);
    }
    // The native window is the default for every launch, including a
    // double-click on the exe and a pipe. `--web` uses the browser; the
    // terminal shells are opt-in with `--tui` or `--classic`.
    if !tui {
        let window = args.iter().any(|arg| arg == "--window");
        let browser = args.iter().any(|arg| arg == "--web");
        let no_open = args.iter().any(|arg| arg == "--no-open");
        args.retain(|arg| arg != "--web" && arg != "--window" && arg != "--no-open");
        let port = if args.iter().any(|arg| arg == "--web-port") {
            match take_option(&mut args, "--web-port") {
                Some(value) => match value.parse::<u16>() {
                    Ok(port) => port,
                    Err(_) => return usage_error(WEB_USAGE),
                },
                None => return usage_error(WEB_USAGE),
            }
        } else {
            web::DEFAULT_PORT
        };
        let resume = take_resume(&mut args);
        if let Some(arg) = args.first() {
            return usage_error(&format!("unexpected argument '{arg}'\n{WEB_USAGE}"));
        }
        return match web_shell(window, browser, no_open, NATIVE_WINDOW) {
            Some(WebShell::Window) => web::run_window(config, directory, resume, port),
            Some(WebShell::Browser) => web::run(config, directory, resume, port, !no_open),
            None => usage_error(WEB_USAGE),
        };
    }
    args.retain(|arg| arg != "--tui");
    // These options only mean something for the web interface.
    if args
        .iter()
        .any(|arg| arg == "--web-port" || arg == "--no-open" || arg == "--window")
    {
        return usage_error(WEB_USAGE);
    }
    let resume = take_resume(&mut args);
    let classic = args.iter().any(|arg| arg == "--classic");
    args.retain(|arg| arg != "--yes" && arg != "--classic");
    if let Some(arg) = args.first() {
        return usage_error(&format!("unexpected argument '{arg}'\n{USAGE}"));
    }
    // Keep the scrollback REPL for pipes, tests and `--classic`; a real
    // terminal gets the full-screen shell.
    if !classic && io::stdin().is_terminal() && io::stdout().is_terminal() {
        tui::run(config, directory, resume)
    } else {
        run_interactive(config, directory, resume)
    }
}

const HEADLESS_USAGE: &str =
    "usage: harnais --headless \"task\" [--context file] [--permissions allow|excluded|override] [--yes] [--json]";
const WEB_USAGE: &str =
    "usage: harnais [--web|--window] [--web-port N] [--no-open] [--resume [name]] [--model name]";
const USAGE: &str = "usage: harnais                     native window (the browser if the platform has no web view)\n       harnais --window [--web-port N] [--resume [name]] [--model name]\n       harnais --web [--web-port N] [--no-open] [--resume [name]] [--model name]\n       harnais --classic [--resume [name]] [--model name] [--no-instructions]\n       harnais --tui [--resume [name]] [--model name] [--no-instructions]\n       harnais --headless \"task\" [--context file] [--permissions allow|excluded|override] [--yes] [--model name] [--no-instructions]\n       harnais --version";

/// Platforms that can show the page in a system web view.
const NATIVE_WINDOW: bool = cfg!(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux"
));

/// Which shell a browser-mode launch uses. The native window is the default
/// when the platform has a web view; `--web` or `--no-open` chooses the
/// browser, and an explicit `--window` wins on a platform that has no web
/// view so the caller can report the clear error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WebShell {
    Window,
    Browser,
}

fn web_shell(window: bool, browser: bool, no_open: bool, supported: bool) -> Option<WebShell> {
    if window && (browser || no_open) {
        return None;
    }
    if window {
        return Some(WebShell::Window);
    }
    if browser || no_open {
        return Some(WebShell::Browser);
    }
    if supported {
        return Some(WebShell::Window);
    }
    Some(WebShell::Browser)
}

fn version_requested(args: &[String]) -> bool {
    !args.iter().any(|arg| arg == "--headless")
        && args.iter().any(|arg| arg == "--version" || arg == "-V")
}

/// Reads `--resume [name]`. A bare flag resumes the latest session and is
/// consumed, so the leftover check does not reject it.
fn take_resume(args: &mut Vec<String>) -> Option<Option<String>> {
    if !args.iter().any(|arg| arg == "--resume") {
        return None;
    }
    let value = take_option(args, "--resume");
    if value.is_none() {
        args.retain(|arg| arg != "--resume");
    }
    Some(value)
}

/// Removes `flag value` from the argument list. A missing value is reported by
/// the caller so the exit status stays 2.
fn take_option(args: &mut Vec<String>, flag: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == flag)?;
    let value = args
        .get(index + 1)
        .filter(|value| !value.starts_with('-'))?;
    let value = value.clone();
    args.drain(index..=index + 1);
    Some(value)
}

struct HeadlessArgs {
    permission: PermissionMode,
    context_path: Option<String>,
    task: String,
    json: bool,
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
    // The mode flags select the branch; they are not part of the task text.
    args.retain(|arg| arg != "--headless");
    let json = args.iter().any(|arg| arg == "--json");
    args.retain(|arg| arg != "--json");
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
        json,
    })
}

fn run_headless_cli(args: Vec<String>, config: Config, json: bool) -> Result<i32> {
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
    let seconds = started.elapsed().as_secs_f64();
    if json || options.json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "summary": summary,
                "model": config.model,
                "duration_seconds": seconds,
            })
        );
    } else {
        println!();
        println!("{summary}");
        eprintln!("\n[headless: done in {seconds:.0}s]");
    }
    Ok(0)
}

fn usage_error(message: &str) -> Result<i32> {
    eprintln!("harness: {message}");
    Ok(2)
}

/// Starts a new conversation: fresh system prompt and a fresh autosave target.
///
/// Keeping the previous name would make the next turn overwrite the file of
/// the conversation the user just cleared.
fn clear_context(messages: &mut Vec<Message>, autosave_name: &mut Option<String>) {
    messages.clear();
    messages.push(Message::system(SYSTEM));
    *autosave_name = None;
}

fn run_interactive(
    mut config: Config,
    directory: PathBuf,
    startup_resume: Option<Option<String>>,
) -> Result<i32> {
    crate::theme::set(&config.theme);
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
    // Keep the session list usable without deleting named saves: only old
    // timestamped autosaves are pruned, newest first. A startup resume prunes
    // after loading instead, so the resumed conversation is protected even
    // when it is older than the newest 50 autosaves.
    if startup_resume.is_none() {
        let _ = store.prune_autosaves(50);
    }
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
    let mut skills = SkillStore::discover(&directory);
    ui::set_skill_names(skills.names());
    let mut active_skill: Option<Skill> = None;
    let mut session = editor().context("could not initialize terminal input")?;
    if let Some(name) = startup_resume {
        do_resume(
            &mut messages,
            &mut config,
            &provider,
            &store,
            &subagents,
            name.as_deref().unwrap_or_default(),
            &mut autosave_name,
        )?;
        let _ = store.prune_autosaves_except(50, autosave_name.as_deref());
        update_statusbar(&config);
    }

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
                clear_context(&mut messages, &mut autosave_name);
                if io::stdout().is_terminal() {
                    print!("\x1b[2J\x1b[H");
                }
                render::show_banner(&config.model);
                println!("{DIM}context cleared\x1b[0m");
                statusbar::repaint();
            }
            Command::Help => println!("{DIM}{HELP}\x1b[0m"),
            Command::Model(name) => {
                let Some(name) = name else {
                    println!("{DIM}model: {} · {MODEL_USAGE}\x1b[0m", config.model);
                    continue;
                };
                apply_model(
                    name,
                    &mut config,
                    &provider,
                    &subagents,
                    &ops::current_cwd(&directory),
                )?;
            }
            Command::Theme(name) => {
                let Some(name) = name else {
                    println!(
                        "{DIM}theme: {} · available: {} (saved in config.json)\x1b[0m",
                        crate::theme::current().slug,
                        crate::theme::names()
                    );
                    continue;
                };
                let Some(selected) = crate::theme::set(name) else {
                    println!("{DIM}{THEME_USAGE}\x1b[0m");
                    continue;
                };
                let saved = config.save_theme(selected.slug, &ops::current_cwd(&directory));
                statusbar::repaint();
                match saved {
                    Ok(()) => println!("{DIM}theme: {} (saved)\x1b[0m", selected.label),
                    Err(error) => println!(
                        "\x1b[31mcannot save theme: {error:#}\x1b[0m\n{DIM}theme: {} (this session only)\x1b[0m",
                        selected.label
                    ),
                }
            }
            Command::Cost => {
                let usage = provider.usage();
                println!(
                    "{DIM}tokens: prompt {} · completion {} · total {}\x1b[0m",
                    usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
                );
            }
            Command::Compact => match ops::compact(&mut messages, &provider) {
                Ok(line) => println!("{DIM}{line}\x1b[0m"),
                Err(line) => println!("\x1b[31m{line}\x1b[0m"),
            },
            Command::Continue => {
                println!();
                match active_skill.as_ref() {
                    Some(skill) => {
                        agent::chat_with_skill(
                            &mut messages,
                            Some("Continue."),
                            &provider,
                            &config,
                            &subagents,
                            Some(skill),
                        );
                    }
                    None => {
                        agent::chat(
                            &mut messages,
                            Some("Continue."),
                            &provider,
                            &config,
                            &subagents,
                        );
                    }
                }
                autosave(
                    &store,
                    &messages,
                    &config,
                    &ops::current_cwd(&directory),
                    &mut save_warned,
                    &mut autosave_name,
                );
                statusbar::set_agents(subagents.busy_names().len());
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
                let saved = config.save_permissions(mode, &ops::current_cwd(&directory));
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
                statusbar::set_agents(subagents.busy_names().len());
            }
            Command::SubagentResult(id) => match subagents.result(id) {
                Some(line) => println!("{DIM}{line}\x1b[0m"),
                None => println!("{DIM}no subagent with id '{id}'\x1b[0m"),
            },
            Command::SubagentCancel(id) => {
                if subagents.cancel(id) {
                    statusbar::set_agents(subagents.busy_names().len());
                    println!("{DIM}subagent {id}: cancellation requested\x1b[0m");
                } else {
                    // A finished worker is not cancellable either, so the
                    // message names the running set instead of claiming the
                    // id never existed.
                    println!("{DIM}no running subagent with id '{id}'\x1b[0m");
                }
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
                    &ops::session_settings(&config, &ops::current_cwd(&directory)),
                ) {
                    Ok(_) => println!("{DIM}saved: {name}\x1b[0m"),
                    Err(error) => println!("\x1b[31mcannot save: {error:#}\x1b[0m"),
                }
            }
            Command::Resume(name) => {
                active_skill = None;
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
            Command::Sessions(argument) => {
                if let Some(argument) = argument {
                    remove_session(argument, &store, &mut autosave_name);
                    continue;
                }
                active_skill = None;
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
            Command::Skills(argument) => {
                handle_skills(
                    argument,
                    &mut skills,
                    &mut active_skill,
                    &ops::current_cwd(&directory),
                    &directory,
                );
                ui::set_skill_names(skills.names());
            }
            Command::Skill(argument) => {
                let Some(argument) = argument else {
                    println!("{DIM}{SKILL_USAGE}\x1b[0m");
                    continue;
                };
                if argument == "off" {
                    active_skill = None;
                    println!("{DIM}skill: off\x1b[0m");
                    continue;
                }
                let (name, args) = match argument.split_once(' ') {
                    Some((name, args)) => (name, args.trim()),
                    None => (argument, ""),
                };
                let Some(skill) = skills.get(name) else {
                    println!("{DIM}no skill named '{name}' — /skills lists them\x1b[0m");
                    continue;
                };
                let skill = skill.clone();
                println!(
                    "{DIM}skill: {} · {} tools{}\x1b[0m",
                    skill.name,
                    skill
                        .tools
                        .as_ref()
                        .map_or("all".to_owned(), |tools| tools.join(", ")),
                    skill
                        .description
                        .is_empty()
                        .then(String::new)
                        .unwrap_or_else(|| format!(" · {}", skill.description))
                );
                active_skill = Some(skill.clone());
                if !args.is_empty() {
                    println!();
                    agent::chat_with_skill(
                        &mut messages,
                        Some(args),
                        &provider,
                        &config,
                        &subagents,
                        Some(&skill),
                    );
                    autosave(
                        &store,
                        &messages,
                        &config,
                        &ops::current_cwd(&directory),
                        &mut save_warned,
                        &mut autosave_name,
                    );
                    statusbar::set_agents(subagents.busy_names().len());
                    println!();
                    println!();
                }
            }
            Command::Session(argument) => {
                let (sub, rest) = match argument.split_once(' ') {
                    Some((sub, rest)) => (sub, rest.trim()),
                    None => (argument, ""),
                };
                match sub {
                    "resume" => {
                        active_skill = None;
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
                            do_export(&messages, &config, &ops::current_cwd(&directory), rest);
                        }
                    }
                    "rename" => {
                        if rest.is_empty() {
                            println!("{DIM}usage: /session rename <new name>\x1b[0m");
                        } else if let Some(current) = autosave_name.clone() {
                            match store.rename(&current, rest) {
                                Ok(path) => {
                                    autosave_name = Some(
                                        path.file_name()
                                            .map(|name| name.to_string_lossy().into_owned())
                                            .unwrap_or_default(),
                                    );
                                    println!("{DIM}renamed to {}\x1b[0m", path.display());
                                }
                                Err(error) => println!("\x1b[31mcannot rename: {error:#}\x1b[0m"),
                            }
                        } else {
                            println!(
                                "{DIM}nothing to rename yet — save or run a turn first\x1b[0m"
                            );
                        }
                    }
                    "rm" => remove_session(rest, &store, &mut autosave_name),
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
                    do_export(&messages, &config, &ops::current_cwd(&directory), path);
                }
            }
            Command::Import(path) => {
                if path.is_empty() {
                    println!("{DIM}{IMPORT_USAGE}\x1b[0m");
                    continue;
                }
                active_skill = None;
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
                let reply = match active_skill.as_ref() {
                    Some(skill) => agent::chat_with_skill(
                        &mut messages,
                        Some(text),
                        &provider,
                        &config,
                        &subagents,
                        Some(skill),
                    ),
                    None => agent::chat(&mut messages, Some(text), &provider, &config, &subagents),
                };
                if let Some(prompt) = reply {
                    println!("{DIM}{prompt}\x1b[0m");
                }
                autosave(
                    &store,
                    &messages,
                    &config,
                    &ops::current_cwd(&directory),
                    &mut save_warned,
                    &mut autosave_name,
                );
                let busy = subagents.busy_names();
                statusbar::set_agents(busy.len());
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
/// Applies `/model`: persists the choice, then updates the live provider and
/// subagent settings so the very next request uses the new model.
fn apply_model(
    name: &str,
    config: &mut Config,
    provider: &Provider,
    subagents: &SubagentManager,
    directory: &Path,
) -> Result<()> {
    let saved = config.save_model(name, directory);
    provider.update_config(config.clone())?;
    subagents.update_config(config.clone());
    statusbar::set_model(name);
    match saved {
        Ok(()) => println!("{DIM}model: {name} (saved)\x1b[0m"),
        Err(error) => println!(
            "\x1b[31mcannot save model: {error:#}\x1b[0m\n{DIM}model: {name} (this session only)\x1b[0m"
        ),
    }
    Ok(())
}

fn update_statusbar(config: &Config) {
    statusbar::set_thinking(config.thinking_level.as_deref().unwrap_or("off"));
    statusbar::set_permissions(config.permissions.as_str());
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
    let settings = ops::session_settings(config, cwd);
    if let Err(error) = ops::autosave(store, messages, &settings, name) {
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
    ops::apply_session_settings(config, provider, &settings, false)?;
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

/// `/skills`: list, inspect, remove, export and import skills.
fn handle_skills(
    argument: Option<&str>,
    store: &mut SkillStore,
    active: &mut Option<Skill>,
    cwd: &Path,
    directory: &Path,
) {
    let Some(argument) = argument else {
        let skills = store.list();
        if skills.is_empty() {
            println!(
                "{DIM}no skills — add .harnais/skills/<name>/SKILL.md in the project or the user state directory\x1b[0m"
            );
            return;
        }
        for skill in skills {
            println!(
                "{DIM}{} · {} · tools: {}\x1b[0m",
                skill.name,
                skill.description,
                skill.tools_label()
            );
        }
        return;
    };
    let (sub, rest) = match argument.split_once(' ') {
        Some((sub, rest)) => (sub, rest.trim()),
        None => (argument, ""),
    };
    match sub {
        "show" if rest.is_empty() => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
        "show" => match store.get(rest) {
            Some(skill) => {
                println!("{}\n{}", skill.name, skill.description);
                println!(
                    "tools: {}\nallow: {}\npermissions: {}",
                    skill.tools_label(),
                    skill.allow_label(),
                    skill
                        .permissions
                        .map_or("global".to_owned(), |mode| mode.to_string())
                );
                println!("---\n{}", skill.prompt);
            }
            None => println!("{DIM}no skill named '{rest}'\x1b[0m"),
        },
        "rm" if rest.is_empty() => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
        "rm" => {
            let name = rest;
            if store.get(name).is_none() {
                println!("{DIM}no skill named '{name}'\x1b[0m");
                return;
            }
            if !confirm(&format!("remove skill '{name}'?")) {
                return;
            }
            match store.remove(name) {
                Ok(path) => {
                    if active.as_ref().is_some_and(|skill| skill.name == name) {
                        *active = None;
                    }
                    println!("{DIM}removed: {}\x1b[0m", path.display());
                }
                Err(error) => println!("\x1b[31mcannot remove: {error:#}\x1b[0m"),
            }
        }
        "export" => {
            let Some((name, path)) = rest.split_once(' ') else {
                println!("{DIM}{SKILLS_USAGE}\x1b[0m");
                return;
            };
            let Some(skill) = store.get(name) else {
                println!("{DIM}no skill named '{name}'\x1b[0m");
                return;
            };
            let target = match std::path::absolute(sessions::expand_user(path.trim())) {
                Ok(target) => target,
                Err(error) => {
                    println!("\x1b[31mcannot export skill: {error:#}\x1b[0m");
                    return;
                }
            };
            match skills::export(skill, &target) {
                Ok(()) => println!("{DIM}exported skill: {}\x1b[0m", target.display()),
                Err(error) => println!("\x1b[31mcannot export skill: {error:#}\x1b[0m"),
            }
        }
        "import" if rest.is_empty() => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
        "import" => {
            let source = match std::path::absolute(sessions::expand_user(rest)) {
                Ok(source) => source,
                Err(error) => {
                    println!("\x1b[31mcannot import skill: {error:#}\x1b[0m");
                    return;
                }
            };
            let skill = match skills::read_import(&source) {
                Ok(skill) => skill,
                Err(error) => {
                    println!("\x1b[31mcannot import skill: {error:#}\x1b[0m");
                    return;
                }
            };
            let root = skills::project_root(directory);
            let exists = root.join(&skill.name).exists();
            if exists && !confirm(&format!("replace existing skill '{}'?", skill.name)) {
                return;
            }
            match skills::install(&skill, &root, exists) {
                Ok(path) => {
                    *store = SkillStore::discover(directory);
                    *active = None;
                    println!(
                        "{DIM}imported skill: {} ({}) — review it with /skills show {}\x1b[0m",
                        skill.name,
                        path.display(),
                        skill.name
                    );
                }
                Err(error) => println!("\x1b[31mcannot import skill: {error:#}\x1b[0m"),
            }
        }
        "marketplace" | "catalog" => {
            for line in skills::catalog_lines() {
                println!("{DIM}{line}\x1b[0m");
            }
            println!("{DIM}install one with /skills install <name>\x1b[0m");
        }
        "scan" if rest.is_empty() => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
        "scan" => match store.get(rest) {
            Some(skill) => {
                for line in skills::report_lines(&skills::scan(skill)) {
                    println!("{DIM}{line}\x1b[0m");
                }
            }
            None => println!("{DIM}no skill named '{rest}'\x1b[0m"),
        },
        "install" if rest.is_empty() => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
        "install" => {
            let Some(entry) = skills::catalog_entry(rest) else {
                println!("{DIM}no marketplace skill named '{rest}'\x1b[0m");
                return;
            };
            let report = skills::scan(&skills::from_catalog(&entry));
            for line in skills::report_lines(&report) {
                println!("{DIM}{line}\x1b[0m");
            }
            if report.is_dangerous()
                && !confirm(&format!(
                    "install '{}' despite the dangerous scan?",
                    entry.name
                ))
            {
                return;
            }
            let root = skills::project_root(directory);
            let exists = root.join(entry.name).exists();
            if exists && !confirm(&format!("replace existing skill '{}'?", entry.name)) {
                return;
            }
            match skills::install_catalog(rest, &root, report.is_dangerous(), exists) {
                Ok((path, _)) => {
                    *store = SkillStore::discover(directory);
                    *active = None;
                    println!(
                        "{DIM}installed skill: {} ({}) — review it with /skills show {}\x1b[0m",
                        entry.name,
                        path.display(),
                        entry.name
                    );
                }
                Err(error) => println!("\x1b[31mcannot install skill: {error:#}\x1b[0m"),
            }
        }
        _ => println!("{DIM}{SKILLS_USAGE}\x1b[0m"),
    }
    let _ = cwd;
}

/// `/sessions rm <n>` passes `rm <n>`; `/session rm <n>` passes only `<n>`.
fn session_index(argument: &str) -> Option<usize> {
    let text = argument.trim();
    let text = text.strip_prefix("rm").unwrap_or(text).trim();
    text.parse().ok()
}

/// `/sessions rm <n>` and `/session rm <n>`.
fn remove_session(argument: &str, store: &SessionStore, autosave_name: &mut Option<String>) {
    let Some(index) = session_index(argument) else {
        println!("{DIM}usage: /sessions rm <number from /sessions>\x1b[0m");
        return;
    };
    let found = store.list();
    let Some((_, name)) = index
        .checked_sub(1)
        .filter(|index| *index < found.len().min(15))
        .and_then(|index| found.get(index))
    else {
        println!("{DIM}usage: /sessions rm <number from /sessions>\x1b[0m");
        return;
    };
    if !confirm(&format!("delete session '{name}'?")) {
        return;
    }
    match store.remove(name) {
        Ok(()) => {
            if autosave_name.as_deref() == Some(name.as_str()) {
                *autosave_name = None;
            }
            println!("{DIM}removed: {name}\x1b[0m");
        }
        Err(error) => println!("\x1b[31mcannot remove session: {error:#}\x1b[0m"),
    }
}

fn do_export(messages: &[Message], config: &Config, cwd: &Path, path: &str) {
    let settings = ops::session_settings(config, cwd);
    match ops::export(messages, &settings, path) {
        Ok(target) => println!("{DIM}exported: {}\x1b[0m", target.display()),
        Err(error) => println!("\x1b[31m{error}\x1b[0m"),
    }
}

fn do_import(
    messages: &mut Vec<Message>,
    config: &mut Config,
    provider: &Provider,
    subagents: &SubagentManager,
    path: &str,
    autosave_name: &mut Option<String>,
) -> Result<()> {
    let (loaded, settings, source) = match ops::load_session(&SessionStore::default(), path) {
        Ok(value) => value,
        Err(error) => {
            println!("\x1b[31m{error}\x1b[0m");
            return Ok(());
        }
    };
    if !confirm("replace current context?") {
        return Ok(());
    }
    *messages = loaded;
    ops::apply_session_settings(config, provider, &settings, false)?;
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
    for line in sessions::numbered(found) {
        println!("{DIM}{line}\x1b[0m");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_plain_launch_prefers_the_native_window() {
        assert_eq!(web_shell(false, false, false, true), Some(WebShell::Window));
        assert_eq!(
            web_shell(false, false, false, false),
            Some(WebShell::Browser)
        );
        assert_eq!(web_shell(false, true, false, true), Some(WebShell::Browser));
        assert_eq!(web_shell(false, false, true, true), Some(WebShell::Browser));
        assert_eq!(web_shell(true, false, false, false), Some(WebShell::Window));
        assert_eq!(web_shell(true, true, false, true), None);
        assert_eq!(web_shell(true, false, true, true), None);
    }

    #[test]
    fn session_removal_accepts_both_command_forms() {
        assert_eq!(session_index("rm 2"), Some(2));
        assert_eq!(session_index("2"), Some(2));
        assert_eq!(session_index(" rm 2 "), Some(2));
        assert_eq!(session_index("rm"), None);
        assert_eq!(session_index("two"), None);
    }

    #[test]
    fn clearing_the_context_starts_a_fresh_autosave() {
        let (config, root) = crate::test_support::make_config("http://127.0.0.1:1/v1", json!({}));
        let store = SessionStore::new(crate::test_support::temp_dir("clear-autosave"));
        let previous = "autosave-previous.json";
        store
            .save(
                &[Message::user("old conversation")],
                previous,
                &SessionSettings::default(),
            )
            .unwrap();

        let mut messages = vec![Message::system(SYSTEM), Message::user("old conversation")];
        let mut autosave_name = Some(previous.to_owned());
        clear_context(&mut messages, &mut autosave_name);
        assert_eq!(messages, vec![Message::system(SYSTEM)]);
        assert!(autosave_name.is_none());

        messages.push(Message::user("new conversation"));
        let mut warned = false;
        autosave(
            &store,
            &messages,
            &config,
            &root,
            &mut warned,
            &mut autosave_name,
        );
        assert!(autosave_name
            .as_deref()
            .is_some_and(|name| name != previous));
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(store.dir().join(previous)).unwrap()).unwrap();
        assert_eq!(raw["messages"][0]["content"], "old conversation");
        let _ = std::fs::remove_dir_all(store.dir());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sessions_list_numbers_choices_and_handles_empty_list() {
        let found = vec![(SystemTime::now(), "autosave-one.json".to_owned())];
        assert_eq!(sessions::numbered(&found), vec![" 1. autosave-one.json"]);
        assert_eq!(sessions::numbered(&[]), vec!["no saved sessions"]);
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
        ops::apply_session_settings(&mut config, &provider, &settings, false).unwrap();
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
        let saved = ops::session_settings(&config, &target);
        assert_eq!(
            saved.cwd.as_deref(),
            Some(target.to_string_lossy().as_ref())
        );
        let result = ops::apply_session_settings(&mut config, &provider, &saved, false);
        let actual = std::env::current_dir().unwrap();
        // Saves and autosaves must record the directory the session moved to,
        // not the one the REPL started in.
        let stored = ops::session_settings(&config, &ops::current_cwd(&root));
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

        ops::apply_session_settings(&mut config, &provider, &settings, false).unwrap();
        assert_eq!(std::env::current_dir().unwrap(), previous);
        ops::apply_session_settings(&mut config, &provider, &SessionSettings::default(), false)
            .unwrap();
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
        ops::apply_session_settings(&mut config, &provider, &settings, false).unwrap();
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
    fn help_and_version_after_headless_stay_task_text() {
        for flag in ["--help", "-h", "--version", "-V"] {
            let argv = args(&["--headless", "fix", flag, "now"]);
            assert!(
                !help_requested(&argv),
                "{flag} after --headless must not hijack the run"
            );
            assert!(
                !version_requested(&argv),
                "{flag} after --headless must not print a version"
            );
            // The flag is ordinary task text for the model, not an option.
            let parsed = parse_headless_args(args(&["--headless", flag])).expect("valid arguments");
            assert_eq!(parsed.task, flag, "{flag} must reach the model as the task");
        }
        // Without --headless the same flags keep their meaning.
        assert!(help_requested(&args(&["--help"])));
        assert!(version_requested(&args(&["--version"])));
        assert!(version_requested(&args(&["-V", "--resume"])));
    }

    #[test]
    fn headless_json_is_an_option_not_task_text() {
        let parsed = parse_headless_args(args(&["--headless", "--json", "fix", "it"]))
            .expect("valid arguments");
        assert!(parsed.json);
        assert_eq!(parsed.task, "fix it");
        assert!(!parse_headless_args(args(&["fix", "it"])).unwrap().json);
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
