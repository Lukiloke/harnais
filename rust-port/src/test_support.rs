use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

use crate::config::Config;

/// Creates a unique, writable directory under `target/test-tmp`.
///
/// Tests deliberately avoid the OS temp directory: some sandboxed build
/// environments allow writes only inside the workspace, and a test that
/// depends on `%TEMP%` then fails for reasons unrelated to the code.
pub fn temp_dir(prefix: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    let dir = base.join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test directory");
    dir
}

/// Serializes tests that drive the process-wide Ctrl+C flag. Both the agent
/// tests and the offline end-to-end test must share this one lock.
pub fn interrupt_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

pub struct MockServer {
    pub base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    join: JoinHandle<()>,
}

impl MockServer {
    pub fn start(replies: Vec<Reply>) -> Self {
        let count = replies.len();
        let mut replies = replies.into_iter();
        Self::start_dynamic(count, move |_, _| replies.next().expect("test reply"))
    }

    pub fn start_dynamic(
        count: usize,
        mut reply_for: impl FnMut(usize, &Value) -> Reply + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test server");
        let address = listener.local_addr().expect("test server address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let join = thread::spawn(move || {
            for index in 0..count {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let Ok(cloned) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(cloned);
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() || line.is_empty() {
                        return;
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0; content_length];
                if reader.read_exact(&mut body).is_err() {
                    return;
                }
                let Ok(request) = serde_json::from_slice::<Value>(&body) else {
                    return;
                };
                if let Ok(mut requests) = captured.lock() {
                    requests.push(request.clone());
                }
                let reply = reply_for(index, &request);
                let reason = match reply.status {
                    200 => "OK",
                    400 => "Bad Request",
                    500 => "Internal Server Error",
                    _ => "Test Response",
                };
                let header = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reason,
                    reply.content_type,
                    reply.body.len()
                );
                if stream.write_all(header.as_bytes()).is_err()
                    || stream.write_all(reply.body.as_bytes()).is_err()
                {
                    return;
                }
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            requests,
            join,
        }
    }

    pub fn finish(self) -> Vec<Value> {
        let _ = self.join.join();
        self.requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }
}

pub fn make_config(base_url: &str, extra: Value) -> (Config, PathBuf) {
    let path = temp_dir("config");
    let mut values = serde_json::Map::new();
    values.insert("base_url".into(), Value::String(base_url.to_owned()));
    values.insert("model".into(), Value::String("test-model".to_owned()));
    values.insert("api_key".into(), Value::String("test-key".to_owned()));
    if let Value::Object(extra) = extra {
        values.extend(extra);
    }
    std::fs::write(
        path.join("config.json"),
        serde_json::to_vec(&Value::Object(values)).expect("serialize config"),
    )
    .expect("write test config");
    let config = Config::load_from(&path).expect("load test config");
    (config, path)
}
