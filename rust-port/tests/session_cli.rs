//! Process-level checks for the session CLI. They run the real binary with a
//! private HOME, so no model request is made: `--resume` loads before the REPL
//! and the scripted input only renames, removes or exits.

use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
        &["--resume", "keepme"],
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

    let (stdout, stderr) = run(&home, &work, &["--resume", "renamed"], "/exit\n");
    assert!(
        stdout.contains("resumed: renamed.json (2 messages)"),
        "--resume renamed did not reload the renamed file.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Removing a numbered session through its confirmation prompt.
    let remove_home = root.join("remove-home");
    write_config(&work, &remove_home);
    let remove_sessions = remove_home.join(".harnais").join("sessions");
    write_session(&remove_sessions, "trash.json", "REMOVE-MARKER");
    let (stdout, stderr) = run(&remove_home, &work, &[], "/sessions rm 1\ny\n/exit\n");
    assert!(
        stdout.contains("removed: trash.json"),
        "/sessions rm did not remove the chosen session.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!remove_sessions.join("trash.json").exists());

    // `/session rm <n>` passes only the number; it must work too.
    write_session(&remove_sessions, "trash2.json", "REMOVE-MARKER-2");
    let (stdout, stderr) = run(&remove_home, &work, &[], "/session rm 1\ny\n/exit\n");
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
        &["--resume", "autosave-active"],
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
