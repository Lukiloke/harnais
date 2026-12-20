//! Local web interface.
//!
//! `harnais --web` serves one page on loopback and drives the same agent loop
//! as the terminal shells. The page polls a JSON state endpoint; actions are
//! small POSTs. The server owns one session, a message queue and the skills
//! marketplace, and it implements [`TurnUi`] so streaming, tool cards and
//! approvals reach the browser.
//!
//! No framework and no new dependency: the HTTP/1.1 subset, the page and the
//! JSON are all in the binary.

use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::{
    agent::{self, Confirmation, TurnUi},
    config::Config,
    ops,
    provider::{Message, Provider, StreamEvent, SYSTEM},
    sessions::{SessionSettings, SessionStore},
    skills::{self, Skill, SkillStore},
    subagents::SubagentManager,
    theme,
};

pub const DEFAULT_PORT: u16 = 7878;

#[derive(Clone, Debug, PartialEq, Eq)]
struct QueueItem {
    id: u64,
    text: String,
}

/// Messages typed while a turn runs wait here, in order, and can be edited,
/// moved or deleted before they are sent.
#[derive(Default)]
struct Queue {
    items: VecDeque<QueueItem>,
    next_id: u64,
}

impl Queue {
    fn push(&mut self, text: String) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.items.push_back(QueueItem { id, text });
        id
    }

    fn edit(&mut self, id: u64, text: String) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        item.text = text;
        true
    }

    fn delete(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        self.items.len() != before
    }

    fn move_item(&mut self, id: u64, delta: isize) -> bool {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return false;
        };
        let target = index as isize + delta;
        if target < 0 || target >= self.items.len() as isize {
            return false;
        }
        self.items.swap(index, target as usize);
        true
    }

    fn pop(&mut self) -> Option<QueueItem> {
        self.items.pop_front()
    }

    fn json(&self) -> Vec<Value> {
        self.items
            .iter()
            .map(|item| json!({ "id": item.id, "text": item.text }))
            .collect()
    }
}

#[derive(Clone, Debug)]
struct ToolCard {
    command: String,
    output: String,
}

/// What the browser sees for the turn that is running now.
#[derive(Default)]
struct UiState {
    stream: String,
    reasoning: String,
    tools: Vec<ToolCard>,
    status: String,
    approval: Option<String>,
    approval_preview: Option<String>,
    answer: Option<Confirmation>,
}

struct Inner {
    config: Config,
    messages: Vec<Message>,
    queue: Queue,
    current: Option<String>,
    busy: bool,
    /// A compact or a session switch is changing the history. New turns wait.
    maintenance: bool,
    activity: Vec<String>,
    notice: Vec<String>,
    autosave: Option<String>,
    save_warned: bool,
    directory: PathBuf,
    skills: SkillStore,
    active_skill: Option<Skill>,
    store: SessionStore,
    provider: Provider,
    subagents: SubagentManager,
    version: u64,
}

struct Shared {
    inner: Mutex<Inner>,
    ui: Mutex<UiState>,
    approval: Condvar,
}

impl Shared {
    fn new(config: Config, directory: PathBuf, resume: Option<Option<String>>) -> Result<Self> {
        let provider = Provider::new(config.clone())?;
        // The browser has no prompt loop, so a worker that asked for a command
        // approval would wait forever. Headless subagents deny the command and
        // keep going instead.
        let subagents = SubagentManager::new(provider.clone(), config.clone(), true);
        let store = SessionStore::default();
        let mut config = config;
        let mut messages = vec![Message::system(SYSTEM)];
        let mut autosave = None;
        if let Some(name) = resume {
            let path = if name.as_deref().unwrap_or_default().is_empty() {
                store.list().first().map(|(_, name)| store.dir().join(name))
            } else {
                store.find(name.as_deref().unwrap_or_default())
            };
            if let Some(path) = path {
                let mut settings = SessionSettings::default();
                if let Ok(loaded) = store.load(&path, Some(&mut settings)) {
                    messages = loaded;
                    let _ = ops::apply_session_settings(&mut config, &provider, &settings, true);
                    autosave = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned());
                }
            }
        }
        let skills = SkillStore::discover(&directory);
        Ok(Self {
            inner: Mutex::new(Inner {
                config,
                messages,
                queue: Queue::default(),
                current: None,
                busy: false,
                maintenance: false,
                activity: Vec::new(),
                notice: Vec::new(),
                autosave,
                save_warned: false,
                directory,
                skills,
                active_skill: None,
                store,
                provider,
                subagents,
                version: 0,
            }),
            ui: Mutex::new(UiState::default()),
            approval: Condvar::new(),
        })
    }

    fn bump(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.version += 1;
        }
    }
}

/// A bound server that has not accepted a connection yet. The native window
/// serves on a background thread, so the accept loop and the UI do not block
/// each other.
pub struct Server {
    url: String,
    listener: TcpListener,
    token: String,
    shared: Arc<Shared>,
}

impl Server {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Serves until the process stops.
    pub fn serve(self) -> Result<i32> {
        for stream in self.listener.incoming() {
            let Ok(stream) = stream else {
                continue;
            };
            let shared = self.shared.clone();
            let token = self.token.clone();
            thread::spawn(move || handle(stream, shared, token));
        }
        Ok(0)
    }
}

/// Binds the loopback port and prepares the page URL.
pub fn start(
    config: Config,
    directory: PathBuf,
    resume: Option<Option<String>>,
    port: u16,
) -> Result<Server> {
    // The saved theme applies to the page and the native window too, not
    // only to the terminal shells.
    theme::set(&config.theme);
    let shared = Arc::new(Shared::new(config, directory, resume)?);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
    let address = listener.local_addr()?;
    let token = random_token();
    let url = format!("http://127.0.0.1:{}/?token={token}", address.port());
    Ok(Server {
        url,
        listener,
        token,
        shared,
    })
}

/// Starts the server and blocks until the process is stopped.
pub fn run(
    config: Config,
    directory: PathBuf,
    resume: Option<Option<String>>,
    port: u16,
    open: bool,
) -> Result<i32> {
    // A turn installs the handler later; install it now so Ctrl+C in this
    // console stops the server even before the first prompt.
    agent::install_interrupt_handler();
    agent::exit_on_interrupt();
    let server = start(config, directory, resume, port)?;
    let url = server.url().to_owned();
    println!("harnais web: {url}");
    println!("loopback only · Ctrl+C stops the server");
    // The test harness sets this so a pty run cannot open a real browser.
    if open && std::env::var_os("HARNATS_NO_BROWSER").is_none() {
        open_browser(&url);
    }
    server.serve()
}

