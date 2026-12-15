use serde_json::{Map, Value};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, RwLock,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rustyline::error::ReadlineError;

use crate::{
    config::Config,
    provider::Provider,
    render::DIM,
    tools::{approved, run_bash, PermissionMode},
    ui::Session,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentStatus {
    Running,
    Progress,
    Waiting,
    Done,
    Error,
}

impl AgentStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Progress => "progress",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

#[derive(Debug)]
pub struct AgentState {
    pub id: String,
    pub name: String,
    pub mode: PermissionMode,
    pub status: AgentStatus,
    pub result: Option<String>,
    pub pending_command: Option<String>,
    pub cancelled: bool,
}

/// Keep a run from flooding the machine with workers.
const MAX_ACTIVE_SUBAGENTS: usize = 4;

fn at_capacity(active: usize) -> bool {
    active >= MAX_ACTIVE_SUBAGENTS
}

/// True when a worker can still do work: it counts against the limit and it
/// is the only state a cancellation can change.
fn is_active(status: &AgentStatus) -> bool {
    matches!(
        status,
        AgentStatus::Running | AgentStatus::Progress | AgentStatus::Waiting
    )
}

struct AgentRecord {
    state: Arc<Mutex<AgentState>>,
    join: Option<JoinHandle<()>>,
}

struct ApprovalRequest {
    agent_id: String,
    name: String,
    command: String,
    answer: Sender<bool>,
}

struct ManagerInner {
    agents: Mutex<Vec<AgentRecord>>,
    approval_tx: Sender<ApprovalRequest>,
    approval_rx: Mutex<Receiver<ApprovalRequest>>,
}

/// Owns spawned worker threads and bridges their approval prompts to the main REPL.
#[derive(Clone)]
pub struct SubagentManager {
    inner: Arc<ManagerInner>,
    provider: Provider,
    /// Shared with workers so a `/think` or resumed session setting reaches
    /// subagents spawned later, as it does through Python's global config.
    config: Arc<RwLock<Config>>,
    default_mode: Arc<Mutex<PermissionMode>>,
    headless: bool,
    last_progress: Arc<Mutex<Instant>>,
}

impl SubagentManager {
    pub fn new(provider: Provider, config: Config, headless: bool) -> Self {
        let (approval_tx, approval_rx) = mpsc::channel();
        Self {
            inner: Arc::new(ManagerInner {
                agents: Mutex::new(Vec::new()),
                approval_tx,
                approval_rx: Mutex::new(approval_rx),
            }),
            default_mode: Arc::new(Mutex::new(config.subagent_permissions)),
            provider,
            config: Arc::new(RwLock::new(config)),
            headless,
            last_progress: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Replaces the settings used by subagents spawned from now on.
    pub fn update_config(&self, config: Config) {
        match self.default_mode.lock() {
            Ok(mut mode) => *mode = config.subagent_permissions,
            Err(poisoned) => *poisoned.into_inner() = config.subagent_permissions,
        }
        match self.config.write() {
            Ok(mut current) => *current = config,
            Err(poisoned) => *poisoned.into_inner() = config,
        }
    }

    fn config_snapshot(&self) -> Config {
        match self.config.read() {
            Ok(config) => config.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// True when a worker without an approval path must deny a gated command.
    #[cfg(test)]
    pub fn is_headless(&self) -> bool {
        self.headless
    }

    pub fn default_mode(&self) -> PermissionMode {
        self.default_mode
            .lock()
            .map(|mode| *mode)
            .unwrap_or(PermissionMode::Excluded)
    }

    pub fn handle_tool(&self, name: &str, args: &Map<String, Value>) -> String {
        match name {
            "spawn_subagent" => {
                let task = string_arg(args, "task").trim().to_owned();
                if task.is_empty() {
                    return "(error: 'task' is required)".to_owned();
                }
                let name = string_arg(args, "name").trim().to_owned();
                let name = if name.is_empty() { "subagent" } else { &name };
                let context = string_arg(args, "context").trim().to_owned();
                if at_capacity(self.active_count()) {
                    return format!(
                        "(error: {MAX_ACTIVE_SUBAGENTS} subagents are already running; wait for one to finish)"
                    );
                }
                self.note_progress();
                let id = self.spawn(name, &task, (!context.is_empty()).then_some(context));
                format!(
                    "Subagent '{name}' started (id {id}). It works in the background; poll with subagent_status to monitor it and collect its result when it's done."
                )
            }
            "subagent_status" => self.status_report(),
            _ => format!("(unknown tool: {name})"),
        }
    }

    fn spawn(&self, name: &str, task: &str, context: Option<String>) -> String {
        let id = format!("{:08x}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
        let state = Arc::new(Mutex::new(AgentState {
            id: id.clone(),
            name: name.to_owned(),
            mode: self.default_mode(),
            status: AgentStatus::Running,
            result: None,
            pending_command: None,
            cancelled: false,
        }));
        if let Ok(mut agents) = self.inner.agents.lock() {
            agents.push(AgentRecord {
                state: state.clone(),
                join: None,
            });
        }

        let manager = self.clone();
        let provider = self.provider.clone();
        let config = self.config_snapshot();
        let name = name.to_owned();
        let task = task.to_owned();
        let worker_state = state.clone();
        let join = std::thread::Builder::new()
            .name(format!("subagent-{id}"))
            .spawn(move || {
                crate::agent::run_subagent_agent(
                    provider,
                    config,
                    manager,
                    worker_state,
                    name,
                    task,
                    context,
                );
            });
        match join {
            Ok(join) => {
                if let Ok(mut agents) = self.inner.agents.lock() {
                    if let Some(record) = agents
                        .iter_mut()
                        .find(|record| record.state.lock().is_ok_and(|state| state.id == id))
                    {
                        record.join = Some(join);
                    }
                }
            }
            Err(error) => {
                if let Ok(mut state) = state.lock() {
                    state.status = AgentStatus::Error;
                    state.result = Some(format!("could not start subagent: {error}"));
                }
            }
        }
        self.publish_count();
        id
    }

    /// Mirrors the live worker count into the status bar. Called when a worker
    /// starts and when it reaches any terminal state, so `agents: N` cannot
    /// stay stuck after a subagent finishes while the REPL is idle.
    pub(crate) fn publish_count(&self) {
        crate::statusbar::set_agents(self.active_count());
    }

    fn active_count(&self) -> usize {
        self.inner
            .agents
            .lock()
            .map(|agents| {
                agents
                    .iter()
                    .filter(|record| {
                        record
                            .state
                            .lock()
                            .is_ok_and(|state| is_active(&state.status))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// Returns the recorded status/result for one worker.
    pub fn result(&self, id: &str) -> Option<String> {
        let agents = self.inner.agents.lock().ok()?;
        let record = agents
            .iter()
            .find(|record| record.state.lock().is_ok_and(|state| state.id == id))?;
        let state = record.state.lock().ok()?;
        let mut line = format!("[{}] {}: {}", state.id, state.name, state.status.as_str());
        if let Some(result) = &state.result {
            line.push_str(&format!("\n{result}"));
        }
        Some(line)
    }

    /// Asks one worker to stop at its next checkpoint.
    pub fn cancel(&self, id: &str) -> bool {
        let Ok(agents) = self.inner.agents.lock() else {
            return false;
        };
        for record in agents.iter() {
            let Ok(mut state) = record.state.lock() else {
                continue;
            };
            if state.id == id {
                // A finished worker has nothing left to stop. Returning true
                // would tell the user the cancellation was accepted while the
                // result stays complete.
                if !is_active(&state.status) {
                    return false;
                }
                state.cancelled = true;
                state.pending_command = None;
                return true;
            }
        }
        false
    }

    /// Applies a subagent's permission policy and waits for the main window if approval is needed.
    pub fn run_command(&self, state: &Arc<Mutex<AgentState>>, command: &str) -> String {
        let (mode, cancelled) = state
            .lock()
            .map(|state| (state.mode, state.cancelled))
            .unwrap_or((PermissionMode::Excluded, false));
        if cancelled {
            return "(cancelled by user)".to_owned();
        }
        if approved(mode, command) {
            return run_bash(command).unwrap_or_else(|error| format!("(command error: {error})"));
        }
        if self.headless {
            let first_line = command.lines().next().unwrap_or_default();
            return format!(
                "(denied: '{}' is not permitted because headless subagents cannot receive approval; use a different approach)",
                first_line.chars().take(60).collect::<String>()
            );
        }

        let (answer_tx, answer_rx) = mpsc::channel();
        let request = {
            let Ok(mut current) = state.lock() else {
                return "(denied: subagent state unavailable)".to_owned();
            };
            current.status = AgentStatus::Waiting;
            current.pending_command = Some(command.to_owned());
            ApprovalRequest {
                agent_id: current.id.clone(),
                name: current.name.clone(),
                command: command.to_owned(),
                answer: answer_tx,
            }
        };
        if self.inner.approval_tx.send(request).is_err() {
            if let Ok(mut current) = state.lock() {
                current.status = AgentStatus::Running;
                current.pending_command = None;
            }
            return "(denied: approval prompt is unavailable)".to_owned();
        }
        let allowed = answer_rx.recv().unwrap_or(false);
        if let Ok(mut current) = state.lock() {
            current.status = AgentStatus::Running;
            current.pending_command = None;
        }
        if allowed {
            run_bash(command).unwrap_or_else(|error| format!("(command error: {error})"))
        } else {
            "(denied by user: use a different approach that doesn't need this permission)"
                .to_owned()
        }
    }

    /// Asks the user to approve each pending subagent command on the main terminal.
    pub fn pump_permissions(&self, session: &mut Session) {
        self.pump_permissions_with(|prompt| session.readline(prompt));
    }

    /// Asks through the caller's own UI instead of stdout and rustyline.
    /// The full-screen shell passes its approval modal here; without it a
    /// worker that needs approval would wait forever.
    pub fn pump_permissions_ui(&self, mut ask: impl FnMut(&str, &str) -> bool) {
        while let Some(request) = self.next_approval() {
            let allowed = ask(&request.name, &request.command);
            let _ = request.answer.send(allowed);
            let _ = request.agent_id;
        }
    }

    fn next_approval(&self) -> Option<ApprovalRequest> {
        let receiver = self.inner.approval_rx.lock().ok()?;
        receiver.try_recv().ok()
    }

    /// `read_answer` is the readline call; separating it keeps the interruption
    /// branch testable without a terminal.
    fn pump_permissions_with(
        &self,
        mut read_answer: impl FnMut(&str) -> Result<String, ReadlineError>,
    ) {
        while let Some(request) = self.next_approval() {
            println!(
                "\n\x1b[31m[run? subagent]\x1b[0m\n{DIM}{} (subagent) wants to run:\x1b[0m\n\x1b[35m$ {}\x1b[0m",
                request.name, request.command
            );
            let answer = read_answer(&format!("{DIM}allow? [y/N] \x1b[0m"));
            let allowed = match answer {
                Ok(answer) => {
                    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
                }
                // Ctrl+C, EOF or a read error denies: an interruption is never
                // consent, and the worker must not stay parked on the panel.
                Err(ReadlineError::Interrupted | ReadlineError::Eof) => {
                    println!();
                    false
                }
                Err(_) => {
                    println!();
                    false
                }
            };
            let _ = request.answer.send(allowed);
            let _ = request.agent_id;
        }
    }

    pub fn status_lines(&self) -> Vec<String> {
        let Ok(agents) = self.inner.agents.lock() else {
            return Vec::new();
        };
        agents
            .iter()
            .filter_map(|record| {
                let state = record.state.lock().ok()?;
                let mut line = format!("[{}] {}: {}", state.id, state.name, state.status.as_str());
                if state.status == AgentStatus::Waiting {
                    let command = state.pending_command.as_deref().unwrap_or_default();
                    line.push_str(&format!(
                        " — needs approval: {}",
                        command.chars().take(50).collect::<String>()
                    ));
                } else if state.status == AgentStatus::Done {
                    line.push_str(&format!(" ({})", chrono::Local::now().format("%H:%M:%S")));
                }
                Some(line)
            })
            .collect()
    }

    pub fn busy_names(&self) -> Vec<String> {
        let Ok(agents) = self.inner.agents.lock() else {
            return Vec::new();
        };
        agents
            .iter()
            .filter_map(|record| {
                let state = record.state.lock().ok()?;
                matches!(
                    state.status,
                    AgentStatus::Running | AgentStatus::Progress | AgentStatus::Waiting
                )
                .then(|| state.name.clone())
            })
            .collect()
    }

    pub fn has_agents(&self) -> bool {
        self.inner
            .agents
            .lock()
            .is_ok_and(|agents| !agents.is_empty())
    }

    pub fn status_report(&self) -> String {
        let Ok(agents) = self.inner.agents.lock() else {
            return "(subagent registry unavailable)".to_owned();
        };
        if agents.is_empty() {
            return "No subagents have been spawned.".to_owned();
        }
        agents
            .iter()
            .filter_map(|record| {
                let state = record.state.lock().ok()?;
                let mut line = format!("[{}] {}: {}", state.id, state.name, state.status.as_str());
                if state.status == AgentStatus::Waiting {
                    line.push_str(&format!(
                        " — needs approval: {}",
                        state
                            .pending_command
                            .as_deref()
                            .unwrap_or_default()
                            .chars()
                            .take(50)
                            .collect::<String>()
                    ));
                }
                if state.status == AgentStatus::Done {
                    line.push_str(&format!(" ({})", chrono::Local::now().format("%H:%M:%S")));
                }
                if let Some(result) = &state.result {
                    line.push_str(&format!(
                        "\n  result: {}",
                        result.chars().take(1500).collect::<String>()
                    ));
                }
                Some(line)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn wait_progress(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let Ok(agents) = self.inner.agents.lock() else {
                return;
            };
            let states = agents
                .iter()
                .map(|record| record.state.clone())
                .collect::<Vec<_>>();
            drop(agents);
            // A waiting worker is parked on an approval only the main thread
            // can answer; waiting on it here would stall the caller for the
            // full deadline without any progress being possible.
            let active = states.iter().any(|state| {
                state.lock().is_ok_and(|state| {
                    matches!(state.status, AgentStatus::Running | AgentStatus::Progress)
                })
            });
            if !active {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Records that a worker produced fresh useful progress.
    pub(crate) fn note_progress(&self) {
        match self.last_progress.lock() {
            Ok(mut last) => *last = Instant::now(),
            Err(poisoned) => *poisoned.into_inner() = Instant::now(),
        }
        if let Ok(agents) = self.inner.agents.lock() {
            for record in agents.iter() {
                let mut state = match record.state.lock() {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if state.status == AgentStatus::Running {
                    state.status = AgentStatus::Progress;
                }
            }
        }
    }

    /// Joins every spawned subagent; used at the end of headless runs.
    pub fn wait_all(&self) {
        let handles = {
            let Ok(mut agents) = self.inner.agents.lock() else {
                return;
            };
            agents
                .iter_mut()
                .filter_map(|record| record.join.take())
                .collect::<Vec<_>>()
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

fn string_arg<'a>(args: &'a Map<String, Value>, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, net::TcpListener, thread};

    fn test_config() -> Config {
        let dir = crate::test_support::temp_dir("subagents");
        fs::write(
            dir.join("config.json"),
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"test","api_key":"test"}"#,
        )
        .unwrap();
        let config = Config::load_from(&dir).unwrap();
        let _ = fs::remove_dir_all(dir);
        config
    }

    #[test]
    fn status_is_empty_before_any_subagent_is_spawned() {
        let config = test_config();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config, false);
        assert_eq!(manager.status_report(), "No subagents have been spawned.");
        assert!(!manager.has_agents());
    }

    #[test]
    fn update_config_refreshes_default_mode_for_future_workers() {
        let config = test_config();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config.clone(), false);
        assert_eq!(manager.default_mode(), PermissionMode::Excluded);
        manager.update_config(config.with_subagent_permissions(PermissionMode::Allow));
        assert_eq!(manager.default_mode(), PermissionMode::Allow);
    }

    #[test]
    fn wait_progress_does_not_block_on_an_agent_that_needs_approval() {
        let config = test_config();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config, false);
        let state = Arc::new(Mutex::new(AgentState {
            id: "00000001".to_owned(),
            name: "scout".to_owned(),
            mode: PermissionMode::Allow,
            status: AgentStatus::Waiting,
            result: None,
            pending_command: Some("mkdir gated".to_owned()),
            cancelled: false,
        }));
        manager
            .inner
            .agents
            .lock()
            .unwrap()
            .push(AgentRecord { state, join: None });
        let started = std::time::Instant::now();
        manager.wait_progress();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a subagent that needs approval must not stall the caller"
        );
    }

    #[test]
    fn a_headless_worker_denies_a_gated_command_without_parking() {
        let config = test_config();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config, true);
        let marker = crate::test_support::temp_dir("headless-deny").join("gated");
        let command = format!("mkdir \"{}\"", marker.display());
        let state = Arc::new(Mutex::new(AgentState {
            id: "00000001".to_owned(),
            name: "scout".to_owned(),
            mode: PermissionMode::Allow,
            status: AgentStatus::Running,
            result: None,
            pending_command: None,
            cancelled: false,
        }));
        let started = std::time::Instant::now();
        let output = manager.run_command(&state, &command);
        assert!(
            output.contains("headless subagents cannot receive approval"),
            "a headless worker did not deny the command: {output}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a headless worker parked on approval"
        );
        assert!(!marker.exists(), "a denied command still ran");
    }

    #[test]
    fn an_interrupted_approval_denies_the_parked_worker() {
        // Ctrl+C and EOF must both resolve the panel as an explicit "no":
        // without them the worker waits on the approval channel forever.
        for interrupted in [true, false] {
            let config = test_config();
            let provider = Provider::new(config.clone()).unwrap();
            let manager = SubagentManager::new(provider, config, false);
            let state = Arc::new(Mutex::new(AgentState {
                id: "00000001".to_owned(),
                name: "scout".to_owned(),
                mode: PermissionMode::Allow,
                status: AgentStatus::Running,
                result: None,
                pending_command: None,
                cancelled: false,
            }));
            manager.inner.agents.lock().unwrap().push(AgentRecord {
                state: state.clone(),
                join: None,
            });
            let worker = {
                let manager = manager.clone();
                let state = state.clone();
                std::thread::spawn(move || manager.run_command(&state, "mkdir gated"))
            };

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let mut asked = 0;
            while !worker.is_finished() && std::time::Instant::now() < deadline {
                manager.pump_permissions_with(|_| {
                    asked += 1;
                    if interrupted {
                        Err(ReadlineError::Interrupted)
                    } else {
                        Err(ReadlineError::Eof)
                    }
                });
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let denial = worker.join().unwrap();
            assert_eq!(asked, 1, "the panel must ask exactly once");
            assert!(denial.contains("denied by user"), "got {denial}");
            let state = state.lock().unwrap();
            assert_eq!(state.status, AgentStatus::Running);
            assert!(state.pending_command.is_none());
        }
    }

    #[test]
    fn the_spawn_limit_is_four_active_agents() {
        assert!(!at_capacity(0));
        assert!(!at_capacity(3));
        assert!(at_capacity(4));
        assert!(at_capacity(5));
    }

    /// A server that accepts a request and never answers, so a worker that
    /// reaches it stays `running` for the length of the test.
    fn hanging_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind hanging server");
        let address = listener.local_addr().expect("hanging server address");
        thread::spawn(move || {
            let mut held = Vec::new();
            for _ in 0..8 {
                match listener.accept() {
                    Ok((stream, _)) => held.push(stream),
                    Err(_) => return,
                }
            }
        });
        format!("http://{address}/v1")
    }

    fn manager_for(base_url: &str) -> (SubagentManager, std::path::PathBuf) {
        let (config, dir) = crate::test_support::make_config(base_url, serde_json::json!({}));
        let provider = Provider::new(config.clone()).unwrap();
        (SubagentManager::new(provider, config, false), dir)
    }

    fn spawn_args(name: &str) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("name".into(), Value::String(name.to_owned()));
        args.insert(
            "task".into(),
            Value::String("wait for the reply".to_owned()),
        );
        args
    }

    #[test]
    fn four_running_workers_fill_the_limit_and_a_fifth_is_refused() {
        let (manager, dir) = manager_for(&hanging_server());
        for index in 1..=MAX_ACTIVE_SUBAGENTS {
            let reply = manager.handle_tool("spawn_subagent", &spawn_args(&format!("w{index}")));
            assert!(
                reply.contains("started"),
                "spawn {index} of {MAX_ACTIVE_SUBAGENTS} was refused: {reply}"
            );
        }
        assert_eq!(manager.busy_names().len(), MAX_ACTIVE_SUBAGENTS);
        let refused = manager.handle_tool("spawn_subagent", &spawn_args("overflow"));
        assert_eq!(
            refused,
            format!(
                "(error: {MAX_ACTIVE_SUBAGENTS} subagents are already running; wait for one to finish)"
            )
        );
        assert_eq!(
            manager.busy_names().len(),
            MAX_ACTIVE_SUBAGENTS,
            "a refused spawn must not add a worker"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelling_a_finished_worker_is_refused() {
        let (manager, dir) = manager_for("http://127.0.0.1:1/v1");
        for status in [AgentStatus::Done, AgentStatus::Error] {
            let state = Arc::new(Mutex::new(AgentState {
                id: "0000000a".to_owned(),
                name: "finished".to_owned(),
                mode: PermissionMode::Allow,
                status: status.clone(),
                result: Some("done".to_owned()),
                pending_command: None,
                cancelled: false,
            }));
            manager.inner.agents.lock().unwrap().push(AgentRecord {
                state: state.clone(),
                join: None,
            });
            assert!(
                !manager.cancel("0000000a"),
                "a {status:?} worker must not report a cancellation request"
            );
            assert!(!state.lock().unwrap().cancelled);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cancelled_worker_refuses_to_run_its_next_command() {
        let (manager, dir) = manager_for(&hanging_server());
        let id = manager.spawn("scout", "wait", None);
        let state = manager.inner.agents.lock().unwrap()[0].state.clone();
        assert!(
            !manager.cancel("no-such-id"),
            "an unknown id must not report a cancelled worker"
        );
        state.lock().unwrap().pending_command = Some("queued".to_owned());
        assert!(manager.cancel(&id), "a running worker must be cancellable");
        assert!(
            state.lock().unwrap().pending_command.is_none(),
            "cancelling must drop the queued command"
        );
        // The real effect: the worker no longer runs shell commands.
        assert_eq!(
            manager.run_command(&state, "cd . && echo must-not-run"),
            "(cancelled by user)"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn spawn_tool_requires_a_nonempty_task() {
        let config = test_config();
        let provider = Provider::new(config.clone()).unwrap();
        let manager = SubagentManager::new(provider, config, false);
        assert_eq!(
            manager.handle_tool("spawn_subagent", &Map::new()),
            "(error: 'task' is required)"
        );
    }
}
