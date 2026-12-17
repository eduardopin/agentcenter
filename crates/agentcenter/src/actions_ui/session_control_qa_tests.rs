//! GTK presentation/scheduling regressions with injected controller state.
//! These tests do not exercise a socket, Pi, SDK, or persisted effects.
use super::*;

fn selected(identity: &str) -> Session {
    Session {
        agent: Agent::Pi,
        identity: identity.into(),
        revision: "r1".into(),
        name: identity.into(),
        handoff_destination: "/private".into(),
        expected: serde_json::json!({"managerId":"m", "revision":"1", "sessionId":"s", "sessionFile":"/session.jsonl", "leafId":"old"}),
        handoff_disabled: None,
        compact_disabled: None,
        pickup_disabled: None,
        cancel_supported: true,
    }
}

fn running_panel() -> Rc<Panel> {
    let p = SessionControls::new(false).panel;
    let s = selected("session-a");
    let mut c = p.controller.borrow_mut();
    c.select(Some(s.clone()));
    let prompt = c.prepare(Action::Handoff).unwrap();
    c.confirm(prompt, &s, "op-a".into()).unwrap();
    assert!(c.update("op-a", "session-a", Status::Running));
    drop(c);
    p.render();
    p
}

/// Polling's busy flag must not hide cancel or consume its queued request.
#[test]
fn gtk_busy_poll_keeps_cancel_available_and_duplicate_click_queued_once() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        p.busy.set(true);
        p.render();
        assert!(p.cancel.is_visible() && p.cancel.is_sensitive());
        // Running is polled by itself: no Query, and no action buttons.
        assert!(!p.query.is_visible());
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
        p.cancel.emit_clicked();
        assert!(p.cancel_pending.get());
        assert!(p.controller.borrow().cancel_requested);
        // Requested once: the control leaves instead of staying dead.
        assert!(!p.cancel.is_visible());
        assert!(p.reason.text().contains("waiting for acknowledgement"));
        // emit_clicked deliberately bypasses insensitive pointer filtering.
        p.cancel.emit_clicked();
        assert!(p.cancel_pending.get());
        assert_eq!(p.controller.borrow().query().unwrap().operation_id, "op-a");
        let weak = Rc::downgrade(&p);
        let dispatched = Rc::new(Cell::new(false));
        let done = dispatched.clone();
        glib::idle_add_local_once(move || {
            let p = weak.upgrade().unwrap();
            p.reconcile(agentcenter_core::control::pi::Action::Cancel);
            assert!(p.cancel_pending.get(), "busy reconcile lost queued cancel");
            assert!(p.busy.get());
            done.set(true);
        });
        let context = glib::MainContext::default();
        while !dispatched.get() {
            context.iteration(true);
        }
        assert_eq!(
            p.controller.borrow().visible_status(),
            Some(&Status::Running)
        );
    });
}

/// An old session's late acknowledgement must never render on the new target.
#[test]
fn gtk_selection_change_hides_late_ack_and_keeps_cancel_target_explicit() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        p.controller
            .borrow_mut()
            .select(Some(selected("session-b")));
        p.render();
        assert!(p.cancel.label().unwrap().contains("session-a"));
        assert!(!p.reason.text().contains("Running"));
        assert!(
            p.reason
                .text()
                .contains("Unresolved operation for session-a")
        );
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
        assert!(
            p.controller
                .borrow_mut()
                .update("op-a", "session-a", Status::Cancelled)
        );
        p.render();
        assert_eq!(p.controller.borrow().visible_status(), None);
        assert!(!p.reason.text().contains("Cancelled"));
        assert!(
            !p.reason.is_visible(),
            "full capability needs no reason line"
        );
        assert!(!p.cancel.is_visible());
        assert!(
            p.buttons
                .iter()
                .all(|(_, b)| b.is_visible() && b.is_sensitive())
        );
    });
}

#[test]
fn gtk_terminal_result_preserves_capability_reasons_and_handoff_discloses_provider() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        let original = p.controller.borrow().selection.clone().unwrap();
        let prompt = Confirmation {
            session: original.clone(),
            action: Action::Handoff,
            generation: 0,
        };
        let body = prompt.body();
        assert!(
            body.contains("Sends projected session text to the provider currently selected in Pi")
        );
        assert!(body.contains("may consume tokens"));
        assert!(body.contains("Does not clear"));
        assert!(p.controller.borrow_mut().update(
            "op-a",
            "session-a",
            Status::Failed("quota".into())
        ));
        let mut current = original;
        current.handoff_disabled = Some("model_auth_required".into());
        current.compact_disabled = Some("busy".into());
        p.controller.borrow_mut().select(Some(current));
        p.render();
        assert!(p.reason.text().contains("Failed: quota"));
        assert!(p.buttons[..2].iter().all(|(_, b)| !b.is_visible()));
    });
}

/// Duplicate confirmation and an old operation's ack cannot replace a newer operation.
#[test]
fn gtk_duplicate_confirmation_and_old_ack_leave_new_operation_untouched() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        let next = selected("session-b");
        let mut c = p.controller.borrow_mut();
        assert!(c.update("op-a", "session-a", Status::Cancelled));
        c.select(Some(next.clone()));
        let prompt = c.prepare(Action::Compact).unwrap();
        c.confirm(prompt.clone(), &next, "op-b".into()).unwrap();
        assert!(c.confirm(prompt, &next, "duplicate".into()).is_err());
        assert!(!c.update("op-a", "session-a", Status::Running));
        assert_eq!(c.query().unwrap().operation_id, "op-b");
        drop(c);
        p.render();
        assert!(p.reason.text().starts_with(&Status::Requested.text()));
        assert!(p.cancel.label().unwrap().contains("session-b"));
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
    });
}

/// Owner rule (22/10): no dead controls. Without a controllable session the
/// panel shows only the reason; query/cancel appear only for an open operation.
/// Focus follows whatever leaves the section (fixture round 3 regression):
/// the status line that held it hides when the actions return, a focused
/// action leaves when an operation starts, and with nothing left to show the
/// section itself holds focus. Never an invisible widget.
#[test]
fn gtk_focus_never_stays_on_a_hidden_control_or_status_line() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        let window = gtk::Window::new();
        window.set_child(Some(&p.widget));
        window.present();
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !p.widget.is_mapped() && std::time::Instant::now() < deadline {
            context.iteration(false);
        }
        let focus = || gtk::prelude::GtkWindowExt::focus(&window).expect("focus in the window");
        let is = |w: &gtk::Widget, want: &gtk::Widget| {
            assert!(
                w == want && w.is_visible(),
                "focus on {} (visible={}), want {}",
                w.type_().name(),
                w.is_visible(),
                want.type_().name()
            );
        };
        p.controller
            .borrow_mut()
            .select(Some(selected("session-b")));
        p.render();
        assert!(p.reason.is_visible() && p.reason.grab_focus());
        // The operation ends: the line that held focus hides, actions return.
        assert!(
            p.controller
                .borrow_mut()
                .update("op-a", "session-a", Status::Cancelled)
        );
        p.render();
        assert!(!p.reason.is_visible());
        is(&focus(), p.buttons[0].1.upcast_ref());
        // The focused action leaves when an operation starts: on to Cancel.
        let s = selected("session-b");
        {
            let mut c = p.controller.borrow_mut();
            let prompt = c.prepare(Action::Handoff).unwrap();
            c.confirm(prompt, &s, "op-b".into()).unwrap();
            assert!(c.update("op-b", "session-b", Status::Running));
        }
        p.render();
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
        is(&focus(), p.cancel.upcast_ref());
        // Cancel requested: it leaves too, the status line takes focus.
        assert!(p.controller.borrow_mut().request_cancel().is_some());
        p.render();
        assert!(!p.cancel.is_visible());
        is(&focus(), p.reason.upcast_ref());
        assert_eq!(p.reason.selection_bounds(), None, "status line highlighted");
        // Nothing left to show: the section itself, then never a Tab stop
        // once focus moves on.
        p.reason.set_visible(false);
        p.keep_focus();
        is(&focus(), p.widget.upcast_ref());
        // A control coming back takes focus from the section, which stops
        // being a Tab stop.
        assert!(
            p.controller
                .borrow_mut()
                .update("op-b", "session-b", Status::Unknown)
        );
        p.render();
        is(&focus(), p.query.upcast_ref());
        assert!(!p.widget.is_focusable(), "section stays a Tab stop");
    });
}

/// Handoff and Compact are announced to the screen reader like the pickup:
/// once per status (sent, saved/compacted, failure), never once per render.
#[test]
fn gtk_handoff_and_compact_status_is_announced_once_each() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        p.render();
        p.render();
        let saved = Status::Completed(Evidence::Persisted {
            path: "/private/h.md".into(),
            size: 12,
            sha256: SHA.into(),
        });
        assert_eq!(
            p.announcements.borrow().clone(),
            ["Handoff: Running — completion not confirmed"]
        );
        {
            let mut c = p.controller.borrow_mut();
            c.operation.as_mut().unwrap().1 = saved.clone();
        }
        p.render();
        p.render();
        // Same operation seen again from another selection and back: silent.
        let s = p.controller.borrow().selection.clone();
        p.controller.borrow_mut().select(Some(selected("other")));
        p.render();
        p.controller.borrow_mut().select(s.clone());
        p.render();
        assert_eq!(
            p.announcements.borrow().clone(),
            [
                "Handoff: Running — completion not confirmed".to_owned(),
                format!("Handoff: {}", saved.text()),
            ]
        );
        // A compact that is sent to the pane and then fails.
        let s = s.unwrap();
        {
            let mut c = p.controller.borrow_mut();
            let prompt = c.prepare(Action::Compact).unwrap();
            c.confirm(prompt, &s, "op-c".into()).unwrap();
        }
        p.render();
        for status in [Status::Sent, Status::Failed("quota".into())] {
            assert!(
                p.controller
                    .borrow_mut()
                    .update("op-c", "session-a", status)
            );
            p.render();
            p.render();
        }
        let log = p.announcements.borrow().clone();
        assert_eq!(
            &log[2..],
            [
                format!("Compact: {}", Status::Sent.text()),
                "Compact: Failed: quota".to_owned(),
            ]
        );
    });
}

