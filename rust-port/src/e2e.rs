//! Offline end-to-end coverage: the real provider -> agent -> tool -> session
//! path against a local HTTP stub. No API key and no network beyond loopback.
//!
//! These tests deliberately assert on the requests the binary would send and
//! on the files it would save, not only on the in-memory message list.

use serde_json::{json, Value};
use std::{
    fs,
    time::{Duration, Instant},
};

use crate::{
    agent::chat_with_skill,
    config::Config,
    provider::{Message, Provider, SYSTEM},
    sessions::SessionStore,
    skills::SkillStore,
    statusbar,
    subagents::SubagentManager,
    test_support::{interrupt_guard, make_config, temp_dir, MockServer, Reply},
};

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

fn system_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|message| message["role"] == "system")
        .filter_map(|message| message["content"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_names(request: &Value) -> Vec<String> {
    let mut names = request["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| {
            tool["function"]["name"]
                .as_str()
                .expect("tool name")
                .to_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn config_in(project: &std::path::Path, base_url: &str) -> Config {
    fs::write(
        project.join("config.json"),
        json!({
            "base_url": base_url,
            "model": "test-model",
            "api_key": "test-key",
        })
        .to_string(),
    )
    .expect("write config");
    Config::load_from(project).expect("load config")
}

#[test]
fn a_full_offline_conversation_uses_skills_instructions_tools_and_sessions() {
    let _guard = interrupt_guard();
    let project = temp_dir("e2e-project");
    fs::write(
        project.join("AGENTS.md"),
        "# Project rules\n\nPROJECT-RULES-MARKER\n",
    )
    .expect("write AGENTS.md");
    let skill_dir = project.join(".harnais").join("skills").join("review");
    fs::create_dir_all(&skill_dir).expect("create skill directory");
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review notes\ntools: [read_file, write_file]\npermissions: excluded\n---\nSKILL-PROMPT-MARKER\n",
    )
    .expect("write skill");
    let skills = SkillStore::discover(&project);
    let skill = skills
        .get("review")
        .expect("project skill discovered")
        .clone();

    let notes = project.join("notes.txt");
    let notes_path = notes.to_string_lossy().into_owned();
    let server = MockServer::start_dynamic(3, move |index, _request| match index {
        0 => sse_tool(
            "write-1",
            "write_file",
            json!({"path": notes_path, "content": "NATIVE-FILE-MARKER\n"}),
        ),
        1 => sse_tool(
            "read-1",
            "read_file",
            json!({"path": notes_path, "limit": 20}),
        ),
        _ => sse_content("The notes contain NATIVE-FILE-MARKER"),
    });

    let mut config = config_in(&project, &server.base_url);
    let provider = Provider::new(config.clone()).expect("provider");
    let manager = SubagentManager::new(provider.clone(), config.clone(), false);
    let mut messages = vec![Message::system(SYSTEM)];
    let notice = chat_with_skill(
        &mut messages,
        Some("read the notes"),
        &provider,
        &config,
        &manager,
        Some(&skill),
    );
    assert!(notice.is_none());
    assert_eq!(
        messages.last(),
        Some(&Message::assistant(
            Some("The notes contain NATIVE-FILE-MARKER".to_owned()),
            Vec::new()
        ))
    );
    assert_eq!(
        fs::read_to_string(&notes).unwrap(),
        "NATIVE-FILE-MARKER\n",
        "the model-requested write_file never reached disk"
    );

    let requests = server.finish();
    assert_eq!(requests.len(), 3, "write -> read -> final answer");
    for request in &requests {
        assert_eq!(request["model"], "test-model");
        assert_eq!(
            tool_names(request),
            vec!["read_file".to_owned(), "write_file".to_owned()],
            "the active skill must filter the offered tools"
        );
        assert!(
            !tool_names(request).contains(&"bash".to_owned()),
            "a tool the skill did not attach leaked into the request"
        );
    }
    let first_system = system_text(&requests[0]);
    assert!(
        first_system.contains("PROJECT-RULES-MARKER"),
        "AGENTS.md did not reach the request"
    );
    assert!(
        first_system.contains("SKILL-PROMPT-MARKER"),
        "the skill prompt did not reach the request"
    );
    let write_result = requests[1]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(write_result["role"], "tool");
    assert!(
        write_result["content"]
            .as_str()
            .unwrap()
            .contains("wrote 19 bytes to"),
        "write_file output did not go back to the model: {write_result}"
    );
    let read_result = requests[2]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(read_result["role"], "tool");
    assert!(
        read_result["content"]
            .as_str()
            .unwrap()
            .contains("NATIVE-FILE-MARKER"),
        "read_file output did not go back to the model: {read_result}"
    );

    // Persist exactly as the REPL does after a turn. The prompt material is
    // request-only; the session file must contain the conversation and tools.
    let store = SessionStore::new(temp_dir("e2e-sessions"));
    let mut autosave_name = None;
    let mut warned = false;
    super::autosave(
        &store,
        &messages,
        &config,
        &project,
        &mut warned,
        &mut autosave_name,
    );
    assert!(!warned);
    let name = autosave_name.expect("autosave chosen");
    let raw = fs::read_to_string(store.dir().join(&name)).expect("read autosave");
    assert!(
        !raw.contains("SKILL-PROMPT-MARKER"),
        "the skill prompt leaked into the saved session"
    );
    assert!(
        !raw.contains("PROJECT-RULES-MARKER"),
        "AGENTS.md leaked into the saved session"
    );
    let saved: Value = serde_json::from_str(&raw).expect("saved session JSON");
    assert_eq!(
        saved["messages"].as_array().unwrap().len(),
        messages.len(),
        "the saved conversation lost messages"
    );

    // `/model` must persist and the next request must use the new value.
    let model_server =
        MockServer::start_dynamic(1, |_, _| plain_content("answered by the new model"));
    super::apply_model("e2e-next-model", &mut config, &provider, &manager, &project)
        .expect("apply model");
    let on_disk: Value =
        serde_json::from_str(&fs::read_to_string(project.join("config.json")).unwrap()).unwrap();
    assert_eq!(on_disk["model"], "e2e-next-model");
    config.base_url = model_server.base_url.clone();
    provider.update_config(config.clone()).unwrap();
    let answer = provider
        .complete(&[Message::system("sys")], &[], false, |_| {})
        .expect("next completion");
    assert_eq!(answer.content, "answered by the new model");
    let model_requests = model_server.finish();
    assert_eq!(model_requests.len(), 1);
    assert_eq!(
        model_requests[0]["model"], "e2e-next-model",
        "/model did not reach the next request"
    );

    // `/compact` keeps the latest turn verbatim while summarizing older ones.
    let compact_server =
        MockServer::start_dynamic(1, |_, _| plain_content("COMPACT-SUMMARY-MARKER"));
    config.base_url = compact_server.base_url.clone();
    provider.update_config(config.clone()).unwrap();
    let mut long = messages.clone();
    long.insert(1, Message::user("OLD-QUESTION-MARKER"));
    long.insert(
        2,
        Message::assistant(Some("OLD-ANSWER-MARKER".to_owned()), Vec::new()),
    );
    let before = long.len();
    let final_answer = long.last().cloned();
    super::ops::compact(&mut long, &provider).expect("compact should summarize");
    let compact_requests = compact_server.finish();
    assert_eq!(compact_requests.len(), 1);
    assert!(
        system_text(&compact_requests[0]).contains("Summarize the conversation"),
        "compact did not ask for a summary"
    );
    assert!(
        compact_requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"] == "OLD-QUESTION-MARKER"),
        "compact did not summarize the older turn"
    );
    assert!(
        long.len() < before,
        "compact did not reduce the history: {before} -> {}",
        long.len()
    );
    assert!(
        long.iter().any(|message| matches!(
            message,
            Message::User { content } if content == "read the notes"
        )),
        "compact lost the current user turn"
    );
    assert_eq!(
        long.last().cloned(),
        final_answer,
        "compact lost the final answer"
    );
    assert!(
        long.iter().any(|message| matches!(
            message,
            Message::System { content } if content.contains("COMPACT-SUMMARY-MARKER")
        )),
        "compact did not install the summary"
    );
    assert!(
        !long.iter().any(|message| matches!(
            message,
            Message::User { content } if content == "OLD-QUESTION-MARKER"
        )),
        "the summarized turn stayed in the history"
    );

    let _ = fs::remove_dir_all(project);
    let _ = fs::remove_dir_all(store.dir());
}

#[test]
fn the_status_bar_tracks_a_real_subagent_from_spawn_to_result() {
    let _guard = interrupt_guard();
    statusbar::set_agents(0);
    let server = MockServer::start_dynamic(1, |_, _| {
        // Keep the worker running long enough to observe `agents: 1` even on
        // a loaded CI machine.
        std::thread::sleep(Duration::from_millis(1000));
        plain_content("SUBAGENT-RESULT-MARKER")
    });
    let (config, config_dir) = make_config(&server.base_url, json!({}));
    let provider = Provider::new(config.clone()).unwrap();
    let manager = SubagentManager::new(provider, config.clone(), false);

    let started = manager.handle_tool(
        "spawn_subagent",
        json!({"name": "scout", "task": "inspect"})
            .as_object()
            .unwrap(),
    );
    let id = started
        .split("id ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("spawn message carries an id")
        .trim()
        .to_owned();
    assert_eq!(
        statusbar::agents(),
        1,
        "the bar did not show the running subagent: {started}"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if manager
            .result(&id)
            .is_some_and(|line| line.contains("done"))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while statusbar::agents() != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        statusbar::agents(),
        0,
        "the bar kept a finished subagent in its count"
    );
    let result = manager.result(&id).expect("subagent result");
    assert!(result.contains("done"), "{result}");
    assert!(result.contains("SUBAGENT-RESULT-MARKER"), "{result}");
    manager.wait_all();
    let worker_requests = server.finish();
    assert!(
        worker_requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"]
                .as_str()
                .is_some_and(|content| content.contains("You are subagent"))),
        "the worker request did not carry the subagent prompt"
    );
    let _ = fs::remove_dir_all(config_dir);
}
