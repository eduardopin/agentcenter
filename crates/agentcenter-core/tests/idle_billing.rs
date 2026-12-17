//! Idle-but-billing signals from Claude transcript metadata: timestamps and
//! counters only, never prompt or answer text.

use agentcenter_core::cockpit::{
    Cockpit, IDLE_SUBAGENT_CAP, IdleBilling, IdleBillingReason, Loops, SUBAGENT_ORPHAN_TTL_MS,
    Thresholds,
};
use agentcenter_core::fixture::TempDir;
use agentcenter_core::overlay::SessionOverlay;
use agentcenter_core::overlay::transcript::{Format, Transcripts, civil_from_days};
use agentcenter_core::{ProcRoot, Registry, Sampler};
use std::path::{Path, PathBuf};

const CANARY: &str = "IDLE-BILLING-CANARY-9d2f4a";
const T0: u64 = 1_792_205_608_000;
const MIN: u64 = 60_000;

/// `ms` since the epoch as the ISO timestamp a transcript uses.
fn iso(ms: u64) -> String {
    let secs = ms / 1_000;
    let millis = ms % 1_000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

fn user_prompt(at: u64, text: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"user\",\
         \"content\":\"{text}\"}}}}\n",
        iso(at)
    )
}

fn assistant(id: &str, at: u64) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"requestId\":\"{id}\",\
         \"message\":{{\"model\":\"m\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}],\
         \"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n",
        iso(at)
    )
}

fn assistant_stop(id: &str, at: u64, stop: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"requestId\":\"{id}\",\
         \"message\":{{\"model\":\"m\",\"content\":[{{\"type\":\"text\",\"text\":\"x\"}}],\
         \"stop_reason\":\"{stop}\",\
         \"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n",
        iso(at)
    )
}

fn synthetic(id: &str, at: u64) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"requestId\":\"{id}\",\
         \"message\":{{\"model\":\"<synthetic>\",\"usage\":{{\"input_tokens\":10,\
         \"output_tokens\":1}}}}}}\n",
        iso(at)
    )
}

fn zero_usage(id: &str, at: u64) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"requestId\":\"{id}\",\
         \"message\":{{\"model\":\"m\",\"usage\":{{\"input_tokens\":0,\
         \"output_tokens\":0}}}}}}\n",
        iso(at)
    )
}

fn scheduled(at: u64, payload: &str) -> String {
    format!(
        "{{\"type\":\"system\",\"subtype\":\"scheduled_task_fire\",\
         \"timestamp\":\"{}\",\"payload\":\"{payload}\"}}\n",
        iso(at)
    )
}

fn stop_hook_pending(at: u64, output: &str) -> String {
    format!(
        "{{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\
         \"timestamp\":\"{}\",\"hookEvent\":\"Stop\",\"preventedContinuation\":false,\
         \"hasOutput\":true,\"output\":\"{output}\"}}\n",
        iso(at)
    )
}

fn stop_hook_prevented(at: u64, output: &str) -> String {
    format!(
        "{{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\
         \"timestamp\":\"{}\",\"hookEvent\":\"Stop\",\"preventedContinuation\":true,\
         \"hasOutput\":true,\"output\":\"{output}\"}}\n",
        iso(at)
    )
}

fn stop_hook_quiet(at: u64, output: &str) -> String {
    format!(
        "{{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\
         \"timestamp\":\"{}\",\"hookEvent\":\"Stop\",\"preventedContinuation\":false,\
         \"hasOutput\":false,\"output\":\"{output}\"}}\n",
        iso(at)
    )
}

fn subagent_start(name: &str, id: &str, at: u64, prompt: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"assistant\",\
         \"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\
         \"input\":{{\"prompt\":\"{prompt}\"}}}}]}}}}\n",
        iso(at)
    )
}

fn subagent_result(id: &str, at: u64, output: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"user\",\
         \"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",\
         \"content\":\"{output}\"}}]}}}}\n",
        iso(at)
    )
}

