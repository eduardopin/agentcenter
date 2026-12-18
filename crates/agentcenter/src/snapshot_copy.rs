//! File > Copy Snapshot as JSON: the current snapshot, pretty-printed, on the
//! clipboard.
//!
//! The action has no accelerator on purpose: it is a menu command, and the
//! shortcuts contract stays the one `shortcuts.rs` publishes. The JSON is the
//! same document the CLI writes, with metadata only: no prompt, transcript or
//! tool output reaches it. After a sampler error the last good snapshot stays
//! available to copy.

use adw::prelude::*;
use agentcenter_core::Snapshot;
use gtk::gio;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Menu action that copies the snapshot.
pub const ACTION: &str = "win.copy-snapshot-json";

/// Action name registered on the window (the part after `win.`).
pub const ACTION_NAME: &str = "copy-snapshot-json";

const NO_SNAPSHOT: &str = "No snapshot available to copy yet.";
const SERIALIZE_FAILED: &str = "Could not serialize snapshot as JSON.";

/// The snapshot as the CLI writes it: the same schema, pretty-printed.
pub fn format_snapshot_json(snapshot: &Snapshot) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(snapshot)
}

/// Toast text naming what reached the clipboard: session count and size.
pub fn toast_message(snapshot: &Snapshot, bytes: usize) -> String {
    let sessions = match snapshot.sessions.len() {
        1 => "1 session".to_string(),
        n => format!("{n} sessions"),
    };
    format!("Copied snapshot JSON ({sessions}, {})", size_label(bytes))
}

/// `420 B`, `1.2 KB`, `48.3 KB`, `1.5 MB` (1024-byte units, one decimal).
///
/// A KB figure that would round to `1024.0` is promoted to MB: 1_048_575 bytes
/// reads `1.0 MB`, never `1024.0 KB`.
fn size_label(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const KB_PROMOTES_TO_MB: f64 = 1023.95;
    if (bytes as f64) < KB {
        format!("{bytes} B")
    } else if (bytes as f64) < KB * KB_PROMOTES_TO_MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB))
    }
}