/// Same page and agent, in a native window instead of a browser tab.
/// Windows uses WebView2, macOS uses WKWebView, Linux uses WebKitGTK.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub fn run_window(
    config: Config,
    directory: PathBuf,
    resume: Option<Option<String>>,
    port: u16,
) -> Result<i32> {
    agent::install_interrupt_handler();
    agent::exit_on_interrupt();
    let server = start(config, directory, resume, port)?;
    let url = server.url().to_owned();
    println!("harnais window: {url}");
    thread::spawn(move || {
        let _ = server.serve();
    });
    crate::window::run(&url).context("could not open the native window")?;
    Ok(0)
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
pub fn run_window(
    _config: Config,
    _directory: PathBuf,
    _resume: Option<Option<String>>,
    _port: u16,
) -> Result<i32> {
    anyhow::bail!("the native window is available on Windows, macOS and Linux; use --web")
}

/// Replaces the system opener. Tests point it at a script that records the
/// URL, and a wrapper can redirect the browser.
const OPEN_COMMAND_ENV: &str = "HARNATS_OPEN_COMMAND";

/// Best effort: the URL is always printed, so a missing browser helper is not
/// an error.
fn open_browser(url: &str) {
    if let Some(program) = std::env::var_os(OPEN_COMMAND_ENV) {
        spawn_opener(program, url);
        return;
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd");
        command.raw_arg(windows_start_command(url));
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    let _ = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `cmd` splits an unquoted argument at `=`, which cut the token from the
/// URL and left the browser on a 401 page. Keep the URL quoted.
#[cfg(target_os = "windows")]
fn windows_start_command(url: &str) -> String {
    format!("/C start \"\" \"{url}\"")
}

/// Runs an injected opener with the URL as its last argument. On Windows a
/// `.cmd`/`.bat` script must go through `cmd /C`; an `.exe` runs directly.
fn spawn_opener(program: std::ffi::OsString, url: &str) {
    #[cfg(target_os = "windows")]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let script = Path::new(&program)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
        if script {
            let mut command = std::process::Command::new("cmd");
            // Outer quotes make cmd keep the script path quoted; without them
            // cmd strips the first quote and fails to find the script.
            command.raw_arg(format!("/C \"\"{}\" \"{url}\"\"", program.display()));
            command
        } else {
            let mut command = std::process::Command::new(&program);
            command.arg(url);
            command
        }
    };
    #[cfg(not(target_os = "windows"))]
    let mut command = {
        let mut command = std::process::Command::new(&program);
        command.arg(url);
        command
    };
    let _ = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn random_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    nanos.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    format!("{:016x}{:016x}", hasher.finish(), nanos as u64)
}

fn token_ok(expected: &str, given: &str) -> bool {
    expected.len() == given.len()
        && expected
            .bytes()
            .zip(given.bytes())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right))
            == 0
}

struct Request {
    method: String,
    path: String,
    query: String,
    token_header: String,
    body: String,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let (path, query) = target
        .split_once('?')
        .map_or((target.as_str(), ""), |(path, query)| (path, query));
    let mut length = 0usize;
    let mut token_header = String::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            break;
        }
        if header.trim().is_empty() {
            break;
        }
        let lowered = header.to_ascii_lowercase();
        if let Some(value) = lowered.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if let Some(value) = lowered.strip_prefix("x-token:") {
            token_header = value.trim().to_owned();
        }
    }
    if length > 1_000_000 {
        return None;
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut body).ok()?;
    }
    Some(Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        token_header,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| value.to_owned())
    })
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

fn handle(mut stream: TcpStream, shared: Arc<Shared>, token: String) {
    let Some(request) = read_request(&mut stream) else {
        respond(&mut stream, 400, "text/plain", "bad request");
        return;
    };
    let given = query_param(&request.query, "token").unwrap_or(request.token_header.clone());
    if !token_ok(&token, &given) {
        respond(&mut stream, 401, "text/plain", "missing or wrong token");
        return;
    }
    let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
    let (status, content_type, payload) = route(&shared, &request.method, &request.path, &body);
    respond(&mut stream, status, content_type, &payload);
}

