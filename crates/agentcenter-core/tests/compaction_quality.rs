//! Compaction quality of a Claude transcript: boundary metadata and tool-call
//! re-fetches, all metadata-only.

use agentcenter_core::cockpit::{
    Cockpit, CompactionQuality, CompactionTrigger, Thresholds, Tokens,
};
use agentcenter_core::fixture::TempDir;
use agentcenter_core::overlay::Overlay;
use agentcenter_core::overlay::SessionOverlay;
use agentcenter_core::overlay::transcript::{Format, Transcripts};
use agentcenter_core::{ProcRoot, Registry, Sampler, Snapshot};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const CANARY: &str = "COMPACTION-CANARY-4c1d8e";

fn call(id: &str, name: &str, input: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"requestId\":\"r-{id}\",\"message\":{{\"model\":\"m\",\
         \"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\
         \"input\":{input}}}],\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n"
    )
}

fn boundary(trigger: &str, metadata: &str) -> String {
    format!(
        "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\
         \"compactMetadata\":{{\"trigger\":\"{trigger}\"{metadata}}}}}\n"
    )
}

fn request(id: &str, ctx: u64) -> String {
    format!(
        "{{\"type\":\"assistant\",\"requestId\":\"r-{id}\",\"message\":{{\"model\":\"m\",\
         \"usage\":{{\"input_tokens\":{ctx},\"output_tokens\":1}}}}}}\n"
    )
}

fn write(lines: &[String]) -> (TempDir, std::path::PathBuf) {
    let t = TempDir::new("ac-compaction").unwrap();
    let path = t.path().join("t.jsonl");
    std::fs::write(&path, lines.concat()).unwrap();
    (t, path)
}

