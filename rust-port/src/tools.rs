use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

/// How often the timeout/cancellation loop re-checks the child.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long to wait for the output readers once the child is gone.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// Runs a command the interactive turn may abort with Ctrl+C. `None` means the
/// caller's flag was seen while the shell ran: its process tree was killed and
/// the partial output is discarded, so the turn can be rolled back cleanly.
pub fn run_bash_cancellable(command: &str, cancelled: &AtomicBool) -> Result<Option<String>> {
    run_bash_with_cancel(command, Duration::from_secs(60), &|| {
        cancelled.load(Ordering::SeqCst)
    })
}

/// Shell permission policy; the prefix checks intentionally match the Python implementation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PermissionMode {
    #[default]
    Allow,
    Excluded,
    Override,
}

impl PermissionMode {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Excluded, Self::Override];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "excluded" => Some(Self::Excluded),
            "override" => Some(Self::Override),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Excluded => "excluded",
            Self::Override => "override",
        }
    }
}

impl std::fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

const SAFE_PREFIXES: &[&str] = &[
    "ls",
    "cat",
    "pwd",
    "echo",
    "grep",
    "find",
    "head",
    "tail",
    "wc",
    "which",
    "date",
    "git status",
    "git log",
    "git diff",
    "git show",
];
const EXCLUDED_PREFIXES: &[&str] = &[
    "rm",
    "mv",
    "dd",
    "mkfs",
    "shutdown",
    "reboot",
    "chmod",
    "chown",
    "git push",
    "git reset",
    "git clean",
    "curl",
    "wget",
    "sudo",
];

/// Returns true if the selected mode runs `command` without prompting.
pub fn approved(mode: PermissionMode, command: &str) -> bool {
    match mode {
        PermissionMode::Override => true,
        PermissionMode::Excluded => !EXCLUDED_PREFIXES
            .iter()
            .any(|prefix| command.starts_with(prefix)),
        PermissionMode::Allow => SAFE_PREFIXES
            .iter()
            .any(|prefix| command.starts_with(prefix)),
    }
}

/// Parses the JSON object supplied as a tool call's function arguments.
pub fn parse_tool_args(raw: &str) -> Result<serde_json::Map<String, Value>, String> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(args)) => Ok(args),
        Ok(_) => Err("(bad tool arguments: not an object)".to_owned()),
        Err(error) => Err(format!("(bad tool arguments: {error})")),
    }
}

/// Runs a shell command, collecting both output streams and enforcing the original 60s timeout.
pub fn run_bash(command: &str) -> Result<String> {
    run_bash_with_timeout(command, Duration::from_secs(60))
}

fn run_bash_with_timeout(command: &str, timeout: Duration) -> Result<String> {
    Ok(run_bash_with_cancel(command, timeout, &|| false)?.unwrap_or_default())
}

fn run_bash_with_cancel(
    command: &str,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let mut process = shell_command(command);
    process.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = process.spawn().context("could not start shell command")?;
    let stdout = child
        .stdout
        .take()
        .context("shell stdout was not captured")?;
    let stderr = child
        .stderr
        .take()
        .context("shell stderr was not captured")?;
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = out_tx.send(read_lossy(stdout));
    });
    thread::spawn(move || {
        let _ = err_tx.send(read_lossy(stderr));
    });

    let started = Instant::now();
    let mut timed_out = false;
    let mut interrupted = false;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .context("could not wait for shell command")?
        {
            break status;
        }
        // Ctrl+C is checked between polls so the shell dies as promptly as a
        // timed-out one, instead of waiting for the 60 s budget.
        if cancel() {
            interrupted = true;
            terminate_process_tree(&mut child);
            break child
                .wait()
                .context("could not collect interrupted shell command")?;
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            terminate_process_tree(&mut child);
            break child
                .wait()
                .context("could not collect timed-out shell command")?;
        }
        thread::sleep(POLL_INTERVAL);
    };

    // The child is gone, so its pipes close almost immediately; the short
    // grace period keeps a detached grandchild from stalling the whole turn.
    let deadline = Instant::now() + OUTPUT_GRACE;
    let out = receive_output(&out_rx, &mut child, deadline, &mut timed_out);
    let err = receive_output(&err_rx, &mut child, deadline, &mut timed_out);
    if interrupted {
        return Ok(None);
    }
    let stdout = out.trim();
    let stderr = err.trim();
    let mut text = match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("{stdout}\n[stderr] {stderr}"),
        (false, true) => stdout.to_owned(),
        (true, false) => format!("[stderr] {stderr}"),
        (true, true) => "(no output)".to_owned(),
    };
    let code = process_exit_code(&status);
    if let Some(code) = code.filter(|code| *code != 0) {
        text.push_str(&format!("\n[exit code: {code}]"));
    } else if code.is_none() {
        text.push_str("\n[exit code: -1]");
    }
    Ok(Some(truncate_tail(text)))
}

