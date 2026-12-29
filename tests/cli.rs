//! Runs the real program against a local server that plays the provider.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

struct Server {
    url: String,
    /// The path, the headers in lower case, and the body of each request.
    requests: Arc<Mutex<Vec<(String, String, Value)>>>,
}

/// Answers the requests in order, each with a status and a body.
fn serve(replies: Vec<(u16, String)>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for (status, reply) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut path = String::new();
            reader.read_line(&mut path).unwrap();
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                headers += &line.to_lowercase();
            }
            let length = headers.lines().find_map(|l| l.strip_prefix("content-length:"));
            let mut body = vec![0; length.map_or(0, |l| l.trim().parse().unwrap())];
            reader.read_exact(&mut body).unwrap();
            let body = serde_json::from_slice(&body).unwrap_or_default();
            seen.lock().unwrap().push((path.split(' ').nth(1).unwrap().into(), headers, body));
            let kind = if reply.starts_with('{') { "application/json" } else { "text/event-stream" };
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    Server { url, requests }
}

struct Setup {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Setup {
    fn new(kind: &str, url: &str) -> Self {
        let setup = Self { home: tempfile::tempdir().unwrap(), work: tempfile::tempdir().unwrap() };
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        std::fs::write(
            setup.home.path().join("config.toml"),
            format!(
                "provider = 'mock'\nshell = '{shell}'\n[providers.mock]\nkind = '{kind}'\nbase_url = '{url}'\nmodel = 'm1'\napi_key_env = 'MOCK_KEY'\n"
            ),
        )
        .unwrap();
        setup
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_drone"));
        command.args(args).current_dir(self.work.path()).env("DRONE_HOME", self.home.path());
        command.env("MOCK_KEY", "secret-key").env("NO_PROXY", "127.0.0.1").env("no_proxy", "127.0.0.1");
        command.stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn work(&self) -> &Path {
        self.work.path()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn openai(delta: Value, finish: &str) -> (u16, String) {
    let first = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
    let last = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]});
    let usage = json!({"choices": [], "usage": {"prompt_tokens": 200_000, "completion_tokens": 3}});
    (200, format!(": ping\n\ndata: {first}\n\ndata: {last}\n\ndata: {usage}\n\ndata: [DONE]\n\n"))
}

fn openai_call(name: &str, args: Value) -> (u16, String) {
    openai(
        json!({"reasoning_content": "because", "tool_calls": [
            {"index": 0, "id": "c1", "type": "function", "function": {"name": name, "arguments": args.to_string()}}
        ]}),
        "tool_calls",
    )
}

fn anthropic(blocks: &[Value], stop: &str) -> (u16, String) {
    let mut events = vec![json!({"type": "message_start", "message": {
        "id": "msg", "type": "message", "role": "assistant", "model": "m1", "content": [], "stop_reason": null,
        "stop_sequence": null, "usage": {"input_tokens": 10, "output_tokens": 1}}})];
    for (index, block) in blocks.iter().enumerate() {
        let (start, deltas) = match block["type"].as_str().unwrap() {
            "text" => (
                json!({"type": "text", "text": ""}),
                vec![json!({"type": "text_delta", "text": block["text"]})],
            ),
            "thinking" => (
                json!({"type": "thinking", "thinking": "", "signature": ""}),
                vec![json!({"type": "signature_delta", "signature": block["signature"]})],
            ),
            _ => (
                json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                vec![json!({"type": "input_json_delta", "partial_json": block["input"].to_string()})],
            ),
        };
        events.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
        for delta in deltas {
            events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 5}}));
    events.push(json!({"type": "message_stop"}));
    let body = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect();
    (200, body)
}

#[test]
fn openai_edits_a_file_and_continues_later() {
    let server = serve(vec![
        openai_call("write_file", json!({"path": "hello.txt", "content": "hi\n"})),
        openai(json!({"content": "All done."}), "stop"),
        openai(json!({"content": "Still here."}), "stop"),
    ]);
    let setup = Setup::new("openai", &format!("{}/v1", server.url));
    // The mock reports 200000 tokens of context, so keep it from summarizing.
    let config = setup.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("auto_compact_tokens = 1000000\n{text}")).unwrap();

    let output = setup.run(&["-p", "--mode", "edit", "make a file"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "All done.\n");
    assert_eq!(std::fs::read_to_string(setup.work().join("hello.txt")).unwrap(), "hi\n");

    let output = setup.run(&["-p", "-c", "and now?"]);
    assert_eq!(stdout(&output), "Still here.\n", "{output:?}");
    let requests = server.requests.lock().unwrap();
    let (path, headers, first) = &requests[0];
    assert_eq!(path, "/v1/chat/completions");
    assert!(headers.contains("authorization: bearer secret-key"));
    assert_eq!(first["model"], "m1");
    let messages = requests[2].2["messages"].as_array().unwrap();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant", "user"]);
    assert_eq!(messages[2]["reasoning_content"], "because");
    assert_eq!(messages[3]["tool_call_id"], "c1");
}

