use anyhow::Result;
use rustyline::error::ReadlineError;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

use crate::{
    config::Config,
    guard::Guard,
    provider::{Message, Provider, ProviderError, StreamEvent, ToolCall, SUBAGENT_SYSTEM, SYSTEM},
    render::{note_thinking, show_tool, LiveAnswer, DIM},
    skills::Skill,
    subagents::{AgentState, AgentStatus, SubagentManager},
    tools::{
        approved, edit_file, glob_files, grep_files, parse_tool_args, read_file, run_bash,
        write_file,
    },
};

const HEADLESS_INSTRUCTION: &str = "Work fully autonomously until the task is complete. You will not be asked anything mid-run, so never stop to ask questions — make the reasonable decision yourself. When you are done, end with a final message that is a concise summary of exactly what you did and what the result was.";

const SUBAGENT_NOTE: &str =
    "You are subagent '{name}'. Stay on your task only; the main agent handles everything else.";

/// Set by the console handler; read by the turn that is running.
static INTERRUPT: AtomicBool = AtomicBool::new(false);

/// What the user chose when a command needed approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Yes,
    Always,
    No,
    Interrupted,
}

/// Output surface for one interactive turn.
///
/// The classic REPL implements this with stdout; the full-screen shell
/// implements it with its own transcript and modal dialogs. Keeping this
/// boundary here means the provider/tool loop is identical in both modes.
pub trait TurnUi {
    fn begin(&mut self);
    fn stream(&mut self, event: StreamEvent<'_>, started: Instant);
    fn finish(&mut self);
    fn tool(&mut self, command: &str, output: &str);
    fn reasoning_note(&mut self, text: &str, started: Instant);
    fn error(&mut self, text: &str);
    fn confirm(&mut self, command: &str) -> Confirmation;
}

/// Stdout-backed renderer used by the classic scrollback REPL.
#[derive(Default)]
struct ConsoleUi {
    live: Option<LiveAnswer>,
}

impl TurnUi for ConsoleUi {
    fn begin(&mut self) {
        self.live = Some(LiveAnswer::new());
    }

    fn stream(&mut self, event: StreamEvent<'_>, started: Instant) {
        let live = self.live.get_or_insert_with(LiveAnswer::new);
        match event {
            StreamEvent::Reasoning(text) => live.reasoning(text),
            StreamEvent::Content(text) => live.content(text, started),
        }
    }

    fn finish(&mut self) {
        if let Some(live) = self.live.take() {
            live.finish();
        }
    }

    fn tool(&mut self, command: &str, output: &str) {
        show_tool(command, output);
    }

    fn reasoning_note(&mut self, text: &str, started: Instant) {
        note_thinking(text, started);
    }

    fn error(&mut self, text: &str) {
        println!("\x1b[31m{text}\x1b[0m");
    }

    fn confirm(&mut self, command: &str) -> Confirmation {
        let mut editor = match crate::ui::editor() {
            Ok(editor) => editor,
            Err(_) => return Confirmation::No,
        };
        let mut read_answer = |prompt: &str| editor.readline(prompt);
        confirm_action_with(command, &mut read_answer)
    }
}

/// Lets the full-screen shell cancel a running turn without a SIGINT.
pub fn request_interrupt() {
    INTERRUPT.store(true, Ordering::SeqCst);
}

/// The web server has no turn input of its own: Ctrl+C in its console must
/// stop the process, not only set the turn flag.
static EXIT_ON_INTERRUPT: AtomicBool = AtomicBool::new(false);

pub fn exit_on_interrupt() {
    EXIT_ON_INTERRUPT.store(true, Ordering::SeqCst);
}

pub fn install_interrupt_handler() {
    HANDLER.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            INTERRUPT.store(true, Ordering::SeqCst);
            if EXIT_ON_INTERRUPT.load(Ordering::SeqCst) {
                std::process::exit(0);
            }
        });
    });
}
static HANDLER: std::sync::Once = std::sync::Once::new();
/// Exact commands the user approved with `a` for the rest of this process.
static ALWAYS: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> = std::sync::OnceLock::new();

fn always_approved(command: &str) -> bool {
    ALWAYS
        .get()
        .and_then(|set| set.lock().ok().map(|set| set.contains(command)))
        .unwrap_or(false)
}

fn remember_approval(command: &str) {
    let set = ALWAYS.get_or_init(|| std::sync::Mutex::new(HashSet::new()));
    match set.lock() {
        Ok(mut set) => {
            set.insert(command.to_owned());
        }
        Err(poisoned) => {
            poisoned.into_inner().insert(command.to_owned());
        }
    }
}

/// Runs one interactive user turn, streaming the answer and executing requested tools.
///
/// Ctrl+C during the turn rolls the whole turn back, like Python's
/// `del messages[mark:]`: the messages added by this turn are dropped, the
/// return value is the notice to show, and the REPL keeps running.
pub fn chat(
    messages: &mut Vec<Message>,
    user: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
) -> Option<&'static str> {
    chat_with_skill(messages, user, provider, config, subagents, None)
}

/// Runs one turn with an optional active skill: its prompt is added to each
/// request (never to the saved history) and its tool list narrows what the
/// model may call.
pub fn chat_with_skill(
    messages: &mut Vec<Message>,
    user: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
    skill: Option<&Skill>,
) -> Option<&'static str> {
    let mut ui = ConsoleUi::default();
    chat_with_skill_ui(messages, user, provider, config, subagents, skill, &mut ui)
}

