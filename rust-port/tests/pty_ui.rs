//! Drives the real binary through a pseudo-terminal. The provider is a local
//! stub that streams slowly on one prompt and answers a second prompt with
//! Markdown, so the full-screen shell can be checked the way a user uses it.

use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde_json::json;

/// Both web tests bind the default port, so they must not run at once.
static WEB_SERVER: Mutex<()> = Mutex::new(());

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

/// Minimal OpenAI-compatible server: slow stream for `SLOW-MARKER`, a Markdown
/// answer for anything else.
struct Stub {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn start_stub() -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub provider");
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let answers = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let answers = Arc::clone(&answers);
                    thread::spawn(move || serve(stream, answers));
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    Stub { port, stop }
}

fn serve(mut stream: TcpStream, answers: Arc<AtomicUsize>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&request).to_string();
        if let Some(head) = text.find("\r\n\r\n") {
            let headers = text[..head].to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if request.len() >= head + 4 + length {
                break;
            }
        }
    }
    let body = String::from_utf8_lossy(&request).to_string();
    // The request also has headers; parse only the JSON body.
    let json_body = body
        .find("\r\n\r\n")
        .map(|start| &body[start + 4..])
        .unwrap_or(body.as_str());
    let payload: serde_json::Value =
        serde_json::from_str(json_body).unwrap_or(serde_json::Value::Null);
    let messages = payload["messages"].as_array().cloned().unwrap_or_default();
    let last_role = messages
        .last()
        .and_then(|message| message["role"].as_str())
        .unwrap_or_default()
        .to_owned();
    let last_user = messages
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default()
        .to_owned();
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    if body.contains("SLOW-MARKER") {
        for index in 1..=40 {
            send_text(&mut stream, &format!("word{index} **bold** and *soft* "));
            thread::sleep(Duration::from_millis(120));
        }
    } else if body.contains("GATED ") {
        if last_role == "tool" {
            let answer = answers.fetch_add(1, Ordering::SeqCst) + 1;
            send_text(&mut stream, &format!("GATED-DONE-{answer}"));
        } else {
            let marker = last_user.trim_start_matches("GATED ").trim();
            send_tool(
                &mut stream,
                "gated-1",
                "bash",
                json!({"command": format!("mkdir \"{marker}\"")}),
            );
        }
    } else {
        send_text(
            &mut stream,
            "SECOND **bold** and `code`\n```rust\nlet x = 1;\n```\nEND-MARKER",
        );
    }
    let _ = stream.write_all(b"data: [DONE]\n\n");
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn send_tool(stream: &mut TcpStream, id: &str, name: &str, arguments: serde_json::Value) {
    let payload = json!({
        "choices": [{
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}
            }]}
        }]
    });
    let _ = write!(stream, "data: {payload}\n\n");
    let _ = stream.flush();
}

fn send_text(stream: &mut TcpStream, text: &str) {
    let payload = json!({ "choices": [{ "delta": { "content": text } }] });
    let _ = write!(stream, "data: {payload}\n\n");
    let _ = stream.flush();
}

fn send(writer: &Arc<Mutex<Box<dyn Write + Send>>>, bytes: &[u8]) {
    let mut out = writer.lock().unwrap();
    out.write_all(bytes).unwrap();
    out.flush().unwrap();
}

fn wait_for(capture: &Arc<Mutex<String>>, needle: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if capture.lock().unwrap().contains(needle) {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The capture keeps earlier screens, so a plain "APPROVAL REQUIRED" search
/// can match the previous modal. Look only at the text after `marker`, the
/// end of the previous turn, before answering.
fn wait_for_after(
    capture: &Arc<Mutex<String>>,
    marker: &str,
    needle: &str,
    limit: Duration,
) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let text = capture.lock().unwrap();
        if let Some(position) = text.rfind(marker) {
            if text[position..].contains(needle) {
                return true;
            }
        }
        drop(text);
        thread::sleep(Duration::from_millis(50));
    }
    false
}

#[cfg(windows)]
fn write_opener_script(dir: &Path) -> PathBuf {
    let path = dir.join("opener.cmd");
    fs::write(&path, "@echo off\r\necho %~1>\"%HARNATS_OPEN_LOG%\"\r\n").unwrap();
    path
}