#[test]
fn anthropic_runs_a_command() {
    let server = serve(vec![
        anthropic(
            &[
                json!({"type": "thinking", "signature": "sig"}),
                json!({"type": "tool_use", "id": "t1", "name": "run_command", "input": {"command": "echo marco"}}),
            ],
            "tool_use",
        ),
        anthropic(&[json!({"type": "text", "text": "polo"})], "end_turn"),
    ]);
    let setup = Setup::new("anthropic", &server.url);
    let output = setup.run(&["-p", "--mode", "full", "go"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(stdout(&output), "polo\n");
    let requests = server.requests.lock().unwrap();
    assert!(requests[0].0.starts_with("/v1/messages"));
    assert!(requests[0].1.contains("x-api-key: secret-key"), "{}", requests[0].1);
    let messages = requests[1].2["messages"].as_array().unwrap();
    assert_eq!(messages[1]["content"][0]["signature"], "sig");
    let result = &messages[2]["content"][0];
    assert_eq!((&result["type"], &result["tool_use_id"]), (&json!("tool_result"), &json!("t1")));
    assert!(result["content"].as_str().unwrap().contains("marco"));
}

#[test]
fn asks_before_changing_anything() {
    for mode in ["ask", "plan"] {
        let server = serve(vec![
            openai_call("write_file", json!({"path": "x", "content": "x"})),
            openai(json!({"content": "ok"}), "stop"),
        ]);
        let setup = Setup::new("openai", &server.url);
        std::fs::write(setup.home.path().join("config.toml"), {
            let text = std::fs::read_to_string(setup.home.path().join("config.toml")).unwrap();
            format!("auto_compact_tokens = 1000000\n{text}")
        })
        .unwrap();
        assert!(setup.run(&["-p", "--mode", mode, "go"]).status.success());
        assert!(!setup.work().join("x").exists());
        let requests = server.requests.lock().unwrap();
        let result = requests[1].2["messages"].as_array().unwrap().last().unwrap().clone();
        assert!(result["content"].as_str().unwrap().starts_with("ERROR: "), "{result}");
    }
}

#[test]
fn summarizes_a_long_conversation() {
    let server = serve(vec![
        openai_call("list_dir", json!({})),
        openai(json!({"content": "THE SUMMARY"}), "stop"),
        openai(json!({"content": "finished"}), "stop"),
    ]);
    let setup = Setup::new("openai", &server.url);
    let output = setup.run(&["-p", "go"]);
    assert_eq!(stdout(&output), "finished\n");
    let requests = server.requests.lock().unwrap();
    let messages = requests[2].2["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages[1]["content"].as_str().unwrap().contains("THE SUMMARY"));
}

#[test]
fn retries_when_busy_and_explains_errors() {
    let server = serve(vec![
        (503, "{}".into()),
        openai(json!({"content": "ok"}), "stop"),
        (401, json!({"error": {"message": "wrong key"}}).to_string()),
    ]);
    let setup = Setup::new("openai", &server.url);
    assert_eq!(stdout(&setup.run(&["-p", "go"])), "ok\n");
    let output = setup.run(&["-p", "go"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("wrong key"));
}

#[test]
fn login_use_models_logout() {
    let setup = Setup { home: tempfile::tempdir().unwrap(), work: tempfile::tempdir().unwrap() };
    let mut child = setup
        .command(&["login", "groq"])
        .env_remove("GROQ_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"gsk_123\n").unwrap();
    assert!(child.wait().unwrap().success());
    let keys = setup.home.path().join("keys.toml");
    assert!(std::fs::read_to_string(&keys).unwrap().contains("gsk_123"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&keys).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let output = setup.run(&["-p", "hi"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("no model chosen for groq"), "{output:?}");

    assert!(setup.run(&["use", "groq", "some-model"]).status.success());
    let config = std::fs::read_to_string(setup.home.path().join("config.toml")).unwrap();
    assert!(config.contains("some-model"));
    assert!(setup.run(&["logout", "groq"]).status.success());
    assert!(!std::fs::read_to_string(&keys).unwrap().contains("gsk_123"));

    let server = serve(vec![(200, json!({"data": [{"id": "m1"}, {"id": "m2"}]}).to_string())]);
    let setup = Setup::new("openai", &server.url);
    assert_eq!(stdout(&setup.run(&["models"])), "m1\nm2\n");
}

#[test]
fn reads_a_pipe_but_does_not_wait_for_a_silent_one() {
    let server = serve(vec![openai(json!({"content": "a"}), "stop"), openai(json!({"content": "b"}), "stop")]);
    let setup = Setup::new("openai", &server.url);
    let start = |args: &[&str]| {
        setup.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    };
    let mut child = start(&["-p", "review"]);
    child.stdin.take().unwrap().write_all(b"the diff").unwrap();
    assert_eq!(stdout(&child.wait_with_output().unwrap()), "a\n");

    let mut child = start(&["-p", "hello"]);
    let _open = child.stdin.take();
    assert_eq!(stdout(&child.wait_with_output().unwrap()), "b\n");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests[0].2["messages"][1]["content"], "review\n\nthe diff");
    assert_eq!(requests[1].2["messages"][1]["content"], "hello");
}