/// Same turn as [`chat_with_skill`], rendered through a caller-provided UI.
#[allow(clippy::too_many_arguments)]
pub fn chat_with_skill_ui(
    messages: &mut Vec<Message>,
    user: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
    skill: Option<&Skill>,
    ui: &mut dyn TurnUi,
) -> Option<&'static str> {
    let mark = messages.len();
    install_interrupt_handler();
    // A Ctrl+C from the previous turn must not cancel this one.
    INTERRUPT.store(false, Ordering::SeqCst);
    let instructions = config
        .load_instructions
        .then(|| project_instructions(config))
        .flatten();
    let outcome = run_turn(
        messages,
        user,
        provider,
        config,
        subagents,
        skill,
        instructions.as_deref(),
        &INTERRUPT,
        ui,
    );
    INTERRUPT.store(false, Ordering::SeqCst);
    match outcome {
        Some(()) => None,
        None => {
            messages.truncate(mark);
            Some("· interrupted, removed from context")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_turn(
    messages: &mut Vec<Message>,
    user: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
    skill: Option<&Skill>,
    instructions: Option<&str>,
    cancelled: &AtomicBool,
    ui: &mut dyn TurnUi,
) -> Option<()> {
    if let Some(user) = user {
        messages.push(Message::user(user));
    }
    let mut guard = Guard::new(config.max_tool_rounds);
    while guard.next_round() {
        if cancelled.load(Ordering::SeqCst) {
            return None;
        }
        // The wrap-up nudge belongs to this request only: storing it would
        // replay a stale "N rounds left" instruction when the session is
        // resumed and could make the model stop early for no reason.
        let request = request_messages(messages, guard.wrap_up_needed(), skill, instructions);
        let tools =
            crate::provider::tool_schemas_for(skill.and_then(|skill| skill.tools.as_deref()));
        let started = Instant::now();
        ui.begin();
        let response = provider.complete_cancellable(&request, &tools, true, cancelled, |event| {
            ui.stream(event, started);
        });
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                ui.finish();
                // A stream cut by Ctrl+C is a cancellation, not a failure.
                if cancelled.load(Ordering::SeqCst) {
                    return None;
                }
                let status = error
                    .downcast_ref::<ProviderError>()
                    .and_then(|failure| failure.status);
                let hint = if status == Some(400) {
                    " — context likely full, try /clear"
                } else {
                    ""
                };
                ui.error(&format!(
                    "· provider error{}: {}{}",
                    status.map(|code| format!(" ({code})")).unwrap_or_default(),
                    error,
                    hint
                ));
                return Some(());
            }
        };
        ui.finish();
        if cancelled.load(Ordering::SeqCst) {
            return None;
        }

        if !response.tool_calls.is_empty() {
            messages.push(Message::assistant(
                (!response.content.is_empty()).then_some(response.content.clone()),
                response.tool_calls.clone(),
            ));
            for call in response.tool_calls {
                if cancelled.load(Ordering::SeqCst) {
                    return None;
                }
                let is_spawn = call.function.name == "spawn_subagent";
                let (command, mut output) = run_tool_call(&call, subagents, skill, |command| {
                    run_interactive_command_ui(command, config, skill, cancelled, ui)
                });
                ui.tool(&command, &output);
                output = guard.check(&command, &output);
                messages.push(Message::tool(call.id, output));
                if is_spawn {
                    // A fresh worker has not reached its provider yet, so a
                    // status poll right away reads "running" and only burns
                    // the turn's tool rounds; the interactive loop waits for
                    // progress like the headless and subagent loops already do.
                    subagents.wait_progress();
                }
            }
            continue;
        }
        if response.content.is_empty() {
            if !response.reasoning.is_empty() {
                ui.reasoning_note(&response.reasoning, started);
            }
            ui.error("(empty response)");
            return Some(());
        }
        // Keep the answer: without it the next turn has the question but not
        // the reply, and the model re-explains from scratch.
        messages.push(Message::assistant(Some(response.content), Vec::new()));
        return Some(());
    }
    if final_summary(messages, provider).is_empty() {
        ui.error("Stopped: too many tool rounds.");
    }
    Some(())
}

/// Builds the request for one round, adding the guard's wrap-up nudge without
/// appending it to the conversation history.
fn request_messages<'a>(
    messages: &'a [Message],
    nudge: Option<String>,
    skill: Option<&Skill>,
    instructions: Option<&str>,
) -> Cow<'a, [Message]> {
    if nudge.is_none() && skill.is_none() && instructions.is_none() {
        return Cow::Borrowed(messages);
    }
    let mut request = messages.to_vec();
    // Keep the base system message first: it carries the tool protocol and
    // the OS-specific shell rules. Project instructions and the skill follow.
    let mut at = usize::from(!request.is_empty());
    if let Some(instructions) = instructions {
        request.insert(
            at,
            Message::system(format!(
                "Project instructions (AGENTS.md/CLAUDE.md):\n\n{instructions}"
            )),
        );
        at += 1;
    }
    if let Some(skill) = skill {
        request.insert(
            at,
            Message::system(format!(
                "Active skill '{}' ({}) — follow this skill's instructions for the task.\n\n{}",
                skill.name, skill.description, skill.prompt
            )),
        );
    }
    if let Some(nudge) = nudge {
        request.push(Message::system(nudge));
    }
    Cow::Owned(request)
}

