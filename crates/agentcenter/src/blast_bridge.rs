//! Feeds the detail's blast card from the core graphify worker.
//!
//! The worker thread is spawned on the first session with a working directory
//! and never before, so a window whose detail is never opened pays nothing. The
//! main thread only queues a path and drains finished replies; git and the
//! graph parse stay on the worker. A short poll runs only while a reply is
//! awaited and is capped, so a settled window owns no timer.

use crate::detail::Detail;
use agentcenter_core::Snapshot;
use agentcenter_core::graphify::{Options, Reply, Worker};
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

/// Least time between two requests for the directory already shown.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Period of the poll that runs while a reply is awaited.
const POLL_EVERY: Duration = Duration::from_millis(50);

/// Longest the poll waits for a reply before it gives up and unhooks itself.
const POLL_CAP: Duration = Duration::from_secs(10);

pub struct BlastBridge {
    me: Weak<Self>,
    detail: Rc<Detail>,
    worker: RefCell<Option<Worker>>,
    current_cwd: RefCell<Option<PathBuf>>,
    last_requested: RefCell<Option<(PathBuf, Instant)>>,
    awaiting: Cell<Option<Instant>>,
    poll_source: RefCell<Option<glib::SourceId>>,
    #[cfg(test)]
    requests: Cell<u32>,
}

/// The working directory of the session `pid` in `snapshot`, when it has one.
fn cwd_of(pid: Option<u32>, snapshot: Option<&Snapshot>) -> Option<PathBuf> {
    let pid = pid?;
    snapshot?
        .sessions
        .iter()
        .find(|s| s.pid == pid)
        .and_then(|s| s.cwd.as_deref())
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
}

impl BlastBridge {
    pub fn new(detail: Rc<Detail>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            detail,
            worker: RefCell::new(None),
            current_cwd: RefCell::new(None),
            last_requested: RefCell::new(None),
            awaiting: Cell::new(None),
            poll_source: RefCell::new(None),
            #[cfg(test)]
            requests: Cell::new(0),
        })
    }

    /// The user picked `pid` (or nothing): remember its directory and ask for
    /// its blast radius at once. The detail already hid the card on the switch.
    pub fn select(&self, pid: Option<u32>, snapshot: Option<&Snapshot>) {
        match cwd_of(pid, snapshot) {
            Some(cwd) => self.begin(cwd),
            None => self.forget(),
        }
    }

    /// One snapshot tick. Applies finished replies, and asks again only while
    /// the detail is on screen: at once for a new directory, at most once per
    /// [`REFRESH_INTERVAL`] for the same one.
    pub fn refresh(&self, pid: Option<u32>, snapshot: &Snapshot, detail_visible: bool) {
        self.drain_replies();
        if !detail_visible {
            return;
        }
        let Some(cwd) = cwd_of(pid, Some(snapshot)) else {
            self.forget();
            return;
        };
        if self.current_cwd.borrow().as_ref() != Some(&cwd) {
            self.begin(cwd);
            return;
        }
        if self.awaiting.get().is_some() {
            return;
        }
        let due = self
            .last_requested
            .borrow()
            .as_ref()
            .is_none_or(|(_, at)| at.elapsed() >= REFRESH_INTERVAL);
        if due {
            self.begin(cwd);
        }
    }

    fn forget(&self) {
        self.current_cwd.replace(None);
        self.last_requested.replace(None);
        self.awaiting.set(None);
    }

    fn begin(&self, cwd: PathBuf) {
        self.current_cwd.replace(Some(cwd.clone()));
        self.worker
            .borrow_mut()
            .get_or_insert_with(|| Worker::spawn(Options::default()))
            .request(cwd.clone());
        let now = Instant::now();
        self.last_requested.replace(Some((cwd, now)));
        self.awaiting.set(Some(now));
        #[cfg(test)]
        self.requests.set(self.requests.get() + 1);
        self.arm_poll();
    }

    fn arm_poll(&self) {
        if self.poll_source.borrow().is_some() {
            return;
        }
        let me = self.me.clone();
        let id = glib::timeout_add_local(POLL_EVERY, move || {
            me.upgrade()
                .map_or(glib::ControlFlow::Break, |bridge| bridge.poll())
        });
        self.poll_source.replace(Some(id));
    }

    fn poll(&self) -> glib::ControlFlow {
        self.drain_replies();
        if self
            .awaiting
            .get()
            .is_some_and(|since| since.elapsed() >= POLL_CAP)
        {
            self.awaiting.set(None);
        }
        if self.awaiting.get().is_some() {
            return glib::ControlFlow::Continue;
        }
        self.poll_source.take();
        glib::ControlFlow::Break
    }

    fn drain_replies(&self) {
        let replies: Vec<Reply> = match self.worker.borrow().as_ref() {
            Some(worker) => std::iter::from_fn(|| worker.try_recv()).collect(),
            None => return,
        };
        for reply in replies {
            self.apply_reply(reply);
        }
    }

    /// Paints a reply only when it answers the directory now shown; a reply
    /// for a session the user already left is dropped.
    fn apply_reply(&self, reply: Reply) {
        if self.current_cwd.borrow().as_ref() != Some(&reply.cwd) {
            return;
        }
        self.detail.set_blast_radius(reply.result.as_deref());
        self.awaiting.set(None);
    }

    #[cfg(test)]
    fn is_spawned(&self) -> bool {
        self.worker.borrow().is_some()
    }

    #[cfg(test)]
    fn polling(&self) -> bool {
        self.poll_source.borrow().is_some()
    }
}