fn task_notification(at: u64, text: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"user\",\
         \"content\":\"<task-notification>{text}</task-notification>\"}}}}\n",
        iso(at)
    )
}

fn task_notification_block(at: u64, text: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"role\":\"user\",\
         \"content\":[{{\"type\":\"text\",\
         \"text\":\"<task-notification>{text}</task-notification>\"}}]}}}}\n",
        iso(at)
    )
}

fn write(lines: &[String]) -> (TempDir, PathBuf) {
    let t = TempDir::new("ac-idle-billing").unwrap();
    let path = t.path().join("t.jsonl");
    std::fs::write(&path, lines.concat()).unwrap();
    (t, path)
}

fn read(lines: &[String]) -> agentcenter_core::overlay::transcript::Usage {
    let (_t, path) = write(lines);
    Transcripts::read_file(&path, Format::Claude).unwrap()
}

#[test]
fn background_requests_are_billing_without_a_recent_prompt() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        assistant_stop("r0", T0 + 10_000, "end_turn"),
        assistant("r1", T0 + 5 * MIN),
        assistant("r2", T0 + 6 * MIN),
        assistant("r3", T0 + 7 * MIN),
    ]);
    let now = T0 + 8 * MIN;
    let billing = u.idle.billing(now).expect("signals observed");
    assert!(billing.active);
    assert_eq!(billing.since_last_user_prompt_ms, Some(8 * MIN));
    assert_eq!(billing.requests_since_user_prompt, 4);
    assert!((billing.requests_per_min - 0.6).abs() < 1e-9);
    assert!(billing.requests_per_min.is_finite());
    assert_eq!(billing.reasons, vec![IdleBillingReason::BackgroundRequests]);
}

#[test]
fn an_open_tool_loop_turn_is_not_background_spend() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        assistant_stop("r1", T0 + 30_000, "tool_use"),
        assistant_stop("r2", T0 + 90_000, "tool_use"),
        assistant_stop("r3", T0 + 150_000, "tool_use"),
        assistant_stop("r4", T0 + 180_000, "tool_use"),
    ]);
    let billing = u.idle.billing(T0 + 190_000).expect("signals observed");
    assert!(!billing.active);
    assert!(billing.reasons.is_empty());
    assert_eq!(billing.requests_per_min, 0.0);
    assert_eq!(billing.requests_since_user_prompt, 4);
}

#[test]
fn scheduled_task_fires_are_counted_and_report_their_signal() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        scheduled(T0 + 10 * MIN, "canary payload"),
    ]);
    let billing = u
        .idle
        .billing(T0 + 10 * MIN + 1_000)
        .expect("signals observed");
    assert!(billing.active);
    assert_eq!(billing.scheduled_task_fires, 1);
    assert_eq!(billing.reasons, vec![IdleBillingReason::ScheduledTaskFire]);
    assert_eq!(billing.requests_per_min, 0.0);
}

#[test]
fn live_subagent_is_counted_until_its_result_arrives() {
    let open = read(&[
        user_prompt(T0, "canary prompt"),
        subagent_start("Task", "agent-1", T0 + 3 * MIN, "canary subagent prompt"),
    ]);
    let billing = open.idle.billing(T0 + 4 * MIN).expect("signals observed");
    assert!(billing.active);
    assert_eq!(billing.live_subagents, 1);
    assert_eq!(billing.reasons, vec![IdleBillingReason::LiveSubagents]);

    let closed = read(&[
        user_prompt(T0, "canary prompt"),
        subagent_start("Task", "agent-1", T0 + 3 * MIN, "canary subagent prompt"),
        subagent_result("agent-1", T0 + 3 * MIN + 30_000, "canary answer"),
    ]);
    let billing = closed.idle.billing(T0 + 4 * MIN).expect("signals observed");
    assert_eq!(billing.live_subagents, 0);
    assert!(!billing.active);
    assert!(billing.reasons.is_empty());
    assert_eq!(
        billing.since_last_user_prompt_ms,
        Some(4 * MIN),
        "a tool result is not a human prompt"
    );
}