/// Reads `AGENTS.md` or `CLAUDE.md` from the working directory, capped so a
/// huge file cannot crowd out the task.
fn project_instructions(config: &Config) -> Option<String> {
    const MAX_BYTES: usize = 50 * 1024;
    let mut parts = Vec::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let Ok(text) = std::fs::read_to_string(config.working_dir.join(name)) else {
            continue;
        };
        let text = text.trim();
        if !text.is_empty() {
            let capped: String = text.chars().take(MAX_BYTES).collect();
            parts.push(format!("# {name}\n\n{capped}"));
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// Budget exhausted: one last request without tools asking the model to report
/// what it did and found, so a long task ends with a useful summary instead of
/// only the round-cap notice. The nudge stays out of the saved context; the
/// summary itself becomes the closing assistant message.
fn final_summary(messages: &mut Vec<Message>, provider: &Provider) -> String {
    let mut request = messages.clone();
    request.push(Message::system(
        "Tool budget exhausted. Stop working now. Write a concise final summary of exactly what you did, what you found, and what remains undone.",
    ));
    match provider.complete(&request, &[], false, |_| {}) {
        Ok(response) => {
            let content = response.content.trim().to_owned();
            if !content.is_empty() {
                let mut answer = crate::render::LiveAnswer::new();
                answer.content(&content, Instant::now());
                answer.finish();
                messages.push(Message::assistant(Some(content.clone()), Vec::new()));
            }
            content
        }
        Err(error) => {
            println!("{DIM}· summary request failed: {error}\x1b[0m");
            String::new()
        }
    }
}

/// One shell command under the interactive policy. A command that is not
/// auto-approved shows the `[run?]` panel; like Python's
/// `except KeyboardInterrupt`, Ctrl+C while that prompt is open means "do not
/// run this one" and leaves the rest of the turn to finish.
#[cfg(test)]
fn run_interactive_command(
    command: &str,
    config: &Config,
    skill: Option<&Skill>,
    cancelled: &AtomicBool,
) -> String {
    run_interactive_command_with(command, config, skill, cancelled, |prompt| {
        let mut editor = match crate::ui::editor() {
            Ok(editor) => editor,
            // No usable terminal input: deny like a closed stdin.
            Err(_) => return Err(ReadlineError::Eof),
        };
        editor.readline(prompt)
    })
}

pub(crate) fn run_interactive_command_ui(
    command: &str,
    config: &Config,
    skill: Option<&Skill>,
    cancelled: &AtomicBool,
    ui: &mut dyn TurnUi,
) -> String {
    run_interactive_command_with_action(command, config, skill, cancelled, |command| {
        ui.confirm(command)
    })
}

/// `read_answer` is the readline call; separating it keeps the interruption
/// branch testable without a terminal.
#[cfg(test)]
fn run_interactive_command_with(
    command: &str,
    config: &Config,
    skill: Option<&Skill>,
    cancelled: &AtomicBool,
    mut read_answer: impl FnMut(&str) -> Result<String, ReadlineError>,
) -> String {
    run_interactive_command_with_action(command, config, skill, cancelled, |command| {
        confirm_action_with(command, &mut read_answer)
    })
}

fn run_interactive_command_with_action(
    command: &str,
    config: &Config,
    skill: Option<&Skill>,
    cancelled: &AtomicBool,
    mut confirm: impl FnMut(&str) -> Confirmation,
) -> String {
    if let Some(skill) = skill {
        if !skill.permits_command(command) {
            return format!(
                "(denied by skill '{}': command outside its allowed patterns)",
                skill.name
            );
        }
    }
    if !approved(config.permissions, command) && !always_approved(command) {
        match confirm(command) {
            Confirmation::Yes => {}
            Confirmation::Always => remember_approval(command),
            Confirmation::Interrupted => {
                // Ctrl+C at the panel refuses this command only, like
                // Python's KeyboardInterrupt around input(): clear the
                // turn-wide flag so the rest of the turn still runs.
                cancelled.store(false, Ordering::SeqCst);
                return "(denied by user)".to_owned();
            }
            Confirmation::No => return "(denied by user)".to_owned(),
        }
    }
    if cancelled.load(Ordering::SeqCst) {
        return "(interrupted by user)".to_owned();
    }
    match crate::tools::run_bash_cancellable(command, cancelled) {
        Ok(Some(output)) => output,
        // Ctrl+C killed the shell; the whole turn is rolled back anyway.
        Ok(None) => "(interrupted by user)".to_owned(),
        Err(error) => format!("(command error: {error})"),
    }
}

fn confirm_action_with(
    command: &str,
    read_answer: &mut impl FnMut(&str) -> Result<String, ReadlineError>,
) -> Confirmation {
    show_diff_preview(command);
    println!("\n\x1b[31m[run?]\x1b[0m\n\x1b[35m\x1b[3m{command}\x1b[0m");
    match read_answer(&format!("{DIM}run this? [y/N/a=always] \x1b[0m")) {
        Ok(answer) => match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Confirmation::Yes,
            "a" | "always" => Confirmation::Always,
            _ => Confirmation::No,
        },
        Err(ReadlineError::Interrupted) => Confirmation::Interrupted,
        // EOF or a read error: deny instead of leaving the turn parked.
        Err(_) => Confirmation::No,
    }
}

/// Shows the pending worktree changes before a command that looks like it
/// writes, without asking for a shell approval.
fn show_diff_preview(command: &str) {
    if let Some(preview) = diff_preview(command) {
        println!("{DIM}{preview}\x1b[0m");
    }
}

/// The `git diff --stat` preview for the approval panel, run in the directory
/// the command will use.
pub(crate) fn diff_preview(command: &str) -> Option<String> {
    diff_preview_in(command, &std::env::current_dir().ok()?)
}

/// `None` when the command does not look like a write, when git is absent,
/// when the directory is not a repository, or when the worktree is clean.
///
/// The old version printed whatever `git diff --stat` wrote, so an approval
/// outside a repository showed git's `fatal: not a git repository` line as if
/// it were a diff.
pub(crate) fn diff_preview_in(command: &str, directory: &Path) -> Option<String> {
    let first = command.lines().next().unwrap_or_default();
    let writes = first.contains('>')
        || ["rm ", "mv ", "cp ", "mkdir ", "touch "]
            .iter()
            .any(|prefix| first.starts_with(prefix));
    if !writes {
        return None;
    }
    let output = std::process::Command::new("git")
        .args(["diff", "--stat"])
        .current_dir(directory)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Executes one parsed tool call and returns the command label plus tool output.
pub fn run_tool_call(
    call: &ToolCall,
    subagents: &SubagentManager,
    skill: Option<&Skill>,
    mut run_command: impl FnMut(&str) -> String,
) -> (String, String) {
    let args = match parse_tool_args(&call.function.arguments) {
        Ok(args) => args,
        Err(error) => return (String::new(), error),
    };
    run_tool(&call.function.name, &args, subagents, skill, |command| {
        run_command(command)
    })
}

fn run_tool(
    name: &str,
    args: &serde_json::Map<String, Value>,
    subagents: &SubagentManager,
    skill: Option<&Skill>,
    mut run_command: impl FnMut(&str) -> String,
) -> (String, String) {
    if let Some(skill) = skill {
        if !skill.allows_tool(name) {
            return (
                name.to_owned(),
                format!(
                    "(denied: the '{}' skill does not enable the '{name}' tool)",
                    skill.name
                ),
            );
        }
    }
    let text_arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default();
    let result = match name {
        "read_file" => read_file(
            text_arg("path"),
            args.get("offset").and_then(Value::as_u64).unwrap_or(1) as usize,
            args.get("limit").and_then(Value::as_u64).unwrap_or(400) as usize,
        ),
        "write_file" => write_file(text_arg("path"), text_arg("content")),
        "edit_file" => edit_file(text_arg("path"), text_arg("old"), text_arg("new")),
        "glob" => glob_files(text_arg("pattern")),
        "grep" => grep_files(
            text_arg("pattern"),
            args.get("path").and_then(Value::as_str),
        ),
        _ => {
            if matches!(name, "spawn_subagent" | "subagent_status") {
                return (name.to_owned(), subagents.handle_tool(name, args));
            }
            let command = text_arg("command").to_owned();
            let output = run_command(&command);
            return (command, output);
        }
    };
    let output = match result {
        Ok(output) => output,
        Err(error) => format!("(tool error: {error:#})"),
    };
    // `glob` and `grep` take a pattern, not a path. Building the label from
    // `path` left the tool card with the bare tool name, so a reader could not
    // tell which search produced the output.
    let label = match name {
        "glob" | "grep" => format!("{name} {}", text_arg("pattern")),
        _ => format!("{name} {}", text_arg("path")),
    };
    (label, output)
}

/// Runs one autonomous task; only the final summary is returned to stdout by the CLI.
pub fn run_headless(
    prompt: &str,
    context: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
) -> Result<String> {
    let mut messages = vec![Message::system(format!(
        "{SYSTEM}\n\n{HEADLESS_INSTRUCTION}"
    ))];
    let mut user_parts = Vec::new();
    if let Some(context) = context.filter(|context| !context.is_empty()) {
        user_parts.push(format!("<context>\n{context}\n</context>"));
    }
    user_parts.push(prompt.to_owned());
    messages.push(Message::user(user_parts.join("\n\n")));

    let mut content = String::new();
    let mut guard = Guard::new(config.headless_max_rounds);
    while guard.next_round() {
        let instructions = config
            .load_instructions
            .then(|| project_instructions(config))
            .flatten();
        let request = request_messages(
            &messages,
            guard.wrap_up_needed(),
            None,
            instructions.as_deref(),
        );
        let response = provider
            .complete(&request, &crate::provider::tool_schemas(), false, |_| {})
            .map_err(|error| anyhow::anyhow!("provider error: {error}"))?;
        content = response.content;
        if response.tool_calls.is_empty() {
            return Ok(content.trim().to_owned());
        }
        messages.push(Message::assistant(
            (!content.is_empty()).then_some(content.clone()),
            response.tool_calls.clone(),
        ));
        for call in response.tool_calls {
            let is_spawn = call.function.name == "spawn_subagent";
            let (command, mut output) = run_tool_call(&call, subagents, None, |command| {
                if approved(config.permissions, command) {
                    run_bash(command).unwrap_or_else(|error| format!("(command error: {error})"))
                } else {
                    let first_line = command.lines().next().unwrap_or_default();
                    format!(
                        "(denied: '{}' is not permitted in headless mode; use a different approach)",
                        first_line.chars().take(60).collect::<String>()
                    )
                }
            });
            output = guard.check(&command, &output);
            eprintln!(
                "{}",
                if command.is_empty() {
                    "  (tool call)".to_owned()
                } else {
                    format!(
                        "  $ {}",
                        command
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(80)
                            .collect::<String>()
                    )
                }
            );
            messages.push(Message::tool(call.id, output));
            if is_spawn {
                subagents.wait_progress();
            }
        }
    }
    eprintln!(
        "harness: stopped after {} tool rounds without a final answer",
        config.headless_max_rounds
    );
    Ok(if content.trim().is_empty() {
        "(no summary)".to_owned()
    } else {
        content.trim().to_owned()
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_subagent_agent(
    provider: Provider,
    config: Config,
    manager: SubagentManager,
    state: Arc<Mutex<AgentState>>,
    name: String,
    task: String,
    context: Option<String>,
) {
    let user = format!(
        "{}{}\n\n<task>\n{}\n</task>",
        SUBAGENT_NOTE.replace("{name}", &name),
        context
            .map(|context| format!("\n\n<context>\n{context}\n</context>"))
            .unwrap_or_default(),
        task,
    );
    let mut messages = vec![
        Message::system(format!("{SYSTEM}\n\n{SUBAGENT_SYSTEM}")),
        Message::user(user),
    ];
    // Every return path below sets `Done` or `Error`; dropping this guard
    // publishes the new count even when the REPL is idle, so the bar cannot
    // keep showing `agents: 1` for a finished worker.
    struct BarGuard(SubagentManager);
    impl Drop for BarGuard {
        fn drop(&mut self) {
            self.0.publish_count();
        }
    }
    let _bar = BarGuard(manager.clone());
    let mut guard = Guard::new(config.headless_max_rounds);
    while guard.next_round() {
        if state.lock().is_ok_and(|state| state.cancelled) {
            set_agent_result(&state, AgentStatus::Error, "cancelled by user".to_owned());
            return;
        }
        let instructions = config
            .load_instructions
            .then(|| project_instructions(&config))
            .flatten();
        let request = request_messages(
            &messages,
            guard.wrap_up_needed(),
            None,
            instructions.as_deref(),
        );
        let response =
            match provider.complete(&request, &crate::provider::tool_schemas(), false, |_| {}) {
                Ok(response) => response,
                Err(error) => {
                    set_agent_result(
                        &state,
                        AgentStatus::Error,
                        format!("provider error: {error}"),
                    );
                    return;
                }
            };
        let content = response.content;
        if state.lock().is_ok_and(|state| state.cancelled) {
            set_agent_result(&state, AgentStatus::Error, "cancelled by user".to_owned());
            return;
        }
        if response.tool_calls.is_empty() {
            set_agent_result(
                &state,
                AgentStatus::Done,
                if content.trim().is_empty() {
                    "(no summary)".to_owned()
                } else {
                    content.trim().to_owned()
                },
            );
            return;
        }
        manager.note_progress();
        messages.push(Message::assistant(
            (!content.is_empty()).then_some(content.clone()),
            response.tool_calls.clone(),
        ));
        for call in response.tool_calls {
            if state.lock().is_ok_and(|state| state.cancelled) {
                set_agent_result(&state, AgentStatus::Error, "cancelled by user".to_owned());
                return;
            }
            let (command, output) = run_tool_call(&call, &manager, None, |command| {
                manager.run_command(&state, command)
            });
            let output = guard.check(&command, &output);
            messages.push(Message::tool(call.id, output));
            if call.function.name == "spawn_subagent" {
                manager.wait_progress();
            }
        }
    }
    set_agent_result(
        &state,
        AgentStatus::Error,
        format!("stopped after {} tool rounds", config.headless_max_rounds),
    );
}

fn set_agent_result(state: &Arc<Mutex<AgentState>>, status: AgentStatus, result: String) {
    if let Ok(mut state) = state.lock() {
        state.status = status;
        state.result = Some(result);
        state.pending_command = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        provider::Provider,
        test_support::{make_config, MockServer, Reply},
    };
    use serde_json::json;
    use std::{fs, time::Duration};

    /// `chat` reads the process-wide interrupt flag, so tests that drive it
    /// must not overlap with each other.
    fn interrupt_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::test_support::interrupt_guard()
    }

    fn manager() -> SubagentManager {
        let dir = crate::test_support::temp_dir("agent");
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config, false);
        let _ = fs::remove_dir_all(dir);
        manager
    }

    fn call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: "call-1".to_owned(),
            kind: "function".to_owned(),
            function: crate::provider::FunctionCall {
                name: name.to_owned(),
                arguments: args.to_owned(),
            },
        }
    }

    #[test]
    fn headless_waits_briefly_for_subagent_progress_before_next_provider_round() {
        // The worker uses the same provider, so it sends its own request while
        // the parent is waiting. Routing by the subagent system prompt keeps
        // the two conversations apart; the parent's second request then proves
        // the wait ran after the worker answered, not merely after a timeout.
        let worker_answered = Arc::new(AtomicBool::new(false));
        let answered = worker_answered.clone();
        let server = MockServer::start_dynamic(3, move |_, request| {
            let messages = request["messages"].as_array().unwrap();
            let is_worker = messages.iter().any(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("You are subagent"))
            });
            if is_worker {
                answered.store(true, Ordering::SeqCst);
                Reply {
                    status: 200,
                    content_type: "application/json",
                    body: json!({"choices":[{"message":{"content":"scout done","tool_calls":[]}}]})
                        .to_string(),
                }
            } else if messages
                .iter()
                .flat_map(|message| message["tool_calls"].as_array().into_iter().flatten())
                .any(|call| call["function"]["name"] == "spawn_subagent")
            {
                assert!(
                    answered.load(Ordering::SeqCst),
                    "parent should wait for subagent progress before the next provider round"
                );
                Reply {
                    status: 200,
                    content_type: "application/json",
                    body: json!({"choices":[{"message":{"content":"done","tool_calls":[]}}]})
                        .to_string(),
                }
            } else {
                Reply {
                    status: 200,
                    content_type: "application/json",
                    body: json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"spawn","type":"function","function":{"name":"spawn_subagent","arguments":r#"{"name":"scout","task":"inspect"}"#}}]}}]}).to_string(),
                }
            }
        });
        let (config, dir) = make_config(&server.base_url, json!({"headless_max_rounds": 2}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), true);
        let started = Instant::now();
        let _ = run_headless("inspect", None, &provider, &config, &manager).unwrap();
        // A 30 s wait is the fallback for a stuck worker; a healthy worker must
        // release the parent well before that.
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "progress wait did not end when the subagent finished"
        );
        let _ = server.finish();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exhausted_tool_budget_requests_a_final_summary_without_tools() {
        let tool_call = |id: &str| {
            Reply {
            status: 200,
            content_type: "application/json",
            body: json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":"bash","arguments":r#"{"command":"echo same"}"#}}]}}]}).to_string(),
        }
        };
        // Three identical results exhaust the budget; a fourth, tool-less
        // request must gather the closing summary.
        let server = MockServer::start(vec![
            tool_call("c1"),
            tool_call("c2"),
            tool_call("c3"),
            Reply {
                status: 200,
                content_type: "application/json",
                body: json!({"choices":[{"message":{"content":"Wrapped up"}}]}).to_string(),
            },
        ]);
        let (config, dir) = make_config(&server.base_url, json!({"max_tool_rounds": 3}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let _guard = interrupt_guard();
        let mut messages = vec![Message::system("sys")];
        chat(&mut messages, Some("work"), &provider, &config, &manager);
        let requests = server.finish();
        assert_eq!(requests.len(), 4);
        assert!(
            requests[3].get("tools").is_none(),
            "the summary request must not offer tools"
        );
        assert!(
            requests[3]["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("Tool budget exhausted")
        );
        assert_eq!(
            messages.last(),
            Some(&Message::assistant(
                Some("Wrapped up".to_owned()),
                Vec::new()
            ))
        );
        // The nudge is request-only: a resumed session must not replay a stale
        // "N tool rounds left" system instruction.
        assert!(
            messages.iter().all(|message| match message {
                Message::System { content } => !content.contains("tool round"),
                _ => true,
            }),
            "the wrap-up nudge leaked into the saved conversation: {messages:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn headless_agent_runs_shell_tool_and_sends_result_back_to_provider() {
        let server = MockServer::start(vec![
            Reply {
                status: 200,
                content_type: "application/json",
                body: json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"bash","arguments":r#"{"command":"echo shell-ok"}"#}}]}}]}).to_string(),
            },
            Reply {
                status: 200,
                content_type: "application/json",
                body: json!({"choices":[{"message":{"role":"assistant","content":"Task complete"}}]}).to_string(),
            },
        ]);
        let (config, config_dir) = make_config(&server.base_url, json!({"headless_max_rounds": 5}));
        let config = config.with_permissions(crate::tools::PermissionMode::Override);
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), true);
        let summary =
            run_headless("run the check", Some(""), &provider, &config, &manager).unwrap();
        let requests = server.finish();
        assert_eq!(summary, "Task complete");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["stream"], false);
        assert_eq!(requests[0]["messages"][1]["content"], "run the check");
        assert_eq!(
            requests[1]["messages"].as_array().unwrap().last().unwrap()["role"],
            "tool"
        );
        assert!(
            requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("shell-ok")
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn headless_subagent_is_spawned_runs_and_reports_its_result() {
        let server = MockServer::start_dynamic(3, |_, request| {
            let messages = request["messages"].as_array().unwrap();
            let user = messages
                .iter()
                .find(|message| message["role"] == "user")
                .unwrap();
            let user_content = user["content"].as_str().unwrap_or_default();
            let has_tool_result = messages.iter().any(|message| message["role"] == "tool");
            let response = if user_content.starts_with("You are subagent") {
                json!({"choices":[{"message":{"role":"assistant","content":"Scout finished"}}]})
            } else if has_tool_result {
                json!({"choices":[{"message":{"role":"assistant","content":"Parent finished"}}]})
            } else {
                json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"spawn-1","type":"function","function":{"name":"spawn_subagent","arguments":r#"{"name":"scout","task":"inspect files"}"#}}]}}]})
            };
            Reply {
                status: 200,
                content_type: "application/json",
                body: response.to_string(),
            }
        });
        let (config, config_dir) = make_config(&server.base_url, json!({"headless_max_rounds": 5}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), true);
        let summary = run_headless("spawn a scout", None, &provider, &config, &manager).unwrap();
        manager.wait_all();
        let requests = server.finish();
        assert_eq!(summary, "Parent finished");
        assert_eq!(requests.len(), 3);
        assert!(manager.status_report().contains("scout: done ("));
        assert!(manager.status_report().contains("Scout finished"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    fn sse_content(text: &str) -> Reply {
        Reply {
            status: 200,
            content_type: "text/event-stream",
            body: format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":{"content":text}}]})
            ),
        }
    }

    fn sse_tool(id: &str, name: &str, arguments: Value) -> Reply {
        Reply {
            status: 200,
            content_type: "text/event-stream",
            body: format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}}]})
            ),
        }
    }

    fn plain_content(text: &str) -> Reply {
        Reply {
            status: 200,
            content_type: "application/json",
            body: json!({"choices":[{"message":{"role":"assistant","content":text}}]}).to_string(),
        }
    }

    #[test]
    fn an_interactive_turn_waits_for_a_spawned_subagent_before_polling_it() {
        // The worker finishes during the parent's post-spawn wait. Polling right
        // away only ever reads its initial "running" state, so the parent used
        // to burn every tool round and end without the subagent's result.
        let server = MockServer::start_dynamic(4, |_, request| {
            let messages = request["messages"].as_array().unwrap();
            let is_worker = messages.iter().any(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("You are a subagent"))
            });
            if is_worker {
                return plain_content("Scout finished");
            }
            let last_tool = messages
                .iter()
                .rev()
                .find(|message| message["role"] == "tool")
                .and_then(|message| message["content"].as_str());
            match last_tool {
                None => sse_tool(
                    "spawn-1",
                    "spawn_subagent",
                    json!({"name":"scout","task":"inspect"}),
                ),
                Some(content) if content.starts_with("Subagent 'scout' started") => {
                    sse_tool("status-1", "subagent_status", json!({}))
                }
                Some(content) => {
                    assert!(
                        content.contains("scout: done"),
                        "parent polled before the subagent finished: {content}"
                    );
                    sse_content("Parent collected it")
                }
            }
        });
        let (config, dir) = make_config(&server.base_url, json!({"max_tool_rounds": 6}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let _guard = interrupt_guard();
        let mut messages = vec![Message::system("sys")];
        chat(
            &mut messages,
            Some("spawn a scout"),
            &provider,
            &config,
            &manager,
        );
        let requests = server.finish();
        assert_eq!(
            requests.len(),
            4,
            "parent should spawn, wait for the worker, then collect its result"
        );
        assert_eq!(
            messages.last(),
            Some(&Message::assistant(
                Some("Parent collected it".to_owned()),
                Vec::new()
            ))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_skill_prompt_is_request_only_and_filters_tools() {
        let server = MockServer::start(vec![plain_content("reviewed")]);
        let (config, dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let skill = Skill {
            name: "review".to_owned(),
            description: "Rust review".to_owned(),
            tools: Some(vec!["bash".to_owned()]),
            allow: Vec::new(),
            permissions: None,
            prompt: "SKILL-PROMPT-MARKER".to_owned(),
            path: std::path::PathBuf::new(),
        };
        let _guard = interrupt_guard();
        let mut messages = vec![Message::system("sys")];
        chat_with_skill(
            &mut messages,
            Some("review it"),
            &provider,
            &config,
            &manager,
            Some(&skill),
        );
        let requests = server.finish();
        let sent = requests[0]["messages"].as_array().unwrap();
        assert!(
            sent.iter().any(|message| message["content"]
                .as_str()
                .is_some_and(|content| content.contains("SKILL-PROMPT-MARKER"))),
            "the skill prompt must reach the provider"
        );
        let tools = requests[0]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "bash");
        assert!(
            messages.iter().all(|message| match message {
                Message::System { content } => !content.contains("SKILL-PROMPT-MARKER"),
                _ => true,
            }),
            "the skill prompt must stay out of the saved history"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn interactive_answer_stays_in_conversation_history() {
        let reply = |text: &str| Reply {
            status: 200,
            content_type: "text/event-stream",
            body: format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":{"content":text}}]})
            ),
        };
        let server = MockServer::start(vec![reply("hello"), reply("world")]);
        let (config, dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let _guard = interrupt_guard();
        let mut messages = vec![Message::system("sys")];
        chat(&mut messages, Some("hi"), &provider, &config, &manager);
        chat(&mut messages, Some("again"), &provider, &config, &manager);
        let requests = server.finish();
        assert_eq!(requests.len(), 2);
        // The second request must carry the first plain answer as an assistant turn.
        assert_eq!(requests[1]["messages"][2]["role"], "assistant");
        assert_eq!(requests[1]["messages"][2]["content"], "hello");
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[1], Message::user("hi"));
        assert_eq!(
            messages[2],
            Message::assistant(Some("hello".to_owned()), Vec::new())
        );
        assert_eq!(
            messages[4],
            Message::assistant(Some("world".to_owned()), Vec::new())
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cancelled_turn_stops_before_any_provider_request() {
        // No mock server: reaching the provider would fail the test through
        // the connection error, so returning `None` proves nothing was sent.
        let dir = crate::test_support::temp_dir("cancel-turn");
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let mut messages = vec![Message::system("sys")];
        let cancelled = AtomicBool::new(true);
        assert!(run_turn(
            &mut messages,
            Some("do something"),
            &provider,
            &config,
            &manager,
            None,
            None,
            &cancelled,
            &mut ConsoleUi::default()
        )
        .is_none());
        // The user message was appended; `chat` is what rolls the turn back.
        assert_eq!(messages.len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cancelled_command_is_never_executed() {
        let dir = crate::test_support::temp_dir("cancel-command");
        let marker = dir.join("ran.txt");
        #[cfg(windows)]
        let command = format!("echo ran > \"{}\"", marker.display());
        #[cfg(unix)]
        let command = format!("echo ran > '{}'", marker.display());
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir)
            .unwrap()
            .with_permissions(crate::tools::PermissionMode::Override);
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            run_interactive_command(&command, &config, None, &cancelled),
            "(interrupted by user)"
        );
        assert!(!marker.exists(), "a cancelled command still ran");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_interrupted_run_panel_denies_without_cancelling_the_turn() {
        let dir = crate::test_support::temp_dir("run-panel");
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        let absent = dir.join("gated-absent");
        let absent_command = format!("mkdir \"{}\"", absent.display());

        // Ctrl+C on the panel refuses this command and clears the turn-wide
        // flag, so the rest of the turn still runs to its final answer.
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            run_interactive_command_with(&absent_command, &config, None, &cancelled, |_| {
                Err(ReadlineError::Interrupted)
            }),
            "(denied by user)"
        );
        assert!(
            !absent.exists(),
            "an interrupted prompt still ran the command"
        );
        assert!(
            !cancelled.load(Ordering::SeqCst),
            "Ctrl+C at the panel must not cancel the rest of the turn"
        );

        // EOF is a refusal too, instead of leaving the turn parked.
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_interactive_command_with(&absent_command, &config, None, &cancelled, |_| {
                Err(ReadlineError::Eof)
            }),
            "(denied by user)"
        );
        assert!(!absent.exists());

        // An explicit "no" stays a refusal.
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_interactive_command_with(&absent_command, &config, None, &cancelled, |_| {
                Ok("n".to_owned())
            }),
            "(denied by user)"
        );
        assert!(!absent.exists());

        // An explicit "yes" still executes.
        let allowed = dir.join("gated-allowed");
        let allowed_command = format!("mkdir \"{}\"", allowed.display());
        let cancelled = AtomicBool::new(false);
        let output =
            run_interactive_command_with(&allowed_command, &config, None, &cancelled, |_| {
                Ok("yes".to_owned())
            });
        assert_ne!(output, "(denied by user)");
        assert!(allowed.exists(), "an explicit yes must run the command");

        let _ = fs::remove_dir_all(dir);
    }

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn run_git(directory: &Path, arguments: &[&str]) {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn the_approval_preview_shows_only_real_pending_changes() {
        if !git_available() {
            return;
        }
        let dir = crate::test_support::temp_dir("diff-preview");
        run_git(&dir, &["init", "-q"]);
        fs::write(dir.join("notes.txt"), "one\n").unwrap();
        run_git(&dir, &["add", "notes.txt"]);
        run_git(
            &dir,
            &[
                "-c",
                "user.name=Preview Test",
                "-c",
                "user.email=preview@example.com",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );

        // A clean worktree and a read-only command show nothing at all.
        assert_eq!(
            diff_preview_in("mkdir build", &dir),
            None,
            "a clean worktree must not show a preview"
        );
        assert_eq!(diff_preview_in("ls -la", &dir), None);

        // The preview must describe the change that is really pending.
        fs::write(dir.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        let preview = diff_preview_in("mkdir build", &dir).expect("pending changes must be shown");
        assert!(preview.contains("notes.txt"), "{preview}");
        assert!(
            preview.contains("2 ++"),
            "the preview must carry git's real line count: {preview}"
        );

        // Outside a repository git fails; its fatal line is not a diff. The
        // scratch directory lives inside this repository, so a directory under
        // the system temp root is the one case git cannot resolve.
        let outside = std::env::temp_dir().join(format!("harnais-preview-{}", std::process::id()));
        if fs::create_dir_all(&outside).is_ok() {
            assert_eq!(
                diff_preview_in("mkdir build", &outside),
                None,
                "a git fatal error was printed as a preview"
            );
            let _ = fs::remove_dir_all(&outside);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_always_answer_runs_the_command_again_without_asking() {
        let dir = crate::test_support::temp_dir("always-approval");
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        let cancelled = AtomicBool::new(false);
        let marker = format!("always-{}", std::process::id());
        // `cd` is not one of the auto-approved prefixes, so the panel opens.
        let command = format!("cd . && echo {marker}");
        let mut asked = 0;
        let first = run_interactive_command_with(&command, &config, None, &cancelled, |prompt| {
            asked += 1;
            assert!(prompt.contains("run this?"), "unexpected prompt: {prompt}");
            Ok("a".to_owned())
        });
        assert!(
            first.contains(&marker),
            "the always-approved command did not run: {first}"
        );
        // `a` remembers this exact command for the process: no second panel.
        let second = run_interactive_command_with(&command, &config, None, &cancelled, |_| {
            panic!("an always-approved command was asked a second time")
        });
        assert!(second.contains(&marker), "{second}");
        assert_eq!(asked, 1, "the panel must open exactly once");

        // A one-time `yes` is not remembered: the next run asks again.
        let once = format!("cd . && echo {marker}-once");
        let mut asks_again = 0;
        for _ in 0..2 {
            let output = run_interactive_command_with(&once, &config, None, &cancelled, |_| {
                asks_again += 1;
                Ok("yes".to_owned())
            });
            assert!(output.contains(&format!("{marker}-once")), "{output}");
        }
        assert_eq!(asks_again, 2, "a one-time yes must be asked again");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_interrupted_turn_is_rolled_back_to_its_mark() {
        // The mock provider flips the console flag while the request is being
        // served, which is exactly what Ctrl+C does during a streamed answer.
        let server = MockServer::start_dynamic(1, |_, _| {
            INTERRUPT.store(true, Ordering::SeqCst);
            Reply {
                status: 200,
                content_type: "text/event-stream",
                body: format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":{"content":"partial answer"}}]})
                ),
            }
        });
        let (config, dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider.clone(), config.clone(), false);
        let _guard = interrupt_guard();
        let mut messages = vec![Message::system("sys")];
        let notice = chat(&mut messages, Some("hi"), &provider, &config, &manager);
        let requests = server.finish();
        assert_eq!(requests.len(), 1);
        assert_eq!(notice, Some("· interrupted, removed from context"));
        // The whole turn is gone; the history before it survives.
        assert_eq!(messages, vec![Message::system("sys")]);
        // The flag does not leak into the next turn.
        assert!(!INTERRUPT.load(Ordering::SeqCst));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_arguments_return_the_original_bad_arguments_error() {
        let manager = manager();
        let (command, output) =
            run_tool_call(&call("bash", "{"), &manager, None, |_| "never".to_owned());
        assert!(command.is_empty());
        assert!(output.starts_with("(bad tool arguments:"));
    }

    #[test]
    fn search_tool_cards_show_the_pattern_they_used() {
        let manager = manager();
        let (command, _) = run_tool_call(
            &call("glob", r#"{"pattern":"**/*.rs"}"#),
            &manager,
            None,
            |_| unreachable!(),
        );
        assert_eq!(command, "glob **/*.rs");
        let (command, _) = run_tool_call(
            &call("grep", r#"{"pattern":"needle","path":"Cargo.toml"}"#),
            &manager,
            None,
            |_| unreachable!(),
        );
        assert_eq!(command, "grep needle");
    }

    #[test]
    fn dispatch_keeps_subagent_tool_names_as_the_command_label() {
        let manager = manager();
        let (command, output) = run_tool_call(
            &call("subagent_status", "{}"),
            &manager,
            None,
            |_| unreachable!(),
        );
        assert_eq!(command, "subagent_status");
        assert_eq!(output, "No subagents have been spawned.");
    }
}