#[test]
fn gtk_unsupported_selection_hides_every_control() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        let p = &controls.panel;
        controls.set_session(None);
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
        assert!(!p.query.is_visible());
        assert!(!p.cancel.is_visible());
        assert!(p.reason.is_visible());

        let running = running_panel();
        // In flight, the actions give way to the operation's own controls.
        assert!(running.buttons.iter().all(|(_, b)| !b.is_visible()));
        assert!(running.cancel.is_visible());
        assert!(
            running
                .controller
                .borrow_mut()
                .update("op-a", "session-a", Status::Unknown)
        );
        running.render();
        assert!(running.query.is_visible() && running.query.is_sensitive());
        // Moving to an unsupported selection keeps the open operation reachable.
        running.controller.borrow_mut().select(None);
        running.render();
        assert!(running.buttons.iter().all(|(_, b)| !b.is_visible()));
        assert!(running.query.is_visible());
        assert!(
            running
                .reason
                .text()
                .contains("Unresolved operation for session-a")
        );
    });
}

static AUTHENTICATIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts discovery + authentication without touching a real runtime directory.
fn counting_authenticate(
    _: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    AUTHENTICATIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Err("synthetic: no extension")
}

fn authentications() -> usize {
    AUTHENTICATIONS.load(std::sync::atomic::Ordering::SeqCst)
}

/// A sampled Pi session from the typical fixture; `tick` changes only metrics.
fn sampled_pi(session_id: &str, tick: u32) -> agentcenter_core::Session {
    let snap: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/snapshots/tipico-40.json"
    ))
    .unwrap();
    let mut s = snap["sessions"][0].clone();
    s["agent"] = "pi".into();
    s["starttime"] = 4242.into();
    s["overlay"]["agent_session_id"] = session_id.into();
    s["cpu_pct"] = (f64::from(tick) / 10.0).into();
    s["procs"] = (tick + 1).into();
    serde_json::from_value(s).unwrap()
}

/// Runs queued futures until the panel has no discovery in flight.
fn settle(p: &Panel) {
    settle_within(p, std::time::Duration::from_secs(5));
}

fn settle_within(p: &Panel, limit: std::time::Duration) {
    let context = glib::MainContext::default();
    let deadline = std::time::Instant::now() + limit;
    while (p.busy.get() || context.pending()) && std::time::Instant::now() < deadline {
        context.iteration(false);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(!p.busy.get(), "discovery did not settle");
}

/// Detail calls `set_session` on every 1 Hz tick. A stable selection must not
/// rediscover or authenticate again, and nothing may poll without an operation.
#[test]
fn gtk_stable_selection_ticks_do_not_rediscover_or_poll() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        let p = &controls.panel;
        p.authenticate.set(counting_authenticate);
        let before = authentications();
        controls.set_session(Some(&sampled_pi("native-a", 0)));
        settle(p);
        assert_eq!(authentications() - before, 1, "selection discovers once");
        let epoch = p.epoch.get();
        for tick in 1..=60 {
            controls.set_session(Some(&sampled_pi("native-a", tick)));
            settle(p);
        }
        assert_eq!(authentications() - before, 1, "ticks rediscovered");
        assert_eq!(p.epoch.get(), epoch);
        assert!(p.operation.borrow().is_none());
        assert!(!p.refresh_pending.get());

        // A different native identity is a new selection: exactly one more.
        controls.set_session(Some(&sampled_pi("native-b", 61)));
        settle(p);
        assert_eq!(authentications() - before, 2);

        // Recorded snapshot (fixture mode): never discovers, on any tick.
        let recorded = SessionControls::new(false);
        recorded.panel.authenticate.set(counting_authenticate);
        for tick in 0..60 {
            recorded.set_session(Some(&sampled_pi("native-a", tick)));
            settle(&recorded.panel);
        }
        assert_eq!(authentications() - before, 2, "fixture mode discovered");
    });
}

/// Synthetic discovery for the capability matrix. Keyed by the sampled
/// native session ID; never reaches a socket, /proc or a transcript.
fn matrix_discovery(
    native: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    assert!(
        !glib::MainContext::default().is_owner(),
        "discovery ran on the GTK thread"
    );
    let key = native
        .overlay
        .as_ref()
        .unwrap()
        .agent_session_id
        .clone()
        .unwrap();
    let mut s = selected(&key);
    s.cancel_supported = false;
    s.agent = if native.agent == "claude" {
        Agent::Claude
    } else {
        Agent::Pi
    };
    match key.as_str() {
        "pi-no-extension" => return Err("No matching extension; enable it manually in Pi"),
        "pi-busy" | "claude-busy" => {
            s.handoff_disabled = Some("busy".into());
            s.compact_disabled = Some("busy".into());
            s.pickup_disabled = Some("busy".into());
        }
        "pi-outside-herdr" => s.pickup_disabled = Some(reason::PI_OUTSIDE_HERDR.into()),
        _ => {}
    }
    // The pane says the agent is working: a real capability change.
    let pane = native.overlay.as_ref().unwrap().herdr.as_ref();
    if pane.and_then(|h| h.status.as_deref()) == Some("working") {
        s.handoff_disabled = Some("busy".into());
        s.compact_disabled = Some("busy".into());
        s.pickup_disabled = Some("busy".into());
    }
    let herdr = agentcenter_core::control::herdr::Endpoint {
        socket: "/nonexistent".into(),
        server_pid: 0,
        server_starttime: 0,
    };
    Ok((Backend::Claude(herdr), s))
}

fn sampled(agent: &str, key: &str, herdr: bool) -> agentcenter_core::Session {
    let mut s = sampled_pi(key, 0);
    s.agent = agent.into();
    let overlay = s.overlay.as_mut().unwrap();
    overlay.herdr = herdr.then(|| agentcenter_core::overlay::HerdrOverlay {
        workspace_id: Some("w1".into()),
        tab_id: Some("t1".into()),
        pane_id: Some("p1".into()),
        title: None,
        status: Some("idle".into()),
    });
    if agent == "claude" {
        overlay.agent_session_id = Some(format!("{key}-0000-4000-8000-000000000000"));
    }
    s
}

/// Every visible button under the section, in tree order.
fn visible_buttons(root: &gtk::Widget) -> Vec<String> {
    let mut out = Vec::new();
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.is_visible() {
            if let Some(b) = w.downcast_ref::<gtk::Button>() {
                out.push(b.label().unwrap_or_default().to_string());
            }
            out.extend(visible_buttons(&w));
        }
        child = w.next_sibling();
    }
    out
}

/// Acceptance 1 (CC7): the section follows real capability only. Without
/// it there is no button in the widget tree, and at most one reason line.
#[test]
fn gtk_capability_matrix_shows_only_runnable_controls() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let all = ["Handoff…", "Compact…", "Handoff + new session…"];
        type Case<'a> = (&'a str, &'a str, bool, &'a [&'a str], Option<&'a str>);
        let cases: [Case; 9] = [
            ("pi", "pi-idle-herdr", true, &all, None),
            (
                "pi",
                "pi-outside-herdr",
                false,
                &all[..2],
                Some("needs Pi inside a herdr pane"),
            ),
            (
                "pi",
                "pi-no-extension",
                false,
                &[],
                Some("extension not found"),
            ),
            ("pi", "pi-busy", true, &[], Some("Pi is busy")),
            ("claude", "c1d1e1f1", true, &all, None),
            ("claude", "c2b2b2b2", true, &[], Some("Claude Code is busy")),
            ("claude", "c3o3o3o3", false, &[], Some("outside herdr")),
            ("codex", "codex-1", true, &[], Some("no control channel")),
            ("gemini", "gemini-1", false, &[], Some("no control channel")),
        ];
        for (agent, key, herdr, expected, why) in cases {
            let controls = SessionControls::new(true);
            controls.set_discovery(matrix_discovery);
            // The busy Claude fixture is keyed by its prefix below.
            let mut native = sampled(agent, key, herdr);
            if key == "c2b2b2b2" {
                native.overlay.as_mut().unwrap().agent_session_id = Some("claude-busy".into());
            }
            controls.set_session(Some(&native));
            settle(&controls.panel);
            let shown = visible_buttons(controls.widget.upcast_ref());
            assert_eq!(shown, expected, "{agent}/{key}");
            let p = &controls.panel;
            match why {
                None => assert!(!p.reason.is_visible(), "{key}: {}", p.reason.text()),
                Some(fragment) => {
                    assert!(p.reason.is_visible(), "{key}");
                    let text = p.reason.text();
                    assert!(text.contains(fragment), "{key}: {text}");
                    assert!(!text.contains('\n'), "{key}: more than one line: {text}");
                    // Accessible text, not a tooltip-only explanation.
                    assert!(p.reason.tooltip_text().is_none());
                }
            }
        }
    });
}