#[test]
fn agent_and_task_calls_are_both_tracked_and_their_results_close_them() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        subagent_start("Agent", "agent-a", T0 + 3 * MIN, "canary agent prompt"),
        subagent_start("Task", "agent-t", T0 + 3 * MIN, "canary task prompt"),
    ]);
    let billing = u.idle.billing(T0 + 4 * MIN).expect("signals observed");
    assert_eq!(billing.live_subagents, 2);

    let u = read(&[
        user_prompt(T0, "canary prompt"),
        subagent_start("Agent", "agent-a", T0 + 3 * MIN, "canary agent prompt"),
        subagent_start("Task", "agent-t", T0 + 3 * MIN, "canary task prompt"),
        subagent_result("agent-a", T0 + 3 * MIN + 30_000, "canary answer"),
    ]);
    let billing = u.idle.billing(T0 + 4 * MIN).expect("signals observed");
    assert_eq!(billing.live_subagents, 1);
}

#[test]
fn live_subagents_are_capped_by_evicting_the_oldest_entry() {
    let mut lines = vec![user_prompt(T0, "canary prompt")];
    for i in 0..300 {
        lines.push(subagent_start(
            "Task",
            &format!("agent-{i}"),
            T0 + 3 * MIN,
            "x",
        ));
    }
    let billing = read(&lines).idle.billing(T0 + 4 * MIN).unwrap();
    assert_eq!(billing.live_subagents, IDLE_SUBAGENT_CAP as u32);

    let mut newest_closed = lines.clone();
    newest_closed.push(subagent_result(
        "agent-299",
        T0 + 3 * MIN + 30_000,
        "closed",
    ));
    let billing = read(&newest_closed).idle.billing(T0 + 4 * MIN).unwrap();
    assert_eq!(
        billing.live_subagents,
        IDLE_SUBAGENT_CAP as u32 - 1,
        "the newest call is tracked and its result closes it"
    );

    let mut evicted = lines.clone();
    evicted.push(subagent_result("agent-0", T0 + 3 * MIN + 30_000, "evicted"));
    let billing = read(&evicted).idle.billing(T0 + 4 * MIN).unwrap();
    assert_eq!(
        billing.live_subagents, IDLE_SUBAGENT_CAP as u32,
        "an evicted call's result changes nothing"
    );
}

#[test]
fn orphaned_subagents_expire_after_the_ttl() {
    let lines = vec![
        user_prompt(T0, "canary prompt"),
        subagent_start("Agent", "agent-1", T0 + 3 * MIN, "canary prompt"),
    ];
    let u = read(&lines);
    let fresh = u.idle.billing(T0 + 4 * MIN).unwrap();
    assert_eq!(fresh.live_subagents, 1);

    let orphan = u
        .idle
        .billing(T0 + 3 * MIN + SUBAGENT_ORPHAN_TTL_MS + 1)
        .unwrap();
    assert_eq!(orphan.live_subagents, 0);
    assert!(!orphan.active);
    assert!(orphan.reasons.is_empty());
}

#[test]
fn a_normal_turn_with_its_reply_is_not_billing_after_the_quiet_threshold() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        assistant("r1", T0 + 10_000),
    ]);
    let billing = u.idle.billing(T0 + 3 * MIN).expect("signals observed");
    assert!(!billing.active);
    assert!(billing.reasons.is_empty());
    assert_eq!(billing.requests_since_user_prompt, 1);
    assert_eq!(billing.requests_per_min, 0.0);
    assert_eq!(billing.since_last_user_prompt_ms, Some(3 * MIN));
}

