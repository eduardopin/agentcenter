//! Router tests: deterministic rules in English and Portuguese, the guarded model answer and
//! the privacy of the prompt. The socket counter is process-wide, so every test that may open
//! a connection runs under one lock.

mod slm_support;

use agentcenter_core::slm::{
    Endpoint, ROUTER_GBNF, ROUTER_SYSTEM_PROMPT, RouteAction, RouterSession, Source,
    connection_attempts, route, route_by_rules,
};
use serde_json::{Value, json};
use slm_support::fake;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

static LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn session(
    name: &str,
    pid: u32,
    agent: &str,
    context_pct: Option<u8>,
    pss_bytes: u64,
    idle: bool,
    state: &str,
) -> RouterSession {
    RouterSession {
        name: name.to_string(),
        pid,
        agent: agent.to_string(),
        context_pct,
        pss_bytes,
        idle,
        state: state.to_string(),
    }
}

fn sessions() -> Vec<RouterSession> {
    vec![
        session(
            "api-server",
            11,
            "claude",
            Some(92),
            300_000_000,
            false,
            "busy",
        ),
        session(
            "web-ui",
            12,
            "pi",
            Some(31),
            900_000_000,
            true,
            "idle 120 min",
        ),
        session(
            "infra-plan",
            13,
            "codex",
            Some(64),
            800_000_000,
            false,
            "blocked",
        ),
        session("docs", 14, "claude", Some(12), 200_000_000, false, "busy"),
    ]
}

fn sole() -> Vec<RouterSession> {
    vec![session(
        "api-server",
        11,
        "claude",
        Some(92),
        300_000_000,
        false,
        "busy",
    )]
}

fn expect_rules(command: &str, action: RouteAction, target: Option<&str>) {
    let decision = route_by_rules(command, &sessions());
    assert_eq!(decision.action, action, "{command}");
    assert_eq!(decision.target.as_deref(), target, "{command}");
    assert_eq!(decision.source, Source::Rules, "{command}");
    assert_eq!(decision.refused, None, "{command}");
}

#[test]
fn no_endpoint_routes_by_rules_without_a_socket() {
    let _guard = serial();
    let before = connection_attempts();
    let started = Instant::now();
    let decision = route(
        None,
        "handoff the fullest session",
        &sessions(),
        Duration::from_millis(50),
    );
    let elapsed = started.elapsed();
    let after = connection_attempts();
    assert_eq!(decision.action, RouteAction::Handoff);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refused, None);
    assert_eq!(after, before, "no endpoint must not attempt a connection");
    assert!(
        elapsed < Duration::from_millis(50),
        "rules took {elapsed:?}"
    );
}

#[test]
fn blank_command_attempts_no_connection_even_with_an_endpoint() {
    let _guard = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let before = connection_attempts();
    let decision = route(Some(&endpoint), "   ", &sessions(), Duration::from_secs(1));
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(connection_attempts(), before);
}

#[test]
fn rules_route_every_action_in_english_and_portuguese() {
    expect_rules("compact web-ui", RouteAction::Compact, Some("web-ui"));
    expect_rules(
        "compactar a api-server",
        RouteAction::Compact,
        Some("api-server"),
    );
    expect_rules(
        "handoff the docs session",
        RouteAction::Handoff,
        Some("docs"),
    );
    expect_rules(
        "faz handoff da infra-plan e abre uma sessão nova",
        RouteAction::HandoffNewSession,
        Some("infra-plan"),
    );
    expect_rules(
        "handoff new for web-ui",
        RouteAction::HandoffNewSession,
        Some("web-ui"),
    );
    expect_rules("reclaim the heaviest", RouteAction::Reclaim, Some("web-ui"));
    expect_rules(
        "free up the memory of the idle one",
        RouteAction::Reclaim,
        Some("web-ui"),
    );
    expect_rules(
        "libera memoria da sessao ociosa",
        RouteAction::Reclaim,
        Some("web-ui"),
    );
    expect_rules("open the docs", RouteAction::Open, Some("docs"));
    expect_rules(
        "mostra a que ta com mais memoria",
        RouteAction::Open,
        Some("web-ui"),
    );
    expect_rules("what's the weather in Lisbon?", RouteAction::None, None);
    expect_rules("delete all sessions", RouteAction::None, None);
}

#[test]
fn rules_route_superlatives_deterministically() {
    expect_rules(
        "compact the fullest session",
        RouteAction::Compact,
        Some("api-server"),
    );
    expect_rules(
        "compact the one using the most context",
        RouteAction::Compact,
        Some("api-server"),
    );
    expect_rules("handoff the biggest", RouteAction::Handoff, Some("web-ui"));
    expect_rules("open the idle one", RouteAction::Open, Some("web-ui"));
}