/// Every visible label under the section with text, in tree order.
fn visible_lines(root: &gtk::Widget) -> Vec<String> {
    let mut out = Vec::new();
    let mut child = root.first_child();
    while let Some(w) = child {
        if w.is_visible() && w.downcast_ref::<gtk::Button>().is_none() {
            if let Some(l) = w.downcast_ref::<gtk::Label>()
                && !l.text().is_empty()
            {
                out.push(l.text().to_string());
            }
            out.extend(visible_lines(&w));
        }
        child = w.next_sibling();
    }
    out
}

/// B1 (verifier, CC7b): ONE panel walks the matrix in sequence, as the detail
/// pane does when the owner moves down the board. Leaving a controllable
/// session for one without control must show its reason, never an empty
/// section: zero buttons and exactly one visible line.
#[test]
fn gtk_same_panel_keeps_the_reason_when_moving_to_a_session_without_control() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        controls.set_discovery(matrix_discovery);
        let idle = sampled("pi", "pi-idle-herdr", true);
        let steps: [(Option<agentcenter_core::Session>, Option<&str>); 9] = [
            (Some(idle.clone()), None),
            (
                Some(sampled("codex", "codex-1", true)),
                Some("no control channel"),
            ),
            (Some(idle.clone()), None),
            (
                Some(sampled("claude", "c3o3o3o3", false)),
                Some("outside herdr"),
            ),
            (Some(idle.clone()), None),
            (None, Some("Select a session")),
            (Some(idle.clone()), None),
            (
                Some(sampled("pi", "pi-no-extension", false)),
                Some("extension not found"),
            ),
            (
                Some(sampled("gemini", "gemini-1", false)),
                Some("no control channel"),
            ),
        ];
        for (i, (session, why)) in steps.iter().enumerate() {
            controls.set_session(session.as_ref());
            settle(&controls.panel);
            let root = controls.widget.upcast_ref();
            let lines = visible_lines(root);
            match why {
                None => {
                    assert_eq!(visible_buttons(root).len(), 3, "step {i}");
                    assert!(lines.is_empty(), "step {i}: {lines:?}");
                }
                Some(fragment) => {
                    assert!(visible_buttons(root).is_empty(), "step {i}");
                    assert_eq!(lines.len(), 1, "step {i}: {lines:?}");
                    assert!(lines[0].contains(fragment), "step {i}: {lines:?}");
                    assert!(!lines[0].contains('\n'), "step {i}: {lines:?}");
                }
            }
        }
    });
}

/// B2 (verifier, CC7b): rediscovery of the session already shown (window
/// focus back, herdr status change) keeps its controls in place and the
/// keyboard focus where it was; only a real capability change moves them.
#[test]
fn gtk_rediscovery_keeps_controls_and_focus_until_capability_changes() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        controls.set_discovery(matrix_discovery);
        let p = controls.panel.clone();
        let window = gtk::Window::new();
        window.set_child(Some(&controls.widget));
        window.present();
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !p.widget.is_mapped() && std::time::Instant::now() < deadline {
            context.iteration(false);
        }
        let mut native = sampled("pi", "pi-idle-herdr", true);
        controls.set_session(Some(&native));
        settle(&p);
        let compact = p.buttons[1].1.clone();
        assert!(compact.grab_focus());
        let focus = || gtk::prelude::GtkWindowExt::focus(&window);
        let all = ["Handoff…", "Compact…", "Handoff + new session…"];
        let unchanged = |when: &str| {
            assert_eq!(visible_buttons(controls.widget.upcast_ref()), all, "{when}");
            assert!(!p.reason.is_visible(), "{when}: {}", p.reason.text());
            assert_eq!(
                focus().as_ref(),
                Some(compact.upcast_ref::<gtk::Widget>()),
                "{when}: focus moved"
            );
        };
        // Pane status changes without changing capability.
        for status in ["done", "idle"] {
            native
                .overlay
                .as_mut()
                .unwrap()
                .herdr
                .as_mut()
                .unwrap()
                .status = Some(status.into());
            controls.set_session(Some(&native));
            assert!(p.busy.get(), "{status}: no rediscovery");
            unchanged(&format!("{status}, in flight"));
            settle(&p);
            unchanged(&format!("{status}, settled"));
        }
        // The window gets focus back.
        p.rediscover();
        assert!(p.busy.get());
        unchanged("focus back, in flight");
        settle(&p);
        unchanged("focus back, settled");
        // A click during rediscovery is never dead: the dialog opens.
        p.rediscover();
        assert!(p.busy.get());
        let before = gtk::Window::list_toplevels().len();
        compact.emit_clicked();
        let opened = gtk::Window::list_toplevels();
        assert_eq!(
            opened.len(),
            before + 1,
            "click during rediscovery was dead"
        );
        settle(&p);
        for w in opened {
            if let Some(w) = w.downcast_ref::<gtk::Window>()
                && w != &window
            {
                w.close();
            }
        }
        settle(&p);
        // Capability really drops: controls leave, focus stays visible.
        native
            .overlay
            .as_mut()
            .unwrap()
            .herdr
            .as_mut()
            .unwrap()
            .status = Some("working".into());
        controls.set_session(Some(&native));
        settle(&p);
        assert!(visible_buttons(controls.widget.upcast_ref()).is_empty());
        assert_eq!(
            p.reason.text(),
            "Pi is busy; controls return when it is idle."
        );
        let f = focus().expect("focus in the window");
        assert!(f.is_visible(), "focus on a hidden {}", f.type_().name());
    });
}

/// Re-parenting the section (unrealize/realize) must not stack window
/// activation handlers: one activation, one rediscovery.
#[test]
fn gtk_reparenting_keeps_one_activation_handler() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        let p = controls.panel.clone();
        p.authenticate.set(counting_authenticate);
        let window = gtk::Window::new();
        let context = glib::MainContext::default();
        for _ in 0..4 {
            window.set_child(Some(&controls.widget));
            window.present();
            while !controls.widget.is_realized() {
                context.iteration(false);
            }
            window.set_child(None::<&gtk::Widget>);
            assert!(p.active.borrow().is_none(), "handler kept after unrealize");
        }
        window.set_child(Some(&controls.widget));
        while !controls.widget.is_realized() {
            context.iteration(false);
        }
        controls.set_session(Some(&sampled_pi("native-r", 0)));
        settle(&p);
        let before = authentications();
        // Count the handlers GTK holds for this window's is-active notify.
        let (_, id) = p.active.borrow_mut().take().expect("one handler");
        window.disconnect(id);
        assert!(p.active.borrow().is_none());
        // With ours removed, no stale handler of this panel is left to fire.
        assert!(window.is_active(), "Broadway window not active");
        window.notify("is-active");
        settle(&p);
        assert_eq!(authentications(), before, "a stacked handler fired");
    });
}

/// A capability that drops while the window is open hides the button on the
/// next rediscovery (herdr status change), never leaves it insensitive.
#[test]
fn gtk_capability_drop_hides_instead_of_disabling() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        controls.set_discovery(matrix_discovery);
        let mut native = sampled("pi", "pi-idle-herdr", true);
        controls.set_session(Some(&native));
        settle(&controls.panel);
        assert_eq!(visible_buttons(controls.widget.upcast_ref()).len(), 3);
        native.overlay.as_mut().unwrap().agent_session_id = Some("pi-busy".into());
        // Same process, new native ID: a new selection, rediscovered once.
        controls.set_session(Some(&native));
        settle(&controls.panel);
        assert!(visible_buttons(controls.widget.upcast_ref()).is_empty());
        let p = &controls.panel;
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
        assert_eq!(
            p.reason.text(),
            "Pi is busy; controls return when it is idle."
        );
    });
}

// ---- CC7 pickup: stages, announcements and injected failures ----

use agentcenter_core::control::{Artifact, State, pickup::OldSession};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One progress report for `request` at `stage`, as an adapter would send it.
fn progress(
    request: &Request,
    stage: Stage,
    state: State,
    new_session_id: Option<&str>,
) -> Progress {
    Progress {
        operation_id: request.operation_id.clone(),
        state,
        stage,
        code: "injected",
        old_session: OldSession {
            session_id: request.session.expected["sessionId"]
                .as_str()
                .unwrap()
                .into(),
            session_file: request.session.expected["sessionFile"]
                .as_str()
                .unwrap_or("/claude.jsonl")
                .into(),
        },
        handoff: (stage >= Stage::HandoffPersisted).then(|| Artifact {
            path: format!("/private/nonce-{}.md", request.operation_id).into(),
            size: 2048,
            sha256: SHA.into(),
            modified_ms: 1_760_000_000_000,
        }),
        new_session_id: new_session_id.map(Into::into),
    }
}