/// Reads a text file, numbering lines so the model can point at them.
pub fn read_file(path: &str, offset: usize, limit: usize) -> Result<String> {
    let text = fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?;
    let limit = limit.clamp(1, 2000);
    let start = offset.saturating_sub(1);
    let lines: Vec<&str> = text.lines().skip(start).take(limit).collect();
    if lines.is_empty() {
        return Ok(format!("(no lines at offset {offset})"));
    }
    Ok(lines
        .iter()
        .enumerate()
        .map(|(index, line)| format!("{:>5}: {line}", start + index + 1))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Writes a text file atomically, creating parent directories.
pub fn write_file(path: &str, content: &str) -> Result<String> {
    let target = PathBuf::from(path);
    if let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    crate::atomic::write_atomic(&target, content.as_bytes())
        .with_context(|| format!("cannot write {path}"))?;
    Ok(format!("wrote {} bytes to {path}", content.len()))
}

/// Converts every line ending to CRLF without doubling an existing one.
fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Replaces exactly one occurrence of `old` with `new`.
pub fn edit_file(path: &str, old: &str, new: &str) -> Result<String> {
    if old.is_empty() {
        bail!("old text must not be empty");
    }
    let text = fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?;
    let mut needle = old.to_owned();
    let mut replacement = new.to_owned();
    let mut matches = text.matches(old).count();
    if matches == 0 && text.contains("\r\n") {
        // `read_file` shows lines without their carriage returns, so a model
        // copying a CRLF passage back sends LF-only text and the edit missed.
        // Retry with the file's own line ending; the new text follows it too.
        needle = to_crlf(old);
        replacement = to_crlf(new);
        matches = text.matches(&needle).count();
    }
    if matches == 0 {
        bail!("text not found in {path}");
    }
    if matches > 1 {
        bail!("text appears {matches} times in {path}; make it unique");
    }
    let updated = text.replacen(&needle, &replacement, 1);
    crate::atomic::write_atomic(Path::new(path), updated.as_bytes())
        .with_context(|| format!("cannot write {path}"))?;
    Ok(format!(
        "edited {path} ({} -> {} bytes)",
        text.len(),
        updated.len()
    ))
}

/// Lists files below the working directory whose relative path matches a glob.
pub fn glob_files(pattern: &str) -> Result<String> {
    let cwd = std::env::current_dir().context("cannot determine current directory")?;
    let mut matches = Vec::new();
    walk_files(&cwd, 0, &mut matches);
    let mut found: Vec<String> = matches
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(&cwd).ok()?;
            let relative = relative.to_string_lossy().replace('\\', "/");
            glob_matches_any(pattern, &relative).then_some(relative)
        })
        .collect();
    found.sort();
    let truncated = found.len() > 200;
    found.truncate(200);
    if found.is_empty() {
        return Ok("(no matches)".to_owned());
    }
    let mut listing = found.join("\n");
    // A silent cut lets the model conclude that the rest does not exist.
    if truncated {
        listing.push_str("\n(truncated at 200 matches; narrow the pattern)");
    }
    Ok(listing)
}

/// Searches text files below `path` (default: the working directory).
pub fn grep_files(pattern: &str, path: Option<&str>) -> Result<String> {
    let root = path
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir().context("cannot determine current directory")?);
    // A typo in the path used to read as "(no matches)", which tells the
    // model the string is absent from a tree that was never read.
    if !root.exists() {
        bail!("no such file or directory: {}", root.display());
    }
    let mut files = Vec::new();
    if root.is_file() {
        files.push(root.clone());
    } else {
        walk_files(&root, 0, &mut files);
    }
    let mut hits = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            if line.contains(pattern) {
                hits.push(format!("{}:{}: {line}", file.display(), index + 1));
                if hits.len() >= 200 {
                    return Ok(format!("{}\n(truncated at 200 matches)", hits.join("\n")));
                }
            }
        }
    }
    if hits.is_empty() {
        return Ok("(no matches)".to_owned());
    }
    Ok(hits.join("\n"))
}

