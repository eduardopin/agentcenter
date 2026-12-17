//! Last assistant paragraph job: opt-in, loopback-only, the captured-content canary and the
//! numeric guard.
//!
//! The connection and paragraph counters are process-wide, so every test in this binary takes one
//! lock and reads a counter before and after the call only while holding it.

use agentcenter_core::ProcRoot;
use agentcenter_core::adapters::AgentRole;
use agentcenter_core::overlay::SessionOverlay;
use agentcenter_core::overlay::transcript::{
    Format, Roots, Transcripts, paragraph_reads, read_last_assistant_paragraph,
};
use agentcenter_core::session::Session;
use agentcenter_core::slm::{
    ASSISTANT_PARAGRAPH_SYSTEM_PROMPT, AssistantParagraphConfig, AssistantParagraphDecision,
    AssistantParagraphError, MAX_PARAGRAPH_CHARS, Source, connection_attempts,
    summarize_last_assistant_paragraph,
};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const PROMPT_CANARY: &str = "AGENTCENTER-CANARY-PROMPT-1";
const TOOL_IN_CANARY: &str = "AGENTCENTER-CANARY-TOOL-IN-2";
const TOOL_OUT_CANARY: &str = "AGENTCENTER-CANARY-TOOL-OUT-3";
const THINK_CANARY: &str = "AGENTCENTER-CANARY-THINK-4";
const COMPACT_CANARY: &str = "AGENTCENTER-CANARY-COMPACT-5";
const CODEX_REASONING_CANARY: &str = "AGENTCENTER-CANARY-CODEX-REASONING-8";
const CODEX_EVENT_REASONING_CANARY: &str = "AGENTCENTER-CANARY-CODEX-EVENT-REASONING-9";
const CODEX_USER_CANARY: &str = "AGENTCENTER-CANARY-CODEX-USER-10";
const PI_COMPACT_CANARY: &str = "AGENTCENTER-CANARY-PI-COMPACT-11";
const PI_BRANCH_CANARY: &str = "AGENTCENTER-CANARY-PI-BRANCH-12";
const CLAUDE_SYSTEM_CANARY: &str = "AGENTCENTER-CANARY-CLAUDE-SYSTEM-13";
const PARA_CANARY: &str = "AGENTCENTER-CANARY-PARA-7f3a9c";
const PARAGRAPH: &str = "AGENTCENTER-CANARY-PARA-7f3a9c fixed 3 bugs in auth.";
const SID: &str = "0b6f4a52-9c1e-4d7a-8f3b-2a1c5e7d9f01";

const HIDDEN_CANARIES: [&str; 11] = [
    PROMPT_CANARY,
    TOOL_IN_CANARY,
    TOOL_OUT_CANARY,
    THINK_CANARY,
    COMPACT_CANARY,
    CODEX_REASONING_CANARY,
    CODEX_EVENT_REASONING_CANARY,
    CODEX_USER_CANARY,
    PI_COMPACT_CANARY,
    PI_BRANCH_CANARY,
    CLAUDE_SYSTEM_CANARY,
];

static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/assistant_paragraph")
}

