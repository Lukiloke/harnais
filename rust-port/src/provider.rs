use anyhow::{anyhow, Context, Result};
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fmt,
    io::{BufRead, BufReader, Read},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    thread,
    time::Duration,
};

use crate::config::Config;

/// The Python OpenAI SDK allows 600 s of silence between reads and 5 s to
/// connect. The blocking reqwest client has no idle-read timeout, so this
/// uses a 600 s deadline for the whole request: a stalled connection fails,
/// and an unusually long but healthy stream can be cut (documented gap).
const HTTP_TIMEOUT: Duration = Duration::from_secs(600);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The OpenAI Python SDK retries connection errors, timeouts, 408, 409, 429 and
/// 5xx twice, with exponential backoff from 0.5 s capped at 8 s, and honours a
/// numeric `retry-after` of at most 60 s.
const MAX_RETRIES: u32 = 2;
const INITIAL_RETRY_DELAY: f64 = 0.5;
const MAX_RETRY_DELAY: f64 = 8.0;
const MAX_RETRY_AFTER: f64 = 60.0;

/// System prompt shared by the interactive, headless, and subagent loops.
#[cfg(target_os = "macos")]
pub const SYSTEM: &str = "You are a coding assistant working in a macOS terminal.\nYou can run shell commands with the `bash` tool (through /bin/sh) to inspect files and make changes; use macOS/BSD command syntax, not GNU-only flags.\nYou can delegate focused subtasks to background subagents with `spawn_subagent`:\ngive each one a clear, self-contained task plus any context it needs, then monitor\nwith `subagent_status` and collect results. Prefer small, precise changes.\nShow command output when relevant.";
#[cfg(all(not(windows), not(target_os = "macos")))]
pub const SYSTEM: &str = "You are a coding assistant working in a Linux terminal.\nYou can run shell commands with the `bash` tool to inspect files and make changes.\nYou can delegate focused subtasks to background subagents with `spawn_subagent`:\ngive each one a clear, self-contained task plus any context it needs, then monitor\nwith `subagent_status` and collect results. Prefer small, precise changes.\nShow command output when relevant.";
#[cfg(windows)]
pub const SYSTEM: &str = "You are a coding assistant working in a Windows terminal.\nYou can run shell commands with the `bash` tool to inspect files and make changes; commands run through cmd.exe, so use Windows shell syntax.\nYou can delegate focused subtasks to background subagents with `spawn_subagent`:\ngive each one a clear, self-contained task plus any context it needs, then monitor\nwith `subagent_status` and collect results. Prefer small, precise changes.\nShow command output when relevant.";

#[cfg(target_os = "macos")]
pub const SUBAGENT_SYSTEM: &str = "You are a subagent working in a macOS terminal, spawned by a main coding agent to complete one focused task. You have a `bash` tool (through /bin/sh); use macOS/BSD command syntax.\nWork autonomously until the task is complete — nobody will answer questions, so make reasonable decisions yourself. Finish with a concise summary of what you did and the result.";
#[cfg(all(not(windows), not(target_os = "macos")))]
pub const SUBAGENT_SYSTEM: &str = "You are a subagent working in a Linux terminal, spawned by a main coding agent to complete one focused task. You have a `bash` tool.\nWork autonomously until the task is complete — nobody will answer questions, so make reasonable decisions yourself. Finish with a concise summary of what you did and the result.";
#[cfg(windows)]
pub const SUBAGENT_SYSTEM: &str = "You are a subagent working in a Windows terminal, spawned by a main coding agent to complete one focused task. You have a `bash` tool; commands run through cmd.exe, so use Windows shell syntax.\nWork autonomously until the task is complete — nobody will answer questions, so make reasonable decisions yourself. Finish with a concise summary of what you did and the result.";