fn walk_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 || out.len() >= 5000 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.')
            || matches!(
                name.as_str(),
                "target" | "node_modules" | "venv" | "dist" | "build"
            )
        {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, depth + 1, out);
        } else {
            out.push(path);
        }
    }
}

/// `**/` matches zero or more directories: the plain matcher requires the
/// separator, so `**/*.rs` (the pattern the tool schema suggests) listed no
/// top-level file at all.
fn glob_matches_any(pattern: &str, text: &str) -> bool {
    if glob_match(pattern, text) {
        return true;
    }
    let mut reduced = pattern.to_owned();
    while let Some(position) = reduced.find("**/") {
        reduced.replace_range(position..position + 3, "");
        if glob_match(&reduced, text) {
            return true;
        }
    }
    false
}

/// Minimal `*`/`?` glob used by `glob_files`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut retry) = (None, 0);
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            retry = ti;
            pi += 1;
        } else if let Some(star) = star {
            pi = star + 1;
            retry += 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

fn receive_output(
    receiver: &Receiver<String>,
    child: &mut Child,
    deadline: Instant,
    timed_out: &mut bool,
) -> String {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match receiver.recv_timeout(remaining) {
        Ok(output) => output,
        Err(RecvTimeoutError::Disconnected) => String::new(),
        Err(RecvTimeoutError::Timeout) => {
            *timed_out = true;
            terminate_process_tree(child);
            receiver.recv_timeout(OUTPUT_GRACE).unwrap_or_default()
        }
    }
}

fn process_exit_code(status: &ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|signal| -signal)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn read_lossy(mut reader: impl Read) -> String {
    let mut bytes = Vec::new();
    if reader.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    // Python opens the pipes in text mode, whose universal-newline handling
    // turns CRLF and lone CR into LF. Match that so Windows command output
    // cannot inject carriage returns into prompts, sessions, or panels.
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into_owned()
    }
}

fn truncate_tail(text: String) -> String {
    let char_count = text.chars().count();
    if char_count <= 4000 {
        return text;
    }
    let tail: String = text.chars().skip(char_count - 4000).collect();
    format!("...[truncated, showing last 4000 of {char_count} chars]\n{tail}")
}

#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut shell = Command::new("cmd.exe");
    // `raw_arg` inserts the command verbatim, which is what Python's
    // `shell=True` does. `args(["/C", command])` would escape inner quotes as
    // `\"`, and cmd.exe does not understand that escape: quoted arguments and
    // `> "path"` redirects would arrive mangled.
    shell.arg("/C").raw_arg(command);
    shell
}

fn terminate_process_tree(child: &mut Child) {
    // Stop the shell first: `taskkill /T` terminates children before their
    // parent, which lets a still-running cmd.exe advance to the next queued
    // command in a compound line (`a & b & c`) before it dies. Children keep
    // reporting the dead shell as their parent, so the tree sweep still finds
    // them afterwards.
    let _ = child.kill();
    terminate_pid_tree(child.id());
}