#[test]
fn stop_hook_continuations_are_counted_and_report_their_signal() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_pending(T0 + 10 * MIN, "canary hook output"),
        assistant("r1", T0 + 10 * MIN + 500),
    ]);
    let billing = u
        .idle
        .billing(T0 + 10 * MIN + 1_000)
        .expect("signals observed");
    assert!(billing.active);
    assert_eq!(billing.stop_hook_continuations, 1);
    assert_eq!(
        billing.reasons,
        vec![
            IdleBillingReason::BackgroundRequests,
            IdleBillingReason::StopHookContinuation
        ]
    );
}

#[test]
fn a_prevented_continuation_is_a_halt_not_a_continuation() {
    let prevented = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_prevented(T0 + 10 * MIN, "canary hook output"),
        assistant("r1", T0 + 10 * MIN + 500),
    ]);
    let billing = prevented.idle.billing(T0 + 10 * MIN + 1_000).unwrap();
    assert_eq!(billing.stop_hook_continuations, 0);
    assert_eq!(billing.reasons, vec![IdleBillingReason::BackgroundRequests]);

    let explicit = read(&[
        user_prompt(T0, "canary prompt"),
        format!(
            "{{\"type\":\"system\",\"subtype\":\"stop_hook_continuation\",\
             \"timestamp\":\"{}\",\"hookEvent\":\"Stop\",\"preventedContinuation\":false}}\n",
            iso(T0 + 10 * MIN)
        ),
    ]);
    let billing = explicit.idle.billing(T0 + 10 * MIN + 1_000).unwrap();
    assert_eq!(billing.stop_hook_continuations, 1);
    assert!(
        billing
            .reasons
            .contains(&IdleBillingReason::StopHookContinuation)
    );

    let blocked = read(&[
        user_prompt(T0, "canary prompt"),
        format!(
            "{{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\
             \"timestamp\":\"{}\",\"hookEvent\":\"Stop\",\"preventedContinuation\":false,\
             \"decision\":\"block\",\"hasOutput\":false}}\n",
            iso(T0 + 10 * MIN)
        ),
    ]);
    let billing = blocked.idle.billing(T0 + 10 * MIN + 1_000).unwrap();
    assert_eq!(billing.stop_hook_continuations, 1);
    assert!(
        billing
            .reasons
            .contains(&IdleBillingReason::StopHookContinuation)
    );

    let confirmed = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_pending(T0 + 10 * MIN, "canary hook output"),
        assistant("r1", T0 + 10 * MIN + 500),
    ]);
    let billing = confirmed.idle.billing(T0 + 10 * MIN + 1_000).unwrap();
    assert_eq!(billing.stop_hook_continuations, 1);

    let unconfirmed = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_pending(T0 + 10 * MIN, "canary hook output"),
    ]);
    let billing = unconfirmed.idle.billing(T0 + 11 * MIN).unwrap();
    assert_eq!(billing.stop_hook_continuations, 0);
}

#[test]
fn a_normal_stop_hook_summary_is_never_a_continuation() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_quiet(T0 + 10 * MIN, "canary hook output"),
    ]);
    let billing = u
        .idle
        .billing(T0 + 10 * MIN + 1_000)
        .expect("signals observed");
    assert!(!billing.active);
    assert_eq!(billing.stop_hook_continuations, 0);
    assert!(billing.reasons.is_empty());

    let only = read(&[stop_hook_quiet(T0 + 10 * MIN, "canary hook output")]);
    assert!(only.idle.billing(T0 + 11 * MIN).is_none());
}

#[test]
fn a_stop_hook_summary_with_output_waits_for_the_request_it_caused() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_pending(T0 + 10 * MIN, "canary hook output"),
    ]);
    let billing = u.idle.billing(T0 + 11 * MIN).unwrap();
    assert_eq!(billing.stop_hook_continuations, 0);

    let prompted = read(&[
        user_prompt(T0, "canary prompt"),
        stop_hook_pending(T0 + 10 * MIN, "canary hook output"),
        user_prompt(T0 + 10 * MIN + 100, "next prompt"),
        assistant("r1", T0 + 10 * MIN + 200),
    ]);
    let billing = prompted.idle.billing(T0 + 10 * MIN + 1_000).unwrap();
    assert_eq!(billing.stop_hook_continuations, 0);
}

