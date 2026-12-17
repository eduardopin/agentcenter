//! CLI integration tests for `agentcenter-cli slm`.

use agentcenter_core::fixture::TempDir;
use agentcenter_core::slm::DEFAULT_MODEL_BUDGET_BYTES;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_agentcenter-cli");

fn run_cli(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_remove("AGENTCENTER_LLM")
        .output()
        .unwrap()
}

fn write_fake_server(dir: &Path) -> PathBuf {
    let script = dir.join("fake-llama.py");
    let body = r#"#!/usr/bin/env python3
import http.server
import signal
import sys

port = 0
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg == "--port" and i + 1 < len(args):
        port = int(args[i + 1])

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass
    def do_GET(self):
        payload = b'{"status":"ok"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

httpd = http.server.HTTPServer(("127.0.0.1", port), Handler)
signal.signal(signal.SIGTERM, lambda s, f: sys.exit(0))
httpd.serve_forever()
"#;
    fs::write(&script, body).unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[test]
fn slm_probe_reports_ready_and_refuses_non_loopback() {
    let refused = run_cli(&["slm", "probe", "--llm", "http://10.0.0.1:8080"]);
    assert_eq!(refused.status.code(), Some(2));
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(err.contains("loopback"), "{err}");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 512];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"status\":\"ok\"}",
            );
        }
    });

    let url = format!("http://127.0.0.1:{port}");
    let ok = run_cli(&["slm", "probe", "--llm", &url, "--json"]);
    srv.join().unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(doc["status"], "ready");
}

#[test]
fn slm_serve_refuses_oversized_gguf_with_exit_2_and_size() {
    let dir = TempDir::new("ac-cli-slm-budget").unwrap();
    let script = write_fake_server(dir.path());
    let model = dir.path().join("too-big.gguf");
    let size = DEFAULT_MODEL_BUDGET_BYTES + 1024;
    File::create(&model).unwrap().set_len(size).unwrap();

    let out = run_cli(&[
        "slm",
        "serve",
        "--server",
        script.to_str().unwrap(),
        "--model",
        model.to_str().unwrap(),
        "--check-only",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&size.to_string()) || err.contains("1300"),
        "{err}"
    );
}

#[test]
fn slm_serve_check_only_starts_probes_and_stops_cleanly() {
    let dir = TempDir::new("ac-cli-slm-serve").unwrap();
    let script = write_fake_server(dir.path());
    let model = dir.path().join("small.gguf");
    fs::write(&model, b"GGUF").unwrap();

    let out = run_cli(&[
        "slm",
        "serve",
        "--server",
        script.to_str().unwrap(),
        "--model",
        model.to_str().unwrap(),
        "--check-only",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ready"), "{stdout}");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf()
}

fn run_cli_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .env_remove("AGENTCENTER_LLM")
        .output()
        .unwrap()
}

fn write_eval_fixture(dir: &Path) -> HashMap<String, String> {
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::create_dir_all(dir.join("eval")).unwrap();
    fs::write(dir.join("eval/state.gbnf"), "root ::= \"x\"\n").unwrap();
    fs::write(dir.join("eval/router.gbnf"), "root ::= \"x\"\n").unwrap();
    fs::write(dir.join("eval/state.system.txt"), "state system\n").unwrap();
    fs::write(dir.join("eval/router.system.txt"), "router system\n").unwrap();
    let mut answers = HashMap::new();
    let mut state = String::new();
    for index in 1..=4 {
        let input = format!("state input {index}");
        let expected = serde_json::json!({"state": "working"});
        let row = serde_json::json!({"input": input.clone(), "expected": expected});
        state.push_str(&row.to_string());
        state.push('\n');
        answers.insert(input, expected.to_string());
    }
    fs::write(dir.join("data/heldout_state.jsonl"), state).unwrap();
    let mut router = String::new();
    for index in 1..=5 {
        let input = format!("router input {index}");
        let expected = serde_json::json!({"action": "compact", "target": "alpha"});
        let row = serde_json::json!({"input": input.clone(), "expected": expected});
        router.push_str(&row.to_string());
        router.push('\n');
        answers.insert(input, expected.to_string());
    }
    fs::write(dir.join("data/heldout_router.jsonl"), router).unwrap();
    answers
}

fn read_http_body(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let length = head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                if key.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })?;
            if buf.len() >= head_end + 4 + length {
                return Some(buf[head_end + 4..head_end + 4 + length].to_vec());
            }
        }
        if buf.len() > 8 * 1024 * 1024 {
            return None;
        }
    }
}

fn request_input(body: &[u8]) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_slice(body).ok()?;
    doc["messages"]
        .as_array()?
        .last()
        .and_then(|message| message["content"].as_str())
        .map(str::to_owned)
}

