//! Pane-state classifier: opt-in, loopback-only, rules fallback and the content canary.
//!
//! The connection counter is process-wide, so every test in this binary takes one lock and reads
//! the counter before and after the call only while holding it.

use agentcenter_core::slm::{
    PaneState, PaneStateConfig, PaneStateError, STATE_GBNF, STATE_SYSTEM_PROMPT, Source,
    classify_pane_state, connection_attempts,
};
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const CANARY: &str = "AGENTCENTER-CANARY-7f3a9c";

static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(h) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..h]).to_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse::<usize>().unwrap())
                .unwrap_or(0);
            if buf.len() >= h + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn serve(status_line: &'static str, body: String) -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let reply = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes());
        request
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

fn completion(content: &str) -> String {
    json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string()
}

fn enabled(endpoint: String) -> PaneStateConfig {
    PaneStateConfig {
        enabled: true,
        endpoint: Some(endpoint),
        ..PaneStateConfig::default()
    }
}

fn assert_no_canary(decision: &agentcenter_core::slm::PaneStateDecision) {
    let json = serde_json::to_string(decision).unwrap();
    let debug = format!("{decision:?}");
    assert!(!json.contains(CANARY), "{json}");
    assert!(!debug.contains(CANARY), "{debug}");
    if let Some(reason) = &decision.refused {
        assert!(!reason.contains(CANARY), "{reason}");
    }
}

#[test]
fn fresh_install_disabled_reads_zero_panes_and_opens_zero_sockets() {
    let _gate = gate();
    let config = PaneStateConfig::default();
    assert!(!config.enabled, "off on a fresh install");
    assert_eq!(config.max_lines, 30);
    assert_eq!(config.max_bytes, 4096);
    let missing: PaneStateConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(missing, config, "missing fields keep the defaults");

    let reads = AtomicUsize::new(0);
    let before = connection_attempts();
    let decision = classify_pane_state(&config, PaneState::Idle, || {
        reads.fetch_add(1, Ordering::SeqCst);
        CANARY.to_string()
    })
    .expect("disabled never errors");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "pane never read");
    assert_eq!(connection_attempts(), before, "no socket was opened");
    assert_eq!(decision.state, PaneState::Idle);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refused, None);
}

#[test]
fn non_loopback_endpoint_is_refused_before_reading_pane() {
    let _gate = gate();
    let reads = AtomicUsize::new(0);
    let before = connection_attempts();
    for configured in [
        "http://192.168.1.50:8080",
        "https://api.example.com",
        "not a url",
        "",
        "http://127.0.0.1",
        "http://127.0.0.1.evil.com:80",
        "http://localhost:8080/v2",
    ] {
        let decision = classify_pane_state(&enabled(configured.into()), PaneState::Working, || {
            reads.fetch_add(1, Ordering::SeqCst);
            CANARY.to_string()
        });
        assert!(
            matches!(decision, Err(PaneStateError::NonLoopbackEndpoint(_))),
            "{configured}: {decision:?}"
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0, "pane never read");
    assert_eq!(connection_attempts(), before, "no socket was opened");
}

#[test]
fn enabled_without_an_endpoint_falls_back_to_rules_and_reads_nothing() {
    let _gate = gate();
    let config = PaneStateConfig {
        enabled: true,
        endpoint: None,
        ..PaneStateConfig::default()
    };
    let reads = AtomicUsize::new(0);
    let before = connection_attempts();
    let decision = classify_pane_state(&config, PaneState::Finished, || {
        reads.fetch_add(1, Ordering::SeqCst);
        CANARY.to_string()
    })
    .expect("no endpoint is a fallback, not an error");
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(connection_attempts(), before);
    assert_eq!(decision.state, PaneState::Finished);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refused.as_deref(), Some("no_endpoint"));
}