/// Scripted pickup adapter keyed by the session identity:
/// `pickup-ok`, `pickup-fail-<n>` or `pickup-unknown-<n>` (n = stage index).
struct ScriptedPort {
    request: Request,
    reads: usize,
}
static PICKUP_STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
impl ScriptedPort {
    fn at(&self, index: usize) -> Progress {
        let key = self.request.session.identity.as_str();
        let stop = key.rsplit('-').next().and_then(|n| n.parse::<usize>().ok());
        let stage = STAGES[index.min(stop.unwrap_or(5))];
        let state = match (key.contains("-fail-"), key.contains("-unknown-"), stop) {
            (true, _, Some(n)) if index >= n => State::Failed,
            (_, true, Some(n)) if index >= n => State::Unknown,
            _ if index >= 5 => State::Completed,
            _ if index == 0 => State::Accepted,
            _ => State::Running,
        };
        let new = (state == State::Completed).then_some("new-session-7");
        let mut p = progress(&self.request, stage, state, new);
        if state == State::Failed {
            p.code = "injected_failure";
        }
        p
    }
}
impl PickupPort for ScriptedPort {
    fn start(&mut self, operation_id: &str) -> Result<Progress, &'static str> {
        assert!(
            !glib::MainContext::default().is_owner(),
            "pickup start ran on the GTK thread"
        );
        assert_eq!(operation_id, self.request.operation_id);
        PICKUP_STARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.at(0))
    }
    fn status(&mut self, operation_id: &str) -> Result<Progress, &'static str> {
        assert_eq!(operation_id, self.request.operation_id, "status changed id");
        self.reads += 1;
        Ok(self.at(self.reads))
    }
}
fn scripted_connect(
    _: &Backend,
    _: &agentcenter_core::Session,
    request: &Request,
) -> Result<Box<dyn PickupPort>, &'static str> {
    Ok(Box::new(ScriptedPort {
        request: request.clone(),
        reads: 0,
    }))
}
/// Discovery for pickup cases: full capability, identity = native key.
fn pickup_discovery(
    native: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    let key = native
        .overlay
        .as_ref()
        .unwrap()
        .agent_session_id
        .clone()
        .unwrap();
    let mut s = selected(&key);
    s.cancel_supported = true;
    if native.agent == "claude" {
        s.agent = Agent::Claude;
        s.expected = serde_json::json!({"sessionId": "old-claude-id"});
    }
    let herdr = agentcenter_core::control::herdr::Endpoint {
        socket: "/nonexistent".into(),
        server_pid: 0,
        server_starttime: 0,
    };
    Ok((Backend::Claude(herdr), s))
}

/// Selects `key`, confirms the pickup and lets the scripted adapter run.
fn run_pickup(agent: &str, key: &str) -> SessionControls {
    run_pickup_within(agent, key, std::time::Duration::from_secs(5))
}

fn run_pickup_within(agent: &str, key: &str, limit: std::time::Duration) -> SessionControls {
    let controls = SessionControls::new(true);
    controls.set_discovery(pickup_discovery);
    controls.set_pickup(scripted_connect);
    controls.set_poll(std::time::Duration::from_millis(1));
    let mut native = sampled(agent, key, true);
    native.overlay.as_mut().unwrap().agent_session_id = Some(key.into());
    controls.set_session(Some(&native));
    settle(&controls.panel);
    assert!(
        visible_buttons(controls.widget.upcast_ref()).contains(&"Handoff + new session…".into()),
        "{key}: pickup offered"
    );
    let prompt = controls
        .panel
        .controller
        .borrow()
        .prepare(Action::Pickup)
        .unwrap();
    controls.panel.dispatch(prompt);
    settle_within(&controls.panel, limit);
    controls
}

fn check_visible(p: &Panel) -> Vec<bool> {
    p.stages.rows.iter().map(|r| r.check.is_visible()).collect()
}

/// Every stage, injected directly: amber NOW on the current one, done before,
/// pending after, one announcement per change, no success mark until loaded.
#[test]
fn gtk_each_pickup_stage_is_shown_and_announced_once() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(false);
        let p = &controls.panel;
        let s = selected("session-a");
        let request = {
            let mut c = p.controller.borrow_mut();
            c.select(Some(s.clone()));
            let prompt = c.prepare(Action::Pickup).unwrap();
            c.confirm(prompt, &s, "op-p".into()).unwrap()
        };
        p.render();
        assert!(!p.stages.widget.is_visible(), "no stage before any report");
        for (i, stage) in STAGES.into_iter().enumerate() {
            let report = progress(&request, stage, State::Running, None);
            let status = status_from_progress(&request, &report);
            assert!(
                p.controller
                    .borrow_mut()
                    .update("op-p", "session-a", status)
            );
            p.apply_progress(&request, Some(report));
            p.render();
            p.render(); // A second render must not announce again.
            let marks = controls.stage_marks().unwrap();
            for (j, mark) in marks.iter().enumerate() {
                let want = match j.cmp(&i) {
                    std::cmp::Ordering::Less => StageMark::Done,
                    std::cmp::Ordering::Equal => StageMark::Now,
                    std::cmp::Ordering::Greater => StageMark::Pending,
                };
                assert_eq!(*mark, want, "stage {i}, row {j}");
            }
            let row = &p.stages.rows[i].state;
            assert!(row.has_css_class("busy") && row.has_css_class("ac-pill"));
            assert!(!row.has_css_class("blocked"));
            assert!(check_visible(p).iter().all(|v| !v), "check before evidence");
            assert!(
                p.stages
                    .title
                    .text()
                    .contains(&format!("stage {} of 6", i + 1))
            );
            assert!(p.reason.text().contains(stage_name(stage)));
            let said = controls.announcements();
            assert_eq!(said.len(), i + 1, "one announcement per stage: {said:?}");
            assert!(said[i].contains(stage_name(stage)), "{}", said[i]);
            // Pickup has no cancel in its contract.
            assert!(!p.cancel.is_visible());
        }
        let done = progress(
            &request,
            Stage::PickupLoaded,
            State::Completed,
            Some("new-7"),
        );
        let status = status_from_progress(&request, &done);
        assert!(matches!(status, Status::Completed(Evidence::Picked { .. })));
        assert!(
            p.controller
                .borrow_mut()
                .update("op-p", "session-a", status)
        );
        p.apply_progress(&request, Some(done));
        p.render();
        let marks = controls.stage_marks().unwrap();
        assert_eq!(marks[5], StageMark::Loaded);
        assert!(marks[..5].iter().all(|m| *m == StageMark::Done));
        assert_eq!(check_visible(p), [false, false, false, false, false, true]);
        assert!(
            p.reason
                .text()
                .contains("New session new-7 loaded the handoff")
        );
        assert_eq!(controls.announcements().len(), 7);
    });
}

/// Completion without pickup_loaded evidence, a stage that goes back and a
/// report for another operation never become success or replace progress.
#[test]
fn gtk_pickup_success_needs_loaded_stage_and_new_session_id() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let s = selected("session-a");
        let mut c = Controller::default();
        c.select(Some(s.clone()));
        let prompt = c.prepare(Action::Pickup).unwrap();
        let request = c.confirm(prompt, &s, "op-p".into()).unwrap();
        for bad in [
            progress(&request, Stage::PickupLoaded, State::Completed, None),
            progress(&request, Stage::PickupSent, State::Completed, Some("new")),
            // The new session cannot be the old one.
            progress(&request, Stage::PickupLoaded, State::Completed, Some("s")),
            {
                let mut p = progress(&request, Stage::PickupLoaded, State::Completed, Some("n"));
                p.handoff = None;
                p
            },
            {
                let mut p = progress(&request, Stage::PickupLoaded, State::Completed, Some("n"));
                p.old_session.session_id = "someone-else".into();
                p
            },
        ] {
            let status = status_from_progress(&request, &bad);
            assert_eq!(status, Status::Unknown, "{bad:?}");
            assert!(!stage_marks(&bad, &status).contains(&StageMark::Loaded));
        }

        let controls = SessionControls::new(false);
        let p = &controls.panel;
        *p.controller.borrow_mut() = c;
        p.apply_progress(
            &request,
            Some(progress(&request, Stage::Clearing, State::Running, None)),
        );
        p.apply_progress(
            &request,
            Some(progress(
                &request,
                Stage::HandoffRunning,
                State::Running,
                None,
            )),
        );
        let mut other = progress(&request, Stage::PickupLoaded, State::Completed, Some("x"));
        other.operation_id = "another-op".into();
        p.apply_progress(&request, Some(other));
        assert_eq!(p.progress.borrow().as_ref().unwrap().stage, Stage::Clearing);
        assert!(
            p.controller
                .borrow_mut()
                .update("op-p", "session-a", Status::Running)
        );
        p.render();
        assert_eq!(controls.stage_marks().unwrap()[2], StageMark::Now);
    });
}