#[cfg(not(windows))]
fn write_opener_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("opener.sh");
    fs::write(
        &path,
        "#!/bin/sh\nprintf '%s' \"$1\" > \"$HARNATS_OPEN_LOG\"\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).unwrap();
    path
}

/// The URL printed on the console, ending before the line break.
fn served_url(capture: &str) -> Option<String> {
    let marker = "harnais web: ";
    let start = capture.find(marker)? + marker.len();
    let rest = &capture[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '\u{1b}')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

#[test]
fn the_web_option_invokes_the_browser_opener_with_the_exact_url() {
    let _web = WEB_SERVER.lock().unwrap_or_else(|error| error.into_inner());
    let work = scratch("open-work");
    let home = scratch("open-home");
    fs::write(
        work.join("config.json"),
        json!({
            "base_url": "http://127.0.0.1:1/v1",
            "model": "stub-model",
            "api_key": "test-key",
        })
        .to_string(),
    )
    .unwrap();
    let log = work.join("opened.txt");
    let script = write_opener_script(&work);

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_harnais"));
    command.args(["--web"]);
    command.cwd(&work);
    command.env("USERPROFILE", &home);
    command.env("HOME", &home);
    command.env("HARNESS_API_KEY", "test-key");
    command.env("HARNATS_OPEN_COMMAND", &script);
    command.env("HARNATS_OPEN_LOG", &log);
    let mut child = pair.slave.spawn_command(command).expect("spawn harnais");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("pty writer")));

    let capture = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&capture);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => sink
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buffer[..read])),
            }
        }
    });
    let reply = Arc::clone(&writer);
    let seen = Arc::clone(&capture);
    thread::spawn(move || loop {
        if seen.lock().unwrap().contains("\x1b[6n") {
            send(&reply, b"\x1b[1;1R");
            break;
        }
        thread::sleep(Duration::from_millis(50));
    });

    assert!(
        wait_for(
            &capture,
            "harnais web: http://127.0.0.1:",
            Duration::from_secs(10)
        ),
        "no-argument start did not serve the web page: {:?}",
        capture.lock().unwrap()
    );
    let output = capture.lock().unwrap().clone();
    let url = served_url(&output).expect("no URL in the console output");
    assert!(url.contains("?token="), "the URL has no token: {url}");

    let start = Instant::now();
    let mut opened = String::new();
    while start.elapsed() < Duration::from_secs(10) {
        if let Ok(text) = fs::read_to_string(&log) {
            if !text.trim().is_empty() {
                opened = text.trim().to_string();
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        opened, url,
        "the opener did not receive the served URL with its token"
    );
    let _ = child.kill();
}

#[test]
fn the_web_option_starts_the_page_in_a_terminal() {
    let _web = WEB_SERVER.lock().unwrap_or_else(|error| error.into_inner());
    let work = scratch("web-work");
    let home = scratch("web-home");
    fs::write(
        work.join("config.json"),
        json!({
            "base_url": "http://127.0.0.1:1/v1",
            "model": "stub-model",
            "api_key": "test-key",
        })
        .to_string(),
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_harnais"));
    command.args(["--web"]);
    command.cwd(&work);
    command.env("USERPROFILE", &home);
    command.env("HOME", &home);
    command.env("HARNESS_API_KEY", "test-key");
    command.env("HARNATS_NO_BROWSER", "1");
    let mut child = pair.slave.spawn_command(command).expect("spawn harnais");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("pty writer")));

    let capture = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&capture);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => sink
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buffer[..read])),
            }
        }
    });
    let reply = Arc::clone(&writer);
    let seen = Arc::clone(&capture);
    thread::spawn(move || loop {
        if seen.lock().unwrap().contains("\x1b[6n") {
            send(&reply, b"\x1b[1;1R");
            break;
        }
        thread::sleep(Duration::from_millis(50));
    });

    assert!(
        wait_for(
            &capture,
            "harnais web: http://127.0.0.1:",
            Duration::from_secs(10)
        ),
        "no-argument start did not serve the web page: {:?}",
        capture.lock().unwrap()
    );
    let output = capture.lock().unwrap().clone();
    assert!(
        output.contains("?token="),
        "the URL has no token: {output:?}"
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "the web server exited at once"
    );
    // A pty cannot raise a console control event, so the server is stopped
    // directly; the Ctrl+C handler is installed for a real console.
    let _ = child.kill();
}