/// A request/response message in the OpenAI chat-completions protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "role")]
pub enum Message {
    #[serde(rename = "system")]
    System { content: String },
    #[serde(rename = "user")]
    User { content: String },
    #[serde(rename = "assistant")]
    Assistant {
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    #[serde(rename = "tool")]
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    pub fn assistant(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self::Assistant {
            content,
            tool_calls,
        }
    }

    pub fn tool(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::Tool {
            tool_call_id: id.into(),
            content: content.into(),
        }
    }
}

/// A complete tool invocation carried in assistant messages.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// Partial streaming update emitted by a compatible provider.
#[derive(Clone, Debug, Default)]
pub struct ToolCallDelta {
    pub index: Option<usize>,
    pub id: Option<String>,
    pub function: Option<FunctionDelta>,
}

#[derive(Clone, Debug, Default)]
pub struct FunctionDelta {
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GluedToolCall {
    pub id: String,
    pub name: String,
    pub args: String,
}

/// The streamed field that changed; reasoning is displayed separately from the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEvent<'a> {
    Reasoning(&'a str),
    Content(&'a str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ChatResponse {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
}

/// HTTP client for an OpenAI-compatible chat-completions endpoint.
#[derive(Clone)]
pub struct Provider {
    client: Client,
    config: Arc<RwLock<Config>>,
    usage: Arc<std::sync::Mutex<Usage>>,
}

impl Provider {
    pub fn new(config: Config) -> Result<Self> {
        if config.api_key.is_empty() {
            return Err(anyhow!(
                "HARNESS_API_KEY or config.json api_key must be set"
            ));
        }
        let client = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .context("could not create HTTP client")?;
        Ok(Self {
            client,
            config: Arc::new(RwLock::new(config)),
            usage: Arc::new(std::sync::Mutex::new(Usage::default())),
        })
    }

    /// Requests a completion, optionally streaming text and reasoning updates to `on_event`.
    pub fn update_config(&self, config: Config) -> Result<()> {
        *self
            .config
            .write()
            .map_err(|_| anyhow!("provider configuration lock poisoned"))? = config;
        Ok(())
    }

    pub fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        stream: bool,
        on_event: impl FnMut(StreamEvent<'_>),
    ) -> Result<ChatResponse> {
        static NEVER: AtomicBool = AtomicBool::new(false);
        self.complete_cancellable(messages, tools, stream, &NEVER, on_event)
    }

    /// Like [`Provider::complete`], but stops reading the stream as soon as
    /// `cancelled` is set. The interactive loop uses this so Ctrl+C and the web
    /// Stop button end a long answer instead of waiting for the last token.
    pub fn complete_cancellable(
        &self,
        messages: &[Message],
        tools: &[Value],
        stream: bool,
        cancelled: &AtomicBool,
        mut on_event: impl FnMut(StreamEvent<'_>),
    ) -> Result<ChatResponse> {
        let config = self
            .config
            .read()
            .map_err(|_| anyhow!("provider configuration lock poisoned"))?
            .clone();
        let mut body = json!({
            "model": config.model,
            "messages": messages,
            "stream": stream,
        });
        // The SDK omits the field entirely when a request carries no tools,
        // which is how the post-budget summary request is made.
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        if let Some((field, value)) = config.thinking_body() {
            // The OpenAI Python SDK flattens extra_body into the top-level request JSON.
            body[&field] = value;
        }

        let endpoint = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
        let response = self.send_with_retries(&endpoint, &config.api_key, &body)?;
        let response = if stream {
            parse_stream(response, cancelled, &mut on_event)?
        } else {
            parse_plain(response)?
        };
        if let Some(usage) = response.usage {
            if let Ok(mut total) = self.usage.lock() {
                total.prompt_tokens = total.prompt_tokens.saturating_add(usage.prompt_tokens);
                total.completion_tokens = total
                    .completion_tokens
                    .saturating_add(usage.completion_tokens);
                total.total_tokens = total.total_tokens.saturating_add(usage.total_tokens);
            }
        }
        Ok(response)
    }

    /// Tokens reported by the provider since startup, summed over every request.
    pub fn usage(&self) -> Usage {
        self.usage.lock().map(|usage| *usage).unwrap_or_default()
    }
}

impl Provider {
    fn send_with_retries(&self, endpoint: &str, api_key: &str, body: &Value) -> Result<Response> {
        let mut retries = 0;
        loop {
            let delay = match self
                .client
                .post(endpoint)
                .bearer_auth(api_key)
                .json(body)
                .send()
            {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => {
                    let status = response.status().as_u16();
                    let retryable = matches!(status, 408 | 409 | 429) || status >= 500;
                    if !retryable || retries == MAX_RETRIES {
                        return ensure_success(response);
                    }
                    retry_after(&response)
                }
                Err(error) => {
                    if retries == MAX_RETRIES {
                        return Err(transport_error(&error).into());
                    }
                    None
                }
            };
            retries += 1;
            let backoff =
                (INITIAL_RETRY_DELAY * 2f64.powi(retries as i32 - 1)).min(MAX_RETRY_DELAY);
            thread::sleep(delay.unwrap_or_else(|| Duration::from_secs_f64(backoff)));
        }
    }
}

/// Delay requested by a numeric `retry-after` header, when it is within the SDK's limit.
fn retry_after(response: &Response) -> Option<Duration> {
    let seconds: f64 = response
        .headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (seconds > 0.0 && seconds <= MAX_RETRY_AFTER).then(|| Duration::from_secs_f64(seconds))
}

fn ensure_success(response: Response) -> Result<Response> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let body = response.text().unwrap_or_default();
    Err(ProviderError {
        status: Some(status),
        message: status_message(status, &body),
    }
    .into())
}

/// A failed provider call. `message` is the text the OpenAI Python SDK exposes as `str(error)`.
#[derive(Debug)]
pub struct ProviderError {
    pub status: Option<u16>,
    pub message: String,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

/// Mirrors the SDK: `Error code: N`, plus ` - message` when the JSON body carries a string message.
fn status_message(status: u16, body: &str) -> String {
    let mut message = format!("Error code: {status}");
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return message;
    };
    let Some(object) = body.as_object() else {
        return message;
    };
    let error = object.get("error").unwrap_or(&body);
    if let Some(text) = error
        .as_object()
        .and_then(|fields| fields.get("message"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        message.push_str(" - ");
        message.push_str(text);
    }
    message
}

/// Connection failures and timeouts carry the SDK's fixed texts.
fn transport_error(error: &reqwest::Error) -> ProviderError {
    let message = if error.is_timeout() {
        "Request timed out."
    } else {
        "Connection error."
    };
    ProviderError {
        status: None,
        message: message.to_owned(),
    }
}

fn parse_plain(response: Response) -> Result<ChatResponse> {
    let payload: CompletionPayload = response.json().context("invalid provider JSON response")?;
    response_from_payload(payload)
}

fn response_from_payload(payload: CompletionPayload) -> Result<ChatResponse> {
    let message = payload
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message)
        .context("provider returned no choices")?;
    Ok(ChatResponse {
        content: message.content.unwrap_or_default(),
        reasoning: message.reasoning_content.unwrap_or_default(),
        tool_calls: message.tool_calls.unwrap_or_default(),
        usage: payload.usage.map(Usage::from),
    })
}

/// Message text exposed by the SDK for an error object or bare string.
fn error_message(error: &Value) -> String {
    error
        .as_object()
        .and_then(|fields| fields.get("message"))
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| error.to_string())
}

fn parse_stream(
    response: Response,
    cancelled: &AtomicBool,
    on_event: &mut impl FnMut(StreamEvent<'_>),
) -> Result<ChatResponse> {
    let mut reader = BufReader::new(response);
    let mut line = String::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = std::collections::BTreeMap::<usize, GluedToolCall>::new();
    let mut error_event = false;
    let mut saw_event_data = false;
    let mut saw_done = false;
    let mut finished = false;
    let mut usage = None;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Err(anyhow!("interrupted by user"));
        }
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .context("failed reading provider stream")?;
        if bytes == 0 {
            break;
        }
        if line.trim().is_empty() {
            error_event = false;
            continue;
        }
        if let Some(event) = line.strip_prefix("event:") {
            error_event = event.trim() == "error";
            continue;
        }
        // SSE comments and the optional id/retry fields carry no payload.
        if line.starts_with(':') || line.starts_with("id:") || line.starts_with("retry:") {
            continue;
        }
        let Some(payload) = line.strip_prefix("data:") else {
            // Unknown SSE fields are ignored by the spec. Only a JSON object
            // before the first data line can be a gateway's plain response.
            if !saw_event_data && line.trim_start().starts_with('{') {
                // A few compatible gateways answer a streaming request with a
                // plain JSON completion, or with a JSON error and status 200.
                // Treating those bytes as empty SSE would report a bogus
                // "(empty response)" instead of the real answer or failure.
                let mut body = line.clone();
                reader
                    .read_to_string(&mut body)
                    .context("failed reading provider response")?;
                let body = body.trim();
                let value: Value = serde_json::from_str(body).context(
                    "invalid provider response: expected an SSE stream or a JSON completion",
                )?;
                if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
                    return Err(ProviderError {
                        status: None,
                        message: error_message(error),
                    }
                    .into());
                }
                let payload: CompletionPayload = serde_json::from_value(value).context(
                    "invalid provider response: expected an SSE stream or a JSON completion",
                )?;
                let response = response_from_payload(payload)?;
                if !response.reasoning.is_empty() {
                    on_event(StreamEvent::Reasoning(&response.reasoning));
                }
                if !response.content.is_empty() {
                    on_event(StreamEvent::Content(&response.content));
                }
                return Ok(response);
            }
            continue;
        };
        let payload = payload.trim();
        if payload == "[DONE]" {
            saw_done = true;
            break;
        }
        if payload.is_empty() {
            continue;
        }
        saw_event_data = true;
        // Check the event name before deserializing: error payloads are not
        // guaranteed to have the shape of a chat-completions chunk.
        if error_event {
            let message = serde_json::from_str::<Value>(payload)
                .ok()
                .and_then(|value| {
                    value
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| payload.to_owned());
            return Err(ProviderError {
                status: None,
                message,
            }
            .into());
        }
        let chunk: StreamChunk =
            serde_json::from_str(payload).context("invalid event in provider SSE stream")?;
        if let Some(error) = chunk.error {
            return Err(ProviderError {
                status: None,
                message: error_message(&error),
            }
            .into());
        }
        if let Some(event_usage) = chunk.usage {
            usage = Some(Usage::from(event_usage));
        }
        let Some(choice) = chunk.choices.unwrap_or_default().into_iter().next() else {
            continue;
        };
        if choice.finish_reason.is_some() {
            finished = true;
        }
        if let Some(reason) = choice
            .delta
            .reasoning_content
            .filter(|text| !text.is_empty())
        {
            reasoning.push_str(&reason);
            on_event(StreamEvent::Reasoning(&reason));
        }
        if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
            content.push_str(&text);
            on_event(StreamEvent::Content(&text));
        }
        for delta in choice.delta.tool_calls.unwrap_or_default() {
            glue_tool_call(&mut calls, &ToolCallDelta::from(delta));
        }
    }
    // A closed socket is not an answer. Without the terminator or a finish
    // reason, the text above is half a turn that the user would take as final.
    if !saw_done && !finished && saw_event_data {
        return Err(anyhow!("provider stream ended before it finished"));
    }
    let tool_calls = calls
        .into_values()
        .map(|call| ToolCall {
            id: call.id,
            kind: "function".to_owned(),
            function: FunctionCall {
                name: call.name,
                arguments: call.args,
            },
        })
        .collect();
    Ok(ChatResponse {
        content,
        reasoning,
        tool_calls,
        usage,
    })
}

