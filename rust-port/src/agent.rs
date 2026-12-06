use anyhow::Result;
use rustyline::error::ReadlineError;
use serde_json::Value;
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
    subagents::{AgentState, AgentStatus, SubagentManager},
    tools::{approved, parse_tool_args, run_bash},
};

const HEADLESS_INSTRUCTION: &str = "Work fully autonomously until the task is complete. You will not be asked anything mid-run, so never stop to ask questions — make the reasonable decision yourself. When you are done, end with a final message that is a concise summary of exactly what you did and what the result was.";

const SUBAGENT_NOTE: &str =
    "You are subagent '{name}'. Stay on your task only; the main agent handles everything else.";

/// Set by the console handler; read by the turn that is running.
static INTERRUPT: AtomicBool = AtomicBool::new(false);
static HANDLER: std::sync::Once = std::sync::Once::new();

/// Installs the Ctrl+C handler once. `ctrlc` allows a single handler per
/// process, and it replaces the default termination behaviour, so it must be
/// installed before the first turn rather than per turn.
fn install_interrupt_handler() {
    HANDLER.call_once(|| {
        let _ = ctrlc::set_handler(|| INTERRUPT.store(true, Ordering::SeqCst));
    });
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
    let mark = messages.len();
    install_interrupt_handler();
    // A Ctrl+C from the previous turn must not cancel this one.
    INTERRUPT.store(false, Ordering::SeqCst);
    let outcome = run_turn(messages, user, provider, config, subagents, &INTERRUPT);
    INTERRUPT.store(false, Ordering::SeqCst);
    match outcome {
        Some(()) => None,
        None => {
            messages.truncate(mark);
            Some("· interrupted, removed from context")
        }
    }
}

fn run_turn(
    messages: &mut Vec<Message>,
    user: Option<&str>,
    provider: &Provider,
    config: &Config,
    subagents: &SubagentManager,
    cancelled: &AtomicBool,
) -> Option<()> {
    if let Some(user) = user {
        messages.push(Message::user(user));
    }
    let mut guard = Guard::new(config.max_tool_rounds);
    while guard.next_round() {
        if let Some(nudge) = guard.wrap_up_needed() {
            messages.push(Message::system(nudge));
        }
        if cancelled.load(Ordering::SeqCst) {
            return None;
        }
        let started = Instant::now();
        let mut live = LiveAnswer::new();
        let response = provider.complete(
            messages,
            &crate::provider::tool_schemas(),
            true,
            |event| match event {
                StreamEvent::Reasoning(text) => live.reasoning(text),
                StreamEvent::Content(text) => live.content(text, started),
            },
        );
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if live.had_content() {
                    live.finish();
                }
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
                println!(
                    "{DIM}· provider error{}: {}{}\x1b[0m",
                    status.map(|code| format!(" ({code})")).unwrap_or_default(),
                    error,
                    hint
                );
                return Some(());
            }
        };
        live.finish();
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
                let (command, mut output) = run_tool_call(&call, subagents, |command| {
                    run_interactive_command(command, config, cancelled)
                });
                show_tool(&command, &output);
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
                note_thinking(&response.reasoning, started);
            }
            println!("\x1b[31m(empty response)\x1b[0m");
            return Some(());
        }
        // Keep the answer: without it the next turn has the question but not
        // the reply, and the model re-explains from scratch.
        messages.push(Message::assistant(Some(response.content), Vec::new()));
        return Some(());
    }
    if final_summary(messages, provider).is_empty() {
        println!("\x1b[31mStopped: too many tool rounds.\x1b[0m");
    }
    Some(())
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
fn run_interactive_command(command: &str, config: &Config, cancelled: &AtomicBool) -> String {
    run_interactive_command_with(command, config, cancelled, |prompt| {
        let mut editor = match crate::ui::editor() {
            Ok(editor) => editor,
            // No usable terminal input: deny like a closed stdin.
            Err(_) => return Err(ReadlineError::Eof),
        };
        editor.readline(prompt)
    })
}