#[test]
fn a_task_notification_does_not_reset_the_human_prompt() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        task_notification(T0 + 5 * MIN, CANARY),
        task_notification_block(T0 + 6 * MIN, CANARY),
        assistant("r1", T0 + 7 * MIN),
    ]);
    assert_eq!(u.idle.last_user_prompt_ms, Some(T0));
    let billing = u.idle.billing(T0 + 8 * MIN).expect("signals observed");
    assert!(billing.active);
    assert_eq!(billing.reasons, vec![IdleBillingReason::BackgroundRequests]);
    assert_eq!(billing.since_last_user_prompt_ms, Some(8 * MIN));
    assert!(!format!("{u:?}").contains(CANARY));
    let tokens = u.tokens(Format::Claude).unwrap();
    assert!(!format!("{tokens:?}").contains(CANARY));
}

#[test]
fn an_active_human_conversation_is_not_idle_billing() {
    let now = T0 + 60 * MIN;
    let u = read(&[
        user_prompt(now - 30_000, "canary prompt"),
        assistant("r1", now - 20_000),
    ]);
    let billing = u.idle.billing(now).expect("signals observed");
    assert!(!billing.active);
    assert!(billing.reasons.is_empty());
    assert_eq!(billing.requests_since_user_prompt, 1);
    assert_eq!(billing.requests_per_min, 0.0);
    assert_eq!(billing.since_last_user_prompt_ms, Some(30_000));
}

#[test]
fn a_truly_idle_session_is_not_idle_billing() {
    let now = T0 + 120 * MIN;
    let u = read(&[
        user_prompt(now - 60 * MIN, "canary prompt"),
        assistant("r1", now - 59 * MIN),
    ]);
    let billing = u.idle.billing(now).expect("signals observed");
    assert!(!billing.active);
    assert!(billing.reasons.is_empty());
    assert_eq!(billing.requests_since_user_prompt, 1);
    assert_eq!(billing.requests_per_min, 0.0);
    assert_eq!(billing.since_last_user_prompt_ms, Some(60 * MIN));
}

#[test]
fn synthetic_and_zero_usage_lines_never_start_billing() {
    let now = T0 + 60 * MIN;
    let u = read(&[
        user_prompt(now - 10 * MIN, "canary prompt"),
        synthetic("s1", now - 9 * MIN),
        zero_usage("z1", now - 8 * MIN),
    ]);
    let billing = u.idle.billing(now).expect("signals observed");
    assert!(!billing.active);
    assert_eq!(billing.requests_since_user_prompt, 0);
    assert_eq!(billing.requests_per_min, 0.0);
    assert!(billing.reasons.is_empty());
}