struct FakeLlm {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for FakeLlm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn start_fake_llm(answers: HashMap<String, String>, fallback: &str) -> FakeLlm {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let fallback = fallback.to_string();
    let handle = thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let body = read_http_body(&mut stream);
                    let answer = body
                        .as_deref()
                        .and_then(request_input)
                        .and_then(|input| answers.get(&input).cloned())
                        .unwrap_or_else(|| fallback.clone());
                    let payload =
                        serde_json::json!({"choices": [{"message": {"content": answer}}]})
                            .to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    FakeLlm {
        url: format!("http://127.0.0.1:{port}"),
        stop,
        handle: Some(handle),
    }
}

#[test]
fn slm_eval_stub_reports_full_accuracy_and_gate_pass() {
    let out = run_cli_in(
        &repo_root(),
        &["slm", "eval", "--stub", "--data-dir", "tools/slm"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("state 100.0%"), "{stdout}");
    assert!(stdout.contains("router 100.0%"), "{stdout}");
    assert!(stdout.contains("peak RSS 0 MB"), "{stdout}");
    assert!(stdout.contains("gate: pass"), "{stdout}");
}

#[test]
fn slm_eval_stub_json_matches_schema() {
    let out = run_cli_in(
        &repo_root(),
        &["slm", "eval", "--stub", "--data-dir", "tools/slm", "--json"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["state"]["accuracy"], 100.0);
    assert_eq!(doc["state"]["passed"], doc["state"]["total"]);
    assert_eq!(doc["router"]["accuracy"], 100.0);
    assert_eq!(doc["router"]["passed"], doc["router"]["total"]);
    assert!(doc["state"]["p50_s"].is_number());
    assert!(doc["router"]["p95_s"].is_number());
    assert_eq!(doc["peak_rss_mb"], 0);
    assert_eq!(doc["gate"], "pass");
}

#[test]
fn slm_eval_stub_output_is_deterministic() {
    let args = ["slm", "eval", "--stub", "--data-dir", "tools/slm", "--json"];
    let first = run_cli_in(&repo_root(), &args);
    let second = run_cli_in(&repo_root(), &args);
    assert_eq!(first.status.code(), second.status.code());
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn slm_eval_llm_passes_gate_on_correct_answers() {
    let dir = TempDir::new("ac-cli-slm-eval-pass").unwrap();
    let answers = write_eval_fixture(dir.path());
    let fake = start_fake_llm(answers, "{}");
    let out = run_cli(&[
        "slm",
        "eval",
        "--llm",
        &fake.url,
        "--data-dir",
        dir.path().to_str().unwrap(),
        "--timeout-ms",
        "5000",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("state 100.0%"), "{stdout}");
    assert!(stdout.contains("router 100.0%"), "{stdout}");
    assert!(stdout.contains("gate: pass"), "{stdout}");
}

#[test]
fn slm_eval_llm_fails_gate_on_wrong_answers() {
    let dir = TempDir::new("ac-cli-slm-eval-fail").unwrap();
    write_eval_fixture(dir.path());
    let fake = start_fake_llm(
        HashMap::new(),
        "{\"state\": \"idle\", \"action\": \"none\", \"target\": \"none\"}",
    );
    let out = run_cli(&[
        "slm",
        "eval",
        "--llm",
        &fake.url,
        "--data-dir",
        dir.path().to_str().unwrap(),
        "--timeout-ms",
        "5000",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("gate: fail"), "{stdout}");
    assert!(stdout.contains("state 0.0%"), "{stdout}");
    assert!(stdout.contains("router 0.0%"), "{stdout}");
}

#[test]
fn slm_eval_llm_fails_gate_on_exact_boundary_accuracies() {
    let dir = TempDir::new("ac-cli-slm-eval-boundary").unwrap();
    write_eval_fixture(dir.path());
    let mut answers = HashMap::new();
    for index in 1..=3 {
        answers.insert(
            format!("state input {index}"),
            serde_json::json!({"state": "working"}).to_string(),
        );
    }
    for index in 1..=4 {
        answers.insert(
            format!("router input {index}"),
            serde_json::json!({"action": "compact", "target": "alpha"}).to_string(),
        );
    }
    let fake = start_fake_llm(answers, "{}");
    let out = run_cli(&[
        "slm",
        "eval",
        "--llm",
        &fake.url,
        "--data-dir",
        dir.path().to_str().unwrap(),
        "--timeout-ms",
        "5000",
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("state 75.0%"), "{stdout}");
    assert!(stdout.contains("router 80.0%"), "{stdout}");
    assert!(stdout.contains("gate: fail"), "{stdout}");
}

#[test]
fn slm_eval_llm_transport_failure_exits_2_not_gate_fail() {
    let dir = TempDir::new("ac-cli-slm-eval-transport").unwrap();
    write_eval_fixture(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf);
        }
    });
    let url = format!("http://{addr}");
    let out = run_cli(&[
        "slm",
        "eval",
        "--llm",
        &url,
        "--data-dir",
        dir.path().to_str().unwrap(),
        "--timeout-ms",
        "5000",
    ]);
    handle.join().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("request failed on row 0"), "{err}");
    assert!(!err.contains("gate failed"), "{err}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("gate: fail"), "{stdout}");
}

#[test]
fn slm_eval_llm_refuses_non_loopback_with_exit_2() {
    let out = run_cli(&[
        "slm",
        "eval",
        "--llm",
        "http://example.com:8080",
        "--data-dir",
        "tools/slm",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("loopback"), "{err}");
}

#[test]
fn slm_eval_rejects_conflicting_sources_with_exit_2() {
    let out = run_cli(&["slm", "eval", "--stub", "--llm", "http://127.0.0.1:8080"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot be combined"), "{err}");
}