#[test]
fn ctrl_c_interrupts_the_answer_and_idle_ctrl_c_exits() {
    let stub = start_stub();
    let work = scratch("pty-work");
    let home = scratch("pty-home");
    fs::write(
        work.join("config.json"),
        json!({
            "base_url": format!("http://127.0.0.1:{}/v1", stub.port),
            "model": "stub-model",
            "api_key": "test-key",
        })
        .to_string(),
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_harnais"));
    command.args(["--tui", "--no-instructions"]);
    command.cwd(&work);
    command.env("USERPROFILE", &home);
    command.env("HOME", &home);
    command.env("HARNESS_API_KEY", "test-key");
    let mut child = pair.slave.spawn_command(command).expect("spawn harnais");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("pty writer")));

    let capture = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&capture);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => sink
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buffer[..read])),
            }
        }
    });

    // ConPTY asks the terminal for the cursor position before it forwards the
    // child's output. A real terminal answers; this test must answer too, and
    // the question can arrive late when the machine is busy.
    let reply = Arc::clone(&writer);
    let seen = Arc::clone(&capture);
    thread::spawn(move || loop {
        if seen.lock().unwrap().contains("\x1b[6n") {
            send(&reply, b"\x1b[1;1R");
            break;
        }
        thread::sleep(Duration::from_millis(50));
    });
    // The shell needs a moment to enter the alternate screen and draw.
    thread::sleep(Duration::from_millis(2500));
    send(&writer, b"SLOW-MARKER\r");
    assert!(
        wait_for(&capture, "word1", Duration::from_secs(8)),
        "the slow answer never started: {:?}",
        capture.lock().unwrap()
    );

    // Ctrl+C while the answer is still streaming.
    send(&writer, &[3]);
    assert!(
        wait_for(&capture, "interrupted", Duration::from_secs(8)),
        "Ctrl+C did not cancel the turn: {:?}",
        capture.lock().unwrap()
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "the app exited after the interrupt"
    );

    // The app must accept a second prompt and answer it.
    send(&writer, b"second\r");
    assert!(
        wait_for(&capture, "END-MARKER", Duration::from_secs(10)),
        "the second prompt was not answered: {:?}",
        capture.lock().unwrap()
    );

    let output = capture.lock().unwrap().clone();
    assert!(output.contains("SECOND"), "missing answer: {output:?}");
    assert!(
        output.contains("let x = 1;"),
        "missing code block: {output:?}"
    );
    assert!(!output.contains("**"), "raw bold marker leaked: {output:?}");
    assert!(!output.contains("```"), "raw code fence leaked: {output:?}");

    // Ctrl+C at the idle prompt leaves the shell.
    send(&writer, &[3]);
    let start = Instant::now();
    let mut exited = false;
    while start.elapsed() < Duration::from_secs(8) {
        if child.try_wait().unwrap().is_some() {
            exited = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(exited, "Ctrl+C at the prompt did not exit the shell");
}

struct Tui {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    // The master must outlive the test: dropping it closes the console and the
    // child stops reading keys.
    _master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    capture: Arc<Mutex<String>>,
}

/// Starts the full-screen shell with the stub provider. The caller kills it.
fn start_tui(port: u16, work: &Path, home: &Path) -> Tui {
    fs::write(
        work.join("config.json"),
        json!({
            "base_url": format!("http://127.0.0.1:{port}/v1"),
            "model": "stub-model",
            "api_key": "test-key",
            "permissions": "allow",
        })
        .to_string(),
    )
    .unwrap();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("open pty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_harnais"));
    command.args(["--tui", "--no-instructions"]);
    command.cwd(work);
    command.env("USERPROFILE", home);
    command.env("HOME", home);
    command.env("HARNESS_API_KEY", "test-key");
    let child = pair.slave.spawn_command(command).expect("spawn harnais");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("pty writer")));

    let capture = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&capture);
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => sink
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buffer[..read])),
            }
        }
    });
    // ConPTY asks for the cursor position; answer it so it forwards output.
    let reply = Arc::clone(&writer);
    let seen = Arc::clone(&capture);
    thread::spawn(move || loop {
        if seen.lock().unwrap().contains("\x1b[6n") {
            send(&reply, b"\x1b[1;1R");
            break;
        }
        thread::sleep(Duration::from_millis(50));
    });
    thread::sleep(Duration::from_millis(2500));
    Tui {
        child,
        _master: pair.master,
        writer,
        capture,
    }
}