fn route(
    shared: &Arc<Shared>,
    method: &str,
    path: &str,
    body: &Value,
) -> (u16, &'static str, String) {
    let json_type = "application/json";
    match (method, path) {
        ("GET", "/") => (
            200,
            "text/html; charset=utf-8",
            crate::web_assets::PAGE.to_owned(),
        ),
        ("GET", "/api/state") => (200, json_type, state_json(shared).to_string()),
        ("POST", "/api/send") => {
            let text = body["text"].as_str().unwrap_or_default().trim().to_owned();
            if text.is_empty() {
                return (
                    400,
                    json_type,
                    json!({"error": "empty message"}).to_string(),
                );
            }
            enqueue(shared, text);
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/queue") => {
            let op = body["op"].as_str().unwrap_or_default();
            let id = body["id"].as_u64().unwrap_or(0);
            let ok = match op {
                "edit" => {
                    let text = body["text"].as_str().unwrap_or_default().trim().to_owned();
                    if text.is_empty() {
                        false
                    } else {
                        let mut inner = shared.inner.lock().unwrap();
                        let changed = inner.queue.edit(id, text);
                        inner.version += 1;
                        changed
                    }
                }
                "delete" => {
                    let mut inner = shared.inner.lock().unwrap();
                    let changed = inner.queue.delete(id);
                    inner.version += 1;
                    changed
                }
                "move" => {
                    let delta = body["delta"].as_i64().unwrap_or(0) as isize;
                    let mut inner = shared.inner.lock().unwrap();
                    let changed = inner.queue.move_item(id, delta);
                    inner.version += 1;
                    changed
                }
                _ => false,
            };
            if ok {
                (200, json_type, state_json(shared).to_string())
            } else {
                (
                    400,
                    json_type,
                    json!({"error": "queue change refused"}).to_string(),
                )
            }
        }
        ("POST", "/api/approve") => {
            let allow = body["allow"].as_bool().unwrap_or(false);
            let always = allow && body["always"].as_bool().unwrap_or(false);
            let answer = if always {
                Confirmation::Always
            } else if allow {
                Confirmation::Yes
            } else {
                Confirmation::No
            };
            {
                let mut ui = shared.ui.lock().unwrap();
                ui.answer = Some(answer);
                ui.approval = None;
                ui.approval_preview = None;
            }
            shared.approval.notify_all();
            shared.bump();
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/interrupt") => {
            agent::request_interrupt();
            {
                let mut ui = shared.ui.lock().unwrap();
                if ui.approval.is_some() {
                    ui.answer = Some(Confirmation::No);
                    ui.approval = None;
                    ui.approval_preview = None;
                }
            }
            shared.approval.notify_all();
            shared.bump();
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/theme") => {
            let name = body["name"].as_str().unwrap_or_default();
            let Some(selected) = theme::set(name) else {
                return (
                    400,
                    json_type,
                    json!({ "error": "unknown theme" }).to_string(),
                );
            };
            {
                let mut inner = shared.inner.lock().unwrap();
                let directory = inner.directory.clone();
                let saved = inner.config.save_theme(selected.slug, &directory);
                inner.notice.push(match saved {
                    Ok(()) => format!("theme: {} (saved)", selected.label),
                    Err(error) => {
                        format!("theme: {} (this session only: {error:#})", selected.label)
                    }
                });
                inner.version += 1;
            }
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/model") => {
            let name = body["name"].as_str().unwrap_or_default().trim().to_owned();
            if name.is_empty() {
                return (400, json_type, json!({"error": "empty model"}).to_string());
            }
            let mut inner = shared.inner.lock().unwrap();
            let directory = inner.directory.clone();
            let saved = inner.config.save_model(&name, &directory);
            let applied = inner.provider.update_config(inner.config.clone());
            inner.subagents.update_config(inner.config.clone());
            let notice = match (saved, applied) {
                (Ok(()), Ok(())) => format!("model: {name} (saved)"),
                (Err(error), _) => {
                    format!("cannot save model: {error:#}\nmodel: {name} (this session only)")
                }
                (_, Err(error)) => format!("model: {name} (provider error: {error:#})"),
            };
            inner.notice.push(notice);
            inner.version += 1;
            drop(inner);
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/thinking") => {
            let level = body["level"].as_str().unwrap_or_default().trim().to_owned();
            if !crate::config::LEVELS.contains(&level.as_str()) {
                return (
                    400,
                    json_type,
                    json!({"error": "unknown thinking level"}).to_string(),
                );
            }
            let mut inner = shared.inner.lock().unwrap();
            let directory = inner.directory.clone();
            inner.config.thinking_level = (level != "off").then(|| level.clone());
            let saved = inner.config.save_thinking(&level, &directory);
            let applied = inner.provider.update_config(inner.config.clone());
            inner.subagents.update_config(inner.config.clone());
            let notice = match (saved, applied) {
                (Ok(()), Ok(())) => format!("thinking: {level} (saved)"),
                (Err(error), _) => format!(
                    "cannot save thinking: {error:#}\nthinking: {level} (this session only)"
                ),
                (_, Err(error)) => {
                    format!("thinking: {level} (provider error: {error:#})")
                }
            };
            inner.notice.push(notice);
            inner.version += 1;
            drop(inner);
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/permissions") => {
            let Some(mode) =
                crate::tools::PermissionMode::parse(body["mode"].as_str().unwrap_or_default())
            else {
                return (
                    400,
                    json_type,
                    json!({"error": "unknown permission mode"}).to_string(),
                );
            };
            let mut inner = shared.inner.lock().unwrap();
            let directory = inner.directory.clone();
            let saved = inner.config.save_permissions(mode, &directory);
            inner.subagents.update_config(inner.config.clone());
            inner.notice.push(match saved {
                Ok(()) => format!("permissions: {mode} (saved)"),
                Err(error) => format!(
                    "cannot save permissions: {error:#}\npermissions: {mode} (this session only)"
                ),
            });
            inner.version += 1;
            drop(inner);
            (200, json_type, state_json(shared).to_string())
        }
        ("POST", "/api/session") => {
            let op = body["op"].as_str().unwrap_or_default();
            let name = body["name"].as_str().unwrap_or_default().trim().to_owned();
            match op {
                "new" => {
                    let mut inner = shared.inner.lock().unwrap();
                    if inner.busy || inner.maintenance {
                        return (
                            409,
                            json_type,
                            json!({"error": "a turn is running"}).to_string(),
                        );
                    }
                    inner.messages = vec![Message::system(SYSTEM)];
                    inner.autosave = None;
                    inner.active_skill = None;
                    // The command log belongs to the old conversation too.
                    inner.activity.clear();
                    inner.notice.push("new session".to_owned());
                    inner.version += 1;
                    drop(inner);
                    (200, json_type, state_json(shared).to_string())
                }
                "resume" => {
                    let path = {
                        let Ok(mut inner) = shared.inner.lock() else {
                            return (
                                500,
                                json_type,
                                json!({"error": "state unavailable"}).to_string(),
                            );
                        };
                        if inner.busy || inner.maintenance {
                            return (
                                409,
                                json_type,
                                json!({"error": "a turn is running"}).to_string(),
                            );
                        }
                        inner.maintenance = true;
                        inner.version += 1;
                        if name.is_empty() {
                            inner
                                .store
                                .list()
                                .first()
                                .map(|(_, file)| inner.store.dir().join(file))
                        } else {
                            // The page lists file names; `/sessions` accepts the
                            // bare name. Accept both.
                            let lookup = name.strip_suffix(".json").unwrap_or(&name);
                            inner.store.find(lookup)
                        }
                    };
                    let Some(path) = path else {
                        release_maintenance(shared);
                        return (
                            404,
                            json_type,
                            json!({"error": "no such session"}).to_string(),
                        );
                    };
                    let store = shared.inner.lock().unwrap().store.clone();
                    let mut settings = SessionSettings::default();
                    match store.load(&path, Some(&mut settings)) {
                        Ok(messages) => {
                            let mut inner = shared.inner.lock().unwrap();
                            inner.messages = messages;
                            // A skill belongs to the conversation that chose it.
                            // Keeping it would push its prompt onto the resumed one.
                            inner.active_skill = None;
                            // The command log belongs to the old conversation too.
                            inner.activity.clear();
                            inner.autosave = path
                                .file_name()
                                .map(|file| file.to_string_lossy().into_owned());
                            let provider = inner.provider.clone();
                            let _ = ops::apply_session_settings(
                                &mut inner.config,
                                &provider,
                                &settings,
                                true,
                            );
                            inner.subagents.update_config(inner.config.clone());
                            inner.notice.push(format!(
                                "resumed: {}",
                                path.file_name()
                                    .map(|file| file.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            ));
                            drop(inner);
                            release_maintenance(shared);
                            (200, json_type, state_json(shared).to_string())
                        }
                        Err(error) => {
                            release_maintenance(shared);
                            (
                                400,
                                json_type,
                                json!({"error": format!("{error:#}")}).to_string(),
                            )
                        }
                    }
                }
                _ => (
                    400,
                    json_type,
                    json!({"error": "unknown session operation"}).to_string(),
                ),
            }
        }
        ("POST", "/api/compact") => {
            let (mut messages, provider) = {
                let Ok(mut inner) = shared.inner.lock() else {
                    return (
                        500,
                        json_type,
                        json!({"error": "state unavailable"}).to_string(),
                    );
                };
                if inner.busy || inner.maintenance {
                    return (
                        409,
                        json_type,
                        json!({"error": "a turn is running"}).to_string(),
                    );
                }
                // Hold the turn gate for the whole provider call, so a queued
                // message cannot start and change the history underneath.
                inner.maintenance = true;
                inner.version += 1;
                (inner.messages.clone(), inner.provider.clone())
            };
            match crate::ops::compact(&mut messages, &provider) {
                Ok(note) => {
                    {
                        let mut inner = shared.inner.lock().unwrap();
                        inner.messages = messages;
                        inner.notice.push(note);
                    }
                    release_maintenance(shared);
                    (200, json_type, state_json(shared).to_string())
                }
                Err(error) => {
                    release_maintenance(shared);
                    (400, json_type, json!({"error": error}).to_string())
                }
            }
        }
        ("POST", "/api/save") => {
            {
                let mut inner = shared.inner.lock().unwrap();
                let settings =
                    ops::session_settings(&inner.config, &ops::current_cwd(&inner.directory));
                let result = inner
                    .store
                    .save(&inner.messages, crate::sessions::CURRENT, &settings);
                inner.notice.push(match result {
                    Ok(path) => format!("saved: {}", path.display()),
                    Err(error) => format!("cannot save: {error:#}"),
                });
                inner.version += 1;
            }
            (200, json_type, state_json(shared).to_string())
        }
        ("GET", "/api/skills") => (200, json_type, skills_json(shared).to_string()),
        ("POST", "/api/skills/scan") => {
            let name = body["name"].as_str().unwrap_or_default();
            match scan_named(shared, name) {
                Some(report) => (200, json_type, report_json(&report).to_string()),
                None => (
                    404,
                    json_type,
                    json!({"error": "no such skill"}).to_string(),
                ),
            }
        }
        ("POST", "/api/skills/browse") => {
            let query = body["query"].as_str().unwrap_or_default();
            match skills::browse(query, skills::BROWSE_LIMIT) {
                Ok(results) => {
                    let results: Vec<Value> = results
                        .iter()
                        .map(|skill| {
                            json!({
                                "name": skill.name,
                                "description": skill.description,
                                "source": skill.source,
                                "slug": skill.slug,
                                "installs": skill.installs,
                                "url": skill.url,
                            })
                        })
                        .collect();
                    (200, json_type, json!({ "results": results }).to_string())
                }
                Err(error) => (
                    400,
                    json_type,
                    json!({ "error": format!("{error:#}") }).to_string(),
                ),
            }
        }
        ("POST", "/api/skills/browse/install") => {
            let source = body["source"].as_str().unwrap_or_default();
            let slug = body["slug"].as_str().unwrap_or_default();
            let force = body["force"].as_bool().unwrap_or(false);
            let replace = body["replace"].as_bool().unwrap_or(false);
            let root = {
                let inner = shared.inner.lock().unwrap();
                skills::project_root(&inner.directory)
            };
            match skills::install_remote(source, slug, &root, force, replace) {
                Ok((path, report)) => {
                    {
                        let mut inner = shared.inner.lock().unwrap();
                        inner.skills = SkillStore::discover(&inner.directory);
                        inner
                            .notice
                            .push(format!("installed skill from the web: {}", path.display()));
                        inner.version += 1;
                    }
                    (
                        200,
                        json_type,
                        json!({
                            "ok": true,
                            "path": path.display().to_string(),
                            "scan": report_json(&report),
                            "state": state_json(shared),
                        })
                        .to_string(),
                    )
                }
                Err(error) => (
                    400,
                    json_type,
                    json!({ "error": format!("{error:#}") }).to_string(),
                ),
            }
        }
        ("POST", "/api/skills/install") => {
            let name = body["name"].as_str().unwrap_or_default();
            let force = body["force"].as_bool().unwrap_or(false);
            // Replacing a skill the user may have edited is a separate decision
            // from accepting a dangerous scan.
            let replace = body["replace"].as_bool().unwrap_or(false);
            let root = {
                let inner = shared.inner.lock().unwrap();
                skills::project_root(&inner.directory)
            };
            match skills::install_catalog(name, &root, force, replace) {
                Ok((path, report)) => {
                    {
                        let mut inner = shared.inner.lock().unwrap();
                        inner.skills = SkillStore::discover(&inner.directory);
                        inner
                            .notice
                            .push(format!("installed skill: {}", path.display()));
                        inner.version += 1;
                    }
                    (
                        200,
                        json_type,
                        json!({
                            "ok": true,
                            "path": path.display().to_string(),
                            "scan": report_json(&report),
                            "state": state_json(shared),
                        })
                        .to_string(),
                    )
                }
                Err(error) => (
                    400,
                    json_type,
                    json!({"error": format!("{error:#}")}).to_string(),
                ),
            }
        }
        ("POST", "/api/skills/remove") => {
            let name = body["name"].as_str().unwrap_or_default();
            let removed = {
                let mut inner = shared.inner.lock().unwrap();
                match inner.skills.remove(name) {
                    Ok(path) => {
                        if inner
                            .active_skill
                            .as_ref()
                            .is_some_and(|skill| skill.name == name)
                        {
                            inner.active_skill = None;
                        }
                        inner
                            .notice
                            .push(format!("removed skill: {}", path.display()));
                        inner.version += 1;
                        Ok(())
                    }
                    Err(error) => Err(format!("{error:#}")),
                }
            };
            match removed {
                Ok(()) => (200, json_type, state_json(shared).to_string()),
                Err(error) => (400, json_type, json!({ "error": error }).to_string()),
            }
        }
        ("POST", "/api/skill") => {
            let name = body["name"].as_str().unwrap_or_default();
            let activated = {
                let mut inner = shared.inner.lock().unwrap();
                if name == "off" {
                    inner.active_skill = None;
                    inner.notice.push("skill: off".to_owned());
                    true
                } else if let Some(skill) = inner.skills.get(name).cloned() {
                    inner.notice.push(format!("skill: {}", skill.name));
                    inner.active_skill = Some(skill);
                    true
                } else {
                    false
                }
            };
            if !activated {
                return (
                    404,
                    json_type,
                    json!({ "error": "no such skill" }).to_string(),
                );
            }
            shared.bump();
            (200, json_type, state_json(shared).to_string())
        }
        _ => (404, "text/plain", "not found".to_owned()),
    }
}

fn enqueue(shared: &Arc<Shared>, text: String) {
    let start = {
        let mut inner = shared.inner.lock().unwrap();
        inner.queue.push(text);
        inner.version += 1;
        if inner.busy || inner.maintenance {
            false
        } else {
            inner.busy = true;
            true
        }
    };
    if start {
        spawn_worker(shared.clone());
    }
}

/// Clears the maintenance flag and starts a queued turn if one waited.
fn release_maintenance(shared: &Arc<Shared>) {
    let start = {
        let mut inner = shared.inner.lock().unwrap();
        inner.maintenance = false;
        inner.version += 1;
        if !inner.busy && !inner.queue.items.is_empty() {
            inner.busy = true;
            true
        } else {
            false
        }
    };
    if start {
        spawn_worker(shared.clone());
    }
}

fn spawn_worker(shared: Arc<Shared>) {
    thread::spawn(move || loop {
        let text = {
            let mut inner = shared.inner.lock().unwrap();
            match inner.queue.pop() {
                Some(item) => {
                    inner.current = Some(item.text.clone());
                    inner.version += 1;
                    Some(item.text)
                }
                None => {
                    inner.busy = false;
                    inner.current = None;
                    inner.version += 1;
                    return;
                }
            }
        };
        let Some(text) = text else {
            return;
        };
        run_turn(&shared, &text);
    });
}

fn run_turn(shared: &Arc<Shared>, text: &str) {
    let (mut messages, provider, config, subagents, skill) = {
        let inner = shared.inner.lock().unwrap();
        (
            inner.messages.clone(),
            inner.provider.clone(),
            inner.config.clone(),
            inner.subagents.clone(),
            inner.active_skill.clone(),
        )
    };
    {
        let mut ui = shared.ui.lock().unwrap();
        *ui = UiState::default();
    }
    let mut ui = WebUi {
        shared: shared.clone(),
    };
    let reply = agent::chat_with_skill_ui(
        &mut messages,
        Some(text),
        &provider,
        &config,
        &subagents,
        skill.as_ref(),
        &mut ui,
    );
    let mut inner = shared.inner.lock().unwrap();
    inner.messages = messages;
    inner.current = None;
    if let Some(note) = reply {
        inner.notice.push(note.to_owned());
    }
    autosave(&mut inner);
    inner.version += 1;
}

fn autosave(inner: &mut Inner) {
    let settings = ops::session_settings(&inner.config, &ops::current_cwd(&inner.directory));
    if let Err(error) = ops::autosave(
        &inner.store,
        &inner.messages,
        &settings,
        &mut inner.autosave,
    ) {
        if !inner.save_warned {
            inner
                .notice
                .push(format!("session persistence unavailable: {error:#}"));
            inner.save_warned = true;
        }
    }
}

struct WebUi {
    shared: Arc<Shared>,
}

impl TurnUi for WebUi {
    fn begin(&mut self) {
        if let Ok(mut ui) = self.shared.ui.lock() {
            ui.stream.clear();
            ui.reasoning.clear();
            ui.status = "streaming".to_owned();
        }
        self.shared.bump();
    }

    fn stream(&mut self, event: StreamEvent<'_>, _started: std::time::Instant) {
        if let Ok(mut ui) = self.shared.ui.lock() {
            match event {
                StreamEvent::Content(text) => ui.stream.push_str(text),
                StreamEvent::Reasoning(text) => ui.reasoning.push_str(text),
            }
        }
        self.shared.bump();
    }

    fn finish(&mut self) {
        if let Ok(mut ui) = self.shared.ui.lock() {
            ui.status.clear();
            // The finished text is in the transcript now; keeping the live
            // buffer would show the same answer twice.
            ui.stream.clear();
            ui.reasoning.clear();
        }
        self.shared.bump();
    }

    fn tool(&mut self, command: &str, output: &str) {
        if let Ok(mut ui) = self.shared.ui.lock() {
            ui.tools.push(ToolCard {
                command: command.to_owned(),
                output: output.to_owned(),
            });
        }
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.activity.push(format!(
                "$ {}",
                command
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(60)
                    .collect::<String>()
            ));
            if inner.activity.len() > 12 {
                inner.activity.remove(0);
            }
        }
        self.shared.bump();
    }

    fn reasoning_note(&mut self, text: &str, _started: std::time::Instant) {
        if let Ok(mut ui) = self.shared.ui.lock() {
            ui.reasoning = text.trim().to_owned();
        }
        self.shared.bump();
    }

    fn error(&mut self, text: &str) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.notice.push(text.to_owned());
            if inner.notice.len() > 8 {
                inner.notice.remove(0);
            }
        }
        self.shared.bump();
    }

    fn confirm(&mut self, command: &str) -> Confirmation {
        let preview = match self.shared.inner.lock() {
            Ok(inner) => agent::diff_preview_in(command, &inner.config.working_dir),
            Err(_) => None,
        };
        {
            let Ok(mut ui) = self.shared.ui.lock() else {
                return Confirmation::No;
            };
            ui.approval = Some(command.to_owned());
            ui.approval_preview = preview;
            ui.answer = None;
        }
        self.shared.bump();
        let Ok(mut ui) = self.shared.ui.lock() else {
            return Confirmation::No;
        };
        while ui.approval.is_some() {
            match self.shared.approval.wait(ui) {
                Ok(guard) => ui = guard,
                Err(_) => return Confirmation::No,
            }
        }
        ui.answer.take().unwrap_or(Confirmation::Interrupted)
    }
}

