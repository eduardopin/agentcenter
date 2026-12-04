//! CLI integration tests for `agentcenter-cli slm`.

use agentcenter_core::fixture::TempDir;
use agentcenter_core::slm::DEFAULT_MODEL_BUDGET_BYTES;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;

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