/// Reassembles one tool-call delta; missing indexes and fields follow the original behavior.
pub fn glue_tool_call(
    calls: &mut std::collections::BTreeMap<usize, GluedToolCall>,
    delta: &ToolCallDelta,
) {
    let call = calls.entry(delta.index.unwrap_or(0)).or_default();
    if let Some(id) = delta.id.as_deref().filter(|id| !id.is_empty()) {
        call.id = id.to_owned();
    }
    if let Some(function) = &delta.function {
        if let Some(name) = &function.name {
            call.name.push_str(name);
        }
        if let Some(arguments) = &function.arguments {
            call.args.push_str(arguments);
        }
    }
}

pub fn tool_schemas() -> Vec<Value> {
    tool_schemas_for(None)
}

/// Names of the built-in tools, in schema order. A skill's `tools:` list and
/// its validation both use this list, so a typo cannot hide every schema.
pub const TOOL_NAMES: &[&str] = &[
    "bash",
    "read_file",
    "write_file",
    "edit_file",
    "glob",
    "grep",
    "spawn_subagent",
    "subagent_status",
];

/// Tool schemas offered to the model, optionally narrowed by a skill's
/// `tools:` list. Passing `None` keeps the full built-in set.
pub fn tool_schemas_for(allowed: Option<&[String]>) -> Vec<Value> {
    let schemas = vec![
        json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Run a shell command and return its output.",
                "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file with line numbers.",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}}, "required": ["path"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Create or replace a text file.",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Replace exactly one occurrence of old text with new text.",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}}, "required": ["path", "old", "new"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "glob",
                "description": "List files under the working directory matching a glob such as **/*.rs.",
                "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "grep",
                "description": "Search text files for a literal string.",
                "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}}, "required": ["pattern"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "spawn_subagent",
                "description": "Spawn a background subagent to work on one focused task autonomously. It runs with its own shell tool; use subagent_status to monitor it.",
                "parameters": {"type": "object", "properties": {
                    "name": {"type": "string", "description": "short role name, e.g. 'test-fixer'"},
                    "task": {"type": "string", "description": "self-contained instructions"},
                    "context": {"type": "string", "description": "optional context: file paths, findings, constraints the subagent needs"}
                }, "required": ["name", "task"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "subagent_status",
                "description": "List all subagents with their status and results. Call this to monitor progress and collect finished results.",
                "parameters": {"type": "object", "properties": {}, "required": []}
            }
        }),
    ];
    let Some(allowed) = allowed else {
        return schemas;
    };
    schemas
        .into_iter()
        .filter(|schema| {
            schema["function"]["name"]
                .as_str()
                .is_some_and(|name| allowed.iter().any(|allowed| allowed == name))
        })
        .collect()
}