fn fixture(format: Format) -> PathBuf {
    let name = match format {
        Format::Claude => "claude.jsonl",
        Format::Codex => "codex.jsonl",
        Format::Pi => "pi.jsonl",
    };
    fixtures().join(name)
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

fn enabled(endpoint: String) -> AssistantParagraphConfig {
    AssistantParagraphConfig {
        enabled: true,
        endpoint: Some(endpoint),
        ..AssistantParagraphConfig::default()
    }
}

fn body_of(raw: &str) -> Value {
    let split = raw
        .find("\r\n\r\n")
        .unwrap_or_else(|| panic!("no header end: {raw}"));
    serde_json::from_str(&raw[split + 4..]).unwrap_or_else(|e| panic!("{e}: {raw}"))
}

fn user_content(raw: &str) -> String {
    body_of(raw)["messages"][1]["content"]
        .as_str()
        .unwrap()
        .to_string()
}

fn assert_no_canary(decision: &AssistantParagraphDecision) {
    let json = serde_json::to_string(decision).unwrap();
    let debug = format!("{decision:?}");
    for canary in HIDDEN_CANARIES {
        assert!(!json.contains(canary), "{canary}: {json}");
        assert!(!debug.contains(canary), "{canary}: {debug}");
    }
    assert!(!json.contains(PARA_CANARY), "{json}");
    assert!(!debug.contains(PARA_CANARY), "{debug}");
    if let Some(reason) = &decision.refusal_reason {
        for canary in HIDDEN_CANARIES {
            assert!(!reason.contains(canary), "{canary}: {reason}");
        }
        assert!(!reason.contains(PARA_CANARY), "{reason}");
    }
}

#[test]
fn fresh_install_disabled_reads_zero_paragraphs_and_opens_zero_sockets() {
    let _gate = gate();
    let config = AssistantParagraphConfig::default();
    assert!(!config.enabled, "off on a fresh install");
    assert_eq!(config.endpoint, None);
    assert_eq!(config.max_chars, MAX_PARAGRAPH_CHARS);
    let missing: AssistantParagraphConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(missing, config, "missing fields keep the defaults");

    let reads = AtomicUsize::new(0);
    let paragraph_before = paragraph_reads();
    let sockets_before = connection_attempts();
    let decision = summarize_last_assistant_paragraph(&config, "rules summary", |_| {
        reads.fetch_add(1, Ordering::SeqCst);
        Some(PARA_CANARY.to_string())
    })
    .expect("disabled never errors");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "paragraph never read");
    assert_eq!(paragraph_reads(), paragraph_before, "reader never ran");
    assert_eq!(
        connection_attempts(),
        sockets_before,
        "no socket was opened"
    );
    assert_eq!(decision.summary, "rules summary");
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refusal_reason, None);
}

#[test]
fn disabled_job_leaves_the_overlay_read_identical_and_the_paragraph_counter_at_zero() {
    let _gate = gate();
    let dir = agentcenter_core::fixture::TempDir::new("ac-paragraph-overlay").unwrap();
    let claude_root = dir.path().join("claude");
    let session_dir = claude_root.join("-home-dev-app");
    std::fs::create_dir_all(&session_dir).unwrap();
    let transcript = session_dir.join(format!("{SID}.jsonl"));
    std::fs::copy(fixture(Format::Claude), &transcript).unwrap();

    let mut sessions = vec![Session {
        agent: "claude".into(),
        role: AgentRole::Agent,
        pid: 4242,
        starttime: Some(5000),
        started_at_ms: None,
        cmdline: None,
        cwd: Some("/home/dev/app".into()),
        procs: 1,
        cpu_pct: None,
        cpu_share_pct: None,
        pss_bytes: None,
        swap_pss_bytes: None,
        read_bps: None,
        write_bps: None,
        stall_pct: None,
        threads_d: None,
        io_bound: false,
        partial: Vec::new(),
        overlay: Some(SessionOverlay {
            agent_session_id: Some(SID.into()),
            ..SessionOverlay::default()
        }),
        processes: Vec::new(),
    }];
    let transcripts = Transcripts::new(
        Roots {
            claude: Some(claude_root),
            codex: None,
            pi: None,
        },
        ProcRoot::default(),
    )
    .with_refresh(Duration::ZERO);

    let paragraph_before = paragraph_reads();
    let sockets_before = connection_attempts();
    let overlays: Vec<Box<dyn agentcenter_core::overlay::Overlay>> = vec![Box::new(transcripts)];
    agentcenter_core::overlay::apply(&overlays, &mut sessions);
    let overlay = sessions[0]
        .overlay
        .clone()
        .expect("overlay read the fixture");
    assert_eq!(overlay.tool_calls, Some(1), "overlay read the transcript");
    assert_eq!(
        paragraph_reads(),
        paragraph_before,
        "overlay pass never touched the paragraph reader"
    );

    let decision = summarize_last_assistant_paragraph(
        &AssistantParagraphConfig::default(),
        "rules summary",
        |_| panic!("disabled job must not read the transcript"),
    )
    .unwrap();
    assert_eq!(
        paragraph_reads(),
        paragraph_before,
        "disabled job never touched the paragraph reader"
    );
    assert_eq!(connection_attempts(), sockets_before);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refusal_reason, None);
}

