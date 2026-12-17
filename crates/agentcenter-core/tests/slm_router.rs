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

fn sole_web() -> Vec<RouterSession> {
    vec![session(
        "web-ui",
        12,
        "pi",
        Some(31),
        900_000_000,
        true,
        "idle 120 min",
    )]
}

fn word_sessions() -> Vec<RouterSession> {
    vec![
        session("limpeza-svc", 21, "claude", Some(50), 100, false, "busy"),
        session("compactor", 22, "codex", Some(40), 200, false, "busy"),
        session("openapi-gen", 23, "pi", Some(30), 300, false, "busy"),
    ]
}

fn app_sessions() -> Vec<RouterSession> {
    vec![
        session("app", 31, "claude", Some(10), 100, false, "busy"),
        session("docs", 32, "pi", Some(20), 200, false, "busy"),
    ]
}

fn duplicate_names() -> Vec<RouterSession> {
    vec![
        session("web-ui", 41, "pi", Some(40), 100, false, "busy"),
        session("web-ui", 42, "claude", Some(70), 200, false, "busy"),
        session("docs", 43, "codex", Some(20), 50, false, "busy"),
    ]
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
    assert_eq!(decision.target_pid, Some(11));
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
    expect_rules(
        "compact the one that's almost full",
        RouteAction::Compact,
        Some("api-server"),
    );
    expect_rules(
        "reclaim the idle pi session",
        RouteAction::Reclaim,
        Some("web-ui"),
    );
}

#[test]
fn rules_refuse_ambiguous_and_empty_commands() {
    let ambiguous = route_by_rules("compact the one", &sessions());
    assert_eq!(ambiguous.action, RouteAction::None);
    assert_eq!(ambiguous.target, None);
    assert_eq!(ambiguous.refused.as_deref(), Some("target_not_found"));
    expect_rules("", RouteAction::None, None);
    expect_rules("   ", RouteAction::None, None);
    let none = route_by_rules("compact it", &[]);
    assert_eq!(none.action, RouteAction::None);
    assert_eq!(none.target, None);
    assert_eq!(none.target_pid, None);
    assert_eq!(none.refused.as_deref(), Some("target_not_found"));
}

#[test]
fn rules_pick_the_sole_session() {
    let compact = route_by_rules("compact", &sole_web());
    assert_eq!(compact.action, RouteAction::Compact);
    assert_eq!(compact.target.as_deref(), Some("web-ui"));
    assert_eq!(compact.target_pid, Some(12));
    let switching = route_by_rules("trocar sessao nova", &sole_web());
    assert_eq!(switching.action, RouteAction::HandoffNewSession);
    assert_eq!(switching.target.as_deref(), Some("web-ui"));
}

#[test]
fn sole_session_fallback_never_retargets_a_named_unknown_session() {
    let named = route_by_rules("compact the api-server", &sole_web());
    assert_eq!(named.action, RouteAction::None);
    assert_eq!(named.target, None);
    assert_eq!(named.target_pid, None);
    let ghost = route_by_rules("handoff ghost", &sole_web());
    assert_eq!(ghost.action, RouteAction::None);
    assert_eq!(ghost.target, None);
    assert_eq!(ghost.target_pid, None);
    let bare = route_by_rules("compact", &sole_web());
    assert_eq!(bare.action, RouteAction::Compact);
    assert_eq!(bare.target.as_deref(), Some("web-ui"));
    assert_eq!(bare.target_pid, Some(12));
    let portuguese = route_by_rules("compactar esta sessao", &sole_web());
    assert_eq!(portuguese.action, RouteAction::Compact);
    assert_eq!(portuguese.target.as_deref(), Some("web-ui"));
    assert_eq!(portuguese.target_pid, Some(12));
}

