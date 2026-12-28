use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Call a tool until the server withdraws tools, recording each step budget note.
async fn work_until_stopped(
    State(notes): State<Arc<Mutex<Vec<String>>>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let messages = body["messages"].as_array().expect("messages");
    if let Some(note) = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find(|text| text.starts_with("[step budget]"))
    {
        notes.lock().expect("notes").push(note.to_owned());
    }
    let has_tools = body["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty());
    let (message, finish_reason) = if has_tools {
        (
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": format!("call-{}", messages.len()),
                    "type": "function",
                    "function": {"name": "unregistered_test_tool", "arguments": "{}"}
                }]
            }),
            "tool_calls",
        )
    } else {
        (json!({"role": "assistant", "content": "done"}), "stop")
    };
    Json(json!({
        "id": "chatcmpl-budget",
        "object": "chat.completion",
        "created": 0,
        "model": "test-only-model",
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

#[tokio::test(flavor = "multi_thread")]
async fn api_run_reaches_its_step_budget_before_the_graph_limit() {
    let notes = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock listener");
    let mock_addr = listener.local_addr().expect("mock address");
    let app = Router::new()
        .route("/v1/chat/completions", post(work_until_stopped))
        .with_state(notes.clone());
    let mock_server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock serve");
    });

    let temp = tempfile::tempdir().expect("temp home");
    let key_file = temp.path().join("model-key");
    let stderr_file = temp.path().join("server-stderr");
    fs::write(&key_file, "test-only-key\n").expect("model key");
    let api_listener = TcpListener::bind("127.0.0.1:0").expect("api listener");
    let port = api_listener.local_addr().expect("api address").port();
    drop(api_listener);

    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command.args(["--host", "127.0.0.1", "--port", &port.to_string()]);
    for (name, _) in std::env::vars_os() {
        let Some(text) = name.to_str() else { continue };
        if text.starts_with("DECEPTICON_")
            || text.starts_with("QUANTUM_AGENT_")
            || matches!(text, "DATABASE_URI" | "POSTGRES_URI" | "PORT")
        {
            command.env_remove(name);
        }
    }
    let mut server = Server(
        command
            .env(
                "DECEPTICON_QUANTUM_MODEL_BASE_URL",
                format!("http://{mock_addr}/v1"),
            )
            .env("DECEPTICON_QUANTUM_MODEL_KEY_FILE", &key_file)
            .env("DECEPTICON_QUANTUM_PLANNING_ROOT", temp.path())
            .env("DECEPTICON_FORCED_MODEL", "test-only-model")
            .env("DECEPTICON_PLUGINS", "standard")
            .env("DECEPTICON_RECURSION_LIMIT", "25")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&stderr_file).expect("stderr file"))
            .spawn()
            .expect("start server"),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .expect("http client");
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !client
        .get(format!("{base}/ok"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        let exited = server.0.try_wait().expect("server status");
        assert!(
            exited.is_none() && Instant::now() < deadline,
            "server did not serve /ok ({exited:?}): {}",
            fs::read_to_string(&stderr_file).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let response = client
        .post(format!("{base}/runs/wait"))
        .json(&json!({
            "assistant_id": "decepticon",
            "input": {"messages": [{"role": "user", "content": "hello"}]}
        }))
        .send()
        .await
        .expect("run request");
    let status = response.status();
    let body = response.text().await.expect("run body");
    assert!(status.is_success(), "{body}");

    let notes = notes.lock().expect("notes").clone();
    let last = notes.last().expect("a step budget note");
    assert!(last.contains("HARD STOP REACHED"), "{notes:#?}");
    assert!(last.contains("of 25 steps"), "{notes:#?}");
    let stderr = fs::read_to_string(&stderr_file).expect("server stderr");
    assert!(!stderr.contains("recursion_limit seed"), "{stderr}");

    mock_server.abort();
}