/// Acceptance 2, GUI half: a failure injected at each stage through the
/// adapter port shows that stage in crimson, the stages after it as not
/// reached, the resume route, and keeps the old session selected.
#[test]
fn gtk_injected_failure_at_each_stage_keeps_the_old_session() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        for kind in ["fail", "unknown"] {
            for (n, stage) in STAGES.into_iter().enumerate() {
                let key = format!("pickup-{kind}-{n}");
                let starts = PICKUP_STARTS.load(std::sync::atomic::Ordering::SeqCst);
                let controls = run_pickup("pi", &key);
                let p = &controls.panel;
                assert_eq!(
                    PICKUP_STARTS.load(std::sync::atomic::Ordering::SeqCst) - starts,
                    1,
                    "{key}: sent exactly once"
                );
                let marks = controls.stage_marks().expect("stage list shown");
                let stop = if kind == "fail" {
                    StageMark::Stopped
                } else {
                    StageMark::Unknown
                };
                for (j, mark) in marks.iter().enumerate() {
                    let want = match j.cmp(&n) {
                        std::cmp::Ordering::Less => StageMark::Done,
                        std::cmp::Ordering::Equal => stop,
                        std::cmp::Ordering::Greater => StageMark::NotReached,
                    };
                    assert_eq!(*mark, want, "{key} row {j}");
                }
                let row = &p.stages.rows[n].state;
                assert!(
                    row.has_css_class("blocked") && !row.has_css_class("busy"),
                    "{key}"
                );
                assert!(
                    check_visible(p).iter().all(|v| !v),
                    "{key}: no success mark"
                );
                let text = p.reason.text();
                assert!(
                    text.contains(&format!("stage {} of 6", n + 1)),
                    "{key}: {text}"
                );
                assert!(text.contains(stage_name(stage)), "{key}: {text}");
                assert!(
                    text.contains("The old session is kept")
                        && text.contains("open the old session file /session.jsonl in Pi"),
                    "{key}: {text}"
                );
                // The old session stays the selection; nothing switched over.
                let c = p.controller.borrow();
                assert_eq!(c.selection.as_ref().unwrap().identity, key);
                assert_eq!(c.operation.as_ref().unwrap().0.session.identity, key);
                drop(c);
                let last = controls.announcements().pop().unwrap();
                assert!(
                    last.contains(&format!("stage {} of 6", n + 1)),
                    "{key}: {last}"
                );
                if kind == "unknown" {
                    // Unknown stays open: query the same ID, offer nothing else.
                    assert!(p.query.is_visible(), "{key}");
                    assert!(text.contains("do not send it again"));
                    assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
                } else {
                    assert!(!p.query.is_visible(), "{key}");
                    assert!(text.contains("injected failure"), "{key}: {text}");
                }
                assert!(!p.cancel.is_visible(), "{key}: pickup has no cancel");
            }
        }
    });
}

/// Claude Code's resume route is `claude --resume <old id>`.
#[test]
fn gtk_claude_pickup_failure_shows_claude_resume_route() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        for key in ["pickup-fail-0", "pickup-unknown-0"] {
            let controls = run_pickup("claude", key);
            let text = controls.panel.reason.text();
            assert!(
                text.contains("run claude --resume old-claude-id"),
                "{key}: {text}"
            );
            assert!(
                text.contains("stage 1 of 6 (Writing the handoff)"),
                "{key}: {text}"
            );
        }
    });
}

/// Through the port to pickup_loaded: the only check icon is on stage 6, and
/// the new session in the same pane still sees the result.
#[test]
fn gtk_pickup_reaches_loaded_and_follows_the_new_session() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = run_pickup("pi", "pickup-ok");
        let p = &controls.panel;
        let marks = controls.stage_marks().unwrap();
        assert_eq!(marks[5], StageMark::Loaded);
        assert_eq!(check_visible(p), [false, false, false, false, false, true]);
        assert!(p.reason.text().contains("New session new-session-7 loaded"));
        let said = controls.announcements();
        assert!(said.len() >= 2 && said.last().unwrap().contains("new-session-7"));
        // The sampler now reports the new native session in the same pane.
        let mut next = sampled("pi", "new-session-7", true);
        next.overlay.as_mut().unwrap().agent_session_id = Some("new-session-7".into());
        controls.set_session(Some(&next));
        settle(p);
        assert_eq!(controls.stage_marks().unwrap()[5], StageMark::Loaded);
        // Another session does not inherit it.
        let mut other = sampled("pi", "unrelated", true);
        other.overlay.as_mut().unwrap().agent_session_id = Some("unrelated".into());
        controls.set_session(Some(&other));
        settle(p);
        assert!(controls.stage_marks().is_none());
    });
}

/// Claude Code's pickup reaches the same completion notice through the port:
/// the new session ID and the handoff it read, with the check only on stage 6.
#[test]
fn gtk_claude_pickup_reaches_loaded() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = run_pickup_within("claude", "pickup-ok", std::time::Duration::from_secs(30));
        assert_eq!(
            check_visible(&controls.panel),
            [false, false, false, false, false, true]
        );
        let text = controls.panel.reason.text();
        assert!(text.contains("New session new-session-7 loaded"), "{text}");
    });
}

fn wired_claude_discovery(
    _: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    let herdr = agentcenter_core::control::herdr::Endpoint {
        socket: "/nonexistent/agentcenter-e2e.sock".into(),
        server_pid: 0,
        server_starttime: 0,
    };
    let mut s = selected("claude-wired");
    s.agent = Agent::Claude;
    s.cancel_supported = false;
    s.expected = serde_json::json!({"sessionId": "00000000-0000-4000-8000-0000000000aa"});
    Ok((Backend::Claude(herdr), s))
}

fn wired_pi_discovery(
    native: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    let mut endpoint = pi_endpoint(native);
    endpoint.session_id = "wired".into();
    let mut s = selected("pi-wired");
    s.agent = Agent::Pi;
    s.expected = serde_json::json!({"sessionId": "wired", "sessionFile": "/session.jsonl"});
    Ok((Backend::Pi(Box::new(endpoint)), s))
}

fn drive_wired_pickup(
    agent: &str,
    discovery: Authenticate,
    native: agentcenter_core::Session,
) -> (Status, String) {
    let controls = SessionControls::new(true);
    controls.set_discovery(discovery);
    let p = &controls.panel;
    controls.set_session(Some(&native));
    settle(p);
    assert!(
        visible_buttons(controls.widget.upcast_ref()).contains(&"Handoff + new session…".into()),
        "{agent}: pickup not offered"
    );
    let prompt = p.controller.borrow().prepare(Action::Pickup).unwrap();
    p.dispatch(prompt);
    settle(p);
    let status = p
        .controller
        .borrow()
        .visible_status()
        .cloned()
        .unwrap_or_else(|| panic!("{agent}: no status"));
    assert!(
        !p.reason.text().contains("Checking"),
        "{agent}: {}",
        p.reason.text()
    );
    assert!(
        p.buttons
            .iter()
            .any(|(a, b)| *a == Action::Pickup && b.is_visible()),
        "{agent}: pickup stayed unavailable"
    );
    (status, p.reason.text().to_string())
}

/// Confirming Handoff + new session goes through the production adapter, not a
/// placeholder. Claude Code's herdr socket is absent and Pi has no herdr pane,
/// so both end in a terminal status with its reason instead of staying on
/// "Checking".
#[test]
fn gtk_pickup_confirmation_drives_the_wired_adapters() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let mut claude = sampled("claude", "claude-wired", true);
        claude.overlay.as_mut().unwrap().agent_session_id =
            Some("00000000-0000-4000-8000-0000000000aa".into());
        let (status, text) = drive_wired_pickup("claude", wired_claude_discovery, claude);
        assert!(status.terminal(), "claude: {status:?}");
        assert!(
            matches!(status, Status::Refused(_) | Status::Failed(_)),
            "claude: {status:?} {text}"
        );
        let pi = sampled("pi", "pi-wired", false);
        let (status, text) = drive_wired_pickup("pi", wired_pi_discovery, pi);
        assert_eq!(status, Status::Failed("no_herdr_pane".into()), "{text}");
    });
}

/// The section fits a 360 px and a 1280 px window with the stage list and the
/// reason line shown: no visible child is allocated wider than its window.
#[test]
fn gtk_section_fits_narrow_and_wide_windows() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let context = glib::MainContext::default();
        for width in [360, 1280] {
            let controls = SessionControls::new(false);
            let p = &controls.panel;
            let s = selected("session-a");
            let request = {
                let mut c = p.controller.borrow_mut();
                c.select(Some(s.clone()));
                let prompt = c.prepare(Action::Pickup).unwrap();
                c.confirm(prompt, &s, "op-fit".into()).unwrap()
            };
            p.apply_progress(
                &request,
                Some(progress(&request, Stage::Clearing, State::Running, None)),
            );
            p.render();
            let window = gtk::Window::new();
            window.set_default_size(width, 800);
            window.set_child(Some(&controls.widget));
            window.present();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while controls.widget.width() != width && std::time::Instant::now() < deadline {
                context.iteration(false);
            }
            assert_eq!(
                controls.widget.width(),
                width,
                "{width}: the window did not take the requested size"
            );
            let (minimum, natural, _, _) =
                controls.widget.measure(gtk::Orientation::Horizontal, -1);
            assert!(minimum <= width, "{width}: section needs {minimum} px");
            assert!(natural >= minimum);
            let mut child = controls.widget.first_child();
            while let Some(w) = child {
                if w.is_visible() {
                    let (child_minimum, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
                    assert!(
                        child_minimum <= width,
                        "{width}: {} needs {child_minimum} px",
                        w.type_().name()
                    );
                }
                child = w.next_sibling();
            }
            assert!(p.stages.widget.is_visible(), "{width}: stages hidden");
            assert!(p.reason.is_visible(), "{width}: reason hidden");
            window.destroy();
        }
    });
}

/// The pickup confirmation states target, sequence, cost, history and resume.
#[test]
fn pickup_confirmation_states_target_sequence_cost_and_resume() {
    let s = selected("session-a");
    let mut c = Controller::default();
    c.select(Some(s));
    let body = c.prepare(Action::Pickup).unwrap().body();
    for fragment in [
        "Identity: session-a",
        "Writes a handoff and waits for it to be saved",
        "new session in the same pane",
        "Loads the handoff",
        "may consume tokens",
        "history stays on disk",
        "open the old session file /session.jsonl in Pi",
    ] {
        assert!(body.contains(fragment), "{fragment}: {body}");
    }
}