#[test]
fn non_loopback_endpoint_is_refused_before_reading_the_paragraph() {
    let _gate = gate();
    let reads = AtomicUsize::new(0);
    let paragraph_before = paragraph_reads();
    let sockets_before = connection_attempts();
    for configured in [
        "http://10.0.0.1:8080",
        "https://api.example.com",
        "not a url",
        "",
        "http://127.0.0.1.evil.com:80",
        "http://localhost.example.com:8080",
        "https://127.0.0.1:8080",
        "http://127.0.0.1",
    ] {
        let decision = summarize_last_assistant_paragraph(
            &enabled(configured.into()),
            "rules summary",
            |_| {
                reads.fetch_add(1, Ordering::SeqCst);
                Some(PARA_CANARY.to_string())
            },
        );
        assert!(
            matches!(
                decision,
                Err(AssistantParagraphError::NonLoopbackEndpoint(_))
            ),
            "{configured}: {decision:?}"
        );
        let rendered = format!("{}", decision.unwrap_err());
        assert!(
            configured.is_empty() || !rendered.contains(configured),
            "no URL echoed: {rendered}"
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0, "paragraph never read");
    assert_eq!(paragraph_reads(), paragraph_before);
    assert_eq!(
        connection_attempts(),
        sockets_before,
        "no socket was opened"
    );
}

#[test]
fn enabled_without_an_endpoint_falls_back_and_reads_nothing() {
    let _gate = gate();
    let config = AssistantParagraphConfig {
        enabled: true,
        endpoint: None,
        ..AssistantParagraphConfig::default()
    };
    let reads = AtomicUsize::new(0);
    let paragraph_before = paragraph_reads();
    let sockets_before = connection_attempts();
    let decision = summarize_last_assistant_paragraph(&config, "rules summary", |_| {
        reads.fetch_add(1, Ordering::SeqCst);
        Some(PARA_CANARY.to_string())
    })
    .expect("no endpoint is a fallback, not an error");
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(paragraph_reads(), paragraph_before);
    assert_eq!(connection_attempts(), sockets_before);
    assert_eq!(decision.summary, "rules summary");
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refusal_reason.as_deref(), Some("no_endpoint"));
}

#[test]
fn canaries_never_leak_outside_the_loopback_request_body() {
    let _gate = gate();
    for format in [Format::Claude, Format::Codex, Format::Pi] {
        let path = fixture(format);
        let paragraph = read_last_assistant_paragraph(&path, MAX_PARAGRAPH_CHARS)
            .unwrap()
            .expect("fixture has an assistant paragraph");
        assert_eq!(paragraph, PARAGRAPH, "{format:?}");
        for canary in HIDDEN_CANARIES {
            assert!(!paragraph.contains(canary), "{format:?}: {paragraph}");
        }

        let (endpoint, server) = serve("HTTP/1.1 200 OK", completion("Fixed 3 bugs in auth."));
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |max| {
                read_last_assistant_paragraph(&path, max).ok().flatten()
            })
            .expect("loopback endpoint accepted");
        assert_eq!(decision.source, Source::Model, "{format:?}");
        assert_eq!(decision.refusal_reason, None);
        assert_eq!(decision.summary, "Fixed 3 bugs in auth.");
        assert_no_canary(&decision);

        let request = server.join().unwrap();
        assert!(
            request.contains(PARA_CANARY),
            "{format:?}: paragraph reached the loopback model"
        );
        for canary in HIDDEN_CANARIES {
            assert!(
                !request.contains(canary),
                "{format:?}: {canary} left the process"
            );
        }
        assert_eq!(user_content(&request), PARAGRAPH, "{format:?}");
    }
}

