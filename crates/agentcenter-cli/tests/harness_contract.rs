//! CLI integration tests for the versioned harness contract: `training` and `harness`.

use agentcenter_core::fixture::TempDir;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_agentcenter-cli");

const ADVISORY_TEXT: &str = "gradient norm 25.0000 at step 20 exceeds the 10.0 threshold. \
eval loss 3.0000 is 3.00 times the training loss 1.0000.";

fn run_cli(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_remove("AGENTCENTER_LLM")
        .output()
        .unwrap()
}

fn wait_status(child: &mut std::process::Child, limit: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {limit:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn write_unhealthy_run(dir: &Path) {
    let adapter =
        r#"{"r":16,"lora_alpha":32.0,"target_modules":["q_proj","v_proj"],"peft_type":"LORA"}"#;
    let trainer = r#"{"global_step":20,"max_steps":100,"epoch":1.0,"log_history":[{"step":19,"loss":1.0,"grad_norm":0.5},{"step":20,"loss":1.0,"eval_loss":3.0,"grad_norm":25.0}]}"#;
    fs::write(dir.join("adapter_config.json"), adapter).unwrap();
    fs::write(dir.join("trainer_state.json"), trainer).unwrap();
}

fn write_healthy_run(dir: &Path) {
    let trainer = r#"{"global_step":5,"max_steps":100,"log_history":[{"step":5,"loss":1.2,"grad_norm":0.4}]}"#;
    fs::write(dir.join("trainer_state.json"), trainer).unwrap();
}

struct MockModel {
    url: String,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for MockModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn mock_model() -> MockModel {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let counter = hits.clone();
    let flag = stop.clone();
    let handle = thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let body = json!({
                        "choices": [{ "message": { "content": ADVISORY_TEXT } }]
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    MockModel {
        url,
        hits,
        stop,
        handle: Some(handle),
    }
}

fn parse_single_doc(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not one JSON document ({error}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn codes_of(entries: &Value) -> Vec<String> {
    entries[0]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| finding["code"].as_str().unwrap().to_string())
        .collect()
}

fn codes(doc: &Value) -> Vec<String> {
    codes_of(&doc["runs"])
}

#[test]
fn training_json_carries_schema_adapter_and_deterministic_findings() {
    let dir = TempDir::new("ac-harness-training").unwrap();
    write_unhealthy_run(dir.path());
    let out = run_cli(&[
        "training",
        "--run-dir",
        dir.path().to_str().unwrap(),
        "--no-gpu",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = parse_single_doc(&out);
    assert_eq!(doc["schema_version"], json!(1));
    assert!(doc["generated_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(doc["gpus"], json!([]));
    let lora = &doc["runs"][0]["run"]["lora"];
    assert_eq!(lora["r"], json!(16));
    assert_eq!(lora["lora_alpha"], json!(32.0));
    assert!(
        lora["target_modules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|module| module == "q_proj")
    );
    let found = codes(&doc);
    assert!(
        found.contains(&"grad_norm_explosion".to_string()),
        "{found:?}"
    );
    assert!(
        found.contains(&"overfitting_divergence".to_string()),
        "{found:?}"
    );
    assert!(doc["runs"][0].get("advisory").is_none());
}

#[test]
fn training_refuses_a_non_loopback_model_with_exit_2() {
    let out = run_cli(&[
        "training",
        "--llm",
        "https://example.com",
        "--no-gpu",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("loopback"), "{err}");
}

#[test]
fn training_attaches_a_guarded_advisory_only_when_findings_exist() {
    let model = mock_model();
    let dir = TempDir::new("ac-harness-advisory").unwrap();
    write_unhealthy_run(dir.path());
    let out = run_cli(&[
        "training",
        "--run-dir",
        dir.path().to_str().unwrap(),
        "--no-gpu",
        "--llm",
        &model.url,
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = parse_single_doc(&out);
    assert_eq!(doc["runs"][0]["advisory"]["source"], json!("model"));
    assert_eq!(doc["runs"][0]["advisory"]["text"], json!(ADVISORY_TEXT));
    assert_eq!(model.hits.load(Ordering::SeqCst), 1);

    let healthy = TempDir::new("ac-harness-healthy").unwrap();
    write_healthy_run(healthy.path());
    let out = run_cli(&[
        "training",
        "--run-dir",
        healthy.path().to_str().unwrap(),
        "--no-gpu",
        "--llm",
        &model.url,
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = parse_single_doc(&out);
    assert_eq!(doc["runs"][0]["findings"], json!([]));
    assert_eq!(doc["runs"][0]["advisory"]["source"], json!("rules"));
    assert_eq!(model.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn harness_once_emits_one_versioned_snapshot_frame() {
    let dir = TempDir::new("ac-harness-once").unwrap();
    write_unhealthy_run(dir.path());
    let out = run_cli(&[
        "harness",
        "--once",
        "--no-gpu",
        "--run-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.matches('\n').count(), 1, "{text}");
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["schema_version"], json!(1));
    assert_eq!(doc["event"], json!("snapshot"));
    assert!(doc["timestamp_ms"].as_u64().unwrap() > 0);
    assert!(doc["sessions"].is_object());
    assert_eq!(doc["gpus"], json!([]));
    assert_eq!(doc["training"][0]["run"]["lora"]["r"], json!(16));
    let found = codes_of(&doc["training"]);
    assert!(
        found.contains(&"grad_norm_explosion".to_string()),
        "{found:?}"
    );
}

#[test]
fn harness_stream_emits_compact_ndjson_frames() {
    let dir = TempDir::new("ac-harness-stream").unwrap();
    write_unhealthy_run(dir.path());
    let out = run_cli(&[
        "harness",
        "--stream",
        "--interval-ms",
        "100",
        "--max-frames",
        "3",
        "--no-gpu",
        "--run-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    for line in lines {
        let frame: Value = serde_json::from_str(line).unwrap();
        assert_eq!(frame["schema_version"], json!(1));
        assert_eq!(frame["event"], json!("snapshot"));
        assert!(frame["timestamp_ms"].as_u64().unwrap() > 0);
    }
}

#[test]
fn harness_stream_exits_zero_when_stdout_pipe_closes() {
    let mut child = Command::new(BIN)
        .args(["harness", "--stream", "--interval-ms", "100", "--no-gpu"])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(frame["event"], json!("snapshot"));
    }
    let status = wait_status(&mut child, Duration::from_secs(5));
    assert!(status.success(), "stream exited with {status}");
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(metadata) = fs::symlink_metadata(path)
            && metadata.file_type().is_socket()
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("socket {} never appeared", path.display());
}

fn query(path: &Path, line: &str) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response).unwrap();
    serde_json::from_str(&response).unwrap_or_else(|error| {
        panic!("bad reply ({error}): {response}");
    })
}

#[test]
fn harness_socket_answers_queries_with_mode_0600_and_cleans_up() {
    let dir = TempDir::new("ac-harness-socket").unwrap();
    write_unhealthy_run(dir.path());
    let socket = dir.path().join("harness.sock");
    let mut child = Command::new(BIN)
        .args([
            "harness",
            "--socket",
            socket.to_str().unwrap(),
            "--max-requests",
            "4",
            "--no-gpu",
            "--run-dir",
            dir.path().to_str().unwrap(),
        ])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);
    let mode = fs::symlink_metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "mode {mode:o}");

    let pong = query(&socket, r#"{"cmd":"ping"}"#);
    assert_eq!(pong["schema_version"], json!(1));
    assert_eq!(pong["ok"], json!(true));
    assert_eq!(pong["event"], json!("pong"));

    let snapshot = query(&socket, r#"{"cmd":"snapshot"}"#);
    assert_eq!(snapshot["schema_version"], json!(1));
    assert_eq!(snapshot["ok"], json!(true));
    assert_eq!(snapshot["event"], json!("snapshot"));
    assert_eq!(snapshot["training"][0]["run"]["lora"]["r"], json!(16));

    let training = query(&socket, r#"{"cmd":"training"}"#);
    assert_eq!(training["schema_version"], json!(1));
    assert_eq!(training["ok"], json!(true));
    assert_eq!(training["event"], json!("training"));
    assert_eq!(training["gpus"], json!([]));
    let found = codes(&training);
    assert!(
        found.contains(&"grad_norm_explosion".to_string()),
        "{found:?}"
    );

    let invalid = query(&socket, "not json");
    assert_eq!(invalid["schema_version"], json!(1));
    assert_eq!(invalid["ok"], json!(false));
    assert!(invalid["error"].as_str().unwrap().contains("invalid JSON"));

    let status = child.wait().unwrap();
    assert!(status.success(), "socket server exited with {status}");
    assert!(
        fs::symlink_metadata(&socket).is_err(),
        "socket {} was not removed",
        socket.display()
    );
}

fn spawn_socket_attempt(path: &Path) -> Output {
    run_cli(&[
        "harness",
        "--socket",
        path.to_str().unwrap(),
        "--max-requests",
        "1",
        "--no-gpu",
    ])
}

#[test]
fn harness_socket_refuses_a_regular_file_and_keeps_it() {
    let dir = TempDir::new("ac-harness-socket-file").unwrap();
    let regular = dir.path().join("regular");
    fs::write(&regular, b"keep me").unwrap();
    let out = spawn_socket_attempt(&regular);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not a Unix socket"), "{err}");
    assert_eq!(fs::read(&regular).unwrap(), b"keep me");
}

#[test]
fn harness_socket_refuses_a_symlink_and_keeps_both_entries() {
    let dir = TempDir::new("ac-harness-socket-link").unwrap();
    let target = dir.path().join("target");
    fs::write(&target, b"keep me").unwrap();
    let link = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let out = spawn_socket_attempt(&link);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("symlink"), "{err}");
    assert_eq!(fs::read(&target).unwrap(), b"keep me");
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn harness_socket_survives_a_client_that_resets_without_reading() {
    let dir = TempDir::new("ac-harness-socket-reset").unwrap();
    let socket = dir.path().join("harness.sock");
    let mut child = Command::new(BIN)
        .args([
            "harness",
            "--socket",
            socket.to_str().unwrap(),
            "--max-requests",
            "2",
            "--no-gpu",
        ])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);
    {
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.write_all(b"{\"cmd\":\"ping\"}\n").unwrap();
        stream.flush().unwrap();
    }
    let pong = query(&socket, r#"{"cmd":"ping"}"#);
    assert_eq!(pong["schema_version"], json!(1));
    assert_eq!(pong["ok"], json!(true));
    assert_eq!(pong["event"], json!("pong"));
    let status = wait_status(&mut child, Duration::from_secs(5));
    assert!(status.success(), "socket server exited with {status}");
}

#[test]
fn harness_socket_refuses_a_live_socket_and_keeps_it_reachable() {
    let dir = TempDir::new("ac-harness-socket-live").unwrap();
    let socket = dir.path().join("harness.sock");
    let mut first = Command::new(BIN)
        .args(["harness", "--socket", socket.to_str().unwrap(), "--no-gpu"])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);
    let second = spawn_socket_attempt(&socket);
    assert_eq!(second.status.code(), Some(2));
    let err = String::from_utf8_lossy(&second.stderr);
    assert!(err.contains("already listening"), "{err}");
    let pong = query(&socket, r#"{"cmd":"ping"}"#);
    assert_eq!(pong["event"], json!("pong"));
    let _ = first.kill();
    let _ = first.wait();
}

#[test]
fn harness_socket_drops_a_dripping_peer_so_the_next_client_is_served() {
    let dir = TempDir::new("ac-harness-socket-drip").unwrap();
    let socket = dir.path().join("harness.sock");
    let mut child = Command::new(BIN)
        .args([
            "harness",
            "--socket",
            socket.to_str().unwrap(),
            "--max-requests",
            "1",
            "--no-gpu",
        ])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);
    let drip = UnixStream::connect(&socket).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let handle = thread::spawn(move || {
        let mut stream = drip;
        while !flag.load(Ordering::SeqCst) {
            if stream.write_all(b"{").is_err() {
                break;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(100));
        }
    });
    thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let pong = query(&socket, r#"{"cmd":"ping"}"#);
    let elapsed = started.elapsed();
    assert_eq!(pong["ok"], json!(true));
    assert_eq!(pong["event"], json!("pong"));
    assert!(
        elapsed < Duration::from_secs(5),
        "second client waited {elapsed:?} behind the dripping peer"
    );
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
    let status = wait_status(&mut child, Duration::from_secs(5));
    assert!(status.success(), "socket server exited with {status}");
}

fn padded_ping(total: usize) -> String {
    let prefix = r#"{"cmd":"ping""#;
    let spaces = total - prefix.len() - 1;
    format!("{prefix}{}{}", " ".repeat(spaces), "}")
}

#[test]
fn harness_socket_accepts_a_4096_byte_line_and_rejects_4097() {
    let dir = TempDir::new("ac-harness-socket-boundary").unwrap();
    let socket = dir.path().join("harness.sock");
    let mut child = Command::new(BIN)
        .args([
            "harness",
            "--socket",
            socket.to_str().unwrap(),
            "--max-requests",
            "2",
            "--no-gpu",
        ])
        .env_remove("AGENTCENTER_LLM")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);
    let accepted = query(&socket, &padded_ping(4096));
    assert_eq!(accepted["schema_version"], json!(1));
    assert_eq!(accepted["ok"], json!(true));
    assert_eq!(accepted["event"], json!("pong"));
    let rejected = query(&socket, &padded_ping(4097));
    assert_eq!(rejected["schema_version"], json!(1));
    assert_eq!(rejected["ok"], json!(false));
    let error = rejected["error"].as_str().unwrap();
    assert!(error.contains("exceeds 4096 bytes"), "{error}");
    let status = wait_status(&mut child, Duration::from_secs(5));
    assert!(status.success(), "socket server exited with {status}");
}

#[test]
fn harness_requires_exactly_one_mode() {
    let out = run_cli(&["harness", "--no-gpu"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("exactly one"), "{err}");
}