#[test]
fn canary_never_leaks_outside_loopback_request_body() {
    let _gate = gate();
    let pane = format!("agent: about to run\n{CANARY}\n1. Yes\n2. No (esc)\n");
    let (endpoint, server) = serve(
        "HTTP/1.1 200 OK",
        completion(r#"{"state":"permission_prompt"}"#),
    );
    let request = {
        let decision = classify_pane_state(&enabled(endpoint), PaneState::Working, || pane.clone())
            .expect("loopback endpoint accepted");
        assert_eq!(decision.state, PaneState::PermissionPrompt);
        assert_eq!(decision.source, Source::Model);
        assert_eq!(decision.refused, None);
        assert_no_canary(&decision);
        decision
    };
    let raw_request = server.join().unwrap();
    assert!(
        raw_request.contains(CANARY),
        "the bounded tail reached the loopback model: {raw_request}"
    );
    assert!(request.state == PaneState::PermissionPrompt);

    let (transport_endpoint, transport_server) =
        serve("HTTP/1.1 500 Internal Server Error", String::new());
    let transport = classify_pane_state(&enabled(transport_endpoint), PaneState::Working, || {
        pane.clone()
    })
    .expect("loopback endpoint accepted");
    assert_eq!(transport.source, Source::Rules);
    assert_eq!(transport.state, PaneState::Working);
    assert_eq!(transport.refused.as_deref(), Some("transport_error"));
    assert_no_canary(&transport);
    let _ = transport_server.join().unwrap();

    let (garbage_endpoint, garbage_server) = serve("HTTP/1.1 200 OK", completion("not a label"));
    let garbage = classify_pane_state(&enabled(garbage_endpoint), PaneState::Working, || {
        pane.clone()
    })
    .expect("loopback endpoint accepted");
    assert_eq!(garbage.source, Source::Rules);
    assert_eq!(garbage.state, PaneState::Working);
    assert!(garbage.refused.is_some());
    assert_no_canary(&garbage);
    let _ = garbage_server.join().unwrap();
}

#[test]
fn guard_refusal_falls_back_to_rules_with_reason() {
    let _gate = gate();
    let pane = format!("{CANARY}\nworking?\n");
    for (body, reason) in [
        (
            completion(r#"{"state":"unknown_label"}"#),
            "label_not_allowed",
        ),
        (completion("{oops"), "not_json"),
    ] {
        let (endpoint, server) = serve("HTTP/1.1 200 OK", body);
        let decision =
            classify_pane_state(&enabled(endpoint), PaneState::AskingUser, || pane.clone())
                .expect("loopback endpoint accepted");
        assert_eq!(decision.source, Source::Rules);
        assert_eq!(decision.state, PaneState::AskingUser);
        assert_eq!(decision.refused.as_deref(), Some(reason));
        assert_no_canary(&decision);
        let _ = server.join().unwrap();
    }
}

#[test]
fn an_answer_without_content_falls_back_with_parse_error() {
    let _gate = gate();
    let pane = format!("{CANARY}\nworking?\n");
    let (endpoint, server) = serve("HTTP/1.1 200 OK", "{}".to_string());
    let decision = classify_pane_state(&enabled(endpoint), PaneState::Working, || pane.clone())
        .expect("loopback endpoint accepted");
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.state, PaneState::Working);
    assert_eq!(decision.refused.as_deref(), Some("parse_error"));
    assert_no_canary(&decision);
    let _ = server.join().unwrap();
}

#[test]
fn bounded_tail_keeps_the_last_lines_and_cuts_on_utf8() {
    let text = format!("{}\n{}", "old\n".repeat(100), "fim ✓");
    let tail = agentcenter_core::slm::bounded_tail(&text, 2, 256);
    assert_eq!(tail.lines().count(), 2);
    assert!(tail.ends_with('✓'));
    let tight = agentcenter_core::slm::bounded_tail(&"á".repeat(400), 60, 300);
    assert!(tight.len() <= 300, "{}", tight.len());
    assert!(tight.len() > 297, "{}", tight.len());
    assert!(tight.is_char_boundary(0));
    assert!(std::str::from_utf8(tight.as_bytes()).is_ok());
    assert!(tight.chars().all(|c| c == 'á'));
}

#[test]
fn bounded_tail_cuts_mid_character_on_the_next_boundary() {
    for unit in ["│", "⎿", "🚀"] {
        let text = format!("x{}", unit.repeat(200));
        let tail = agentcenter_core::slm::bounded_tail(&text, 60, 298);
        assert!(tail.len() <= 298, "{unit}: {}", tail.len());
        assert!(tail.len() > 294, "{unit}: {}", tail.len());
        assert_eq!(tail.len() % unit.len(), 0, "{unit}: {}", tail.len());
        assert!(std::str::from_utf8(tail.as_bytes()).is_ok());
        assert!(
            tail.chars().all(|c| c.to_string() == unit),
            "{unit}: {tail:?}"
        );
    }
}

#[test]
fn bounded_tail_clamps_both_byte_ends() {
    let smallest = agentcenter_core::slm::bounded_tail(&"a".repeat(1000), 60, 0);
    assert_eq!(smallest.len(), 256);
    let largest = agentcenter_core::slm::bounded_tail(&"a".repeat(20_000), 60, 100_000);
    assert_eq!(largest.len(), 8192);
}

#[test]
fn system_prompt_and_gbnf_match_tools_slm_eval_byte_for_byte() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let prompt = std::fs::read_to_string(root.join("tools/slm/eval/state.system.txt")).unwrap();
    let gbnf = std::fs::read_to_string(root.join("tools/slm/eval/state.gbnf")).unwrap();
    assert_eq!(STATE_SYSTEM_PROMPT, prompt);
    assert_eq!(STATE_GBNF, gbnf);
    assert!(prompt.ends_with('\n'));
}

#[test]
fn contributing_md_documents_opt_in_loopback_privacy_exception() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap();
    let start = text.find("## Privacy").expect("Privacy section");
    let rest = &text[start + "## Privacy".len()..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    let privacy = rest[..end].replace('\n', " ");
    assert!(
        privacy.contains("Let the local model read pane text"),
        "{privacy}"
    );
    assert!(privacy.contains("127.0.0.1"), "{privacy}");
    assert!(privacy.contains("loopback"), "{privacy}");
    assert!(privacy.contains("off on a fresh install"), "{privacy}");
    assert!(privacy.contains("metadata only"), "{privacy}");
    assert!(privacy.contains("never stored"), "{privacy}");
    assert!(privacy.contains("never"), "{privacy}");
    assert!(
        privacy.contains("never stored, logged or sent"),
        "the non-opt-in rule keeps its exact wording: {privacy}"
    );
    assert!(
        privacy.contains("never more than 60 lines or 8192 bytes"),
        "{privacy}"
    );
}