#[test]
fn a_long_multibyte_paragraph_is_sent_within_the_cap() {
    let _gate = gate();
    let dir = agentcenter_core::fixture::TempDir::new("ac-paragraph-long").unwrap();
    let path = dir.path().join("claude.jsonl");
    let text = "🚀│".repeat(1500);
    let line = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": text}]
        }
    })
    .to_string();
    std::fs::write(&path, format!("{line}\n")).unwrap();

    let (endpoint, server) = serve("HTTP/1.1 200 OK", completion("Done."));
    let decision = summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |max| {
        read_last_assistant_paragraph(&path, max).ok().flatten()
    })
    .unwrap();
    assert_eq!(decision.source, Source::Model);
    let request = server.join().unwrap();
    let sent = user_content(&request);
    assert_eq!(sent.chars().count(), MAX_PARAGRAPH_CHARS);
    assert!(sent.chars().all(|c| c == '🚀' || c == '│'));
    assert!(
        request.chars().count()
            <= MAX_PARAGRAPH_CHARS + ASSISTANT_PARAGRAPH_SYSTEM_PROMPT.chars().count() + 1024,
        "request is bounded"
    );

    let (small_endpoint, small_server) = serve("HTTP/1.1 200 OK", completion("Done."));
    let config = AssistantParagraphConfig {
        max_chars: 5,
        ..enabled(small_endpoint)
    };
    summarize_last_assistant_paragraph(&config, "rules summary", |max| {
        assert_eq!(max, 5);
        read_last_assistant_paragraph(&path, max).ok().flatten()
    })
    .unwrap();
    let request = small_server.join().unwrap();
    let sent = user_content(&request);
    assert_eq!(sent.chars().count(), 5);
    assert_eq!(sent, "🚀│🚀│🚀");
}

#[test]
fn the_numeric_guard_refuses_a_number_absent_from_the_paragraph() {
    let _gate = gate();
    let paragraph = "Fixed 3 bugs in auth.";
    for (answer, reason) in [
        ("Fixed 99 bugs in auth.", Some("ungrounded_number")),
        ("Ready in 5 minutes.", Some("ungrounded_number")),
        ("Fixed 3 auth bugs.", None),
    ] {
        let (endpoint, server) = serve("HTTP/1.1 200 OK", completion(answer));
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
                Some(paragraph.to_string())
            })
            .expect("loopback endpoint accepted");
        assert_eq!(decision.refusal_reason.as_deref(), reason, "{answer}");
        match reason {
            Some(_) => {
                assert_eq!(decision.source, Source::Rules);
                assert_eq!(decision.summary, "rules summary");
                assert_no_canary(&decision);
            }
            None => {
                assert_eq!(decision.source, Source::Model);
                assert_eq!(decision.summary, answer);
            }
        }
        let _ = server.join().unwrap();
    }
}

#[test]
fn the_numeric_guard_reads_thousands_separators_and_lists_strictly() {
    let _gate = gate();
    for (paragraph, answer, reason) in [
        (
            "fixed issues 3,4 and 7",
            "fixed 34 issues",
            Some("ungrounded_number"),
        ),
        ("steps 1,2,3", "steps 1 to 3", None),
        ("processed 1,000 items", "processed 1000 items", None),
        ("id 12,3456", "id 123456", Some("ungrounded_number")),
    ] {
        let (endpoint, server) = serve("HTTP/1.1 200 OK", completion(answer));
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
                Some(paragraph.to_string())
            })
            .expect("loopback endpoint accepted");
        assert_eq!(
            decision.refusal_reason.as_deref(),
            reason,
            "{paragraph} / {answer}"
        );
        let _ = server.join().unwrap();
    }
}

#[test]
fn the_numeric_guard_refuses_signed_non_ascii_and_spelled_numbers() {
    let _gate = gate();
    for (paragraph, answer) in [
        ("the build took 5 minutes", "the build took -5 minutes"),
        ("version 3 shipped", "version ３ shipped"),
        ("fixed 3 bugs", "fixed four bugs"),
    ] {
        let (endpoint, server) = serve("HTTP/1.1 200 OK", completion(answer));
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
                Some(paragraph.to_string())
            })
            .expect("loopback endpoint accepted");
        assert_eq!(
            decision.refusal_reason.as_deref(),
            Some("ungrounded_number"),
            "{paragraph} / {answer}"
        );
        assert_eq!(decision.source, Source::Rules);
        let _ = server.join().unwrap();
    }

    let (endpoint, server) = serve("HTTP/1.1 200 OK", completion("fixed three bugs"));
    let decision = summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
        Some("fixed 3 bugs".to_string())
    })
    .expect("loopback endpoint accepted");
    assert_eq!(decision.source, Source::Model);
    assert_eq!(decision.refusal_reason, None);
    let _ = server.join().unwrap();
}