fn state_json(shared: &Arc<Shared>) -> Value {
    let (inner_part, meta) = {
        let Ok(inner) = shared.inner.lock() else {
            return json!({"error": "state unavailable"});
        };
        let usage = inner.provider.usage();
        let messages: Vec<Value> = inner
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User { content } => Some(json!({"role": "user", "text": content})),
                Message::Assistant { content, .. } => content
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .map(|text| json!({"role": "assistant", "text": text})),
                Message::Tool { content, .. } => Some(json!({"role": "tool", "text": content})),
                Message::System { .. } => None,
            })
            .collect();
        (
            json!({ "version": inner.version, "busy": inner.busy, "current": inner.current.clone(), "messages": messages, "queue": inner.queue.json(), "activity": inner.activity.clone(), "notice": inner.notice.clone(), }),
            json!({
                "model": inner.config.model.clone(),
                "cwd": ops::current_cwd(&inner.directory).display().to_string(),
                "theme": theme::current().slug,
                "thinking": inner.config.thinking_level.clone().unwrap_or_else(|| "off".to_owned()),
                "permissions": inner.config.permissions.as_str(),
                "skills": inner.skills.names(),
                "active_skill": inner.active_skill.as_ref().map(|skill| skill.name.clone()),
                "tokens": {
                    "prompt": usage.prompt_tokens,
                    "completion": usage.completion_tokens,
                    "total": usage.total_tokens,
                },
                "session": inner.autosave.clone(),
                "sessions": inner
                    .store
                    .list()
                    .into_iter()
                    .take(12)
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>(),
            }),
        )
    };
    let ui_part = {
        let Ok(ui) = shared.ui.lock() else {
            return json!({"error": "state unavailable"});
        };
        json!({
            "stream": ui.stream,
            "reasoning": ui.reasoning,
            "status": ui.status,
            "approval": ui.approval,
            "approval_preview": ui.approval_preview,
            "tools": ui.tools.iter().map(|tool| json!({
                "command": tool.command,
                "output": tool.output,
            })).collect::<Vec<_>>(),
        })
    };
    let mut state = inner_part;
    if let (Some(state), Some(ui)) = (state.as_object_mut(), ui_part.as_object()) {
        for (key, value) in ui {
            state.insert(key.clone(), value.clone());
        }
        state.insert("meta".to_owned(), meta);
    }
    state
}