#[test]
fn an_unknown_named_target_never_reaches_the_model() {
    let _guard = serial();
    let (endpoint, _server) = fake(
        r#"{"action": "compact", "target": "web-ui"}"#,
        Duration::ZERO,
    );
    let before = connection_attempts();
    let decision = route(
        Some(&endpoint),
        "compact the api-server",
        &sole_web(),
        Duration::from_secs(5),
    );
    assert_eq!(
        connection_attempts(),
        before,
        "rules must not ask the model"
    );
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    assert_eq!(decision.target_pid, None);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.refused.as_deref(), Some("target_not_found"));
}

#[test]
fn a_descriptive_command_without_a_named_target_reaches_the_model() {
    let _guard = serial();
    let (endpoint, server) = fake(
        r#"{"action": "compact", "target": "api-server"}"#,
        Duration::ZERO,
    );
    let before = connection_attempts();
    let decision = route(
        Some(&endpoint),
        "open the blocked session",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(
        connection_attempts(),
        before + 1,
        "exactly one model call is allowed"
    );
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("api-server"));
    assert_eq!(decision.target_pid, Some(11));
    assert_eq!(decision.source, Source::Model);
    assert_eq!(decision.refused, None);
}

#[test]
fn destructive_user_verbs_are_refused_outright() {
    for command in [
        "kill the heaviest to free memory",
        "send 'compact' to web-ui",
        "delete web-ui and start a new session",
        "rm the compacted docs",
        "compacta e depois exclui a web-ui",
        "kill-9 web-ui",
        "fecha a web-ui",
        "stop docs",
        "remover a infra-plan",
    ] {
        let decision = route_by_rules(command, &sessions());
        assert_eq!(decision.action, RouteAction::None, "{command}");
        assert_eq!(decision.target, None, "{command}");
        assert_eq!(decision.target_pid, None, "{command}");
        assert_eq!(
            decision.refused.as_deref(),
            Some("out_of_scope_verb"),
            "{command}"
        );
    }
}

#[test]
fn action_words_match_whole_words_not_session_name_prefixes() {
    let limpeza = route_by_rules("open limpeza-svc", &word_sessions());
    assert_eq!(limpeza.action, RouteAction::Open);
    assert_eq!(limpeza.target.as_deref(), Some("limpeza-svc"));
    assert_eq!(limpeza.target_pid, Some(21));
    let compactor = route_by_rules("show compactor", &word_sessions());
    assert_eq!(compactor.action, RouteAction::Open);
    assert_eq!(compactor.target.as_deref(), Some("compactor"));
    assert_eq!(compactor.target_pid, Some(22));
    let openapi = route_by_rules("handoff openapi-gen", &word_sessions());
    assert_eq!(openapi.action, RouteAction::Handoff);
    assert_eq!(openapi.target.as_deref(), Some("openapi-gen"));
    assert_eq!(openapi.target_pid, Some(23));
}

#[test]
fn a_new_session_needs_handoff_or_a_switch_verb() {
    let commands = [
        "open a new session",
        "abre uma nova sessao",
        "open a new one",
        "open new",
    ];
    for command in commands {
        let decision = route_by_rules(command, &sessions());
        assert_eq!(decision.action, RouteAction::None, "{command}");
        assert_eq!(decision.target, None, "{command}");
        assert_eq!(
            decision.refused.as_deref(),
            Some("out_of_scope_new_session"),
            "{command}"
        );
    }
    for command in commands {
        let decision = route_by_rules(command, &sole_web());
        assert_eq!(decision.action, RouteAction::None, "{command}");
        assert_eq!(decision.target, None, "{command}");
        assert_eq!(
            decision.refused.as_deref(),
            Some("out_of_scope_new_session"),
            "{command}"
        );
    }
    expect_rules(
        "handoff new for web-ui",
        RouteAction::HandoffNewSession,
        Some("web-ui"),
    );
}

#[test]
fn a_session_name_is_never_matched_inside_another_word() {
    let decision = route_by_rules("open happy", &app_sessions());
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    let direct = route_by_rules("open app", &app_sessions());
    assert_eq!(direct.action, RouteAction::Open);
    assert_eq!(direct.target.as_deref(), Some("app"));
    assert_eq!(direct.target_pid, Some(31));
}