#[test]
fn a_transcript_without_any_idle_signal_publishes_none() {
    let (_t, path) = write(&[]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    assert!(u.idle.billing(T0).is_none());
    let tokens = agentcenter_core::cockpit::Tokens::default();
    let cockpit = Cockpit::compute_with_loops_at(
        &Thresholds::default(),
        &tokens,
        Loops::default(),
        None,
        None,
        T0,
    );
    assert!(cockpit.idle_billing.is_none());
}

#[test]
fn the_cockpit_carries_the_billing_verdict() {
    let u = read(&[
        user_prompt(T0, "canary prompt"),
        assistant("r1", T0 + 5 * MIN),
        assistant("r2", T0 + 6 * MIN),
    ]);
    let now = T0 + 8 * MIN;
    let tokens = u.tokens(Format::Claude).unwrap();
    let cockpit = Cockpit::compute_with_loops_at(
        &Thresholds::default(),
        &tokens,
        Loops::default(),
        None,
        None,
        now,
    );
    assert_eq!(cockpit.idle_billing, u.idle.billing(now));
    assert!(cockpit.idle_billing.as_ref().unwrap().active);
}

#[test]
fn older_snapshots_and_unknown_reasons_still_deserialize() {
    let json = serde_json::json!({"name": "x"});
    let overlay: SessionOverlay = serde_json::from_value(json).unwrap();
    assert!(overlay.cockpit.is_none());

    let u = read(&[
        user_prompt(T0, "canary prompt"),
        assistant("r1", T0 + 5 * MIN),
    ]);
    let tokens = u.tokens(Format::Claude).unwrap();
    let cockpit = Cockpit::compute_with_loops_at(
        &Thresholds::default(),
        &tokens,
        Loops::default(),
        None,
        None,
        T0 + 8 * MIN,
    );
    let mut value = serde_json::to_value(&cockpit).unwrap();
    assert!(value.get("idle_billing").is_some());
    value.as_object_mut().unwrap().remove("idle_billing");
    let back: Cockpit = serde_json::from_value(value).unwrap();
    assert!(back.idle_billing.is_none());

    let reason: IdleBillingReason = serde_json::from_str("\"future_signal\"").unwrap();
    assert_eq!(reason, IdleBillingReason::Unknown);
    let billing: IdleBilling = serde_json::from_str("{\"reasons\":[\"future_signal\"]}").unwrap();
    assert_eq!(billing.reasons, vec![IdleBillingReason::Unknown]);
}

#[test]
fn idle_billing_reasons_accept_any_json_value() {
    let reasons: Vec<IdleBillingReason> =
        serde_json::from_str(r#"["background_requests","future_reason",42,{"v":1},null]"#).unwrap();
    assert_eq!(
        reasons,
        vec![
            IdleBillingReason::BackgroundRequests,
            IdleBillingReason::Unknown,
            IdleBillingReason::Unknown,
            IdleBillingReason::Unknown,
            IdleBillingReason::Unknown
        ]
    );
}

#[test]
fn message_content_never_reaches_debug_or_json() {
    let lines = [
        user_prompt(T0, CANARY),
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"requestId\":\"r1\",\
             \"message\":{{\"model\":\"m\",\"content\":[{{\"type\":\"text\",\"text\":\"{CANARY}\"}}],\
             \"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n",
            iso(T0 + MIN)
        ),
        scheduled(T0 + 2 * MIN, CANARY),
        stop_hook_pending(T0 + 3 * MIN, CANARY),
        task_notification(T0 + 3 * MIN + 30_000, CANARY),
        task_notification_block(T0 + 3 * MIN + 31_000, CANARY),
        subagent_start("Agent", "agent-1", T0 + 4 * MIN, CANARY),
        subagent_result("agent-1", T0 + 4 * MIN + 30_000, CANARY),
        subagent_start("Task", "agent-2", T0 + 4 * MIN + 40_000, CANARY),
    ];
    let (_t, path) = write(&lines);
    assert!(std::fs::read_to_string(&path).unwrap().contains(CANARY));
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    assert!(!format!("{u:?}").contains(CANARY));
    let tokens = u.tokens(Format::Claude).unwrap();
    assert!(!format!("{tokens:?}").contains(CANARY));
    let cockpit = Cockpit::compute_with_loops_at(
        &Thresholds::default(),
        &tokens,
        Loops::default(),
        None,
        None,
        T0 + 5 * MIN,
    );
    assert!(cockpit.idle_billing.as_ref().unwrap().active);
    assert!(!format!("{cockpit:?}").contains(CANARY));
    assert!(!serde_json::to_string(&cockpit).unwrap().contains(CANARY));

    let root =
        ProcRoot::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/proc/nested"));
    let mut snap = Sampler::new(Registry::default()).tick(&root).unwrap();
    snap.sessions[0].overlay = Some(SessionOverlay {
        cockpit: Some(cockpit),
        ..Default::default()
    });
    assert!(!format!("{snap:?}").contains(CANARY));
    assert!(!serde_json::to_string(&snap).unwrap().contains(CANARY));
}