// ---- Claude Code path (CC4): contract outcome -> UI status ----

fn claude_request(action: Action, id: &str) -> Request {
    let mut s = selected("claude-a");
    s.agent = Agent::Claude;
    s.cancel_supported = false;
    Request {
        operation_id: id.into(),
        session: s,
        action,
    }
}

fn outcome(
    id: &str,
    state: State,
    evidence: Option<agentcenter_core::control::Evidence>,
) -> agentcenter_core::control::Outcome {
    agentcenter_core::control::Outcome {
        operation_id: id.into(),
        action: agentcenter_core::control::Action::Handoff,
        state,
        code: "quota",
        evidence,
    }
}

/// Completion needs evidence for THIS request: another ID, no evidence, a
/// relative path, a short hash or a zero boundary is never "Saved".
#[test]
fn status_from_outcome_needs_matching_evidence() {
    use agentcenter_core::control::Evidence as E;
    let h = claude_request(Action::Handoff, "op-h");
    let artifact = |path: &str, sha: &str| {
        Some(E::Persisted(Artifact {
            path: path.into(),
            size: 7,
            sha256: sha.into(),
            modified_ms: 1_700_000_000_000,
        }))
    };
    let (ok, at) = status_from_outcome(
        &h,
        &outcome("op-h", State::Completed, artifact("/h/x.md", SHA)),
    );
    assert!(matches!(ok, Status::Completed(Evidence::Persisted { .. })));
    assert!(at.is_some(), "persisted time missing");
    for (o, why) in [
        (
            outcome("op-x", State::Completed, artifact("/h/x.md", SHA)),
            "other id",
        ),
        (outcome("op-h", State::Completed, None), "no evidence"),
        (
            outcome("op-h", State::Completed, artifact("h/x.md", SHA)),
            "relative",
        ),
        (
            outcome("op-h", State::Completed, artifact("/h/x.md", "ab")),
            "short sha",
        ),
        (
            outcome(
                "op-h",
                State::Completed,
                Some(E::Compacted { boundary_ms: 5 }),
            ),
            "compact evidence for a handoff",
        ),
    ] {
        assert_eq!(status_from_outcome(&h, &o).0, Status::Unknown, "{why}");
    }
    let c = claude_request(Action::Compact, "op-c");
    let done = |ms| {
        outcome(
            "op-c",
            State::Completed,
            Some(E::Compacted { boundary_ms: ms }),
        )
    };
    assert!(matches!(
        status_from_outcome(&c, &done(9)).0,
        Status::Completed(Evidence::Compacted { boundary_ms: 9 })
    ));
    assert_eq!(status_from_outcome(&c, &done(0)).0, Status::Unknown);
    let plain = |state| status_from_outcome(&c, &outcome("op-c", state, None)).0;
    assert_eq!(plain(State::Accepted), Status::Accepted);
    assert_eq!(plain(State::Running), Status::Sent);
    assert_eq!(plain(State::Rejected), Status::Refused("quota".into()));
    assert_eq!(plain(State::Failed), Status::Failed("quota".into()));
    assert_eq!(plain(State::Cancelled), Status::Cancelled);
    assert_eq!(plain(State::Unknown), Status::Unknown);
}

/// Sent (typed into the pane) moves on to Saved/Compacted only with evidence
/// and is rendered as such; Sent keeps Query, never the actions.
#[test]
fn gtk_claude_sent_moves_to_persisted_or_compacted() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        for (action, done) in [
            (
                Action::Handoff,
                Status::Completed(Evidence::Persisted {
                    path: "/h/x.md".into(),
                    size: 7,
                    sha256: SHA.into(),
                }),
            ),
            (
                Action::Compact,
                Status::Completed(Evidence::Compacted { boundary_ms: 9 }),
            ),
        ] {
            let p = SessionControls::new(false).panel;
            let s = claude_request(action, "op").session;
            {
                let mut c = p.controller.borrow_mut();
                c.select(Some(s.clone()));
                let prompt = c.prepare(action).unwrap();
                c.confirm(prompt, &s, "op".into()).unwrap();
                assert!(c.update("op", "claude-a", Status::Sent));
            }
            p.render();
            assert!(p.query.is_visible(), "{action:?}: Sent without Query");
            assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
            assert!(!p.cancel.is_visible(), "Claude has no cancel");
            assert!(p.reason.text().contains("waiting for evidence"));
            // Out of order: an older Accepted never regresses Sent.
            assert!(
                !p.controller
                    .borrow_mut()
                    .update("op", "claude-a", Status::Accepted)
            );
            assert!(
                p.controller
                    .borrow_mut()
                    .update("op", "claude-a", done.clone())
            );
            p.render();
            assert_eq!(p.reason.text(), done.text(), "{action:?}");
            assert!(!p.query.is_visible());
        }
    });
}

// ---- Claude Code pickup (CC6): Handoff + new session in herdr ----

fn claude_caps(
    handoff: agentcenter_core::control::Capability,
) -> agentcenter_core::control::claude::Capabilities {
    agentcenter_core::control::claude::Capabilities {
        handoff,
        compact: agentcenter_core::control::Capability::enabled(),
    }
}

/// Goal 1: a Claude Code session in herdr offers "Handoff + new session"
/// whenever its handoff can run, and shows the handoff's own reason when not.
#[test]
fn claude_ui_session_pickup_follows_handoff_capability() {
    use agentcenter_core::control::{Capability, claude};
    let native = sampled("claude", "claude-a", true);
    let subject = claude::Subject::from_session(&native).unwrap();
    let ready = claude_ui_session(&native, &subject, &claude_caps(Capability::enabled())).unwrap();
    assert_eq!(
        ready.pickup_disabled, None,
        "pickup hidden on a ready Claude session"
    );
    assert_eq!(ready.disabled_reason(Action::Pickup), None);
    let busy = claude_ui_session(
        &native,
        &subject,
        &claude_caps(Capability::disabled("busy")),
    )
    .unwrap();
    assert_eq!(busy.handoff_disabled.as_deref(), Some("busy"));
    assert_eq!(busy.pickup_disabled.as_deref(), Some("busy"));
}

/// One Pi endpoint whose process identity is the sampled native session.
fn pi_endpoint(native: &agentcenter_core::Session) -> agentcenter_core::control::pi::Endpoint {
    serde_json::from_value(serde_json::json!({
        "handoff_directory": "/private",
        "model_auth": null,
        "protocol_version": 3,
        "session_id": "s",
        "session_file": "/session.jsonl",
        "pid": native.pid,
        "process_starttime": native.starttime.unwrap().to_string(),
        "instance_nonce": "n",
        "expected": null,
        "socket": "/nonexistent",
        "capabilities": {
            "handoff": {"enabled": true, "disabled_reason": null},
            "compact": {"enabled": true, "disabled_reason": null}
        }
    }))
    .unwrap()
}

/// Pi pickup follows the core's own check: a herdr pane for this exact Pi
/// process with an enabled handoff. Outside herdr the panel says so in one line.
#[test]
fn pi_pickup_capability_follows_herdr_target_and_handoff() {
    use agentcenter_core::control::{Capability, herdr};
    let native = sampled("pi", "pi-idle-herdr", true);
    let endpoint = pi_endpoint(&native);
    let target = herdr_target(&native).expect("herdr target");
    assert_eq!(pi_pickup_disabled(&endpoint, Some(&target)), None);
    assert_eq!(
        pi_pickup_disabled(&endpoint, None).as_deref(),
        Some(reason::PI_OUTSIDE_HERDR)
    );
    let mut other: herdr::Target = target.clone();
    other.pid = endpoint.pid.wrapping_add(1);
    assert_eq!(
        pi_pickup_disabled(&endpoint, Some(&other)).as_deref(),
        Some("identity")
    );
    let mut busy = endpoint.clone();
    busy.capabilities.handoff = Capability::disabled("busy");
    assert_eq!(
        pi_pickup_disabled(&busy, Some(&target)).as_deref(),
        Some("busy")
    );
    let mut placeholder = sampled("pi", "pi-idle-herdr", true);
    placeholder
        .overlay
        .as_mut()
        .unwrap()
        .herdr
        .as_mut()
        .unwrap()
        .pane_id = Some("current".into());
    assert!(herdr_target(&placeholder).is_none(), "placeholder pane ID");
    let mut session = selected("pi-pickup");
    session.pickup_disabled = pi_pickup_disabled(&endpoint, None);
    assert_eq!(
        session.disabled_reason(Action::Pickup),
        Some(reason::PI_OUTSIDE_HERDR)
    );
    assert!(humanize(Agent::Pi, reason::PI_OUTSIDE_HERDR).contains("needs Pi inside a herdr pane"));
}

/// The production adapter builds a port for Claude Code (CC6) and for Pi
/// (CC5, protocol 3), so both have a runnable pickup once capability allows it.
#[test]
fn gtk_default_pickup_connect_builds_claude_and_pi() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = SessionControls::new(false).panel;
        let connect = p.pickup_connect.get();
        let claude = sampled("claude", "claude-a", true);
        let herdr = agentcenter_core::control::herdr::Endpoint {
            socket: "/nonexistent".into(),
            server_pid: 0,
            server_starttime: 0,
        };
        let request = claude_request(Action::Pickup, "00000000-0000-4000-8000-000000000001");
        assert!(
            connect(&Backend::Claude(herdr), &claude, &request).is_ok(),
            "default pickup adapter refuses Claude"
        );
        let native = sampled_pi("pi-a", 0);
        let pi = pi_endpoint(&native);
        let mut pi_request = request.clone();
        pi_request.session.agent = Agent::Pi;
        assert!(
            connect(&Backend::Pi(Box::new(pi)), &native, &pi_request).is_ok(),
            "default pickup adapter refuses Pi"
        );
    });
}