#[test]
fn boundaries_carry_pre_post_duration_and_trigger() {
    let (_t, path) = write(&[
        boundary(
            "manual",
            ",\"preTokens\":1000,\"postTokens\":400,\"durationMs\":250",
        ),
        boundary(
            "auto",
            ",\"preTokens\":700,\"postTokens\":300,\"durationMs\":120,\
             \"cumulativeDroppedTokens\":900",
        ),
    ]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    let q = u.compaction;
    assert_eq!((q.manual_count, q.auto_count), (1, 1));
    assert_eq!(
        (
            q.last_pre_tokens,
            q.last_post_tokens,
            q.last_duration_ms,
            q.last_trigger,
        ),
        (700, 300, 120, Some(CompactionTrigger::Auto))
    );
    assert_eq!(q.cumulative_dropped_tokens, 900);
}

#[test]
fn metadata_less_boundary_still_publishes_the_quality() {
    let (_t, path) = write(&[
        call("t1", "Bash", r#"{"command":"ls"}"#),
        "{\"type\":\"system\",\"subtype\":\"compact_boundary\"}\n".to_string(),
        call("t2", "Bash", r#"{"command":"ls"}"#),
        call("t3", "Read", r#"{"file":"a"}"#),
    ]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    let q = u
        .tokens(Format::Claude)
        .unwrap()
        .compaction
        .expect("a boundary publishes the quality even without metadata");
    assert_eq!(q.boundaries_seen, 1);
    assert_eq!((q.manual_count, q.auto_count), (0, 0));
    assert_eq!(q.last_trigger, None);
    assert_eq!(
        (q.total_refetches, q.refetches_after_last_compact),
        (1, 1),
        "refetches after the boundary are still counted"
    );
}

#[test]
fn empty_and_unknown_boundary_metadata_publish_without_panicking() {
    let (_t, path) = write(&[
        call("t1", "Bash", r#"{"command":"ls"}"#),
        "{\"type\":\"system\",\"subtype\":\"compact_boundary\",\
         \"compactMetadata\":{}}\n"
            .to_string(),
        boundary("scheduled", ",\"preTokens\":900,\"postTokens\":300"),
        call("t2", "Read", r#"{"file":"a"}"#),
    ]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    let q = u
        .tokens(Format::Claude)
        .unwrap()
        .compaction
        .expect("quality");
    assert_eq!(q.boundaries_seen, 2);
    assert_eq!((q.manual_count, q.auto_count), (0, 0));
    assert_eq!(q.last_trigger, Some(CompactionTrigger::Unknown));
    assert_eq!((q.last_pre_tokens, q.last_post_tokens), (900, 300));
}

#[test]
fn refetches_count_matching_signatures_after_each_boundary() {
    let (_t, path) = write(&[
        call("t1", "Bash", r#"{"command":"ls"}"#),
        call("t2", "Read", r#"{"file":"a"}"#),
        boundary(
            "manual",
            ",\"preTokens\":100,\"postTokens\":40,\"durationMs\":5",
        ),
        call("t3", "Bash", r#"{"command":"ls"}"#),
        call("t4", "Grep", r#"{"pattern":"x"}"#),
        boundary(
            "auto",
            ",\"preTokens\":60,\"postTokens\":30,\"durationMs\":7,\
             \"cumulativeDroppedTokens\":500",
        ),
        call("t5", "Read", r#"{"file":"a"}"#),
        call("t6", "Edit", r#"{"file":"c"}"#),
    ]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    let q = u.tokens(Format::Claude).unwrap().compaction.unwrap();
    assert_eq!((q.total_refetches, q.refetches_after_last_compact), (2, 1));
    assert_eq!((q.manual_count, q.auto_count), (1, 1));
    assert_eq!(
        (q.last_pre_tokens, q.last_post_tokens, q.last_duration_ms),
        (60, 30, 7)
    );
    assert_eq!(q.cumulative_dropped_tokens, 500);
}

#[test]
fn summary_and_tool_arguments_never_reach_debug_or_json() {
    let (_t, path) = write(&[
        format!(
            "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\
             \"compact_summary\":\"{CANARY}\",\"compactMetadata\":{{\
             \"trigger\":\"auto\",\"preTokens\":1000,\"postTokens\":400,\
             \"summary\":\"{CANARY}\"}}}}\n"
        ),
        format!(
            "{{\"type\":\"user\",\"isCompactSummary\":true,\"message\":{{\
             \"role\":\"user\",\"content\":\"{CANARY} summary text\"}}}}\n"
        ),
        call("t1", "Bash", &format!(r#"{{"command":"echo {CANARY}"}}"#)),
    ]);
    let u = Transcripts::read_file(&path, Format::Claude).unwrap();
    assert!(!format!("{u:?}").contains(CANARY));
    let tokens = u.tokens(Format::Claude).unwrap();
    let cockpit = Cockpit::compute(&Thresholds::default(), &tokens, None, None);
    assert!(!format!("{cockpit:?}").contains(CANARY));
    assert!(!serde_json::to_string(&cockpit).unwrap().contains(CANARY));
    assert_eq!(cockpit.compaction.unwrap().total_refetches, 0);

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

#[test]
fn snapshot_json_without_the_compaction_field_still_reads() {
    let root =
        ProcRoot::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/proc/nested"));
    let mut snap = Sampler::new(Registry::default()).tick(&root).unwrap();
    let quality = CompactionQuality {
        boundaries_seen: 3,
        manual_count: 2,
        auto_count: 1,
        last_pre_tokens: 900,
        last_post_tokens: 300,
        last_duration_ms: 40,
        last_trigger: Some(CompactionTrigger::Manual),
        cumulative_dropped_tokens: 1_800,
        total_refetches: 5,
        refetches_after_last_compact: 2,
    };
    let t = Tokens {
        input: 10_000,
        ctx: 120_000,
        window: 200_000,
        compaction: Some(quality),
        ..Default::default()
    };
    snap.sessions[0].overlay = Some(SessionOverlay {
        cockpit: Some(Cockpit::compute(&Thresholds::default(), &t, None, None)),
        ..Default::default()
    });
    let mut v = serde_json::to_value(&snap).unwrap();
    assert_eq!(
        v["sessions"][0]["overlay"]["cockpit"]["compaction"]["manual_count"],
        2
    );
    v["sessions"][0]["overlay"]["cockpit"]
        .as_object_mut()
        .unwrap()
        .remove("compaction");
    let back: Snapshot = serde_json::from_value(v).unwrap();
    let o = back.sessions[0].overlay.as_ref().unwrap();
    assert!(o.cockpit.as_ref().unwrap().compaction.is_none());

    let plain = Cockpit::compute(&Thresholds::default(), &Tokens::default(), None, None);
    let v = serde_json::to_value(plain).unwrap();
    assert!(v.get("compaction").is_none(), "None fica fora do JSON");
}

#[test]
fn transcript_refresh_publishes_the_compaction_quality() {
    let t = TempDir::new("ac-compaction-overlay").unwrap();
    let root = t.path().join("claude");
    let dir = root.join("-home-dev-app");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("sid-1.jsonl"),
        [
            call("t1", "Bash", r#"{"command":"ls"}"#),
            boundary(
                "auto",
                ",\"preTokens\":800,\"postTokens\":200,\"durationMs\":30",
            ),
            call("t2", "Bash", r#"{"command":"ls"}"#),
            call("t3", "Read", r#"{"file":"b"}"#),
        ]
        .concat(),
    )
    .unwrap();
    let roots = agentcenter_core::overlay::transcript::Roots {
        claude: Some(root),
        ..Default::default()
    };
    let fp = agentcenter_core::fixture::FakeProc::create(t.path().join("proc")).unwrap();
    let mut session = agentcenter_core::session::Session::aggregate(
        "claude".into(),
        agentcenter_core::adapters::AgentRole::Agent,
        7,
        1,
        Vec::new(),
    );
    session.cwd = Some("/home/dev/app".into());
    session.overlay = Some(SessionOverlay {
        agent_session_id: Some("sid-1".into()),
        ..Default::default()
    });
    let proc = fp.proc_root();
    let tr = Transcripts::new(roots, proc).with_refresh(Duration::ZERO);
    for _ in 0..2 {
        tr.begin_tick();
        let mut overlay = session.overlay.take().unwrap_or_default();
        tr.enrich(&session, &mut overlay);
        session.overlay = Some(overlay);
    }
    let cockpit = session
        .overlay
        .as_ref()
        .and_then(|o| o.cockpit.as_ref())
        .expect("cockpit after the scan");
    let q = cockpit.compaction.expect("compaction quality");
    assert_eq!((q.auto_count, q.manual_count), (1, 0));
    assert_eq!((q.last_pre_tokens, q.last_post_tokens), (800, 200));
    assert_eq!((q.total_refetches, q.refetches_after_last_compact), (1, 1));
}

fn tick(tr: &Transcripts, session: &mut agentcenter_core::session::Session) {
    tr.begin_tick();
    let mut overlay = session.overlay.take().unwrap_or_default();
    tr.enrich(session, &mut overlay);
    session.overlay = Some(overlay);
}

fn quality(session: &agentcenter_core::session::Session) -> CompactionQuality {
    session
        .overlay
        .as_ref()
        .and_then(|o| o.cockpit.as_ref())
        .and_then(|c| c.compaction)
        .expect("compaction quality")
}

#[test]
fn boundary_without_post_tokens_is_inferred_on_the_next_tick() {
    let t = TempDir::new("ac-compaction-incremental").unwrap();
    let root = t.path().join("claude");
    let dir = root.join("-home-dev-app");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sid-1.jsonl");
    std::fs::write(
        &file,
        [
            call("t1", "Bash", r#"{"command":"ls"}"#),
            boundary("auto", ",\"preTokens\":800"),
        ]
        .concat(),
    )
    .unwrap();
    let roots = agentcenter_core::overlay::transcript::Roots {
        claude: Some(root),
        ..Default::default()
    };
    let fp = agentcenter_core::fixture::FakeProc::create(t.path().join("proc")).unwrap();
    let mut session = agentcenter_core::session::Session::aggregate(
        "claude".into(),
        agentcenter_core::adapters::AgentRole::Agent,
        7,
        1,
        Vec::new(),
    );
    session.cwd = Some("/home/dev/app".into());
    session.overlay = Some(SessionOverlay {
        agent_session_id: Some("sid-1".into()),
        ..Default::default()
    });
    let tr = Transcripts::new(roots, fp.proc_root()).with_refresh(Duration::ZERO);

    tick(&tr, &mut session);
    let q = quality(&session);
    assert_eq!(q.boundaries_seen, 1);
    assert_eq!((q.last_pre_tokens, q.last_post_tokens), (800, 0));
    assert_eq!(q.cumulative_dropped_tokens, 0);

    let first = request("after", 300);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(first.as_bytes())
        .unwrap();
    tick(&tr, &mut session);
    let q = quality(&session);
    assert_eq!(q.last_post_tokens, 300, "context of the first request");
    assert_eq!(q.cumulative_dropped_tokens, 500, "800 - 300");
}