#[derive(Deserialize)]
struct CompletionPayload {
    choices: Vec<CompletionChoice>,
    #[serde(default)]
    usage: Option<UsageWire>,
}

#[derive(Deserialize)]
struct UsageWire {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
    #[serde(default)]
    total_tokens: Option<u64>,
}

impl From<UsageWire> for Usage {
    fn from(value: UsageWire) -> Self {
        let prompt = value.prompt_tokens.unwrap_or_default();
        let completion = value.completion_tokens.unwrap_or_default();
        Self {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: value
                .total_tokens
                .unwrap_or_else(|| prompt.saturating_add(completion)),
        }
    }
}

#[derive(Deserialize)]
struct CompletionChoice {
    message: ApiMessage,
}

#[derive(Deserialize)]
struct ApiMessage {
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Deserialize)]
struct StreamChunk {
    /// Some compatible providers send `"choices": null` on the final
    /// usage-only event. The OpenAI SDK treats that like an empty list.
    #[serde(default)]
    choices: Option<Vec<StreamChoice>>,
    /// Some compatible providers report failures as an SSE event instead of an HTTP status.
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    usage: Option<UsageWire>,
}

#[derive(Deserialize)]
struct StreamChoice {
    delta: StreamDelta,
    /// Non-null on the last choice of a complete stream. The OpenAI SDK also
    /// reads this to know the turn ended instead of the socket dropping.
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDeltaWire>>,
}