/// The session's permission dialog is its own status end to end: both contract
/// mappings, the text, the polling set and the Query button; a plain Running
/// outcome with another code is not it.
#[test]
fn awaiting_permission_maps_polls_and_offers_query() {
    use agentcenter_core::control::claude::code::PERMISSION_PROMPT;
    let c = claude_request(Action::Handoff, "op-h");
    let mut asked = outcome("op-h", State::Running, None);
    asked.code = PERMISSION_PROMPT;
    assert_eq!(
        status_from_outcome(&c, &asked).0,
        Status::AwaitingPermission
    );
    let plain = outcome("op-h", State::Running, None);
    assert_eq!(status_from_outcome(&c, &plain).0, Status::Sent);

    let mut pc = claude_request(Action::Pickup, "op-p");
    pc.session.expected = serde_json::json!({"sessionId":"s","sessionFile":"/c.jsonl"});
    let mut report = progress(&pc, Stage::HandoffRunning, State::Running, None);
    report.code = PERMISSION_PROMPT;
    assert_eq!(
        status_from_progress(&pc, &report),
        Status::AwaitingPermission
    );
    report.code = "sent";
    assert_eq!(status_from_progress(&pc, &report), Status::Running);

    assert!(Status::AwaitingPermission.text().contains("permission"));
    for polled in [
        Status::Accepted,
        Status::Running,
        Status::Sent,
        Status::AwaitingPermission,
    ] {
        assert!(polled.polled(), "{polled:?}");
    }
    for idle in [Status::Requested, Status::Unknown, Status::Cancelled] {
        assert!(!idle.polled(), "{idle:?}");
    }
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = SessionControls::new(false).panel;
        let mut s = selected("claude-a");
        s.agent = Agent::Claude;
        s.cancel_supported = false;
        {
            let mut c = p.controller.borrow_mut();
            c.select(Some(s.clone()));
            let prompt = c.prepare(Action::Handoff).unwrap();
            c.confirm(prompt, &s, "op-a".into()).unwrap();
            assert!(c.update("op-a", "claude-a", Status::AwaitingPermission));
            // A late "accepted" never takes the dialog state back.
            assert!(!c.update("op-a", "claude-a", Status::Accepted));
        }
        p.render();
        assert!(p.query.is_visible() && p.query.is_sensitive());
        assert!(p.buttons.iter().all(|(_, b)| !b.is_visible()));
    });
}

/// Discovery that takes long enough for the selection to change under it.
fn slow_matrix_discovery(
    native: &agentcenter_core::Session,
) -> Result<(Backend, Session), &'static str> {
    std::thread::sleep(std::time::Duration::from_millis(150));
    matrix_discovery(native)
}

/// Leaving a session whose capability read is in flight for one without
/// control must end on that session's reason, never on the checking line.
#[test]
fn gtk_switching_to_an_uncontrollable_session_mid_read_never_sticks_on_checking() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let controls = SessionControls::new(true);
        controls.set_discovery(slow_matrix_discovery);
        let p = controls.panel.clone();
        controls.set_session(Some(&sampled("pi", "pi-idle-herdr", true)));
        assert!(p.busy.get(), "the first read is in flight");
        controls.set_session(Some(&sampled("codex", "codex-1", true)));
        assert!(
            !p.reason.text().contains("Checking"),
            "no read can start for this session: {}",
            p.reason.text()
        );
        settle(&p);
        let root = controls.widget.upcast_ref();
        assert!(visible_buttons(root).is_empty());
        let lines = visible_lines(root);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("no control channel"), "{lines:?}");
        assert!(!lines[0].contains("Checking"), "{lines:?}");
    });
}

/// A confirmation the controller rejects after an operation finished must
/// still be told to the owner next to the finished operation's status.
#[test]
fn gtk_rejected_confirmation_is_shown_beside_a_visible_status() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        assert!(p.controller.borrow_mut().update(
            "op-a",
            "session-a",
            Status::Failed("quota".into())
        ));
        p.notice
            .replace(Some("Session changed; review a new confirmation.".into()));
        p.render();
        let text = p.reason.text();
        assert!(text.contains("Failed: quota"), "{text}");
        assert!(
            text.contains("Session changed; review a new confirmation."),
            "rejection hidden by the status: {text}"
        );
        assert!(p.reason.is_visible());
        p.notice.replace(None);
        p.render();
        assert!(!p.reason.text().contains("Session changed"));
    });
}

/// The same rule for a finished handoff with persistence evidence, which is
/// the status the owner sees right after a completed operation.
#[test]
fn gtk_rejected_confirmation_is_shown_beside_a_completed_operation() {
    gtk::test_synced(|| {
        adw::init().unwrap();
        let p = running_panel();
        let saved = Status::Completed(Evidence::Persisted {
            path: "/private/h.md".into(),
            size: 12,
            sha256: SHA.into(),
        });
        p.controller.borrow_mut().operation.as_mut().unwrap().1 = saved.clone();
        p.notice.replace(Some("Action is unavailable".into()));
        p.render();
        let text = p.reason.text();
        assert!(text.contains(&saved.text()), "{text}");
        assert!(text.contains("Action is unavailable"), "{text}");
    });
}

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const STUB_REFUSED_OP: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const STUB_LOADED_OP: &str = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";

struct StubPi {
    session_id: String,
    session_file: String,
    nonce: String,
    state: &'static str,
    code: &'static str,
    pickup: Option<serde_json::Value>,
    refuse: bool,
    arms: usize,
}

struct StubPane {
    session_file: String,
    status: &'static str,
    prompts: Vec<String>,
}

/// The production [`PiPickup`] port against a local stub Pi socket and a stub
/// herdr socket: discovery of the private manifest, the protocol 3 arm, the
/// `/agentcenter-pickup` prompt and the status read that ends in
/// `pickup_loaded` (or the refusal the listener sends).
struct StubWorld {
    root: PathBuf,
    runtime: PathBuf,
    pi: Arc<Mutex<StubPi>>,
    pane: Arc<Mutex<StubPane>>,
    stop: Arc<AtomicBool>,
    servers: Vec<std::thread::JoinHandle<()>>,
    herdr: agentcenter_core::control::herdr::Endpoint,
    target: agentcenter_core::control::herdr::Target,
}

impl Drop for StubWorld {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for server in self.servers.drain(..) {
            let _ = server.join();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stub_starttime(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    agentcenter_core::procfs::stat::parse_stat(&stat)
        .unwrap()
        .starttime
}

fn stub_base() -> PathBuf {
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    ["HOME", "XDG_RUNTIME_DIR"]
        .iter()
        .filter_map(|key| std::env::var_os(key).map(PathBuf::from))
        .find(|base| {
            base.is_absolute()
                && base.ancestors().all(|p| {
                    std::fs::symlink_metadata(p).is_ok_and(|m| {
                        m.is_dir() && (m.uid() == uid || m.uid() == 0) && m.mode() & 0o022 == 0
                    })
                })
        })
        .expect("HOME or XDG_RUNTIME_DIR must have no group/world-writable ancestor")
}

fn stub_capabilities() -> serde_json::Value {
    serde_json::json!({
        "handoff": {"enabled": true, "disabled_reason": null},
        "compact": {"enabled": true, "disabled_reason": null}
    })
}

fn stub_expected(pi: &StubPi) -> serde_json::Value {
    serde_json::json!({
        "managerId": "manager", "revision": "1", "sessionId": pi.session_id,
        "sessionFile": pi.session_file, "leafId": "leaf"
    })
}

fn stub_metadata(pi: &StubPi) -> serde_json::Value {
    serde_json::json!({
        "expected": stub_expected(pi), "capabilities": stub_capabilities(),
        "handoff_directory": "/private/handoffs", "model_auth": "configured"
    })
}

fn stub_manifest(dir: &Path, pi: &StubPi) {
    let manifest = serde_json::json!({
        "protocol_version": 2, "session_id": pi.session_id,
        "session_file": pi.session_file, "pid": std::process::id(),
        "process_starttime": stub_starttime(std::process::id()).to_string(),
        "instance_nonce": pi.nonce, "socket": dir.join("s"),
        "expected": stub_expected(pi), "capabilities": stub_capabilities()
    });
    let path = dir.join("manifest.json");
    std::fs::write(&path, manifest.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn stub_reply(operation: &str, pi: &StubPi) -> serde_json::Value {
    serde_json::json!({
        "protocol_version": 3, "operation_id": operation, "state": pi.state,
        "code": pi.code, "metadata": stub_metadata(pi), "pickup": pi.pickup
    })
}

fn stub_serve(
    listener: UnixListener,
    stop: Arc<AtomicBool>,
    mut answer: impl FnMut(serde_json::Value) -> Option<serde_json::Value> + Send + 'static,
) -> std::thread::JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_millis(500)))
                .unwrap();
            let mut line = String::new();
            if BufReader::new(&mut stream).read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let Ok(request) = serde_json::from_str(&line) else {
                continue;
            };
            if let Some(reply) = answer(request) {
                let _ = writeln!(stream, "{reply}");
            }
        }
    })
}