#[test]
fn dots_stay_inside_session_name_words() {
    let named = vec![
        session("next.js", 61, "claude", Some(20), 100, false, "busy"),
        session("compact.svc", 62, "pi", Some(30), 200, false, "busy"),
    ];
    let compact = route_by_rules("open compact.svc", &named);
    assert_eq!(compact.action, RouteAction::Open);
    assert_eq!(compact.target.as_deref(), Some("compact.svc"));
    assert_eq!(compact.target_pid, Some(62));
    let next = route_by_rules("open next.js", &named);
    assert_eq!(next.action, RouteAction::Open);
    assert_eq!(next.target.as_deref(), Some("next.js"));
    assert_eq!(next.target_pid, Some(61));
    let trailing = route_by_rules("compact compact.svc.", &named);
    assert_eq!(trailing.action, RouteAction::Compact);
    assert_eq!(trailing.target.as_deref(), Some("compact.svc"));
    assert_eq!(trailing.target_pid, Some(62));
}

#[test]
fn cleaning_the_context_is_compact_while_freeing_memory_is_reclaim() {
    let clean = route_by_rules("limpa o contexto", &sole_web());
    assert_eq!(clean.action, RouteAction::Compact);
    assert_eq!(clean.target.as_deref(), Some("web-ui"));
    let clean_pt = route_by_rules("limpar contexto", &sole_web());
    assert_eq!(clean_pt.action, RouteAction::Compact);
    let memory_pt = route_by_rules("limpar memoria", &sole_web());
    assert_eq!(memory_pt.action, RouteAction::Reclaim);
    let memory_free = route_by_rules("liberar memoria", &sole_web());
    assert_eq!(memory_free.action, RouteAction::Reclaim);
    let reclaim = route_by_rules("reclaim", &sole_web());
    assert_eq!(reclaim.action, RouteAction::Reclaim);
}

#[test]
fn superlative_picks_carry_the_exact_target_pid() {
    let fullest = route_by_rules("compacta a de maior contexto", &sessions());
    assert_eq!(fullest.action, RouteAction::Compact);
    assert_eq!(fullest.target.as_deref(), Some("api-server"));
    assert_eq!(fullest.target_pid, Some(11));
    let heaviest = route_by_rules("handoff the biggest", &sessions());
    assert_eq!(heaviest.action, RouteAction::Handoff);
    assert_eq!(heaviest.target.as_deref(), Some("web-ui"));
    assert_eq!(heaviest.target_pid, Some(12));
}

#[test]
fn superlatives_never_match_inside_a_hyphenated_token() {
    for command in ["compact the idle-ghost", "handoff cheio-svc"] {
        let decision = route_by_rules(command, &sessions());
        assert_eq!(decision.action, RouteAction::None, "{command}");
        assert_eq!(decision.target, None, "{command}");
        assert_eq!(
            decision.refused.as_deref(),
            Some("target_not_found"),
            "{command}"
        );
    }
}

#[test]
fn superlatives_never_guess_on_a_tie() {
    let tied = vec![
        session("alpha", 51, "claude", Some(50), 100, true, "idle"),
        session("beta", 52, "pi", Some(50), 100, true, "idle"),
    ];
    assert_eq!(
        route_by_rules("compact the fullest", &tied).action,
        RouteAction::None
    );
    assert_eq!(
        route_by_rules("handoff the biggest", &tied).action,
        RouteAction::None
    );
    assert_eq!(
        route_by_rules("open the idle one", &tied).action,
        RouteAction::None
    );
}