#[derive(Deserialize)]
struct ToolCallDeltaWire {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDeltaWire>,
}

#[derive(Deserialize)]
struct FunctionDeltaWire {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

impl From<ToolCallDeltaWire> for ToolCallDelta {
    fn from(delta: ToolCallDeltaWire) -> Self {
        Self {
            index: delta.index,
            id: delta.id,
            function: delta.function.map(|function| FunctionDelta {
                name: function.name,
                arguments: function.arguments,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{make_config, MockServer, Reply};
    use serde_json::json;

    fn delta(
        index: Option<usize>,
        id: Option<&str>,
        name: Option<&str>,
        args: Option<&str>,
    ) -> ToolCallDelta {
        ToolCallDelta {
            index,
            id: id.map(str::to_owned),
            function: Some(FunctionDelta {
                name: name.map(str::to_owned),
                arguments: args.map(str::to_owned),
            }),
        }
    }

    #[test]
    fn the_prompts_name_the_host_terminal() {
        #[cfg(windows)]
        let terminal = "Windows";
        #[cfg(target_os = "macos")]
        let terminal = "macOS";
        #[cfg(all(not(windows), not(target_os = "macos")))]
        let terminal = "Linux";
        assert!(SYSTEM.contains(terminal), "{}", SYSTEM);
        assert!(SUBAGENT_SYSTEM.contains(terminal), "{}", SUBAGENT_SYSTEM);
    }

    #[test]
    fn merges_multiple_fragments_for_one_call() {
        let mut calls = std::collections::BTreeMap::new();
        glue_tool_call(
            &mut calls,
            &delta(Some(0), Some("call_1"), Some("bash"), None),
        );
        glue_tool_call(&mut calls, &delta(Some(0), None, None, Some("{\"comm")));
        glue_tool_call(
            &mut calls,
            &delta(Some(0), None, None, Some("and\": \"ls\"}")),
        );
        assert_eq!(
            calls[&0],
            GluedToolCall {
                id: "call_1".to_owned(),
                name: "bash".to_owned(),
                args: "{\"command\": \"ls\"}".to_owned(),
            }
        );
    }

    #[test]
    fn interleaved_calls_remain_in_stream_index_order() {
        let mut calls = std::collections::BTreeMap::new();
        glue_tool_call(
            &mut calls,
            &delta(Some(0), Some("a"), Some("bash"), Some("{\"command\"")),
        );
        glue_tool_call(
            &mut calls,
            &delta(Some(1), Some("b"), Some("bash"), Some("{\"command\"")),
        );
        glue_tool_call(&mut calls, &delta(Some(0), None, None, Some(": \"ls\"}")));
        glue_tool_call(&mut calls, &delta(Some(1), None, None, Some(": \"pwd\"}")));
        assert_eq!(calls[&0].args, "{\"command\": \"ls\"}");
        assert_eq!(calls[&1].args, "{\"command\": \"pwd\"}");
    }

    #[test]
    fn absent_index_defaults_to_zero_and_missing_function_is_ignored() {
        let mut calls = std::collections::BTreeMap::new();
        glue_tool_call(
            &mut calls,
            &delta(None, Some("x"), Some("bash"), Some("{}")),
        );
        glue_tool_call(
            &mut calls,
            &ToolCallDelta {
                index: Some(0),
                id: None,
                function: None,
            },
        );
        assert_eq!(
            calls[&0],
            GluedToolCall {
                id: "x".into(),
                name: "bash".into(),
                args: "{}".into()
            }
        );
    }

    #[test]
    fn the_tool_name_list_matches_the_offered_schemas() {
        let names: Vec<String> = tool_schemas()
            .iter()
            .filter_map(|schema| schema["function"]["name"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            names,
            TOOL_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn streamed_sse_reassembles_text_reasoning_and_tool_calls() {
        let sse = [
            json!({"choices":[{"index":0,"delta":{"reasoning_content":"thinking"}}]}),
            json!({"choices":[{"index":0,"delta":{"content":"answer"}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bash","arguments":r#"{"comm"#}}]}}]}),
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":r#"and":"echo ok"}"#}}]}}]}),
            json!({"choices":[],"usage":{"total_tokens":1}}),
            json!({"choices":null}),
        ]
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n";
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: sse,
        }]);
        let (config, config_dir) = make_config(
            &server.base_url,
            json!({"thinking_arg":"reasoning_effort","thinking_level":"high"}),
        );
        let provider = Provider::new(config).unwrap();
        let mut events = Vec::new();
        let response = provider
            .complete(
                &[Message::user("hello")],
                &tool_schemas(),
                true,
                |event| match event {
                    StreamEvent::Reasoning(text) => events.push(("reasoning", text.to_owned())),
                    StreamEvent::Content(text) => events.push(("content", text.to_owned())),
                },
            )
            .unwrap();
        let requests = server.finish();
        assert_eq!(response.reasoning, "thinking");
        assert_eq!(response.content, "answer");
        assert_eq!(response.tool_calls[0].id, "call_1");
        assert_eq!(response.tool_calls[0].function.name, "bash");
        assert_eq!(
            response.tool_calls[0].function.arguments,
            r#"{"command":"echo ok"}"#
        );
        assert_eq!(
            events,
            vec![
                ("reasoning", "thinking".to_owned()),
                ("content", "answer".to_owned())
            ]
        );
        assert_eq!(requests[0]["stream"], true);
        assert_eq!(requests[0]["reasoning_effort"], "high");
        assert_eq!(requests[0]["messages"][0]["role"], "user");
        assert_eq!(
            requests[0]["tools"].as_array().unwrap().len(),
            tool_schemas().len()
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn a_stream_cut_before_its_end_is_an_error() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"choices\":[{\"delta\":{\"content\":\"half an ans\"}}]}\n\n".to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap_err();
        let _ = server.finish();
        assert!(
            error
                .to_string()
                .contains("provider stream ended before it finished"),
            "a cut stream must not pass as a complete answer: {error}"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn a_finish_reason_without_done_still_completes() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n".to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let response = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .expect("a provider that closes after finish_reason is complete");
        let _ = server.finish();
        assert_eq!(response.content, "done");
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn streamed_error_event_is_reported_instead_of_looking_empty() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"error\":{\"message\":\"boom\"}}\n\n".to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap_err();
        let requests = server.finish();
        assert_eq!(error.to_string(), "boom");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn typed_sse_error_event_is_reported() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "event: error\ndata: {\"message\":\"overloaded\"}\n\n".to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap_err();
        let requests = server.finish();
        assert_eq!(error.to_string(), "overloaded");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn typed_sse_error_event_does_not_require_a_chunk_shaped_payload() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "event: error\ndata: overloaded, retry later\n\n".to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap_err();
        let requests = server.finish();
        assert_eq!(error.to_string(), "overloaded, retry later");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn unknown_sse_fields_before_data_are_ignored() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: format!(
                "vendor: keepalive\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":{"content":"hello"}}]})
            ),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let response = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap();
        let requests = server.finish();
        assert_eq!(response.content, "hello");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn streaming_request_accepts_a_plain_json_completion() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "application/json",
            body: json!({"choices":[{"message":{"reasoning_content":"plan","content":"done"}}]})
                .to_string(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let mut events = Vec::new();
        let response = provider
            .complete(&[Message::user("hi")], &[], true, |event| match event {
                StreamEvent::Reasoning(text) => events.push(("reasoning", text.to_owned())),
                StreamEvent::Content(text) => events.push(("content", text.to_owned())),
            })
            .unwrap();
        let requests = server.finish();
        assert_eq!(response.content, "done");
        assert_eq!(response.reasoning, "plan");
        assert_eq!(
            events,
            vec![
                ("reasoning", "plan".to_owned()),
                ("content", "done".to_owned())
            ]
        );
        assert_eq!(requests[0]["stream"], true);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn a_cancelled_stream_stops_before_reading_any_event() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\ndata: [DONE]\n\n"
                .to_owned(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let cancelled = AtomicBool::new(true);
        let mut events = 0;
        let result =
            provider.complete_cancellable(&[Message::user("hello")], &[], true, &cancelled, |_| {
                events += 1
            });
        let requests = server.finish();
        assert!(result.is_err());
        assert_eq!(events, 0);
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn streaming_request_reports_a_json_error_sent_with_status_200() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "application/json",
            body: json!({"error":{"message":"bad gateway"}}).to_string(),
        }]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], true, |_| {})
            .unwrap_err();
        let requests = server.finish();
        assert_eq!(error.to_string(), "bad gateway");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    fn plain_answer(text: &str) -> Reply {
        Reply {
            status: 200,
            content_type: "application/json",
            body: json!({"choices":[{"message":{"content":text}}]}).to_string(),
        }
    }

    fn plain_error(status: u16) -> Reply {
        Reply {
            status,
            content_type: "application/json",
            body: json!({"error":{"message":"nope"}}).to_string(),
        }
    }

    #[test]
    fn status_message_matches_the_openai_sdk_text() {
        assert_eq!(status_message(404, "not json"), "Error code: 404");
        assert_eq!(
            status_message(400, r#"{"error":{"message":"bad"}}"#),
            "Error code: 400 - bad"
        );
        assert_eq!(
            status_message(400, r#"{"message":"top"}"#),
            "Error code: 400 - top"
        );
        assert_eq!(
            status_message(400, r#"{"error":{"message":""}}"#),
            "Error code: 400"
        );
        assert_eq!(
            status_message(400, r#"{"error":"text"}"#),
            "Error code: 400"
        );
        assert_eq!(status_message(400, "[1]"), "Error code: 400");
    }

    #[test]
    fn transient_server_errors_are_retried_like_the_openai_sdk() {
        let server = MockServer::start(vec![plain_error(500), plain_answer("recovered")]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let response = provider
            .complete(&[Message::user("hi")], &[], false, |_| {})
            .unwrap();
        let requests = server.finish();
        assert_eq!(response.content, "recovered");
        assert_eq!(requests.len(), 2);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn client_errors_are_not_retried() {
        let server = MockServer::start(vec![plain_error(400)]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], false, |_| {})
            .unwrap_err();
        let requests = server.finish();
        let failure = error.downcast_ref::<ProviderError>().unwrap();
        assert_eq!(failure.status, Some(400));
        assert_eq!(error.to_string(), "Error code: 400 - nope");
        assert_eq!(requests.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn retries_stop_after_the_sdk_limit() {
        let server = MockServer::start(vec![plain_error(503), plain_error(503), plain_error(503)]);
        let (config, config_dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let error = provider
            .complete(&[Message::user("hi")], &[], false, |_| {})
            .unwrap_err();
        let requests = server.finish();
        assert_eq!(error.to_string(), "Error code: 503 - nope");
        assert_eq!(requests.len(), 3);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn message_wire_shape_matches_openai_roles() {
        let value = serde_json::to_value(Message::assistant(
            None,
            vec![ToolCall {
                id: "call_1".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "bash".into(),
                    arguments: "{}".into(),
                },
            }],
        ))
        .unwrap();
        assert_eq!(value["role"], "assistant");
        assert_eq!(value["content"], Value::Null);
        assert_eq!(value["tool_calls"][0]["type"], "function");
        let plain =
            serde_json::to_value(Message::assistant(Some("hi".into()), Vec::new())).unwrap();
        assert_eq!(plain["content"], "hi");
        assert!(plain.get("tool_calls").is_none());
    }

    #[test]
    fn provider_usage_is_reported_and_accumulated() {
        let server = MockServer::start(vec![Reply {
            status: 200,
            content_type: "application/json",
            body: json!({
                "choices": [{"message": {"content": "ok"}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14}
            })
            .to_string(),
        }]);
        let (config, dir) = make_config(&server.base_url, json!({}));
        let provider = Provider::new(config).unwrap();
        let response = provider
            .complete(&[Message::user("hi")], &[], false, |_| {})
            .unwrap();
        assert_eq!(response.usage.unwrap().total_tokens, 14);
        assert_eq!(provider.usage().prompt_tokens, 10);
        assert_eq!(provider.usage().completion_tokens, 4);
        assert_eq!(provider.usage().total_tokens, 14);
        let _ = server.finish();
        let _ = std::fs::remove_dir_all(dir);
    }
}