fn scan_named(shared: &Arc<Shared>, name: &str) -> Option<skills::ScanReport> {
    let inner = shared.inner.lock().ok()?;
    if let Some(skill) = inner.skills.get(name) {
        return Some(skills::scan(skill));
    }
    let entry = skills::catalog_entry(name)?;
    Some(skills::scan(&skills::from_catalog(&entry)))
}

fn report_json(report: &skills::ScanReport) -> Value {
    json!({
        "verdict": report.verdict.as_str(),
        "findings": report.findings.iter().map(|finding| json!({
            "severity": finding.severity.as_str(),
            "rule": finding.rule,
            "detail": finding.detail,
        })).collect::<Vec<_>>(),
    })
}

fn skills_json(shared: &Arc<Shared>) -> Value {
    let Ok(inner) = shared.inner.lock() else {
        return json!({"error": "skills unavailable"});
    };
    let project = skills::project_root(&inner.directory);
    let active = inner.active_skill.as_ref().map(|skill| skill.name.as_str());
    skills_payload(&inner.skills, &project, active)
}

/// Builds the drawer payload. `on_disk` is true when the project has a skill
/// directory that does not load, so the page can offer an explicit replacement
/// instead of an install that always fails with "already exists".
fn skills_payload(store: &SkillStore, project: &Path, active: Option<&str>) -> Value {
    let installed: Vec<Value> = store
        .list()
        .iter()
        .map(|skill| {
            json!({
                "name": skill.name,
                "description": skill.description,
                "tools": skill.tools_label(),
                "allow": skill.allow_label(),
                "path": skill.path.display().to_string(),
                "source": skill
                    .path
                    .parent()
                    .and_then(|dir| dir.parent())
                    .map(|root| root.display().to_string())
                    .unwrap_or_default(),
                "managed": skills::is_managed(&skill.path),
                "scan": report_json(&skills::scan(skill)),
            })
        })
        .collect();
    let catalog: Vec<Value> = skills::catalog()
        .iter()
        .map(|entry| {
            let skill = skills::from_catalog(entry);
            json!({
                "name": entry.name,
                "description": entry.description,
                "tools": skill.tools_label(),
                "installed": store.get(entry.name).is_some(),
                "on_disk": project.join(entry.name).exists(),
                "scan": report_json(&skills::scan(&skill)),
            })
        })
        .collect();
    json!({
        "installed": installed,
        "catalog": catalog,
        "active": active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn the_windows_opener_keeps_the_url_quoted() {
        let url = "http://127.0.0.1:7878/?token=abc123";
        let line = windows_start_command(url);
        assert!(
            line.contains(&format!("\"{url}\"")),
            "cmd would split the token from an unquoted URL: {line}"
        );
    }

    #[test]
    fn queue_edits_deletes_and_moves_in_place() {
        let mut queue = Queue::default();
        let first = queue.push("first".to_owned());
        let second = queue.push("second".to_owned());
        assert_eq!(queue.items.len(), 2);

        assert!(queue.edit(first, "first edited".to_owned()));
        assert_eq!(queue.items[0].text, "first edited");
        assert!(!queue.edit(999, "nope".to_owned()));

        assert!(queue.move_item(second, -1));
        assert_eq!(queue.items[0].id, second);
        assert!(!queue.move_item(second, -1), "cannot move past the front");

        assert!(queue.delete(first));
        assert!(!queue.delete(first));
        assert_eq!(queue.pop().map(|item| item.text), Some("second".to_owned()));
        assert!(queue.items.is_empty());
    }

    fn shared_with_config(prefix: &str) -> (Arc<Shared>, PathBuf) {
        let dir = crate::test_support::temp_dir(prefix);
        config_file(&dir);
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());
        (shared, dir)
    }

    #[test]
    fn the_model_route_updates_state_and_config() {
        let (shared, dir) = shared_with_config("web-model");
        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/model",
            &json!({"name": "next-model"}),
        );
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(state["meta"]["model"], "next-model");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            saved["model"], "next-model",
            "a restart must keep the new model"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_thinking_route_updates_state_and_config() {
        let (shared, dir) = shared_with_config("web-thinking");
        let (status, _, body) = route(&shared, "POST", "/api/thinking", &json!({"level": "high"}));
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(state["meta"]["thinking"], "high");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(saved["thinking_level"], "high");

        let (status, _, _) = route(&shared, "POST", "/api/thinking", &json!({"level": "turbo"}));
        assert_eq!(status, 400, "an unknown level must be refused");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_permissions_route_updates_state_and_config() {
        let (shared, dir) = shared_with_config("web-permissions");
        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/permissions",
            &json!({"mode": "excluded"}),
        );
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(state["meta"]["permissions"], "excluded");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(saved["permissions"], "excluded");

        let (status, _, _) = route(
            &shared,
            "POST",
            "/api/permissions",
            &json!({"mode": "yolo"}),
        );
        assert_eq!(status, 400, "an unknown mode must be refused");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_refused_queue_change_is_reported() {
        let page = crate::web_assets::PAGE;
        assert!(
            page.contains("Cannot update the queue: "),
            "a refused queue action is silent"
        );
    }

    #[test]
    fn a_failed_send_keeps_the_draft() {
        let page = crate::web_assets::PAGE;
        assert!(
            page.contains(r#"await api("/api/send", { text });"#),
            "the composer does not post the typed text"
        );
        assert!(
            page.contains("input.value.trim() === text"),
            "the composer must clear only after the send succeeded"
        );
    }

    #[test]
    fn a_compact_failure_does_not_repeat_its_prefix() {
        let page = crate::web_assets::PAGE;
        assert!(
            page.contains(r#"replace(/^cannot compact:\s*/i, "")"#),
            "the compact error keeps the prefix ops::compact already added"
        );
        assert!(page.contains("setHint(\"Cannot compact: \""));
    }

    #[test]
    fn the_permission_select_posts_to_the_route() {
        let page = crate::web_assets::PAGE;
        assert!(
            page.contains(r#"$("permissions-input").addEventListener("change""#),
            "the permission select needs a change listener"
        );
        assert!(
            page.contains(r#"changeSetting("/api/permissions""#),
            "the change listener must post the new mode"
        );
    }

    #[test]
    fn the_custom_pickers_drive_the_hidden_selects() {
        let page = crate::web_assets::PAGE;
        for name in ["thinking", "permissions"] {
            assert!(
                page.contains(&format!("id=\"{name}-menu\"")),
                "the {name} picker needs a styled menu"
            );
            assert!(
                page.contains(&format!("id=\"{name}-btn\"")),
                "the {name} picker needs a visible button"
            );
        }
        assert!(
            page.contains("select.dispatchEvent(new Event(\"change\""),
            "choosing a styled option must fire the select change handler"
        );
        assert!(
            !page.contains("<select class=\"chip input\" id=\"thinking-input\""),
            "the native select must stay hidden behind the styled picker"
        );
    }

    #[test]
    fn the_page_survives_every_theme_and_width() {
        let page = crate::web_assets::PAGE;
        // Code in a message must not sit on a dark block in the light theme.
        assert!(page.contains("--code:rgba(45,40,34,.08)"));
        assert!(page.contains("background:var(--code)"));
        // Narrow windows keep the cards reachable instead of hiding the side.
        assert!(!page.contains(".side{display:none}"));
        assert!(page.contains("scroll-snap-type:x mandatory"));
        // A menu near an edge moves, flips or scrolls inside the window.
        assert!(page.contains("function placeMenu"));
        assert!(page.contains(".theme-menu.up"));
        assert!(page.contains("max-height:30dvh"));
        // A panel keeps its content height so the side scrolls, not clips.
        assert!(page.contains(".side .panel{flex:0 0 auto}"));
    }

    #[test]
    fn the_compact_route_replaces_the_history_with_a_summary() {
        use crate::test_support::{MockServer, Reply};
        let dir = crate::test_support::temp_dir("web-compact");
        let mock = MockServer::start(vec![Reply {
            status: 200,
            content_type: "application/json",
            body: json!({
                "choices": [{"message": {"role": "assistant", "content": "short summary"}}]
            })
            .to_string(),
        }]);
        std::fs::write(
            dir.join("config.json"),
            json!({"base_url": mock.base_url, "model": "test", "api_key": "x"}).to_string(),
        )
        .unwrap();
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());
        {
            let mut inner = shared.inner.lock().unwrap();
            inner.messages.push(Message::user("first"));
            inner.messages.push(Message::user("second"));
        }

        let (status, _, body) = route(&shared, "POST", "/api/compact", &json!({}));
        assert_eq!(status, 200, "{body}");
        let inner = shared.inner.lock().unwrap();
        assert!(
            inner.messages.iter().any(|message| matches!(
                message,
                Message::System { content } if content.contains("short summary")
            )),
            "the summary must replace the old history"
        );
        assert!(inner.notice.iter().any(|line| line.contains("compacted")));
        drop(inner);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_switch_clears_the_previous_activity() {
        let (shared, dir) = shared_with_config("web-activity");
        {
            let mut inner = shared.inner.lock().unwrap();
            inner
                .store
                .save(
                    &[Message::user("saved")],
                    "saved.json",
                    &SessionSettings::default(),
                )
                .unwrap();
            inner.activity.push("$ old command".to_owned());
        }

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/session",
            &json!({"op": "resume", "name": "saved"}),
        );
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["activity"].as_array().unwrap().is_empty(),
            "resume kept the commands from the previous conversation: {body}"
        );

        shared
            .inner
            .lock()
            .unwrap()
            .activity
            .push("$ another command".to_owned());
        let (status, _, body) = route(&shared, "POST", "/api/session", &json!({"op": "new"}));
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["activity"].as_array().unwrap().is_empty(),
            "a new session kept the commands from the previous one: {body}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resuming_a_session_clears_the_active_skill() {
        let (shared, dir) = shared_with_config("web-resume-skill");
        {
            let mut inner = shared.inner.lock().unwrap();
            inner
                .store
                .save(
                    &[Message::user("saved marker")],
                    "saved.json",
                    &SessionSettings::default(),
                )
                .unwrap();
            inner.active_skill = Some(Skill {
                name: "review".to_owned(),
                description: "checks a diff".to_owned(),
                tools: None,
                allow: Vec::new(),
                permissions: None,
                prompt: "review the diff".to_owned(),
                path: dir.join("SKILL.md"),
            });
        }

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/session",
            &json!({"op": "resume", "name": "saved"}),
        );
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["meta"]["active_skill"].is_null(),
            "the resumed session kept the previous skill: {body}"
        );
        assert!(shared.inner.lock().unwrap().active_skill.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_running_turn_blocks_compact_and_resume() {
        let (shared, dir) = shared_with_config("web-busy");
        shared.inner.lock().unwrap().busy = true;

        let (status, _, _) = route(&shared, "POST", "/api/compact", &json!({}));
        assert_eq!(status, 409, "compacting during a turn must be refused");
        let (status, _, _) = route(
            &shared,
            "POST",
            "/api/session",
            &json!({"op": "resume", "name": "saved"}),
        );
        assert_eq!(status, 409, "resuming during a turn must be refused");
        assert!(
            !shared.inner.lock().unwrap().maintenance,
            "a refused request must not keep the turn gate"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turn_in_flight_refuses_compact_resume_and_new() {
        use crate::test_support::{MockServer, Reply};
        let dir = crate::test_support::temp_dir("web-in-flight");
        // Keep the provider busy so the turn is still writing when the routes
        // are called.
        let mock = MockServer::start_dynamic(1, |_, _| {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            Reply {
                status: 200,
                content_type: "text/event-stream",
                body:
                    "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n"
                        .to_owned(),
            }
        });
        std::fs::write(
            dir.join("config.json"),
            json!({"base_url": mock.base_url, "model": "test", "api_key": "x"}).to_string(),
        )
        .unwrap();
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());
        {
            let mut inner = shared.inner.lock().unwrap();
            inner.messages.push(Message::user("start"));
            inner
                .store
                .save(
                    &[Message::user("saved")],
                    "saved.json",
                    &SessionSettings::default(),
                )
                .unwrap();
        }
        let before = shared.inner.lock().unwrap().messages.clone();

        enqueue(&shared, "hello".to_owned());
        assert!(shared.inner.lock().unwrap().busy, "the turn did not start");

        let (status, _, body) = route(&shared, "POST", "/api/compact", &json!({}));
        assert_eq!(status, 409, "a live turn must refuse compact: {body}");
        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/session",
            &json!({"op": "resume", "name": "saved"}),
        );
        assert_eq!(status, 409, "a live turn must refuse resume: {body}");
        let (status, _, body) = route(&shared, "POST", "/api/session", &json!({"op": "new"}));
        assert_eq!(status, 409, "a live turn must refuse a new session: {body}");

        {
            let inner = shared.inner.lock().unwrap();
            assert_eq!(inner.messages, before, "a refused route changed history");
            assert!(!inner.maintenance, "a refused route kept the turn gate");
        }
        // Let the turn end before the mock and the directory go away.
        std::thread::sleep(std::time::Duration::from_millis(2200));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_compact_releases_the_turn_gate() {
        use crate::test_support::{MockServer, Reply};
        let dir = crate::test_support::temp_dir("web-compact-fail");
        let mock = MockServer::start_dynamic(3, |_, _| Reply {
            status: 500,
            content_type: "application/json",
            body: "{}".to_owned(),
        });
        std::fs::write(
            dir.join("config.json"),
            json!({"base_url": mock.base_url, "model": "test", "api_key": "x"}).to_string(),
        )
        .unwrap();
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());
        {
            let mut inner = shared.inner.lock().unwrap();
            inner.messages.push(Message::user("first"));
            inner.messages.push(Message::user("second"));
        }

        let (status, _, _) = route(&shared, "POST", "/api/compact", &json!({}));
        assert_eq!(status, 400, "a provider failure must be reported");
        assert!(
            !shared.inner.lock().unwrap().maintenance,
            "the failed request left the turn gate closed"
        );
        let (status, _, _) = route(&shared, "POST", "/api/compact", &json!({}));
        assert_eq!(status, 400, "the next attempt must run, not report busy");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_session_route_lists_resumes_and_starts_fresh() {
        let (shared, dir) = shared_with_config("web-session");
        {
            let inner = shared.inner.lock().unwrap();
            inner
                .store
                .save(
                    &[Message::user("saved marker")],
                    "saved.json",
                    &SessionSettings::default(),
                )
                .unwrap();
        }
        let (status, _, body) = route(&shared, "GET", "/api/state", &json!({}));
        assert_eq!(status, 200);
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["meta"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "saved.json"),
            "the page cannot offer a session it does not list: {body}"
        );

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/session",
            &json!({"op": "resume", "name": "saved.json"}),
        );
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["text"] == "saved marker"),
            "the resumed transcript is missing: {body}"
        );
        assert_eq!(state["meta"]["session"], "saved.json");

        let (status, _, body) = route(&shared, "POST", "/api/session", &json!({"op": "new"}));
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(state["messages"].as_array().unwrap().is_empty());
        assert_eq!(state["meta"]["session"], Value::Null);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tokens_must_match_exactly() {
        assert!(token_ok("abc123", "abc123"));
        assert!(!token_ok("abc123", "abc124"));
        assert!(!token_ok("abc123", "abc12"));
        assert!(!token_ok("abc123", ""));
    }

    fn config_file(dir: &Path) {
        std::fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"x"}"#,
        )
        .unwrap();
    }

    #[test]
    fn a_skill_directory_that_does_not_load_is_reported_on_disk() {
        let dir = crate::test_support::temp_dir("web-on-disk");
        let project = skills::project_root(&dir);
        let skill = project.join("rust-review");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: rust-review\ndescription: mine\ntools: [bsh]\n---\nlocal\n",
        )
        .unwrap();
        let payload = skills_payload(&SkillStore::default(), &project, None);
        let entry = payload["catalog"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "rust-review")
            .unwrap();
        assert_eq!(entry["installed"], false);
        assert_eq!(
            entry["on_disk"], true,
            "the page cannot offer a replacement without this flag"
        );
    }

    #[test]
    fn installing_over_a_present_skill_needs_an_explicit_replace() {
        let dir = crate::test_support::temp_dir("web-replace");
        config_file(&dir);
        let project = skills::project_root(&dir);
        let path = project.join("rust-review").join("SKILL.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "---\nname: rust-review\ndescription: mine\ntools: [bsh]\n---\nLOCAL\n",
        )
        .unwrap();
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/skills/install",
            &json!({"name": "rust-review"}),
        );
        assert_eq!(status, 400, "{body}");
        assert!(
            std::fs::read_to_string(&path).unwrap().contains("LOCAL"),
            "a refused install must keep the local file"
        );

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/skills/install",
            &json!({"name": "rust-review", "replace": true}),
        );
        assert_eq!(status, 200, "{body}");
        assert!(
            !std::fs::read_to_string(&path).unwrap().contains("LOCAL"),
            "a confirmed replace must install the catalog copy"
        );
    }

    fn shared_for_approval(prefix: &str) -> (Arc<Shared>, PathBuf) {
        let dir = crate::test_support::temp_dir(prefix);
        config_file(&dir);
        let config = Config::discover(&dir).unwrap();
        let shared = Arc::new(Shared::new(config, dir.clone(), None).unwrap());
        (shared, dir)
    }

    fn wait_for_approval(shared: &Arc<Shared>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if shared.ui.lock().unwrap().approval.is_some() {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the browser was never asked to approve the command");
    }

    #[test]
    fn always_allow_skips_the_prompt_for_the_exact_command() {
        let (shared, dir) = shared_for_approval("web-always");
        let config = Config::discover(&dir).unwrap();
        let target = dir.join("always-target");
        let command = format!("mkdir \"{}\"", target.display());

        let run = thread::spawn({
            let shared = shared.clone();
            let config = config.clone();
            let command = command.clone();
            move || {
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let mut ui = WebUi { shared };
                agent::run_interactive_command_ui(&command, &config, None, &cancelled, &mut ui)
            }
        });
        wait_for_approval(&shared);
        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/approve",
            &json!({"allow": true, "always": true}),
        );
        assert_eq!(status, 200, "{body}");
        assert_ne!(run.join().unwrap(), "(denied by user)");
        assert!(target.exists(), "an always-allowed command must run");

        // The same command now runs without a modal; a second prompt would
        // park the runner until the test denies it.
        let second = thread::spawn({
            let shared = shared.clone();
            let command = command.clone();
            move || {
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let mut ui = WebUi { shared };
                agent::run_interactive_command_ui(&command, &config, None, &cancelled, &mut ui)
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !second.is_finished() {
            if shared.ui.lock().unwrap().approval.is_some() {
                let _ = route(&shared, "POST", "/api/approve", &json!({"allow": false}));
                let _ = second.join();
                panic!("Always allow asked again for the exact command");
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the remembered command did not finish"
            );
            thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_ne!(
            second.join().unwrap(),
            "(denied by user)",
            "the remembered command must run without the modal"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_refusal_from_the_approval_route_runs_nothing() {
        let (shared, dir) = shared_for_approval("web-deny");
        let config = Config::discover(&dir).unwrap();
        let marker = dir.join("denied-ran");
        // `echo` is a safe prefix and would never ask; `mkdir` is gated.
        let command = format!("mkdir \"{}\"", marker.display());

        let run = thread::spawn({
            let shared = shared.clone();
            let command = command.clone();
            move || {
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let mut ui = WebUi { shared };
                agent::run_interactive_command_ui(&command, &config, None, &cancelled, &mut ui)
            }
        });
        wait_for_approval(&shared);
        let (status, _, body) = route(&shared, "POST", "/api/approve", &json!({"allow": false}));
        assert_eq!(status, 200, "{body}");
        assert_eq!(run.join().unwrap(), "(denied by user)");
        assert!(!marker.exists(), "a denied command still ran");
        assert!(shared.ui.lock().unwrap().approval.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A tiny skills index: `/search?` returns one result, `/skills/...` its
    /// SKILL.md body.
    fn registry_server(count: usize) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let join = thread::spawn(move || {
            for _ in 0..count {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0
                        || header == "\r\n"
                        || header == "\n"
                    {
                        break;
                    }
                }
                let body = if request.contains("/search?") {
                    json!({
                        "skills": [{
                            "id": "rust-best-practices",
                            "title": "Rust Best Practices",
                            "description": "Idiomatic Rust.",
                            "source": "apollographql/skills",
                            "install_count": 42,
                            "refs": {"skills_sh": "https://skills.sh/apollographql/skills/rust-best-practices"}
                        }]
                    })
                    .to_string()
                } else {
                    json!({
                        "id": "rust-best-practices",
                        "title": "Rust Best Practices",
                        "description": "Idiomatic Rust.",
                        "content": "# Rust\nUse Result."
                    })
                    .to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (base, join)
    }

    #[test]
    fn browse_searches_the_internet_and_installs_a_result() {
        static API: Mutex<()> = Mutex::new(());
        let _guard = API.lock().unwrap_or_else(|error| error.into_inner());
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("HARNATS_SKILLS_API", value),
                    None => std::env::remove_var("HARNATS_SKILLS_API"),
                }
            }
        }
        let (base, server) = registry_server(3);
        let _restore = Restore(std::env::var_os("HARNATS_SKILLS_API"));
        std::env::set_var("HARNATS_SKILLS_API", &base);
        let (shared, dir) = shared_for_approval("web-browse");

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/skills/browse",
            &json!({"query": "rust review"}),
        );
        assert_eq!(status, 200, "{body}");
        let payload: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(payload["results"][0]["name"], "rust-best-practices");
        assert_eq!(payload["results"][0]["source"], "apollographql/skills");

        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/skills/browse/install",
            &json!({"source": "apollographql/skills", "slug": "rust-best-practices"}),
        );
        assert_eq!(status, 200, "{body}");
        let path = dir
            .join(".harnais")
            .join("skills")
            .join("rust-best-practices")
            .join("SKILL.md");
        assert!(path.exists(), "the remote skill was not written");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("Use Result"));

        // A second install must not replace the file silently.
        let (status, _, body) = route(
            &shared,
            "POST",
            "/api/skills/browse/install",
            &json!({"source": "apollographql/skills", "slug": "rust-best-practices"}),
        );
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("already exists"), "{body}");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn web_subagents_cannot_park_on_an_approval() {
        let (shared, dir) = shared_for_approval("web-headless");
        assert!(
            shared.inner.lock().unwrap().subagents.is_headless(),
            "a web subagent would wait forever for a prompt"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_skills_drawer_offers_an_internet_search() {
        let (shared, dir) = shared_for_approval("web-browse-page");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("/api/skills/browse") && body.contains("browse-query"),
            "the drawer has no internet search"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_page_offers_always_allow() {
        let (shared, dir) = shared_for_approval("web-page-always");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("Always allow"),
            "the modal has no always choice"
        );
        assert!(
            body.contains("allow-always") && body.contains("always: true"),
            "the always button is not wired to the route"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_long_approval_command_cannot_hide_the_buttons() {
        let (shared, dir) = shared_for_approval("web-long-approval");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("max-height:calc(100dvh - 24px)"),
            "the modal can grow past the viewport"
        );
        assert!(
            body.contains("min-height:0;overflow-y:auto;flex-shrink:1"),
            "a long command cannot scroll inside the modal"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_page_starts_in_the_composer() {
        let (shared, dir) = shared_for_approval("web-focus");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("refresh(true).then(focusComposer)"),
            "the page does not focus the composer when it opens"
        );
        assert!(
            body.contains("function focusComposer()"),
            "the composer focus helper is missing"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_approval_takes_the_keyboard_and_escape_denies() {
        let (shared, dir) = shared_for_approval("web-approval-focus");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("$(\"deny\").focus()"),
            "the approval does not focus its safe answer"
        );
        assert!(
            body.contains("!$(\"approval\").hidden"),
            "Escape does not close the approval"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn closing_the_drawer_or_a_queue_edit_returns_the_keyboard() {
        let (shared, dir) = shared_for_approval("web-focus-return");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains(
                "$(\"drawer-close\").addEventListener(\"click\", () => { $(\"drawer\").hidden = true; focusComposer(); });"
            ),
            "closing the drawer leaves the keyboard nowhere"
        );
        assert!(
            body.contains("render(state);\n    focusComposer();"),
            "cancelling a queue edit leaves the keyboard nowhere"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stop_and_theme_choices_return_the_keyboard() {
        let (shared, dir) = shared_for_approval("web-focus-controls");
        let (status, _, body) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            body.contains("api(\"/api/interrupt\", {});\n  refresh(true).then(focusComposer);"),
            "the Stop button leaves the keyboard on a hidden button"
        );
        assert!(
            body.contains(
                "setHint(\"Cannot change theme: \" + error.message);\n  }\n  focusComposer();"
            ),
            "a theme choice leaves the keyboard on a hidden menu item"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_web_approval_shows_the_pending_git_diff_preview() {
        let available = std::process::Command::new("git")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !available {
            return;
        }
        let (shared, dir) = shared_for_approval("web-diff-preview");
        let git = |arguments: &[&str]| {
            let output = std::process::Command::new("git")
                .args(arguments)
                .current_dir(&dir)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {arguments:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(dir.join("notes.txt"), "one\n").unwrap();
        git(&["add", "notes.txt"]);
        git(&[
            "-c",
            "user.name=Preview Test",
            "-c",
            "user.email=preview@example.com",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        std::fs::write(dir.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
        let command = format!("mkdir \"{}\"", dir.join("out").display());
        let config = Config::discover(&dir).unwrap();
        let run = thread::spawn({
            let shared = shared.clone();
            let command = command.clone();
            move || {
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let mut ui = WebUi { shared };
                agent::run_interactive_command_ui(&command, &config, None, &cancelled, &mut ui)
            }
        });
        wait_for_approval(&shared);

        let (status, _, body) = route(&shared, "GET", "/api/state", &Value::Null);
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(state["approval"], json!(command));
        let preview = state["approval_preview"]
            .as_str()
            .unwrap_or_else(|| panic!("the pending diff did not reach the page: {body}"));
        assert!(preview.contains("notes.txt"), "{preview}");
        assert!(preview.contains("2 ++"), "{preview}");

        // The page carries the box and wires it to the state field.
        let (status, _, page) = route(&shared, "GET", "/", &Value::Null);
        assert_eq!(status, 200);
        assert!(
            page.contains("approval-diff"),
            "the approval box has no diff area"
        );
        assert!(
            page.contains("state.approval_preview"),
            "the approval box does not read the preview"
        );

        // Answering clears the preview so a stale diff cannot linger.
        let (status, _, body) = route(&shared, "POST", "/api/approve", &json!({"allow": false}));
        assert_eq!(status, 200, "{body}");
        let state: Value = serde_json::from_str(&body).unwrap();
        assert!(
            state["approval_preview"].is_null(),
            "a stale preview stayed after the answer"
        );
        assert_eq!(run.join().unwrap(), "(denied by user)");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn query_parameters_are_read_by_name() {
        assert_eq!(
            query_param("token=deadbeef&x=1", "token"),
            Some("deadbeef".to_owned())
        );
        assert_eq!(query_param("x=1", "token"), None);
    }
}