/// Installs `win.copy-snapshot-json` on the window.
pub fn install(
    window: &adw::ApplicationWindow,
    last: &Rc<RefCell<Option<Arc<Snapshot>>>>,
    toasts: &adw::ToastOverlay,
) {
    let action = gio::SimpleAction::new(ACTION_NAME, None);
    let weak = window.downgrade();
    let weak_toasts = toasts.downgrade();
    let last = last.clone();
    let previous: Rc<RefCell<Option<gtk::glib::WeakRef<adw::Toast>>>> = Rc::default();
    action.connect_activate(move |_, _| {
        let (Some(window), Some(toasts)) = (weak.upgrade(), weak_toasts.upgrade()) else {
            return;
        };
        let snapshot = last.borrow().clone();
        let message = match snapshot.as_deref() {
            None => NO_SNAPSHOT.to_string(),
            Some(snap) => match format_snapshot_json(snap) {
                Ok(json) => {
                    window.clipboard().set_text(&json);
                    toast_message(snap, json.len())
                }
                Err(_) => SERIALIZE_FAILED.to_string(),
            },
        };
        if let Some(prev) = previous.borrow_mut().take().and_then(|p| p.upgrade()) {
            prev.dismiss();
        }
        let toast = adw::Toast::new(&message);
        toasts.add_toast(toast.clone());
        *previous.borrow_mut() = Some(toast.downgrade());
    });
    gtk::prelude::ActionMapExt::add_action(window, &action);
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentcenter_core::fixture::{FakeProc, FakeProcess, TempDir};
    use agentcenter_core::overlay::claude_state::ClaudeState;
    use agentcenter_core::overlay::transcript::claude::slug;
    use agentcenter_core::overlay::transcript::{Roots, Transcripts, civil_from_days};
    use agentcenter_core::overlay::{self, Overlay};
    use agentcenter_core::snapshot::SNAPSHOT_SCHEMA_VERSION;
    use agentcenter_core::{Frame, Registry, Sampler};
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    fn snap_of(name: &str) -> Snapshot {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/snapshots")
            .join(name);
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn format_snapshot_json_is_pretty_and_round_trips() {
        let snapshot = snap_of("uma.json");
        let json = format_snapshot_json(&snapshot).unwrap();
        assert!(json.contains("\n  \"schema_version\": "), "{json}");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["schema_version"], SNAPSHOT_SCHEMA_VERSION);
        let back: Snapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.sessions.len(), snapshot.sessions.len());
        assert_eq!(
            back.sessions.iter().map(|s| s.pid).collect::<Vec<_>>(),
            snapshot.sessions.iter().map(|s| s.pid).collect::<Vec<_>>()
        );
    }

    #[test]
    fn toast_message_names_the_count_and_the_size() {
        let one = snap_of("uma.json");
        let forty = snap_of("tipico-40.json");
        let mut none = one.clone();
        none.sessions.clear();
        assert_eq!(
            toast_message(&one, 420),
            "Copied snapshot JSON (1 session, 420 B)"
        );
        assert_eq!(
            toast_message(&none, 420),
            "Copied snapshot JSON (0 sessions, 420 B)"
        );
        assert_eq!(
            toast_message(&one, 1_229),
            "Copied snapshot JSON (1 session, 1.2 KB)"
        );
        assert_eq!(
            toast_message(&forty, 49_459),
            "Copied snapshot JSON (40 sessions, 48.3 KB)"
        );
        assert_eq!(
            toast_message(&one, 1_048_575),
            "Copied snapshot JSON (1 session, 1.0 MB)"
        );
        assert_eq!(
            toast_message(&one, 1_572_864),
            "Copied snapshot JSON (1 session, 1.5 MB)"
        );
    }

    fn app(id: &str) -> adw::Application {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id(id)
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        app
    }

    fn pump_until(done: impl Fn() -> bool) -> bool {
        pump_within(Duration::from_secs(5), done)
    }

    fn pump_within(limit: Duration, done: impl Fn() -> bool) -> bool {
        let context = gtk::glib::MainContext::default();
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    /// Drains pending events for a short while, so a closing window and its
    /// dismissed toast leave no frame behind for the next test.
    fn drain() {
        let context = gtk::glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_millis(300);
        while std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Closes the window and drains, the way every GTK test here must end.
    fn close_and_drain(window: &crate::window::Window) {
        window.window.close();
        drain();
    }

    fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut out = vec![root.clone()];
        let mut child = root.first_child();
        while let Some(widget) = child {
            out.extend(descendants(&widget));
            child = widget.next_sibling();
        }
        out
    }

    /// Every mapped label under the window's content, the `adw::ToastOverlay`
    /// included: what the user actually reads.
    fn visible_labels(window: &adw::ApplicationWindow) -> Vec<String> {
        window
            .content()
            .map(|content| {
                descendants(&content)
                    .into_iter()
                    .filter(|w| w.is_mapped())
                    .filter_map(|w| w.downcast::<gtk::Label>().ok())
                    .map(|l| l.label().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Reads the clipboard, bounded to 5 s: Broadway answers the local
    /// selection without waiting on another process. A read that fails is a
    /// failure, not an empty clipboard.
    fn clipboard_text(window: &adw::ApplicationWindow) -> String {
        let read: Rc<RefCell<Option<Result<String, String>>>> = Rc::default();
        let done = read.clone();
        window
            .clipboard()
            .read_text_async(None::<&gio::Cancellable>, move |res| {
                *done.borrow_mut() = Some(match res {
                    Ok(Some(text)) => Ok(text.to_string()),
                    Ok(None) => Ok(String::new()),
                    Err(err) => Err(err.to_string()),
                });
            });
        assert!(
            pump_until(|| read.borrow().is_some()),
            "clipboard read never answered"
        );
        match read.borrow().clone().expect("answered above") {
            Ok(text) => text,
            Err(err) => panic!("clipboard read failed: {err}"),
        }
    }

    fn open_window(app: &adw::Application) -> crate::window::Window {
        let window = crate::window::Window::new(
            app,
            false,
            &crate::prefs::Prefs::from_source(None, None),
            |_| {},
        );
        window.window.present();
        window
    }

    fn activate(window: &adw::ApplicationWindow) {
        gtk::prelude::WidgetExt::activate_action(window, ACTION, None)
            .expect("the File menu action is registered on the window");
    }

    fn wait_for_label(window: &adw::ApplicationWindow, text: &str) -> bool {
        pump_until(|| visible_labels(window).iter().any(|l| l == text))
    }

    #[test]
    fn window_action_copies_the_loaded_snapshot() {
        gtk::test_synced(|| {
            let app = app("io.agentcenter.CopySnapshotQA");
            let window = open_window(&app);
            window.window.clipboard().set_text("sentinel-before-copy");
            assert_eq!(clipboard_text(&window.window), "sentinel-before-copy");

            let snapshot = snap_of("uma.json");
            window.apply(Ok(Frame {
                snapshot: Arc::new(snapshot.clone()),
                history: None,
            }));
            activate(&window.window);
            let text = clipboard_text(&window.window);
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["schema_version"], SNAPSHOT_SCHEMA_VERSION);
            let copied: Snapshot = serde_json::from_str(&text).unwrap();
            assert_eq!(copied.sessions.len(), snapshot.sessions.len());
            assert_eq!(
                copied.sessions.iter().map(|s| s.pid).collect::<Vec<_>>(),
                snapshot.sessions.iter().map(|s| s.pid).collect::<Vec<_>>()
            );

            let expected = toast_message(&snapshot, text.len());
            assert!(
                wait_for_label(&window.window, &expected),
                "toast {expected:?} missing from {:?}",
                visible_labels(&window.window)
            );
            close_and_drain(&window);
        });
    }

    #[test]
    fn no_snapshot_leaves_the_clipboard_alone_and_says_so() {
        gtk::test_synced(|| {
            let app = app("io.agentcenter.CopySnapshotEmptyQA");
            let window = open_window(&app);
            window.window.clipboard().set_text("sentinel-before-copy");
            assert_eq!(clipboard_text(&window.window), "sentinel-before-copy");

            activate(&window.window);
            assert_eq!(clipboard_text(&window.window), "sentinel-before-copy");
            assert!(
                wait_for_label(&window.window, NO_SNAPSHOT),
                "toast {NO_SNAPSHOT:?} missing from {:?}",
                visible_labels(&window.window)
            );
            close_and_drain(&window);
        });
    }

    #[test]
    fn toast_title_names_what_was_copied() {
        gtk::test_synced(|| {
            let app = app("io.agentcenter.CopySnapshotToastQA");
            let window = open_window(&app);
            let one = snap_of("uma.json");
            window.apply(Ok(Frame {
                snapshot: Arc::new(one.clone()),
                history: None,
            }));
            activate(&window.window);
            let uma_expected = toast_message(&one, format_snapshot_json(&one).unwrap().len());
            assert!(uma_expected.starts_with("Copied snapshot JSON (1 session, "));
            assert!(
                wait_for_label(&window.window, &uma_expected),
                "toast {uma_expected:?} missing from {:?}",
                visible_labels(&window.window)
            );

            let forty = snap_of("tipico-40.json");
            window.apply(Ok(Frame {
                snapshot: Arc::new(forty.clone()),
                history: None,
            }));
            activate(&window.window);
            let forty_json = format_snapshot_json(&forty).unwrap();
            let forty_expected = toast_message(&forty, forty_json.len());
            assert!(forty_expected.starts_with("Copied snapshot JSON (40 sessions, "));
            assert!(forty_expected.ends_with(" KB)"), "{forty_expected}");
            let replaced = pump_within(Duration::from_secs(2), || {
                let labels = visible_labels(&window.window);
                labels.contains(&forty_expected) && !labels.contains(&uma_expected)
            });
            assert!(
                replaced,
                "within 2 s expected {forty_expected:?} and not {uma_expected:?}, saw {:?}",
                visible_labels(&window.window)
            );
            assert_eq!(clipboard_text(&window.window), forty_json);
            close_and_drain(&window);
        });
    }

    const CANARY: &str = "AGENTCENTER-CANARY-copy-snapshot";
    const SID: &str = "33333333-2222-4333-8444-555555555555";
    const OP: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    const START: u64 = 5000;

    fn pickup_fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agentcenter-core/tests/fixtures/claude_pickup")
            .join(name);
        fs::read_to_string(path).unwrap()
    }

    fn iso(ms: u64) -> String {
        let (s, ms) = (ms / 1000, ms % 1000);
        let (y, mo, d) = civil_from_days((s / 86400) as i64);
        let t = s % 86400;
        format!(
            "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
            t / 3600,
            t / 60 % 60,
            t % 60
        )
    }

    /// The two `claude_pickup` fixtures with their placeholders filled and a
    /// canary in every content field, plus an assistant line with usage (for
    /// the context figure) and a compact summary line.
    fn transcript(path: &Path, read: &Path) -> String {
        let now = 1_792_800_000_000;
        let mut text = format!(
            "{{\"type\":\"assistant\",\"sessionId\":\"{SID}\",\"timestamp\":\"{}\",\
             \"requestId\":\"req_copy_snapshot\",\"message\":{{\"model\":\"claude-opus-5-5\",\
             \"content\":[{{\"type\":\"text\",\"text\":\"{CANARY} resumo\"}}],\
             \"usage\":{{\"input_tokens\":1000,\"cache_creation_input_tokens\":0,\
             \"cache_read_input_tokens\":20000,\"output_tokens\":50}}}}}}\n",
            iso(now)
        );
        for (name, base) in [("handoff.jsonl", now + 1), ("pickup.jsonl", now + 5)] {
            let mut body = pickup_fixture(name).replace("AGENTCENTER-CANARY-cc6", CANARY);
            for i in 0..4 {
                body = body.replace(&format!("@TS{i}@"), &iso(base + i));
            }
            body = body
                .replace("@SID@", SID)
                .replace("@OP@", OP)
                .replace("@ID@", &OP[..8])
                .replace("@PATH@", path.to_str().unwrap())
                .replace("@READ@", read.to_str().unwrap());
            text.push_str(&body);
        }
        text.push_str(&format!(
            "{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"sessionId\":\"{SID}\",\
             \"timestamp\":\"{}\",\"content\":\"Conversation compacted {CANARY}\",\
             \"compactMetadata\":{{\"trigger\":\"manual\",\"preTokens\":21000}}}}\n",
            iso(now + 9)
        ));
        text.push_str(&format!(
            "{{\"type\":\"user\",\"sessionId\":\"{SID}\",\"timestamp\":\"{}\",\
             \"isCompactSummary\":true,\"message\":{{\"role\":\"user\",\
             \"content\":\"This session is being continued. Summary: {CANARY} session summary\"}}}}\n",
            iso(now + 10)
        ));
        text
    }

    fn fake_proc(root: &Path, repo: &Path) -> FakeProc {
        let fp = FakeProc::create(root.join("proc")).unwrap();
        let mut init = FakeProcess::new(1, 0, "systemd");
        init.uid = 0;
        fp.add(&init).unwrap();
        let mut claude = FakeProcess::new(4242, 1, "claude");
        claude.starttime = START;
        claude.cwd = Some(repo.to_string_lossy().into());
        fp.add(&claude).unwrap();
        fp
    }

    /// CC-b4c3610b: a snapshot built by the real overlays over the pickup
    /// transcripts carries the session, context and cockpit counters and none
    /// of the transcript's words.
    #[test]
    fn snapshot_json_never_carries_transcript_content() {
        let dir = TempDir::new("ac-copy-snapshot").unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let handoff = repo.join(".claude/handoffs/20261022-120000-copy.md");
        fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        fs::write(&handoff, format!("{CANARY} handoff body\n")).unwrap();

        let data = root.join("data");
        let projects = data.join("claude");
        let project = projects.join(slug(repo.to_str().unwrap()));
        fs::create_dir_all(&project).unwrap();
        let text = transcript(&handoff, &handoff);
        assert!(text.matches(CANARY).count() >= 7, "{text}");
        fs::write(project.join(format!("{SID}.jsonl")), &text).unwrap();

        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(
            sessions.join("4242.json"),
            format!(
                "{{\"pid\":4242,\"sessionId\":\"{SID}\",\"procStart\":\"{START}\",\
                 \"cwd\":\"{}\",\"status\":\"idle\"}}",
                repo.display()
            ),
        )
        .unwrap();

        let fp = fake_proc(&root, &repo);
        let mut snap: Snapshot = Sampler::new(Registry::default())
            .tick(&fp.proc_root())
            .unwrap();
        let overlays: Vec<Box<dyn Overlay>> = vec![
            Box::new(ClaudeState::new(Some(sessions), fp.proc_root())),
            Box::new(
                Transcripts::new(
                    Roots {
                        claude: Some(projects),
                        codex: None,
                        pi: None,
                    },
                    fp.proc_root(),
                )
                .with_refresh(Duration::ZERO),
            ),
        ];
        overlay::apply(&overlays, &mut snap.sessions);

        assert_eq!(snap.sessions.len(), 1, "the fake claude is one session");
        let session = &snap.sessions[0];
        let o = session
            .overlay
            .as_ref()
            .expect("overlay from the transcript");
        assert_eq!(o.agent_session_id.as_deref(), Some(SID));
        assert_eq!(o.tool_calls, Some(2), "Write and Read were scanned");
        assert_eq!(o.tool_calls_open, Some(0));
        assert_eq!(o.model.as_deref(), Some("claude-opus-5-5"));
        assert!(o.context_pct.is_some(), "{o:?}");
        assert!(o.cockpit.is_some(), "{o:?}");

        let json = format_snapshot_json(&snap).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["schema_version"], SNAPSHOT_SCHEMA_VERSION);
        assert!(!json.contains(CANARY), "{json}");
        assert!(!json.contains("handoff body"), "{json}");
        assert!(!json.contains("skill text"), "{json}");
    }
}
