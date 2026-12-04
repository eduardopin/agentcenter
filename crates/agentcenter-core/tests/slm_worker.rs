//! Integration tests for SLM Probe, Server lifecycle, budget enforcement and Worker off-tick execution.

use agentcenter_core::fixture::{TempDir, synthetic};
use agentcenter_core::slm::{
    DEFAULT_MODEL_BUDGET_BYTES, Endpoint, Guard, Job, Message, ProbeStatus, Server, ServerConfig,
    ServerError, Source, Worker, probe,
};
use agentcenter_core::{Registry, Sampler};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn wait_proc_gone(pid: u32, timeout: Duration) -> bool {
    let path = PathBuf::from(format!("/proc/{pid}"));
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    !path.exists()
}

fn write_fake_server_script(dir: &Path) -> PathBuf {
    let script = dir.join("fake-llama-server.py");
    let body = r#"#!/usr/bin/env python3
import http.server
import json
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
        if self.path == "/health":
            payload = b'{"status":"ok"}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        self.send_response(404)
        self.end_headers()
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length:
            self.rfile.read(length)
        payload = json.dumps({
            "choices": [{"message": {"role": "assistant", "content": "ok"}}]
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

httpd = http.server.HTTPServer(("127.0.0.1", port), Handler)

def stop(signum, frame):
    sys.exit(0)

signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
httpd.serve_forever()
"#;
    fs::write(&script, body).unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

fn spawn_health_server(
    status_line: &'static str,
    body: &'static str,
) -> (Endpoint, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let reply = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (
        Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
        handle,
    )
}

fn spawn_slow_chat_server(count: usize, delay: Duration) -> (Endpoint, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#;
    let handle = thread::spawn(move || {
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            thread::sleep(delay);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (
        Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
        handle,
    )
}

fn simple_job(timeout: Duration) -> Job {
    Job::new(
        vec![Message {
            role: "user".into(),
            content: "ping".into(),
        }],
        timeout,
    )
}

#[test]
fn probe_dead_port_returns_unavailable_under_500ms() {
    let port = free_loopback_port();
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let start = Instant::now();
    let status = probe(&endpoint, Duration::from_millis(450));
    let elapsed = start.elapsed();
    assert!(
        matches!(status, ProbeStatus::Unavailable { .. }),
        "expected Unavailable, got {status:?}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "probe took {elapsed:?}, expected < 500ms"
    );
}

#[test]
fn probe_fake_healthy_and_loading_servers() {
    let (ready_ep, ready_srv) = spawn_health_server("HTTP/1.1 200 OK", r#"{"status":"ok"}"#);
    assert_eq!(
        probe(&ready_ep, Duration::from_millis(500)),
        ProbeStatus::Ready
    );
    ready_srv.join().unwrap();

    let (loading_ep, loading_srv) = spawn_health_server(
        "HTTP/1.1 503 Service Unavailable",
        r#"{"status":"loading model"}"#,
    );
    assert_eq!(
        probe(&loading_ep, Duration::from_millis(500)),
        ProbeStatus::Loading
    );
    loading_srv.join().unwrap();
}

#[test]
fn three_slow_jobs_do_not_stall_the_sampler_tick() {
    let (endpoint, server_handle) = spawn_slow_chat_server(3, Duration::from_secs(2));
    let worker = Worker::for_endpoint(endpoint);

    let procs = if cfg!(debug_assertions) { 60 } else { 500 };
    let dir = TempDir::new("ac-slm-tick").unwrap();
    let a = synthetic(dir.path().join("proc-a"), procs, 1, true)
        .unwrap()
        .proc_root();
    let b = synthetic(dir.path().join("proc-b"), procs, 2, true)
        .unwrap()
        .proc_root();
    let mut sampler = Sampler::new(Registry::default());
    let _ = sampler.tick(&a).unwrap();

    let submit_start = Instant::now();
    let handles: Vec<_> = (0..3)
        .map(|_| {
            worker.submit(
                simple_job(Duration::from_secs(10)),
                Guard::labels(&["ok"]),
                "fallback".into(),
            )
        })
        .collect();
    assert!(
        submit_start.elapsed() < Duration::from_millis(50),
        "submit must not block"
    );

    let mut tick_durations = Vec::with_capacity(11);
    for i in 0..11 {
        let root = if i % 2 == 0 { &b } else { &a };
        let t0 = Instant::now();
        let _snap = sampler.tick(root).unwrap();
        tick_durations.push(t0.elapsed());
    }
    tick_durations.sort();
    let median = tick_durations[tick_durations.len() / 2];
    let budget = Duration::from_micros(6_500);
    assert!(
        median < budget,
        "median sampler tick {median:?} exceeded 5ms * 1.3 budget ({budget:?})"
    );
    assert!(
        handles.iter().all(|h| h.try_recv().is_none()),
        "slow jobs should still be running off the tick"
    );

    for handle in handles {
        let outcome = handle.recv();
        assert_eq!(outcome.source, Source::Model);
        assert_eq!(outcome.text, "ok");
    }
    assert!(
        submit_start.elapsed() >= Duration::from_secs(5),
        "3 sequential 2s jobs should run off-tick in the background"
    );
    server_handle.join().unwrap();
}

#[test]
fn stop_removes_child_server_within_2s_and_panic_leaves_no_orphan() {
    let dir = TempDir::new("ac-slm-server").unwrap();
    let script = write_fake_server_script(dir.path());
    let model = dir.path().join("tiny.gguf");
    fs::write(&model, b"GGUF").unwrap();

    let cfg = ServerConfig::new(script.clone(), model.clone());
    let server = Server::spawn(&cfg).unwrap();
    let pid = server.pid();
    assert!(PathBuf::from(format!("/proc/{pid}")).exists());
    assert_eq!(
        probe(server.endpoint(), Duration::from_millis(450)),
        ProbeStatus::Ready
    );

    let mut worker = Worker::managing_server(server);
    let outcome = worker
        .submit(
            simple_job(Duration::from_secs(5)),
            Guard::labels(&["ok"]),
            "fallback".into(),
        )
        .recv();
    assert_eq!(outcome.source, Source::Model);
    assert_eq!(outcome.text, "ok");

    let stop_start = Instant::now();
    worker.stop();
    assert!(
        wait_proc_gone(pid, Duration::from_secs(2)),
        "child pid {pid} remained in /proc after stop"
    );
    assert!(stop_start.elapsed() < Duration::from_secs(2));

    let leaked_pid = Arc::new(Mutex::new(None));
    let leaked_pid_clone = Arc::clone(&leaked_pid);
    let panic_result = std::panic::catch_unwind(move || {
        let cfg2 = ServerConfig::new(script, model);
        let server2 = Server::spawn(&cfg2).unwrap();
        *leaked_pid_clone.lock().unwrap() = Some(server2.pid());
        let _worker2 = Worker::managing_server(server2);
        panic!("simulated caller crash");
    });
    assert!(panic_result.is_err());
    let pid2 = leaked_pid.lock().unwrap().unwrap();
    assert!(
        wait_proc_gone(pid2, Duration::from_secs(2)),
        "orphan child pid {pid2} remained in /proc after panic"
    );
}

#[test]
fn server_refuses_gguf_larger_than_budget_with_size_in_message() {
    let dir = TempDir::new("ac-slm-budget").unwrap();
    let script = write_fake_server_script(dir.path());
    let big_model = dir.path().join("oversized.gguf");
    let over_budget = DEFAULT_MODEL_BUDGET_BYTES + 1;
    let file = File::create(&big_model).unwrap();
    file.set_len(over_budget).unwrap();

    let cfg = ServerConfig::new(script, big_model);
    let err = Server::spawn(&cfg).unwrap_err();
    match &err {
        ServerError::ModelTooLarge {
            size_bytes,
            budget_bytes,
            ..
        } => {
            assert_eq!(*size_bytes, over_budget);
            assert_eq!(*budget_bytes, DEFAULT_MODEL_BUDGET_BYTES);
        }
        other => panic!("expected ModelTooLarge, got {other:?}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains(&over_budget.to_string()) || msg.contains("1300"),
        "error message missing size: {msg}"
    );
}

#[test]
fn lazy_server_starts_only_on_first_submit_and_cleans_up_on_stop() {
    let dir = TempDir::new("ac-slm-lazy").unwrap();
    let script = write_fake_server_script(dir.path());
    let model = dir.path().join("tiny.gguf");
    fs::write(&model, b"GGUF").unwrap();

    let cfg = ServerConfig::new(script, model);
    let mut worker = Worker::for_server(cfg);
    assert_eq!(worker.active_threads(), 0);
    assert_eq!(worker.server_pid(), None);

    let outcome = worker
        .submit(
            simple_job(Duration::from_secs(5)),
            Guard::labels(&["ok"]),
            "fallback".into(),
        )
        .recv();
    assert_eq!(outcome.source, Source::Model);
    assert_eq!(outcome.text, "ok");

    let pid = worker.server_pid().expect("lazy server must be running");
    assert!(PathBuf::from(format!("/proc/{pid}")).exists());

    worker.stop();
    assert!(
        wait_proc_gone(pid, Duration::from_secs(2)),
        "lazy server pid {pid} remained in /proc after stop"
    );
    assert_eq!(worker.server_pid(), None);
}

#[test]
fn stop_aborts_inflight_lazy_server_spawn_within_2s() {
    let dir = TempDir::new("ac-slm-lazy-cancel").unwrap();
    let script = dir.path().join("hanging-server.py");
    fs::write(
        &script,
        "#!/usr/bin/env python3\nimport time\ntime.sleep(60)\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    let model = dir.path().join("tiny.gguf");
    fs::write(&model, b"GGUF").unwrap();

    let mut cfg = ServerConfig::new(script, model);
    cfg.ready_timeout = Duration::from_secs(30);
    let mut worker = Worker::for_server(cfg);
    let handle = worker.submit(
        simple_job(Duration::from_secs(5)),
        Guard::labels(&["ok"]),
        "fallback".into(),
    );
    thread::sleep(Duration::from_millis(150));

    let t0 = Instant::now();
    worker.stop();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "stop during lazy spawn took {elapsed:?}, expected < 2s"
    );
    let outcome = handle.recv();
    assert_eq!(outcome.source, Source::Rules);
}