/// Kills a shell PID and every descendant, without a `Child` handle.
fn terminate_pid_tree(pid: u32) {
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{kill, Signal},
            unistd::Pid,
        };
        // The shell leads its own process group (`process_group(0)`).
        let _ = kill(Pid::from_raw(-(pid as i32)), Signal::SIGKILL);
    }
    #[cfg(windows)]
    {
        // `Child::kill` only stops cmd.exe; a grandchild (ping, a test runner,
        // a server) would keep running and hold the output pipes open.
        // `taskkill /T` is the only tree-aware tool available without unsafe
        // Win32 calls (a job object would be race-free), so retry a failed
        // attempt: a transient failure would otherwise orphan the children.
        let pid = pid.to_string();
        for attempt in 0..3 {
            let killed = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if killed {
                break;
            }
            if attempt < 2 {
                thread::sleep(Duration::from_millis(30));
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
    }
}

#[cfg(unix)]
fn shell_command(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut shell = Command::new("sh");
    shell.args(["-c", command]).process_group(0);
    shell
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_match_the_original_prefix_lists() {
        assert!(approved(PermissionMode::Allow, "ls -la"));
        assert!(!approved(PermissionMode::Allow, "python -V"));
        assert!(!approved(PermissionMode::Excluded, "git push origin main"));
        assert!(approved(PermissionMode::Excluded, "git status"));
        assert!(approved(PermissionMode::Override, "anything"));
        // Prefix matching is intentionally not a shell security boundary.
        assert!(approved(PermissionMode::Allow, "ls && rm -rf /"));
    }

    #[test]
    fn argument_parser_requires_a_json_object() {
        assert_eq!(
            parse_tool_args(r#"{"command":"pwd"}"#).unwrap()["command"],
            "pwd"
        );
        assert!(parse_tool_args("[]").unwrap_err().contains("not an object"));
        assert!(parse_tool_args("{")
            .unwrap_err()
            .starts_with("(bad tool arguments:"));
    }

    #[test]
    fn shell_collects_stderr_exit_status_and_empty_output() {
        #[cfg(windows)]
        let command = "echo hello & echo warning 1>&2 & exit /b 7";
        #[cfg(unix)]
        let command = "echo hello; echo warning 1>&2; exit 7";
        let output = run_bash(command).unwrap();
        assert!(output.contains("hello"));
        assert!(output.contains("[stderr] warning"));
        assert!(output.contains("[exit code: 7]"));
        #[cfg(windows)]
        let quiet = "rem";
        #[cfg(unix)]
        let quiet = "true";
        assert_eq!(run_bash(quiet).unwrap(), "(no output)");
    }

    #[cfg(windows)]
    #[test]
    fn shell_normalizes_windows_line_endings() {
        assert_eq!(run_bash("echo first&echo second").unwrap(), "first\nsecond");
    }

    #[cfg(windows)]
    #[test]
    fn quoted_arguments_and_redirects_reach_cmd_verbatim() {
        let dir = crate::test_support::temp_dir("quoting");
        let target = dir.join("quoted.txt");
        // `args(["/C", command])` escaped the quotes as `\"`, which cmd.exe
        // does not understand, so this command failed before the fix.
        let command = format!("echo \"quoted value\" > \"{}\"", target.display());
        assert_eq!(run_bash(&command).unwrap(), "(no output)");
        let written = std::fs::read_to_string(&target).unwrap();
        assert_eq!(written.trim(), "\"quoted value\"");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn shell_timeout_also_covers_background_processes_holding_pipes_open() {
        let started = Instant::now();
        run_bash_with_timeout("sleep 10 & exit 0", Duration::from_millis(100)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Waits until the shell has really started, so a kill test measures the
    /// kill path instead of racing the process creation.
    #[cfg(windows)]
    fn wait_for_file(path: &std::path::Path, limit: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if path.exists() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        path.exists()
    }

    /// A shell script that reports it started, then runs a slow child, and
    /// writes `marker` only if that child ever finishes.
    #[cfg(windows)]
    fn slow_script(ready: &std::path::Path, marker: &std::path::Path) -> String {
        format!(
            "echo started > \"{}\" & ping -n 3 127.0.0.1 > nul & echo late > \"{}\"",
            ready.display(),
            marker.display()
        )
    }

    #[cfg(windows)]
    #[test]
    fn shell_timeout_returns_promptly_and_reports_an_exit_code() {
        let dir = crate::test_support::temp_dir("timeout");
        let ready = dir.join("ready.txt");
        let marker = dir.join("late.txt");
        let command = slow_script(&ready, &marker);
        let started = Instant::now();
        let output = run_bash_with_timeout(&command, Duration::from_millis(1200)).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the timeout did not return promptly"
        );
        assert!(ready.exists(), "the shell never started the command");
        assert!(output.contains("[exit code:"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The kill primitive itself, exercised directly so the assertion is not
    /// racing the shell's own start-up: `ready` proves the child is running,
    /// and the marker proves whether it survived.
    #[cfg(windows)]
    #[test]
    fn terminating_the_shell_kills_its_descendants() {
        let dir = crate::test_support::temp_dir("kill-tree");
        let ready = dir.join("ready.txt");
        let marker = dir.join("late.txt");
        let mut child = shell_command(&slow_script(&ready, &marker))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(
            wait_for_file(&ready, Duration::from_secs(5)),
            "the shell never started the command"
        );
        // Give the slow child time to exist before killing the shell.
        thread::sleep(Duration::from_millis(150));
        terminate_process_tree(&mut child);
        let _ = child.wait();
        // `ping -n 3` needs about 2.1 s, well inside this window.
        thread::sleep(Duration::from_secs(3));
        assert!(
            !marker.exists(),
            "a descendant kept running after the shell was killed"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn cancelling_kills_the_running_shell_tree() {
        let dir = crate::test_support::temp_dir("cancel");
        let ready = dir.join("ready.txt");
        let marker = dir.join("late.txt");
        let command = slow_script(&ready, &marker);
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let trigger = {
            let cancelled = std::sync::Arc::clone(&cancelled);
            let ready = ready.clone();
            thread::spawn(move || {
                // Interrupt after the slow child is up: cancelling before it
                // exists would just race process creation, not test the kill.
                wait_for_file(&ready, Duration::from_secs(3));
                thread::sleep(Duration::from_millis(150));
                cancelled.store(true, Ordering::SeqCst);
            })
        };
        let output = run_bash_cancellable(&command, &cancelled).unwrap();
        trigger.join().unwrap();
        assert!(
            output.is_none(),
            "an interrupted command reported output: {output:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "cancellation did not end the command promptly"
        );
        assert!(ready.exists(), "the shell never started the command");
        // The cancelled work must not keep running in the background.
        thread::sleep(Duration::from_secs(2));
        let leftover =
            std::fs::read(&marker).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        assert!(
            !marker.exists(),
            "a descendant survived the cancellation: {leftover:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_uninterrupted_command_reports_its_output() {
        #[cfg(windows)]
        let command = "rem";
        #[cfg(unix)]
        let command = "true";
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_bash_cancellable(command, &cancelled).unwrap(),
            Some("(no output)".to_owned())
        );
    }

    #[test]
    fn native_file_tools_roundtrip_and_refuse_ambiguous_edits() {
        let dir = crate::test_support::temp_dir("file-tools");
        let path = dir.join("notes.txt");
        let path = path.to_string_lossy().into_owned();
        write_file(&path, "alpha\nbeta\ngamma\n").unwrap();
        let read = read_file(&path, 2, 1).unwrap();
        assert!(read.contains("2: beta"), "{read}");
        edit_file(&path, "beta", "BETA").unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("BETA"));
        assert!(edit_file(&path, "missing", "x").is_err());
        write_file(&path, "same same").unwrap();
        assert!(edit_file(&path, "same", "x").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn edit_file_accepts_lf_text_for_a_crlf_file() {
        let dir = crate::test_support::temp_dir("file-tools-crlf");
        let path = dir.join("windows.txt");
        let path = path.to_string_lossy().into_owned();
        fs::write(&path, "alpha\r\nbeta\r\ngamma\r\n").unwrap();
        // `read_file` hides the carriage returns, so the model sends LF back.
        let read = read_file(&path, 1, 10).unwrap();
        assert!(read.contains("2: beta"), "{read}");
        edit_file(&path, "beta\ngamma", "BETA\nGAMMA").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "alpha\r\nBETA\r\nGAMMA\r\n"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn glob_patterns_match_relative_paths() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(glob_match("file?.txt", "file1.txt"));
        // The minimal matcher lets `*` cross a separator.
        assert!(glob_match("*.rs", "src/main.rs"));
        assert!(!glob_match("*.rs", "src/main.js"));
        assert!(!glob_match("main.rs", "main.rs.bak"));
    }

    #[test]
    fn a_globstar_matches_files_at_the_top_of_the_tree() {
        // The tool description offers `**/*.rs`, so it must not hide a file
        // that sits directly in the working directory.
        assert!(glob_matches_any("**/*.rs", "main.rs"));
        assert!(glob_matches_any("**/*.rs", "src/main.rs"));
        assert!(glob_matches_any("src/**/*.rs", "src/main.rs"));
        assert!(glob_matches_any("src/**/*.rs", "src/deep/main.rs"));
        assert!(!glob_matches_any("**/*.rs", "src/main.js"));
        assert!(!glob_matches_any("src/**/*.rs", "other/main.rs"));
    }

    #[test]
    fn grep_reports_line_numbers_and_no_matches() {
        let dir = crate::test_support::temp_dir("grep");
        let path = dir.join("notes.txt");
        fs::write(&path, "alpha\nneedle here\n").unwrap();
        let hits = grep_files("needle", Some(path.to_str().unwrap())).unwrap();
        assert!(hits.contains(":2: needle here"), "{hits}");
        assert_eq!(
            grep_files("absent", Some(path.to_str().unwrap())).unwrap(),
            "(no matches)"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grep_reports_a_missing_path_instead_of_no_matches() {
        let dir = crate::test_support::temp_dir("grep-missing");
        let missing = dir.join("absent.txt");
        let error = grep_files("needle", Some(missing.to_str().unwrap())).unwrap_err();
        assert!(
            error.to_string().contains("no such file or directory"),
            "{error}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn shell_truncates_from_the_front() {
        let output = truncate_tail("a".repeat(4100));
        assert!(output.starts_with("...[truncated, showing last 4000 of 4100 chars]"));
        assert!(output.ends_with(&"a".repeat(4000)));
    }
}