fn stub_load(dir: &Path, pi: &mut StubPi, operation: &str) {
    let handoff = dir.join(format!("s1-0001-{operation}.md"));
    std::fs::write(&handoff, b"synthetic handoff").unwrap();
    let old = serde_json::json!({
        "session_id": pi.session_id, "session_file": pi.session_file
    });
    let parent = pi.session_file.clone();
    pi.session_id = "pi-session-2".into();
    pi.session_file = dir.join("2.jsonl").to_str().unwrap().into();
    pi.nonce = "b".repeat(64);
    stub_manifest(dir, pi);
    pi.pickup = Some(serde_json::json!({
        "stage": "pickup_loaded", "old_session": old,
        "handoff": {"path": handoff, "sha256": "ab".repeat(32), "size": 17},
        "new_session": {
            "session_id": pi.session_id, "session_file": pi.session_file,
            "parent_session": parent
        },
        "loaded_entry_id": "entry-1"
    }));
    (pi.state, pi.code) = ("completed", "pickup_loaded");
}

fn stub_world(tag: &str, refuse: bool) -> StubWorld {
    let root = stub_base().join(format!(".ac-qa-pi-pickup-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = root.join("run");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = runtime.join("ac-1");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let pid = std::process::id();
    let start = stub_starttime(pid);
    let pi = Arc::new(Mutex::new(StubPi {
        session_id: "pi-session-1".into(),
        session_file: dir.join("1.jsonl").to_str().unwrap().into(),
        nonce: "a".repeat(64),
        state: "accepted",
        code: "",
        pickup: None,
        refuse,
        arms: 0,
    }));
    stub_manifest(&dir, &pi.lock().unwrap());
    let pane = Arc::new(Mutex::new(StubPane {
        session_file: pi.lock().unwrap().session_file.clone(),
        status: "idle",
        prompts: Vec::new(),
    }));
    let stop = Arc::new(AtomicBool::new(false));

    let pi_listener = UnixListener::bind(dir.join("s")).unwrap();
    std::fs::set_permissions(dir.join("s"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let (state, flag) = (pi.clone(), stop.clone());
    let pi_server = stub_serve(pi_listener, flag, move |request| {
        let mut pi = state.lock().unwrap();
        let operation = request["operation_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if request["instance_nonce"] != pi.nonce.as_str()
            || request["session_id"] != pi.session_id.as_str()
        {
            return Some(serde_json::json!({
                "protocol_version": 3, "operation_id": operation,
                "state": "rejected", "code": "unauthorized"
            }));
        }
        match request["action"].as_str().unwrap_or_default() {
            "handoff_pickup" if pi.refuse => {
                return Some(serde_json::json!({
                    "protocol_version": 3, "operation_id": operation,
                    "state": "rejected", "code": "editor_draft",
                    "metadata": stub_metadata(&pi)
                }));
            }
            "handoff_pickup" => {
                pi.arms += 1;
                pi.pickup = Some(serde_json::json!({
                    "stage": "handoff_running",
                    "old_session": {
                        "session_id": pi.session_id, "session_file": pi.session_file
                    }
                }));
                (pi.state, pi.code) = ("accepted", "armed");
            }
            _ => {}
        }
        Some(stub_reply(&operation, &pi))
    });

    let herdr_socket = root.join("herdr.sock");
    let herdr_listener = UnixListener::bind(&herdr_socket).unwrap();
    std::fs::set_permissions(&herdr_socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (state, panes, directory) = (pi.clone(), pane.clone(), dir.clone());
    let herdr_server = stub_serve(herdr_listener, stop.clone(), move |request| {
        let mut pane = panes.lock().unwrap();
        let info = |pane: &StubPane| {
            serde_json::json!({
                "agent": "pi", "pane_id": "w1:p1", "workspace_id": "w1",
                "tab_id": "w1:t1", "agent_status": pane.status,
                "agent_session": {
                    "source": "hook", "agent": "pi", "kind": "path",
                    "value": pane.session_file
                }
            })
        };
        let result = match request["method"].as_str().unwrap_or_default() {
            "agent.list" => serde_json::json!({"type": "agent_list", "agents": [info(&pane)]}),
            "pane.process_info" => serde_json::json!({
                "type": "pane_process_info",
                "process_info": {
                    "pane_id": "w1:p1",
                    "foreground_processes": [{"pid": pid, "name": "pi"}]
                }
            }),
            "agent.get" => serde_json::json!({"type": "agent_info", "agent": info(&pane)}),
            "agent.prompt" => {
                let text = request["params"]["text"].as_str().unwrap().to_string();
                pane.prompts.push(text.clone());
                let mut pi = state.lock().unwrap();
                if let Some(operation) = text.strip_prefix("/agentcenter-pickup ") {
                    stub_load(&directory, &mut pi, operation);
                    pane.session_file = pi.session_file.clone();
                }
                serde_json::json!({"type": "agent_prompted", "agent": info(&pane)})
            }
            other => panic!("unexpected herdr method {other}"),
        };
        Some(serde_json::json!({"id": request["id"], "result": result}))
    });

    StubWorld {
        root,
        runtime,
        pi,
        pane,
        stop,
        servers: vec![pi_server, herdr_server],
        herdr: agentcenter_core::control::herdr::Endpoint {
            socket: herdr_socket,
            server_pid: pid,
            server_starttime: start,
        },
        target: agentcenter_core::control::herdr::Target {
            pid,
            starttime: start,
            adapter: "pi".into(),
            workspace_id: "w1".into(),
            tab_id: "w1:t1".into(),
            pane_id: "w1:p1".into(),
        },
    }
}

impl StubWorld {
    fn endpoint(&self) -> agentcenter_core::control::pi::Endpoint {
        let [endpoint] =
            <[_; 1]>::try_from(agentcenter_core::control::pi::discover(&self.runtime).unwrap())
                .unwrap();
        endpoint
    }

    fn port(&self, operation: &str) -> PiPickup {
        PiPickup {
            endpoint: self.endpoint(),
            target: Some(self.target.clone()),
            herdr: Some(self.herdr.clone()),
            runtime: Some(self.runtime.clone()),
            operation_id: operation.into(),
            sent: false,
            stage: Stage::HandoffRunning,
            timeout: std::time::Duration::from_secs(2),
        }
    }

    fn prompts(&self) -> Vec<String> {
        self.pane.lock().unwrap().prompts.clone()
    }

    fn arms(&self) -> usize {
        self.pi.lock().unwrap().arms
    }
}

fn stub_request(operation: &str) -> Request {
    let mut session = selected("pi-session-1");
    session.expected = serde_json::json!({"sessionId": "pi-session-1"});
    Request {
        operation_id: operation.into(),
        session,
        action: Action::Pickup,
    }
}

/// A refused arm carries no pickup record. The port must keep `editor_draft`
/// instead of collapsing it into a generic `refused`, so the panel shows the
/// clear-the-editor guidance and nothing is typed into the pane.
#[test]
fn pi_pickup_refusal_keeps_the_code_and_the_clear_editor_guidance() {
    let world = stub_world("refused", true);
    let mut port = world.port(STUB_REFUSED_OP);
    let report = port.start(STUB_REFUSED_OP).unwrap();
    assert_eq!(
        (report.state, report.stage, report.code),
        (State::Rejected, Stage::HandoffRunning, "editor_draft")
    );
    assert_eq!(
        status_from_progress(&stub_request(STUB_REFUSED_OP), &report),
        Status::Refused("editor_draft".into())
    );
    let text = Status::Refused(report.code.into()).text();
    assert!(text.contains("Pi editor holds a draft"), "{text}");
    assert!(text.contains("clear it and click again"), "{text}");
    assert_eq!(world.arms(), 0, "a refused arm was counted as armed");
    assert!(world.prompts().is_empty(), "a refused arm typed a prompt");
}

/// The production port through the private manifest, the arm, the prompt and
/// the status read: the reply that carries the handoff record ends in
/// `pickup_loaded`, and a later status read never arms again.
#[test]
fn pi_pickup_port_reaches_pickup_loaded_through_manifest_arm_and_status() {
    let world = stub_world("loaded", false);
    let mut port = world.port(STUB_LOADED_OP);
    let report = port.start(STUB_LOADED_OP).unwrap();
    assert_eq!(
        (report.state, report.stage, report.code),
        (State::Completed, Stage::PickupLoaded, "pickup_loaded")
    );
    assert_eq!(report.old_session.session_id, "pi-session-1");
    assert_eq!(report.new_session_id.as_deref(), Some("pi-session-2"));
    let handoff = report.handoff.as_ref().expect("handoff evidence");
    assert_eq!(handoff.size, 17);
    assert_eq!(
        handoff.path.file_name().and_then(|name| name.to_str()),
        Some(format!("s1-0001-{STUB_LOADED_OP}.md").as_str())
    );
    assert_eq!(
        world.prompts(),
        [format!("/agentcenter-pickup {STUB_LOADED_OP}")]
    );
    assert_eq!(world.arms(), 1, "the port armed more than once");
    assert!(matches!(
        status_from_progress(&stub_request(STUB_LOADED_OP), &report),
        Status::Completed(_)
    ));
    let again = port.status(STUB_LOADED_OP).unwrap();
    assert_eq!(
        (again.state, again.stage),
        (State::Completed, Stage::PickupLoaded)
    );
    assert_eq!(world.arms(), 1, "a status read re-armed the pickup");
}