impl Drop for BlastBridge {
    fn drop(&mut self) {
        if let Some(source) = self.poll_source.take() {
            source.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::Prefs;
    use crate::window::Window;
    use adw::prelude::*;
    use agentcenter_core::Frame;
    use agentcenter_core::fixture::TempDir;
    use agentcenter_core::graphify::{BlastRadius, CommunityHit};
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;

    fn pump_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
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

    fn drain() {
        pump_until(Duration::from_millis(300), || false);
    }

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// A git repo with one tracked file edited since HEAD and, when `graph`,
    /// a graphify graph whose changed file sits in community "Alpha core" and
    /// is called through an INFERRED edge by `b_caller`.
    fn repo(prefix: &str, graph: bool) -> TempDir {
        repo_with(prefix, graph, "Alpha core")
    }

    fn repo_with(prefix: &str, graph: bool, community: &str) -> TempDir {
        let dir = TempDir::new(prefix).unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        git(root, &["init", "-q"]);
        std::fs::write(root.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("src/a.rs"), "fn a() { 1; }\n").unwrap();
        if graph {
            let out = root.join(agentcenter_core::graphify::GRAPH_DIR);
            std::fs::create_dir_all(&out).unwrap();
            std::fs::write(
                out.join(agentcenter_core::graphify::GRAPH_FILE),
                serde_json::json!({
                    "nodes": [
                        {"id": "a", "label": "a_fn", "source_file": "src/a.rs",
                         "community": 1, "community_name": community},
                        {"id": "b", "label": "b_caller", "source_file": "src/b.rs",
                         "community": 1, "community_name": community}
                    ],
                    "links": [
                        {"source": "b", "target": "a", "relation": "calls",
                         "confidence": "INFERRED"}
                    ]
                })
                .to_string(),
            )
            .unwrap();
        }
        dir
    }

    fn snapshot_in(cwd: &Path) -> (Snapshot, u32) {
        let mut snapshot: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/uma.json")).unwrap();
        snapshot.sessions[0].cwd = Some(cwd.to_string_lossy().into_owned());
        let pid = snapshot.sessions[0].pid;
        (snapshot, pid)
    }

    fn labels_in(root: &gtk::Widget, out: &mut Vec<gtk::Label>) {
        if let Some(label) = root.downcast_ref::<gtk::Label>() {
            out.push(label.clone());
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            labels_in(&widget, out);
            child = widget.next_sibling();
        }
    }

    fn mapped_label_with(window: &adw::ApplicationWindow, needle: &str) -> bool {
        let mut labels = Vec::new();
        labels_in(window.upcast_ref(), &mut labels);
        labels
            .iter()
            .any(|l| l.is_mapped() && l.label().contains(needle))
    }

    fn blast_of(name: &str) -> BlastRadius {
        BlastRadius {
            changed_files: vec!["src/a.rs".into()],
            communities: vec![CommunityHit {
                id: 1,
                name: name.into(),
                changed_nodes: 1,
            }],
            dependents: Vec::new(),
            truncated: false,
        }
    }

    fn bridge() -> Rc<BlastBridge> {
        adw::init().expect("isolated Broadway display required");
        BlastBridge::new(Rc::new(Detail::new(false)))
    }

    #[test]
    fn the_worker_spawns_only_when_a_session_with_a_cwd_is_selected() {
        gtk::test_synced(|| {
            let bridge = bridge();
            assert!(!bridge.is_spawned(), "construction spawns nothing");
            let (mut snapshot, pid) = snapshot_in(Path::new("/nonexistent-ac-blast"));
            bridge.select(None, Some(&snapshot));
            bridge.select(Some(pid), None);
            assert!(!bridge.is_spawned(), "no session, no worker");
            snapshot.sessions[0].cwd = Some(String::new());
            bridge.select(Some(pid), Some(&snapshot));
            assert!(!bridge.is_spawned(), "an empty cwd spawns nothing");
            snapshot.sessions[0].cwd = Some("/nonexistent-ac-blast".into());
            bridge.select(Some(pid), Some(&snapshot));
            assert!(bridge.is_spawned());
            assert!(bridge.polling(), "a reply is awaited");
            assert!(
                pump_until(Duration::from_secs(5), || !bridge.polling()),
                "the poll unhooks itself once the reply is in"
            );
        });
    }

    #[test]
    fn a_reply_for_a_session_left_behind_never_paints_the_card() {
        gtk::test_synced(|| {
            let bridge = bridge();
            bridge.current_cwd.replace(Some(PathBuf::from("/repo-new")));
            bridge.apply_reply(Reply {
                cwd: PathBuf::from("/repo-old"),
                result: Some(Arc::new(blast_of("Old"))),
            });
            assert!(!bridge.detail.blast_card_visible(), "stale reply dropped");
            bridge.apply_reply(Reply {
                cwd: PathBuf::from("/repo-new"),
                result: Some(Arc::new(blast_of("New"))),
            });
            assert!(bridge.detail.blast_card_visible(), "matching reply paints");
            bridge.forget();
            bridge.detail.set_blast_radius(None);
            bridge.apply_reply(Reply {
                cwd: PathBuf::from("/repo-new"),
                result: Some(Arc::new(blast_of("New"))),
            });
            assert!(
                !bridge.detail.blast_card_visible(),
                "nothing selected, nothing painted"
            );
        });
    }

    #[test]
    fn switching_sessions_before_the_reply_keeps_the_old_repo_off_the_card() {
        gtk::test_synced(|| {
            let old = repo("ac-blast-old", true);
            let new = repo("ac-blast-new", false);
            let bridge = bridge();
            let (mut snapshot, pid) = snapshot_in(old.path());
            bridge.select(Some(pid), Some(&snapshot));
            snapshot.sessions[0].cwd = Some(new.path().to_string_lossy().into_owned());
            bridge.select(Some(pid), Some(&snapshot));
            assert!(pump_until(Duration::from_secs(10), || !bridge.polling()));
            drain();
            assert!(
                !bridge.detail.blast_card_visible(),
                "the old repo's graph must not reach the new session's card"
            );
            bridge.select(None, Some(&snapshot));
            assert!(bridge.current_cwd.borrow().is_none());
        });
    }

    #[test]
    fn refresh_throttles_the_same_cwd_and_skips_a_closed_detail() {
        gtk::test_synced(|| {
            let bridge = bridge();
            let (snapshot, pid) = snapshot_in(Path::new("/nonexistent-ac-blast"));
            bridge.refresh(Some(pid), &snapshot, false);
            assert!(!bridge.is_spawned(), "a closed detail spawns nothing");
            assert_eq!(bridge.requests.get(), 0);
            bridge.refresh(Some(pid), &snapshot, true);
            assert!(bridge.is_spawned());
            assert_eq!(bridge.requests.get(), 1, "a new cwd asks at once");
            assert!(pump_until(Duration::from_secs(5), || !bridge.polling()));
            for _ in 0..5 {
                bridge.refresh(Some(pid), &snapshot, true);
            }
            assert_eq!(bridge.requests.get(), 1, "inside the interval: no repeat");
            bridge.refresh(Some(pid), &snapshot, false);
            assert_eq!(bridge.requests.get(), 1);
            let aged = Instant::now() - REFRESH_INTERVAL;
            bridge
                .last_requested
                .replace(Some((PathBuf::from("/nonexistent-ac-blast"), aged)));
            bridge.refresh(Some(pid), &snapshot, true);
            assert_eq!(bridge.requests.get(), 2, "past the interval it asks again");
            drop(bridge);
        });
    }

    #[test]
    fn dropping_the_bridge_removes_its_poll_source() {
        gtk::test_synced(|| {
            let bridge = bridge();
            let (snapshot, pid) = snapshot_in(Path::new("/nonexistent-ac-blast"));
            bridge.select(Some(pid), Some(&snapshot));
            assert!(bridge.polling());
            drop(bridge);
            drain();
        });
    }

    #[test]
    fn a_real_window_shows_the_blast_card_for_a_real_repo() {
        gtk::test_synced(|| {
            adw::init().expect("isolated Broadway display required");
            let repo = repo("ac-blast-e2e", true);
            let app = adw::Application::builder()
                .application_id("io.agentcenter.BlastBridgeQA")
                .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gtk::gio::Cancellable>).unwrap();
            let window = Rc::new(Window::new(
                &app,
                false,
                &Prefs::from_source(None, None),
                |_| {},
            ));
            window.window.set_default_size(1280, 800);
            let (snapshot, pid) = snapshot_in(repo.path());
            window.apply(Ok(Frame {
                snapshot: Arc::new(snapshot),
                history: None,
            }));
            window.window.present();
            drain();
            assert!(
                !window.blast.is_spawned(),
                "nothing is spawned before a session is opened"
            );
            assert!(window.list.select_pid(pid));
            let shown = pump_until(Duration::from_secs(10), || {
                mapped_label_with(&window.window, "Alpha core")
                    && mapped_label_with(&window.window, "b_caller")
            });
            assert!(shown, "the card lists the community and the lead");
            assert!(mapped_label_with(&window.window, "INFERRED"));
            window.window.close();
            drain();
        });
    }

    fn qa_window(id: &str) -> Rc<Window> {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id(id)
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window = Rc::new(Window::new(
            &app,
            false,
            &Prefs::from_source(None, None),
            |_| {},
        ));
        window.window.set_default_size(1280, 800);
        window
    }

    fn frame_of(snapshot: Snapshot) -> Result<Frame, agentcenter_core::procfs::ReadError> {
        Ok(Frame {
            snapshot: Arc::new(snapshot),
            history: None,
        })
    }

    #[test]
    fn a_real_window_never_paints_the_old_repo_after_a_cwd_switch() {
        gtk::test_synced(|| {
            let alpha = repo_with("ac-blast-alpha", true, "Alpha core");
            let beta = repo_with("ac-blast-beta", true, "Beta");
            let window = qa_window("io.agentcenter.BlastBridgeSwitchQA");
            let (snapshot, pid) = snapshot_in(alpha.path());
            window.apply(frame_of(snapshot.clone()));
            window.window.present();
            drain();
            assert!(window.list.select_pid(pid));
            let (switched, _) = snapshot_in(beta.path());
            window.apply(frame_of(switched));
            let mut alpha_seen = false;
            let shown = pump_until(Duration::from_secs(10), || {
                alpha_seen |= mapped_label_with(&window.window, "Alpha core");
                mapped_label_with(&window.window, "Beta")
            });
            assert!(shown, "the new repo's community reaches the card");
            assert!(!alpha_seen, "the old repo never reaches the card");
            window.window.close();
            drain();
        });
    }

    #[test]
    fn a_hidden_detail_on_another_view_requests_nothing_on_the_tick() {
        gtk::test_synced(|| {
            let repo = repo("ac-blast-view", true);
            let window = qa_window("io.agentcenter.BlastBridgeViewQA");
            let (snapshot, pid) = snapshot_in(repo.path());
            window.apply(frame_of(snapshot.clone()));
            window.window.present();
            drain();
            assert!(window.list.select_pid(pid));
            assert!(pump_until(Duration::from_secs(10), || !window
                .blast
                .polling()));
            let before = window.blast.requests.get();
            assert!(before >= 1, "opening the detail asked once");
            window
                .view
                .set_visible_child_name(crate::window::VIEW_RECLAIM);
            let aged = Instant::now() - REFRESH_INTERVAL;
            window
                .blast
                .last_requested
                .replace(Some((repo.path().to_path_buf(), aged)));
            window.apply(frame_of(snapshot));
            assert_eq!(
                window.blast.requests.get(),
                before,
                "the Reclaim view hides the detail: no git work"
            );
            window.window.close();
            drain();
        });
    }
}