#[test]
fn terminal_approval_accepts_refuses_and_remembers() {
    let stub = start_stub();
    let work = scratch("approval-work");
    let home = scratch("approval-home");
    let mut tui = start_tui(stub.port, &work, &home);

    // Relative markers keep the command free of backslashes, which the shell
    // would treat as escapes.
    let denied = "denied-marker";
    send(&tui.writer, format!("GATED {denied}\r").as_bytes());
    assert!(
        wait_for(&tui.capture, "APPROVAL REQUIRED", Duration::from_secs(10)),
        "the approval modal never appeared: {:?}",
        tui.capture.lock().unwrap()
    );
    assert!(wait_for(
        &tui.capture,
        "Run this command?",
        Duration::from_secs(5)
    ));
    assert!(
        wait_for(
            &tui.capture,
            "y yes · a always · n/Esc no",
            Duration::from_secs(5)
        ),
        "the key hint is missing, the modal may have clipped it: {:?}",
        tui.capture.lock().unwrap()
    );
    // Keep the rendered screen for the visual review.
    fs::write(
        work.join("modal-screen.txt"),
        tui.capture.lock().unwrap().as_str(),
    )
    .unwrap();
    send(&tui.writer, b"n");
    assert!(
        wait_for(&tui.capture, "GATED-DONE-1", Duration::from_secs(15)),
        "the denied turn did not finish: {:?}",
        tui.capture.lock().unwrap()
    );
    assert!(!work.join(denied).exists(), "the denied command ran anyway");

    let allowed = "allowed-marker";
    thread::sleep(Duration::from_millis(300));
    send(&tui.writer, format!("GATED {allowed}\r").as_bytes());
    assert!(
        wait_for_after(
            &tui.capture,
            "GATED-DONE-1",
            "APPROVAL REQUIRED",
            Duration::from_secs(10)
        ),
        "the second approval did not appear: {:?}",
        tui.capture.lock().unwrap()
    );
    thread::sleep(Duration::from_millis(300));
    send(&tui.writer, b"y");
    assert!(
        wait_for(&tui.capture, "GATED-DONE-2", Duration::from_secs(15)),
        "the accepted turn did not finish: {:?}",
        tui.capture.lock().unwrap()
    );
    assert!(
        work.join(allowed).exists(),
        "the accepted command did not run"
    );

    let always = "always-marker";
    let command = format!("GATED {always}\r");
    thread::sleep(Duration::from_millis(600));
    send(&tui.writer, command.as_bytes());
    assert!(
        wait_for_after(
            &tui.capture,
            "GATED-DONE-2",
            "APPROVAL REQUIRED",
            Duration::from_secs(10)
        ),
        "the third approval did not appear: {:?}",
        tui.capture.lock().unwrap()
    );
    thread::sleep(Duration::from_millis(300));
    send(&tui.writer, b"a");
    assert!(
        wait_for(&tui.capture, "GATED-DONE-3", Duration::from_secs(15)),
        "the always turn did not finish: {:?}",
        tui.capture.lock().unwrap()
    );
    assert!(
        work.join(always).exists(),
        "the always-approved command did not run"
    );

    // The same command again must run without a new prompt.
    let before = tui
        .capture
        .lock()
        .unwrap()
        .matches("APPROVAL REQUIRED")
        .count();
    send(&tui.writer, command.as_bytes());
    let start = Instant::now();
    loop {
        let text = tui.capture.lock().unwrap().clone();
        if text.contains("GATED-DONE-4") {
            break;
        }
        if text.matches("APPROVAL REQUIRED").count() > before {
            send(&tui.writer, b"n");
            panic!("the always key did not remember the command");
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "the repeat did not finish: {text:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let _ = tui.child.kill();
}