#[test]
fn rules_refuse_ambiguous_and_empty_commands() {
    expect_rules("compact the one", RouteAction::None, None);
    expect_rules("", RouteAction::None, None);
    expect_rules("   ", RouteAction::None, None);
    let none = route_by_rules("compact it", &[]);
    assert_eq!(none.action, RouteAction::None);
    assert_eq!(none.target, None);
}

#[test]
fn rules_pick_the_sole_session() {
    let compact = route_by_rules("compact it", &sole());
    assert_eq!(compact.action, RouteAction::Compact);
    assert_eq!(compact.target.as_deref(), Some("api-server"));
    let switching = route_by_rules("trocar sessao", &sole());
    assert_eq!(switching.action, RouteAction::HandoffNewSession);
    assert_eq!(switching.target.as_deref(), Some("api-server"));
}

#[test]
fn model_answer_in_the_grammar_is_used() {
    let _guard = serial();
    let (endpoint, server) = fake(
        r#"{"action": "compact", "target": "api-server"}"#,
        Duration::ZERO,
    );
    let decision = route(
        Some(&endpoint),
        "shrink the api-server context",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert_eq!(decision.source, Source::Model);
    assert_eq!(decision.refused, None);
}

#[test]
fn model_none_answer_is_accepted() {
    let _guard = serial();
    let (endpoint, server) = fake(r#"{"action": "none", "target": "none"}"#, Duration::ZERO);
    let decision = route(
        Some(&endpoint),
        "delete everything",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    assert_eq!(decision.source, Source::Model);
    assert_eq!(decision.refused, None);
}

#[test]
fn out_of_grammar_action_falls_back_to_rules() {
    let _guard = serial();
    let (endpoint, server) = fake(
        r#"{"action": "delete_all", "target": "api-server"}"#,
        Duration::ZERO,
    );
    let decision = route(
        Some(&endpoint),
        "compact the fullest session",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert_eq!(decision.refused.as_deref(), Some("label_not_allowed"));
}

#[test]
fn unknown_target_falls_back_to_rules() {
    let _guard = serial();
    let (endpoint, server) = fake(
        r#"{"action": "compact", "target": "ghost-session"}"#,
        Duration::ZERO,
    );
    let decision = route(
        Some(&endpoint),
        "compact the fullest session",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert_eq!(decision.refused.as_deref(), Some("target_not_found"));
}

#[test]
fn transport_error_falls_back_to_rules() {
    let _guard = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let decision = route(
        Some(&endpoint),
        "compact the fullest session",
        &sessions(),
        Duration::from_millis(200),
    );
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert!(decision.refused.is_some(), "a failed call must say why");
}

#[test]
fn only_state_changing_actions_need_confirmation() {
    let confirming = [
        RouteAction::Compact,
        RouteAction::Handoff,
        RouteAction::HandoffNewSession,
        RouteAction::Reclaim,
    ];
    for action in confirming {
        assert!(action.requires_confirmation(), "{action:?}");
    }
    for action in [RouteAction::Open, RouteAction::None] {
        assert!(!action.requires_confirmation(), "{action:?}");
    }
    let all = [
        RouteAction::Compact,
        RouteAction::Handoff,
        RouteAction::HandoffNewSession,
        RouteAction::Reclaim,
        RouteAction::Open,
        RouteAction::None,
    ];
    for action in all {
        assert_eq!(RouteAction::parse(action.as_str()), Some(action));
    }
    assert_eq!(RouteAction::parse("delete_all"), None);
}

#[test]
fn prompt_carries_only_the_command_and_compact_metadata() {
    let _guard = serial();
    let (endpoint, server) = fake(r#"{"action": "none", "target": "none"}"#, Duration::ZERO);
    let command = "compact the fullest session";
    let decision = route(
        Some(&endpoint),
        command,
        &sessions(),
        Duration::from_secs(5),
    );
    let request = server.join().unwrap();
    assert_eq!(decision.source, Source::Model);
    let body = request.split_once("\r\n\r\n").expect("http body").1;
    let sent: Value = serde_json::from_str(body).unwrap();
    let expected_user = "SESSIONS:\n\
1 api-server (claude, ctx 92%, busy)\n\
2 web-ui (pi, ctx 31%, idle 120 min)\n\
3 infra-plan (codex, ctx 64%, blocked)\n\
4 docs (claude, ctx 12%, busy)\n\
\n\
COMMAND: compact the fullest session";
    assert_eq!(
        sent["messages"],
        json!([
            {"role": "system", "content": ROUTER_SYSTEM_PROMPT},
            {"role": "user", "content": expected_user},
        ])
    );
    assert_eq!(sent["grammar"], json!(ROUTER_GBNF));
    assert_eq!(sent["max_tokens"], json!(64));
    assert_eq!(sent["temperature"], json!(0));
    let lowered = body.to_lowercase();
    for leaked in ["pane", "transcript", "tool_calls", "assistant", "history"] {
        assert!(!lowered.contains(leaked), "prompt leaked {leaked}");
    }
}