#[test]
fn an_echoed_paragraph_is_refused_with_the_echo_token() {
    let _gate = gate();
    let (endpoint, server) = serve("HTTP/1.1 200 OK", completion(PARAGRAPH));
    let decision = summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
        Some(PARAGRAPH.to_string())
    })
    .expect("loopback endpoint accepted");
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.summary, "rules summary");
    assert_eq!(decision.refusal_reason.as_deref(), Some("echo"));
    assert!(!decision.summary.contains(PARA_CANARY));
    assert!(!format!("{decision:?}").contains(PARA_CANARY));
    let _ = server.join().unwrap();
}

#[test]
fn empty_multiline_and_overlong_answers_fall_back_to_rules() {
    let _gate = gate();
    let paragraph = "Fixed 3 bugs in auth.";
    let long = "x".repeat(201);
    for (answer, reason) in [
        ("", "empty"),
        ("   \n ", "empty"),
        ("Fixed 3 bugs.\nMore later.", "multiline"),
        (long.as_str(), "too_long"),
    ] {
        let (endpoint, server) = serve("HTTP/1.1 200 OK", completion(answer));
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
                Some(paragraph.to_string())
            })
            .expect("loopback endpoint accepted");
        assert_eq!(decision.source, Source::Rules, "{answer:?}");
        assert_eq!(decision.summary, "rules summary");
        assert_eq!(
            decision.refusal_reason.as_deref(),
            Some(reason),
            "{answer:?}"
        );
        assert_no_canary(&decision);
        let _ = server.join().unwrap();
    }
}

#[test]
fn an_empty_paragraph_falls_back_without_a_socket() {
    let _gate = gate();
    let sockets_before = connection_attempts();
    for paragraph in [None, Some(String::new()), Some("   \n\t ".to_string())] {
        let decision = summarize_last_assistant_paragraph(
            &enabled("http://127.0.0.1:9".into()),
            "rules summary",
            move |_| paragraph.clone(),
        )
        .expect("loopback endpoint accepted");
        assert_eq!(decision.source, Source::Rules);
        assert_eq!(decision.summary, "rules summary");
        assert_eq!(decision.refusal_reason.as_deref(), Some("empty_paragraph"));
    }
    assert_eq!(connection_attempts(), sockets_before);
}

#[test]
fn transport_failures_fall_back_with_a_fixed_token() {
    let _gate = gate();
    let paragraph = "Fixed 3 bugs in auth.";
    for (status, body, reason) in [
        (
            "HTTP/1.1 500 Internal Server Error",
            String::new(),
            "transport_error",
        ),
        ("HTTP/1.1 200 OK", "{}".to_string(), "parse_error"),
    ] {
        let (endpoint, server) = serve(status, body);
        let decision =
            summarize_last_assistant_paragraph(&enabled(endpoint), "rules summary", |_| {
                Some(paragraph.to_string())
            })
            .expect("loopback endpoint accepted");
        assert_eq!(decision.source, Source::Rules);
        assert_eq!(decision.summary, "rules summary");
        assert_eq!(decision.refusal_reason.as_deref(), Some(reason));
        assert_no_canary(&decision);
        let _ = server.join().unwrap();
    }
}

#[test]
fn contributing_privacy_section_documents_both_jobs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("CONTRIBUTING.md")).unwrap();
    let start = text.find("## Privacy").expect("Privacy section");
    let rest = &text[start + "## Privacy".len()..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    let privacy = rest[..end].replace('\n', " ");
    for phrase in [
        "Let the local model read pane text",
        "Let the local model summarize the last assistant paragraph",
        "loopback",
        "127.0.0.1",
        "off on a fresh install",
        "metadata only",
        "never stored",
        "never stored, logged or sent",
        "never more than 60 lines or 8192 bytes",
        "at most 2000 characters",
        "tool inputs and tool outputs",
        "never read for this job and never sent",
    ] {
        assert!(privacy.contains(phrase), "missing {phrase:?}: {privacy}");
    }
}
