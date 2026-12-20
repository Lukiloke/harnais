//! Process-level checks for the session CLI. They run the real binary with a
//! private HOME, so no model request is made: `--resume` loads before the REPL
//! and the scripted input only renames, removes or exits.

use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn scratch(prefix: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join(format!("{prefix}-{}-{nonce}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create scratch directory");
    root
}

fn write_config(work: &Path, home: &Path) {
    fs::create_dir_all(work).unwrap();
    fs::write(
        work.join("config.json"),
        json!({
            "base_url": "http://127.0.0.1:1/v1",
            "model": "test-model",
            "api_key": "test-key",
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(home.join(".harnais").join("sessions")).unwrap();
}

fn write_session(sessions: &Path, name: &str, marker: &str) {
    let payload = json!({
        "version": 1,
        "saved_at": "2026-12-06T12:00:00",
        "settings": {"model": "test-model", "cwd": null},
        "messages": [{"role": "user", "content": marker}],
    });
    fs::write(sessions.join(name), payload.to_string()).unwrap();
}

fn run(home: &Path, work: &Path, args: &[&str], input: &str) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(args)
        .current_dir(work)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("HARNATS_STATE_DIR", home.join(".harnais"))
        .env("HARNESS_API_KEY", "test-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start harnais");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    // A command that waits for input which never arrives must fail the test
    // instead of hanging the whole suite.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if child.try_wait().expect("poll harnais").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("harnais did not exit; args: {args:?}, input: {input:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().expect("collect harnais output");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn an_unknown_option_is_an_error_not_a_silent_web_start() {
    let root = scratch("unknown-flag");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--bogus"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNESS_API_KEY", "test-key")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run harnais");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(
        stderr.contains("unexpected argument '--bogus'"),
        "the typo was not reported.\nstderr:\n{stderr}"
    );
}

#[test]
fn resume_rename_remove_and_prune_work_through_the_binary() {
    let root = scratch("session-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let sessions = home.join(".harnais").join("sessions");
    write_session(&sessions, "keepme.json", "RENAME-MARKER");

    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic", "--resume", "keepme"],
        "/session rename renamed\n/exit\n",
    );
    assert!(
        stdout.contains("resumed: keepme.json"),
        "--resume did not load the named session.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("renamed to") && sessions.join("renamed.json").is_file(),
        "/session rename did not rename the active session.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !sessions.join("keepme.json").exists(),
        "the old session file survived the rename"
    );

    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic", "--resume", "renamed"],
        "/exit\n",
    );
    assert!(
        stdout.contains("resumed: renamed.json (2 messages)"),
        "--resume renamed did not reload the renamed file.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Removing a numbered session through its confirmation prompt.
    let remove_home = root.join("remove-home");
    write_config(&work, &remove_home);
    let remove_sessions = remove_home.join(".harnais").join("sessions");
    write_session(&remove_sessions, "trash.json", "REMOVE-MARKER");
    let (stdout, stderr) = run(
        &remove_home,
        &work,
        &["--classic"],
        "/sessions rm 1\ny\n/exit\n",
    );
    assert!(
        stdout.contains("removed: trash.json"),
        "/sessions rm did not remove the chosen session.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!remove_sessions.join("trash.json").exists());

    // `/session rm <n>` passes only the number; it must work too.
    write_session(&remove_sessions, "trash2.json", "REMOVE-MARKER-2");
    let (stdout, stderr) = run(
        &remove_home,
        &work,
        &["--classic"],
        "/session rm 1\ny\n/exit\n",
    );
    assert!(
        stdout.contains("removed: trash2.json"),
        "/session rm did not remove the chosen session.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!remove_sessions.join("trash2.json").exists());

    // A startup resume must not let autosave pruning delete the active file,
    // even when 55 newer autosaves exist.
    let prune_home = root.join("prune-home");
    write_config(&work, &prune_home);
    let prune_sessions = prune_home.join(".harnais").join("sessions");
    let active = prune_sessions.join("autosave-active.json");
    write_session(&prune_sessions, "autosave-active.json", "ACTIVE-MARKER");
    for index in 0..55 {
        write_session(
            &prune_sessions,
            &format!("autosave-new-{index:02}.json"),
            &format!("NEW-{index}"),
        );
    }
    let (stdout, stderr) = run(
        &prune_home,
        &work,
        &["--classic", "--resume", "autosave-active"],
        "/exit\n",
    );
    assert!(
        stdout.contains("resumed: autosave-active.json"),
        "the active autosave was not resumed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        active.is_file(),
        "pruning deleted the autosave that --resume had just loaded"
    );
    let remaining = fs::read_dir(&prune_sessions).unwrap().count();
    assert!(
        remaining <= 51,
        "pruning kept {remaining} sessions; expected at most 50 autosaves plus current"
    );

    let _ = fs::remove_dir_all(root);
}

#[cfg(windows)]
#[test]
fn a_detached_web_launch_serves_the_page_and_calls_the_opener() {
    use std::io::Read;
    use std::net::TcpStream;
    use std::os::windows::process::CommandExt;

    let root = scratch("detached-web");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let log = work.join("opened.txt");
    let script = work.join("opener.cmd");
    fs::write(&script, "@echo off\r\necho %~1>\"%HARNATS_OPEN_LOG%\"\r\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--web"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNATS_STATE_DIR", home.join(".harnais"))
        .env("HARNESS_API_KEY", "test-key")
        .env("HARNATS_OPEN_COMMAND", &script)
        .env("HARNATS_OPEN_LOG", &log)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // CREATE_NO_WINDOW: the child has no console at all.
        .creation_flags(0x0800_0000)
        .spawn()
        .expect("start harnais");
    let mut child_stdout = child.stdout.take().unwrap();
    let mut child_stderr = child.stderr.take().unwrap();
    let output = Arc::new(Mutex::new(String::new()));
    let errors = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&output);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(read) = child_stdout.read(&mut buffer) {
            if read == 0 {
                break;
            }
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    });
    let sink = Arc::clone(&errors);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(read) = child_stderr.read(&mut buffer) {
            if read == 0 {
                break;
            }
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut url = String::new();
    while Instant::now() < deadline {
        let text = output.lock().unwrap().clone();
        if let Some(start) = text.find("harnais web: ") {
            let rest = &text[start + "harnais web: ".len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '\u{1b}')
                .unwrap_or(rest.len());
            if !rest[..end].is_empty() {
                url = rest[..end].to_string();
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    let diagnostics = format!(
        "stdout:\n{}\nstderr:\n{}",
        output.lock().unwrap(),
        errors.lock().unwrap()
    );
    if url.is_empty() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("a detached launch did not serve the web page. {diagnostics}");
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut opened = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&log) {
            if !text.trim().is_empty() {
                opened = text.trim().to_string();
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    let rest = url.strip_prefix("http://").expect("http URL");
    let (authority, query) = rest.split_once('/').expect("path");
    let port = authority.rsplit(':').next().expect("port");
    let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap()))
        .expect("connect to the page");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /{query} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let status_ok = response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200");

    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        opened, url,
        "the opener did not receive the served URL. {diagnostics}"
    );
    assert!(status_ok, "the page did not answer 200. {response}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_web_shell_starts_in_the_theme_saved_in_config() {
    use std::io::Read;
    use std::net::TcpStream;

    let root = scratch("web-start-theme");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let config_path = work.join("config.json");
    let mut config: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    config["theme"] = json!("atelier");
    fs::write(&config_path, config.to_string()).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--web", "--no-open", "--web-port", "0"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNATS_STATE_DIR", home.join(".harnais"))
        .env("HARNESS_API_KEY", "test-key")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start harnais");
    let mut stdout = child.stdout.take().unwrap();
    let text = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&text);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(read) = stdout.read(&mut buffer) {
            if read == 0 {
                break;
            }
            sink.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buffer[..read]));
        }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut url = String::new();
    while Instant::now() < deadline {
        let output = text.lock().unwrap().clone();
        if let Some(start) = output.find("harnais web: ") {
            let rest = &output[start + "harnais web: ".len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '\u{1b}')
                .unwrap_or(rest.len());
            if !rest[..end].is_empty() {
                url = rest[..end].to_string();
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    if url.is_empty() {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "the web shell did not start. stdout:\n{}",
            text.lock().unwrap()
        );
    }
    let rest = url.strip_prefix("http://").expect("http URL");
    let (authority, query) = rest.split_once('/').expect("path");
    let port = authority
        .rsplit(':')
        .next()
        .expect("port")
        .parse::<u16>()
        .unwrap();
    let token = query.strip_prefix("?token=").unwrap_or(query);
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to the server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /api/state?token={token} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let _ = child.kill();
    let _ = child.wait();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or(&response);
    let state: serde_json::Value = serde_json::from_str(body).expect("state JSON");
    assert_eq!(
        state["meta"]["theme"], "atelier",
        "the web shell ignored the configured theme: {state}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_window_option_is_rejected_with_the_terminal_shell() {
    let root = scratch("window-usage-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--tui", "--window"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNESS_API_KEY", "test-key")
        .stdin(Stdio::null())
        .output()
        .expect("start harnais");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: harnais"),
        "--tui --window did not print the usage line: {stderr}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn help_and_version_answer_without_a_config_file() {
    let root = scratch("help-version");
    let work = root.join("work");
    let home = root.join("home");
    // Deliberately no config.json: these two flags must answer before the
    // config search, or a new user could not read the usage at all.
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&home).unwrap();
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
            .arg(flag)
            .current_dir(&work)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("HARNATS_STATE_DIR", home.join(".harnais"))
            .stdin(Stdio::null())
            .output()
            .expect("run harnais");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{flag}: stderr:\n{stderr}");
        assert!(stdout.contains("usage: harnais"), "{flag}:\n{stdout}");
        assert!(
            stdout.contains("--headless"),
            "{flag} must list the headless mode:\n{stdout}"
        );
        assert!(
            !stderr.contains("config.json not found"),
            "{flag} looked for a config file first:\n{stderr}"
        );
    }
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
            .arg(flag)
            .current_dir(&work)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("HARNATS_STATE_DIR", home.join(".harnais"))
            .stdin(Stdio::null())
            .output()
            .expect("run harnais");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert_eq!(
            stdout.trim(),
            format!("harnais {}", env!("CARGO_PKG_VERSION")),
            "{flag} printed the wrong version"
        );
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn skills_rm_keeps_the_skill_on_no_and_deletes_it_on_yes() {
    let root = scratch("skills-rm");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let skill_dir = work.join(".harnais").join("skills").join("review");
    fs::create_dir_all(&skill_dir).unwrap();
    let skill_file = skill_dir.join("SKILL.md");
    fs::write(
        &skill_file,
        "---\nname: review\ndescription: Review diffs\ntools: [read_file]\n---\nBE-STRICT\n",
    )
    .unwrap();

    // "n" must keep the skill on disk.
    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic"],
        "/skills rm review\nn\n/exit\n",
    );
    assert!(
        stdout.contains("remove skill 'review'?"),
        "no confirmation was asked.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        skill_file.is_file(),
        "a refused removal deleted the skill.\nstdout:\n{stdout}"
    );
    assert!(!stdout.contains("removed:"), "a refusal reported a removal");

    // "y" must delete the skill directory.
    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic"],
        "/skills rm review\ny\n/exit\n",
    );
    assert!(
        stdout.contains("removed:"),
        "the confirmation did not report the removal.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !skill_file.exists(),
        "a confirmed removal kept the skill file"
    );
    assert!(
        !skill_dir.exists(),
        "the skill directory survived its removal"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn headless_treats_help_and_version_as_task_text() {
    let root = scratch("headless-flags");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    for flag in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
            .args(["--headless", flag])
            .current_dir(&work)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("HARNATS_STATE_DIR", home.join(".harnais"))
            .env("HARNESS_API_KEY", "test-key")
            .stdin(Stdio::null())
            .output()
            .expect("run harnais");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stdout.contains("usage: harnais"),
            "{flag} after --headless printed the usage instead of running the task:\n{stdout}"
        );
        assert!(
            !stdout.contains("harnais 0."),
            "{flag} after --headless printed a version"
        );
        // The flag became the task, so the run reaches the provider and fails
        // there: exit 1 with a provider error, not the usage branch.
        assert_eq!(
            output.status.code(),
            Some(1),
            "{flag}: stdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stderr.contains("provider error"),
            "{flag} did not reach the provider as task text:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cancelling_an_unknown_subagent_says_no_running_worker() {
    let root = scratch("subagent-cancel-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic"],
        "/subagents cancel nope\n/exit\n",
    );
    assert!(
        stdout.contains("no running subagent with id 'nope'"),
        "/subagents cancel did not name the running set.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn skills_lists_the_project_skills_and_shows_their_prompt() {
    let root = scratch("skills-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let skill = work.join(".harnais").join("skills").join("review");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review diffs for bugs\ntools: [read_file]\n---\nBE-STRICT-MARKER\n",
    )
    .unwrap();

    let (stdout, stderr) = run(
        &home,
        &work,
        &["--classic"],
        "/skills\n/skills show review\n/exit\n",
    );
    assert!(
        stdout.contains("review \u{b7} Review diffs for bugs \u{b7} tools: read_file"),
        "the skill list did not name the skill and its tools.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("BE-STRICT-MARKER"),
        "/skills show did not print the prompt.\nstdout:\n{stdout}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn json_without_headless_is_a_usage_error() {
    let root = scratch("json-usage-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--json"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNATS_STATE_DIR", home.join(".harnais"))
        .env("HARNESS_API_KEY", "test-key")
        .output()
        .expect("start harnais");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--json needs --headless"),
        "--json alone did not report the usage error: {stderr}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn web_only_options_are_rejected_with_the_terminal_shell() {
    let root = scratch("usage-cli");
    let work = root.join("work");
    let home = root.join("home");
    write_config(&work, &home);
    let output = Command::new(env!("CARGO_BIN_EXE_harnais"))
        .args(["--tui", "--no-open"])
        .current_dir(&work)
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("HARNESS_API_KEY", "test-key")
        .stdin(Stdio::null())
        .output()
        .expect("start harnais");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: harnais"),
        "--tui --no-open did not print the usage line: {stderr}"
    );
    let _ = fs::remove_dir_all(root);
}