/// `read_answer` is the readline call; separating it keeps the interruption
/// branch testable without a terminal.
fn run_interactive_command_with(
    command: &str,
    config: &Config,
    cancelled: &AtomicBool,
    mut read_answer: impl FnMut(&str) -> Result<String, ReadlineError>,
) -> String {
    if !approved(config.permissions, command) && !confirm_with(command, cancelled, &mut read_answer)
    {
        return "(denied by user)".to_owned();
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

fn confirm_with(
    command: &str,
    cancelled: &AtomicBool,
    read_answer: &mut impl FnMut(&str) -> Result<String, ReadlineError>,
) -> bool {
    println!("\n\x1b[31m[run?]\x1b[0m\n\x1b[35m\x1b[3m{command}\x1b[0m");
    match read_answer(&format!("{DIM}run this? [y/N] \x1b[0m")) {
        Ok(answer) => matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        // Ctrl+C at the panel refuses this command only, like Python's
        // KeyboardInterrupt around input(): clear the turn-wide flag so the
        // rest of the turn still runs and the model receives the denial.
        Err(ReadlineError::Interrupted) => {
            println!();
            cancelled.store(false, Ordering::SeqCst);
            false
        }
        // EOF or a read error: deny instead of leaving the turn parked.
        Err(_) => {
            println!();
            false
        }
    }
}

/// Executes one parsed tool call and returns the command label plus tool output.
pub fn run_tool_call(
    call: &ToolCall,
    subagents: &SubagentManager,
    mut run_command: impl FnMut(&str) -> String,
) -> (String, String) {
    let args = match parse_tool_args(&call.function.arguments) {
        Ok(args) => args,
        Err(error) => return (String::new(), error),
    };
    run_tool(&call.function.name, &args, subagents, |command| {
        run_command(command)
    })
}

fn run_tool(
    name: &str,
    args: &serde_json::Map<String, Value>,
    subagents: &SubagentManager,
    mut run_command: impl FnMut(&str) -> String,
) -> (String, String) {
    if matches!(name, "spawn_subagent" | "subagent_status") {
        return (name.to_owned(), subagents.handle_tool(name, args));
    }
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let output = run_command(&command);
    (command, output)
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
        if let Some(nudge) = guard.wrap_up_needed() {
            messages.push(Message::system(nudge));
        }
        let response = provider
            .complete(&messages, &crate::provider::tool_schemas(), false, |_| {})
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
            let (command, mut output) = run_tool_call(&call, subagents, |command| {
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
    let mut guard = Guard::new(config.headless_max_rounds);
    while guard.next_round() {
        if let Some(nudge) = guard.wrap_up_needed() {
            messages.push(Message::system(nudge));
        }
        let response =
            match provider.complete(&messages, &crate::provider::tool_schemas(), false, |_| {}) {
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
            let (command, output) = run_tool_call(&call, &manager, |command| {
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
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|error| error.into_inner())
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
            &cancelled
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
            run_interactive_command(&command, &config, &cancelled),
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
            run_interactive_command_with(&absent_command, &config, &cancelled, |_| Err(
                ReadlineError::Interrupted
            )),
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
            run_interactive_command_with(&absent_command, &config, &cancelled, |_| Err(
                ReadlineError::Eof
            )),
            "(denied by user)"
        );
        assert!(!absent.exists());

        // An explicit "no" stays a refusal.
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_interactive_command_with(&absent_command, &config, &cancelled, |_| Ok(
                "n".to_owned()
            )),
            "(denied by user)"
        );
        assert!(!absent.exists());

        // An explicit "yes" still executes.
        let allowed = dir.join("gated-allowed");
        let allowed_command = format!("mkdir \"{}\"", allowed.display());
        let cancelled = AtomicBool::new(false);
        let output = run_interactive_command_with(&allowed_command, &config, &cancelled, |_| {
            Ok("yes".to_owned())
        });
        assert_ne!(output, "(denied by user)");
        assert!(allowed.exists(), "an explicit yes must run the command");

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
        let (command, output) = run_tool_call(&call("bash", "{"), &manager, |_| "never".to_owned());
        assert!(command.is_empty());
        assert!(output.starts_with("(bad tool arguments:"));
    }

    #[test]
    fn dispatch_keeps_subagent_tool_names_as_the_command_label() {
        let manager = manager();
        let (command, output) =
            run_tool_call(&call("subagent_status", "{}"), &manager, |_| unreachable!());
        assert_eq!(command, "subagent_status");
        assert_eq!(output, "No subagents have been spawned.");
    }
}