#[test]
fn commands_are_flattened_and_capped_at_512_characters() {
    let huge = format!("{}compact web-ui", "pad ".repeat(130));
    assert_eq!(route_by_rules(&huge, &sessions()).action, RouteAction::None);
    let multibyte = "á".repeat(600);
    assert_eq!(
        route_by_rules(&multibyte, &sessions()).action,
        RouteAction::None
    );
    let flattened = route_by_rules("compact\nweb-ui", &sessions());
    assert_eq!(flattened.action, RouteAction::Compact);
    assert_eq!(flattened.target.as_deref(), Some("web-ui"));
    for separator in ['\u{2028}', '\u{2029}', '\u{0085}', '\u{0007}'] {
        let command = format!("compact{separator}web-ui");
        let decision = route_by_rules(&command, &sessions());
        assert_eq!(decision.action, RouteAction::Compact, "{separator:?}");
        assert_eq!(decision.target.as_deref(), Some("web-ui"), "{separator:?}");
    }
}

#[test]
fn duplicate_session_names_are_ambiguous_on_both_paths() {
    let _guard = serial();
    let rules = route_by_rules("compact web-ui", &duplicate_names());
    assert_eq!(rules.action, RouteAction::None);
    assert_eq!(rules.target, None);
    assert_eq!(rules.target_pid, None);
    let (endpoint, server) = fake(
        r#"{"action": "compact", "target": "web-ui"}"#,
        Duration::ZERO,
    );
    let decision = route(
        Some(&endpoint),
        "shrink the api-server context",
        &duplicate_names(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    assert_eq!(decision.refused.as_deref(), Some("target_ambiguous"));
}

#[test]
fn a_rule_hit_never_calls_the_model() {
    let _guard = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let before = connection_attempts();
    let decision = route(
        Some(&endpoint),
        "compact web-ui",
        &sessions(),
        Duration::from_secs(1),
    );
    assert_eq!(connection_attempts(), before);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::Compact);
    assert_eq!(decision.target.as_deref(), Some("web-ui"));
    assert_eq!(decision.target_pid, Some(12));
    assert_eq!(decision.refused, None);
}

#[test]
fn an_explicit_refusal_verb_never_reaches_the_model() {
    let _guard = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
    let before = connection_attempts();
    let decision = route(
        Some(&endpoint),
        "kill the heaviest to free memory",
        &sessions(),
        Duration::from_secs(1),
    );
    assert_eq!(connection_attempts(), before);
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    assert_eq!(decision.refused.as_deref(), Some("out_of_scope_verb"));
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
    assert_eq!(decision.target_pid, Some(11));
    assert_eq!(decision.source, Source::Model);
    assert_eq!(decision.refused, None);
}

#[test]
fn model_none_answer_is_accepted() {
    let _guard = serial();
    let (endpoint, server) = fake(r#"{"action": "none", "target": "none"}"#, Duration::ZERO);
    let decision = route(
        Some(&endpoint),
        "roll this one over, it is getting crowded",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
    assert_eq!(decision.target_pid, None);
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
        "roll this one over, it is getting crowded",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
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
        "roll this one over, it is getting crowded",
        &sessions(),
        Duration::from_secs(5),
    );
    let _request = server.join().unwrap();
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::None);
    assert_eq!(decision.target, None);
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
        "roll this one over, it is getting crowded",
        &sessions(),
        Duration::from_millis(200),
    );
    assert_eq!(decision.source, Source::Rules);
    assert_eq!(decision.action, RouteAction::None);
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
    let command = "roll this one over, it is getting crowded";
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
COMMAND: roll this one over, it is getting crowded";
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

#[test]
fn the_prompt_flattens_control_and_line_separator_characters() {
    let _guard = serial();
    let (endpoint, server) = fake(r#"{"action": "none", "target": "none"}"#, Duration::ZERO);
    let decision = route(
        Some(&endpoint),
        "roll this one over,\u{2028}it is getting crowded\u{0085}",
        &sessions(),
        Duration::from_secs(5),
    );
    let request = server.join().unwrap();
    assert_eq!(decision.source, Source::Model);
    let body = request.split_once("\r\n\r\n").expect("http body").1;
    let sent: Value = serde_json::from_str(body).unwrap();
    let user = sent["messages"][1]["content"].as_str().unwrap();
    assert!(user.contains("COMMAND: roll this one over, it is getting crowded"));
    assert!(!user.contains('\u{2028}'));
    assert!(!user.contains('\u{0085}'));
}
