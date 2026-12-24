//! Isolated GTK action-path test; no OS keyboard injection or live controls.
use super::*;

fn descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut out = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(widget) = child {
        out.extend(descendants(&widget));
        child = widget.next_sibling();
    }
    out
}

fn settle() {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(350);
    while std::time::Instant::now() < until {
        let context = gtk::glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Settles until `done` holds, up to ~3.5 s: under a loaded suite rows and
/// idles land a few frames late. True when it held.
fn settle_until(done: impl Fn() -> bool) -> bool {
    for _ in 0..10 {
        if done() {
            return true;
        }
        settle();
    }
    done()
}

#[test]
fn cc2_native_reclaim_same_detail_back_and_async_refresh() {
    reclaim_return_scenario(false);
}

#[test]
fn cc2_native_reclaim_explicit_back_restores_navigation_chrome() {
    reclaim_return_scenario(true);
}

fn reclaim_return_scenario(explicit_back: bool) {
    gtk::test_synced(move || {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id(if explicit_back {
                "io.agentcenter.CC2ReclaimExplicitQA"
            } else {
                "io.agentcenter.CC2ReclaimPopQA"
            })
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let selected = Rc::new(Cell::new(None));
        let observed = selected.clone();
        let window = Rc::new(Window::new(
            &app,
            false,
            &Prefs::from_source(None, None),
            move |pid| observed.set(pid),
        ));
        window.window.set_default_size(360, 640);
        let mut fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/uma.json")).unwrap();
        fixture["sessions"][0]["cpu_pct"] = serde_json::json!(0.0);
        fixture["sessions"][0]["overlay"]["status"] = serde_json::json!("idle");
        let snapshot: Snapshot = serde_json::from_value(fixture).unwrap();
        let pid = snapshot.sessions[0].pid;
        for tick in 0..crate::reclaim_page::WINDOW_TICKS {
            let mut sample = snapshot.clone();
            sample.taken_at_ms += tick as u64 * 1000;
            window.apply(Ok(Frame {
                snapshot: Arc::new(sample),
                history: None,
            }));
        }
        window.window.present();
        window.view.set_visible_child_name(VIEW_RECLAIM);
        window.reclaim.refresh(None);
        settle();
        let origin = descendants(window.reclaim.widget.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.tooltip_text().as_deref() == Some("View session"))
            .expect("idle fixture offers a session link");
        assert!(origin.grab_focus());
        settle();
        let scroll = window.reclaim.scroll.vadjustment().value();
        let same_detail = window.detail.page.clone();
        assert!(origin.activate());
        settle();
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_SESSIONS)
        );
        assert!(window.split.shows_content());
        assert_eq!(window.split.content(), Some(same_detail.clone()));
        assert_eq!(selected.get(), Some(pid));
        let back = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Back to Reclaim"))
            .unwrap();
        assert!(back.is_visible());
        // Deliver a later sampler frame on the main loop, without a live sampler
        // or terminal owner. Selection and current focus must survive metrics.
        assert!(back.grab_focus());
        let later = window.clone();
        let mut updated = snapshot.clone();
        updated.taken_at_ms += 20_000;
        updated.sessions[0].pss_bytes = updated.sessions[0].pss_bytes.map(|bytes| bytes + 1024);
        gtk::glib::idle_add_local_once(move || {
            later.apply(Ok(Frame {
                snapshot: Arc::new(updated),
                history: None,
            }));
        });
        settle();
        assert_eq!(selected.get(), Some(pid));
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(back.clone().upcast())
        );
        assert_eq!(window.split.content(), Some(same_detail));
        if explicit_back {
            assert!(back.activate());
        } else {
            window
                .detail
                .page
                .activate_action("navigation.pop", None)
                .unwrap();
        }
        settle();
        assert!(
            window.strip.widget.is_visible(),
            "Reclaim navigation chrome must return"
        );
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_RECLAIM)
        );
        assert!(!window.split.shows_content());
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(origin.upcast())
        );
        assert_eq!(window.reclaim.scroll.vadjustment().value(), scroll);
        window.window.close();
        settle();
    });
}

/// Returning from detail to Reclaim must restore both focus and the saved
/// scroll position without `GtkViewport` scroll-to-focus drifting `vadjustment`
/// during or after the return.
#[test]
fn cc2_native_reclaim_return_restores_scroll_without_viewport_drift() {
    gtk::test_synced(|| {
        let _look = DesktopLook::set();
        let app = adw::Application::builder()
            .application_id("io.agentcenter.CC2ReclaimScrollRestoreQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window = Rc::new(Window::new(
            &app,
            false,
            &Prefs::from_source(None, None),
            |_| {},
        ));
        window.window.set_default_size(360, 640);
        let mut fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/tipico-40.json"))
                .unwrap();
        if let Some(sessions) = fixture["sessions"].as_array_mut() {
            for s in sessions.iter_mut() {
                s["cpu_pct"] = serde_json::json!(0.0);
                if let Some(ov) = s.get_mut("overlay").and_then(|v| v.as_object_mut()) {
                    ov.insert("status".into(), serde_json::json!("idle"));
                }
            }
        }
        let snapshot: Snapshot = serde_json::from_value(fixture).unwrap();
        for tick in 0..crate::reclaim_page::WINDOW_TICKS {
            let mut sample = snapshot.clone();
            sample.taken_at_ms += tick as u64 * 1000;
            window.apply(Ok(Frame {
                snapshot: Arc::new(sample),
                history: None,
            }));
        }
        window.window.present();
        window.view.set_visible_child_name(VIEW_RECLAIM);
        window.reclaim.refresh(None);
        settle();
        let buttons: Vec<gtk::Button> = descendants(window.reclaim.widget.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .filter(|b| b.tooltip_text().as_deref() == Some("View session"))
            .collect();
        assert!(buttons.len() >= 10, "expected multiple idle rows");
        let adj = window.reclaim.scroll.vadjustment();
        assert!(
            adj.upper() > adj.page_size() + 100.0,
            "expected scrollable reclaim list: upper={} page={}",
            adj.upper(),
            adj.page_size()
        );
        let origin = buttons[8].clone();
        assert!(origin.grab_focus());
        settle();
        for (saved, explicit_back) in [(0.0_f64, false), (40.0_f64, true)] {
            adj.set_value(saved);
            settle();
            assert_eq!(adj.value(), saved);
            assert!(origin.activate());
            settle();
            assert!(window.split.shows_content());
            let max_drift = Rc::new(Cell::new(0.0_f64));
            let drift = max_drift.clone();
            let handler = adj.connect_value_changed(move |a| {
                let d = (a.value() - saved).abs();
                if d > drift.get() {
                    drift.set(d);
                }
            });
            if explicit_back {
                let back = descendants(window.window.upcast_ref())
                    .into_iter()
                    .filter_map(|w| w.downcast::<gtk::Button>().ok())
                    .find(|b| b.label().as_deref() == Some("Back to Reclaim"))
                    .unwrap();
                assert!(back.activate());
            } else {
                window
                    .detail
                    .page
                    .activate_action("navigation.pop", None)
                    .unwrap();
            }
            settle();
            adj.disconnect(handler);
            assert_eq!(
                window.view.visible_child_name().as_deref(),
                Some(VIEW_RECLAIM)
            );
            assert_eq!(
                gtk::prelude::GtkWindowExt::focus(&window.window),
                Some(origin.clone().upcast())
            );
            assert_eq!(
                adj.value(),
                saved,
                "saved={saved} explicit_back={explicit_back}: final scroll drifted"
            );
            assert_eq!(
                max_drift.get(),
                0.0,
                "saved={saved} explicit_back={explicit_back}: viewport drifted during return"
            );
            assert_eq!(
                window
                    .reclaim
                    .scroll
                    .child()
                    .and_downcast::<gtk::Viewport>()
                    .map(|v| v.is_scroll_to_focus()),
                Some(true),
                "scroll-to-focus must be restored after returning to Reclaim"
            );
        }
        window.window.close();
        settle();
    });
}

#[test]
fn cc2_native_disabled_focus_explains_itself_and_collapsed_back_restores_row_focus() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.CC2IsolatedQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window = Window::new(&app, false, &Prefs::from_source(None, None), |_| {});
        window.window.set_default_size(360, 640);
        let snapshot: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/uma.json")).unwrap();
        let pid = snapshot.sessions[0].pid;
        window.apply(Ok(Frame {
            snapshot: Arc::new(snapshot.clone()),
            history: None,
        }));
        window.window.present();
        settle();
        assert!(!window.split.shows_content());
        assert!(window.list.select_pid(pid));
        let list_view = descendants(window.window.upcast_ref())
            .into_iter()
            .filter(|w| w.has_css_class("session-rack"))
            .find_map(|w| w.downcast::<gtk::ListView>().ok())
            .unwrap();
        list_view.emit_by_name::<()>("activate", &[&0_u32]);
        settle();
        assert!(window.split.shows_content());
        let focus = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Focus"))
            .expect("the detail's focus action (the title row shortens it to Focus at 360 sp)");
        assert!(
            !focus.is_sensitive(),
            "live=false cannot focus a real terminal"
        );
        assert!(
            descendants(window.window.upcast_ref()).iter().any(|w| {
                w.downcast_ref::<gtk::Label>()
                    .is_some_and(|l| l.label().contains("fixture"))
            }),
            "disabled explanation must be visible text"
        );
        window
            .detail
            .page
            .activate_action("navigation.pop", None)
            .unwrap();
        settle();
        assert!(!window.split.shows_content());
        let restored = gtk::prelude::GtkWindowExt::focus(&window.window).unwrap();
        let list_view = descendants(window.window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("session-rack"))
            .unwrap();
        assert!(restored.is_ancestor(&list_view) || restored == list_view);
        window.window.close();
        settle();
    });
}

fn tipico() -> Snapshot {
    serde_json::from_str(include_str!("../tests/fixtures/snapshots/tipico-40.json")).unwrap()
}

fn cockpit() -> Snapshot {
    serde_json::from_str(include_str!("../tests/fixtures/snapshots/cockpit.json")).unwrap()
}

/// A window of `width` x `height` that has taken `snapshot` and settled.
fn open(id: &str, width: i32, height: i32, snapshot: &Snapshot) -> Window {
    adw::init().expect("isolated Broadway display required");
    let app = adw::Application::builder()
        .application_id(id)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = Window::new(&app, false, &Prefs::from_source(None, None), |_| {});
    window.window.set_default_size(width, height);
    window.apply(Ok(Frame {
        snapshot: Arc::new(snapshot.clone()),
        history: None,
    }));
    window.window.present();
    settle();
    window
}

#[test]
fn wide_window_has_strip_above_the_maps_with_the_list_below() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.WinWideQA", 1280, 800, &tipico());
        assert!(!window.narrow.get());
        assert!(window.strip.widget.is_visible());
        assert!(!window.strip.is_compact());
        assert!(!window.map.is_compact());
        assert!(!window.switcher_bar.reveals());
        assert_eq!(window.history.borrow().len(), 1, "a sample per frame");
        let sidebar = window.split.sidebar().unwrap();
        assert!(
            window.map.widget().is_ancestor(&sidebar),
            "the maps sit above the list in the main page"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn mid_window_collapses_and_stacks_the_map_above_the_list() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.WinMidQA", 840, 700, &tipico());
        assert!(window.narrow.get());
        assert!(!window.strip.is_compact());
        assert!(!window.map.is_compact());
        assert!(!window.switcher_bar.reveals());
        let sidebar = window.split.sidebar().unwrap();
        assert!(window.map.widget().is_ancestor(&sidebar));
        window.window.close();
        settle();
    });
}

#[test]
fn narrow_window_compacts_strip_and_map_and_moves_the_switcher_down() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.WinNarrowQA", 360, 640, &tipico());
        assert!(window.narrow.get());
        assert!(window.strip.is_compact());
        assert!(window.map.is_compact());
        assert!(window.switcher_bar.reveals());
        window.window.close();
        settle();
    });
}

#[test]
#[ignore = "Broadway with no browser never applies a resize of a mapped window; run on the WSLg display"]
fn growing_back_undoes_the_compact_layout() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.WinGrowQA", 360, 640, &tipico());
        window.window.set_default_size(1100, 700);
        settle();
        assert!(!window.narrow.get());
        assert!(!window.strip.is_compact());
        assert!(!window.map.is_compact());
        assert!(!window.switcher_bar.reveals());
        assert_eq!(window.map.tier(), crate::map_page::Tier::Wide);
        window.window.close();
        settle();
    });
}

#[test]
fn a_waiting_chip_opens_its_session_and_reclaim_opens_the_page() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinChipQA", 1280, 800, &snap);
        let chip = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.has_css_class("chip"))
            .expect("a waiting chip");
        chip.emit_clicked();
        settle();
        assert!(window.list.has_selection(), "the chip selected its session");
        let reclaim = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.has_css_class("reclaim"))
            .expect("the Reclaim button");
        reclaim.emit_clicked();
        settle();
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_RECLAIM)
        );
        window.window.close();
        settle();
    });
}

fn busiest_pid(snapshot: &Snapshot) -> u32 {
    snapshot
        .sessions
        .iter()
        .max_by_key(|s| s.procs)
        .unwrap()
        .pid
}

fn content_stack(window: &Window) -> gtk::Stack {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Stack>().ok())
        .find(|s| s.child_by_name("overview").is_some() && s.child_by_name("detail").is_some())
        .expect("the content stack")
}

/// Focus is on a row of the session list, not on the window or the sort menu.
fn focus_is_on_a_list_row(window: &Window) -> bool {
    gtk::prelude::GtkWindowExt::focus(&window.window)
        .is_some_and(|f| f.type_().name() == "GtkListItemWidget" || f.is::<gtk::ListView>())
}

#[test]
fn wide_back_returns_the_content_to_the_map_and_focuses_the_row() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinBackWideQA", 1280, 800, &snap);
        assert!(!window.narrow.get());
        let content = content_stack(&window);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("detail"));
        let back = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.tooltip_text().as_deref() == Some("Back to the maps"))
            .expect("a back button beside the session name");
        assert!(back.is_mapped(), "the button shows with the detail open");
        back.emit_clicked();
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("overview"));
        assert!(!back.is_mapped(), "nothing to go back from on the map");
        assert!(focus_is_on_a_list_row(&window), "focus returns to the row");
        window.window.close();
        settle();
    });
}

#[test]
fn wide_escape_action_goes_back_only_while_the_detail_is_open() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinBackEscQA", 1280, 800, &snap);
        let content = content_stack(&window);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.detail-back", None)
            .expect("the back action of Esc and Alt+Left");
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("overview"));
        assert!(focus_is_on_a_list_row(&window));
        let action = gtk::gio::prelude::ActionMapExt::lookup_action(&window.window, "detail-back")
            .and_downcast::<gtk::gio::SimpleAction>()
            .unwrap();
        assert!(!action.is_enabled(), "on the map Esc is left to others");
        window.window.close();
        settle();
    });
}

#[test]
fn wide_clicking_the_same_chip_again_reopens_the_detail() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinBackAgainQA", 1280, 800, &snap);
        let content = content_stack(&window);
        let chip = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.has_css_class("chip"))
            .expect("a waiting chip");
        chip.emit_clicked();
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("detail"));
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.detail-back", None).unwrap();
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("overview"));
        chip.emit_clicked();
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("detail"));
        window.window.close();
        settle();
    });
}

#[test]
fn collapsed_back_returns_focus_to_the_session_row() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinBackNarrowQA", 840, 700, &snap);
        assert!(window.narrow.get());
        assert!(window.list.select_pid(busiest_pid(&snap)));
        window.list.focus_selected();
        window.split.set_show_content(true);
        settle();
        assert!(window.split.shows_content());
        window
            .detail
            .page
            .activate_action("navigation.pop", None)
            .unwrap();
        settle();
        assert!(!window.split.shows_content());
        assert!(focus_is_on_a_list_row(&window));
        window.window.close();
        settle();
    });
}

#[test]
fn a_capture_ignores_the_saved_sort_order() {
    gtk::test_synced(|| {
        let dir = crate::prefs::test_support::compiled("window-sort");
        let prefs = crate::prefs::test_support::memory_prefs(&dir);
        prefs.set_sort_key(SortKey::Memory);
        assert_eq!(startup_sort_key(&prefs, false), SortKey::Memory);
        assert_eq!(startup_sort_key(&prefs, true), SortKey::default());
    });
}

fn without_session(snapshot: &Snapshot, pid: u32) -> Snapshot {
    let mut next = snapshot.clone();
    next.taken_at_ms += 1000;
    next.sessions.retain(|s| s.pid != pid);
    next
}

#[test]
fn collapsed_detail_closes_when_its_session_ends() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinEndedNarrowQA", 840, 700, &snap);
        assert!(window.narrow.get());
        let pid = busiest_pid(&snap);
        assert!(window.list.select_pid(pid));
        window.split.set_show_content(true);
        settle();
        assert!(window.split.shows_content());
        window.apply(Ok(Frame {
            snapshot: Arc::new(without_session(&snap, pid)),
            history: None,
        }));
        settle();
        assert!(!window.list.has_selection(), "the session is gone");
        assert!(
            !window.split.shows_content(),
            "no blank page under the back header: the list shows again"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn wide_detail_back_is_off_on_the_reclaim_view() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.WinBackReclaimQA", 1280, 800, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        let action = gtk::gio::prelude::ActionMapExt::lookup_action(&window.window, "detail-back")
            .and_downcast::<gtk::gio::SimpleAction>()
            .unwrap();
        assert!(action.is_enabled(), "detail open on the Sessions view");
        window.view.set_visible_child_name(VIEW_RECLAIM);
        settle();
        assert!(
            !action.is_enabled(),
            "Esc must not flip a stack the user cannot see"
        );
        window.view.set_visible_child_name(VIEW_SESSIONS);
        settle();
        assert!(action.is_enabled(), "back on Sessions, the detail is open");
        window.window.close();
        settle();
    });
}

#[test]
fn escape_and_alt_left_are_bound_to_the_back_action() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.WinKeysQA", 1280, 800, &tipico());
        let controllers = window.window.observe_controllers();
        let mut triggers = Vec::new();
        for i in 0..controllers.n_items() {
            let Some(keys) = controllers
                .item(i)
                .and_downcast::<gtk::ShortcutController>()
            else {
                continue;
            };
            for j in 0..keys.n_items() {
                let shortcut = keys.item(j).and_downcast::<gtk::Shortcut>().unwrap();
                let named = shortcut
                    .action()
                    .and_downcast::<gtk::NamedAction>()
                    .map(|a| a.action_name().to_string());
                if named.as_deref() == Some("win.detail-back") {
                    triggers.push(shortcut.trigger().unwrap().to_str().to_string());
                }
            }
        }
        triggers.sort();
        assert_eq!(triggers, ["<Alt>Left", "Escape"]);
        window.window.close();
        settle();
    });
}

// ---- Layout card (dbce1c48): maps on top, full-width list below -------------

fn bounds_in(w: &impl IsA<gtk::Widget>, root: &impl IsA<gtk::Widget>) -> gtk::graphene::Rect {
    w.compute_bounds(root).expect("allocated and mapped")
}

fn mapped_tokens_and_memory(window: &Window) -> (bool, bool) {
    (
        window.map.token_map().is_mapped(),
        window.map.memory_map().is_mapped(),
    )
}

#[test]
fn paned_position_gives_the_maps_all_but_the_top_five_list_rows() {
    let list = LIST_TOP_PX;
    // Maps: everything above the list's bar, header and five rows.
    assert_eq!(
        paned_position(800, PanedMode::Maps, false, None),
        800 - list
    );
    assert_eq!(
        paned_position(1200, PanedMode::Maps, false, None),
        1200 - list
    );
    // Too short for 220 px of maps and five rows: the rows win, and at the
    // tallest density (LIST_TIGHT_PX) so the fifth is whole, not a sliver.
    assert_eq!(
        paned_position(400, PanedMode::Maps, false, None),
        400 - LIST_TIGHT_PX
    );
    // The last height with room for the maps' 220 px keeps the list as it was.
    assert_eq!(
        paned_position(LIST_TOP_PX + 220, PanedMode::Maps, false, None),
        220
    );
    // One pixel shorter and the tight list takes over.
    assert_eq!(
        paned_position(LIST_TOP_PX + 219, PanedMode::Maps, false, None),
        LIST_TOP_PX + 219 - LIST_TIGHT_PX
    );
    // Detail: 65 %, still leaving the rows.
    assert_eq!(paned_position(1000, PanedMode::Detail, false, None), 650);
    // The detail page has no maps, so a short window keeps LIST_TOP_PX.
    assert_eq!(
        paned_position(500, PanedMode::Detail, false, None),
        500 - LIST_TOP_PX
    );
    // Strips replace the maps: a fixed short top.
    assert_eq!(paned_position(700, PanedMode::Maps, true, None), 64);
    // A dragged position is kept, between 220 px of maps and five rows.
    assert_eq!(paned_position(1000, PanedMode::Maps, false, Some(300)), 300);
    assert_eq!(
        paned_position(1000, PanedMode::Maps, false, Some(900)),
        1000 - list
    );
    assert_eq!(paned_position(1000, PanedMode::Maps, false, Some(10)), 220);
}

/// Owner (25/10): the maps were squeezed and unreadable. The maps take the
/// larger share and the list shows its top five sessions, the rest a scroll
/// away.
#[test]
fn the_maps_take_most_of_the_window_and_the_list_shows_its_top_five() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutTopFiveQA", 1280, 800, &tipico());
        let root = &window.window;
        let all = descendants(root.upcast_ref());
        let paned = all
            .iter()
            .find_map(|w| w.clone().downcast::<gtk::Paned>().ok())
            .expect("the maps/list paned");
        let rack = all
            .iter()
            .find(|w| w.has_css_class("session-rack"))
            .expect("the list view")
            .clone();
        let viewport = rack
            .ancestor(gtk::ScrolledWindow::static_type())
            .expect("the list scrolls");
        // Under a loaded suite the paned and the list view settle a few
        // frames late: read until the layout holds still, up to ~3.5 s.
        let measure = || {
            let v = bounds_in(&viewport, root);
            let rows: Vec<_> = descendants(&rack)
                .into_iter()
                .filter(|w| w.has_css_class("session-row") && w.is_drawable())
                .map(|w| bounds_in(&w, root))
                .collect();
            let whole = rows
                .iter()
                .filter(|r| r.y() >= v.y() - 1.0 && r.y() + r.height() <= v.y() + v.height() + 1.0)
                .count();
            (
                paned.position(),
                paned.height() - paned.position(),
                rows.len(),
                whole,
            )
        };
        // The top five: the list read from its top, wherever the selection
        // scrolled it.
        let top = || {
            viewport
                .downcast_ref::<gtk::ScrolledWindow>()
                .expect("scrolled window")
                .vadjustment()
                .set_value(0.0)
        };
        top();
        settle();
        let mut seen = measure();
        for _ in 0..10 {
            if seen.0 > seen.1 && seen.3 == 5 {
                break;
            }
            top();
            settle();
            seen = measure();
        }
        let (maps, list, rows, whole) = seen;
        assert!(maps > list, "maps {maps} px over list {list} px");
        assert!(
            rows >= 5 && window.model.borrow().len() > 5,
            "more sessions than rows in view"
        );
        assert_eq!(whole, 5, "five whole rows in view, the sixth scrolled");
        window.window.close();
        settle();
    });
}

#[test]
fn wide_window_puts_the_token_map_left_and_the_memory_map_right() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutWideQA", 1280, 800, &cockpit());
        assert_eq!(window.map.tier(), crate::map_page::Tier::Wide);
        assert_eq!(mapped_tokens_and_memory(&window), (true, true));
        let root = &window.window;
        let (t, m) = (
            bounds_in(window.map.token_map(), root),
            bounds_in(window.map.memory_map(), root),
        );
        assert!(t.x() + t.width() <= m.x() + 1.0, "tokens left of memory");
        assert!((t.width() - m.width()).abs() <= 4.0, "50/50 halves");
        window.window.close();
        settle();
    });
}

#[test]
fn the_list_spans_the_full_width_below_the_maps_and_keeps_five_rows() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutListQA", 1280, 800, &tipico());
        let root = &window.window;
        let rack = descendants(root.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("session-rack"))
            .expect("the list view");
        let (l, m) = (
            bounds_in(&rack, root),
            bounds_in(window.map.memory_map(), root),
        );
        assert!(l.y() >= m.y() + m.height() - 1.0, "list below the maps");
        assert!(
            l.width() >= 1280.0 * 0.95,
            "list is full width: {}",
            l.width()
        );
        assert!(
            l.height() >= (LIST_MIN_ROWS * ROW_PX) as f32,
            "five rows of room: {}",
            l.height()
        );
        window.window.close();
        settle();
    });
}

#[test]
fn mid_window_shows_one_map_with_a_tokens_memory_toggle() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutMidQA", 840, 700, &cockpit());
        assert_eq!(window.map.tier(), crate::map_page::Tier::Toggle);
        assert!(window.map.toggle().is_mapped(), "the toggle shows");
        assert_eq!(window.map.shown_map(), crate::map_page::Shown::Tokens);
        assert_eq!(mapped_tokens_and_memory(&window), (true, false));
        window.map.toggle().set_active_name(Some("memory"));
        settle();
        assert_eq!(window.map.shown_map(), crate::map_page::Shown::Memory);
        assert_eq!(mapped_tokens_and_memory(&window), (false, true));
        window.map.toggle().set_active_name(Some("tokens"));
        settle();
        assert_eq!(mapped_tokens_and_memory(&window), (true, false));
        window.window.close();
        settle();
    });
}

#[test]
fn memory_uses_the_whole_row_without_token_data() {
    gtk::test_synced(|| {
        for (w, h) in [(1280, 800), (840, 700)] {
            let id = format!("io.agentcenter.LayoutNoTokensQA{w}");
            let window = open(&id, w, h, &tipico());
            assert_eq!(mapped_tokens_and_memory(&window), (false, true));
            assert!(!window.map.toggle().is_mapped());
            assert!(window.map.memory_map().width() >= window.map.widget().width() - 32);
            window.apply(Ok(Frame {
                snapshot: Arc::new(cockpit()),
                history: None,
            }));
            settle();
            assert_eq!(mapped_tokens_and_memory(&window), (true, w == 1280));
            assert_eq!(window.map.toggle().is_mapped(), w == 840);
            window.window.close();
            settle();
        }
    });
}

#[test]
fn narrow_window_shows_two_labelled_strips_and_no_map() {
    gtk::test_synced(|| {
        // The cockpit fixture carries token burn; tipico-40 has none, and an
        // empty Tokens strip is left out at 360 px
        // (at_360_the_tokens_strip_is_left_out_while_it_has_no_sessions).
        let window = open("io.agentcenter.LayoutNarrowQA", 360, 640, &cockpit());
        assert!(
            !window.map.token_input().sessions.is_empty(),
            "the fixture carries token spend"
        );
        assert_eq!(window.map.tier(), crate::map_page::Tier::Strips);
        assert_eq!(mapped_tokens_and_memory(&window), (false, false));
        let labels: Vec<String> = descendants(window.map.widget().upcast_ref())
            .into_iter()
            .filter(|w| w.is_mapped())
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .map(|l| l.label().to_string())
            .collect();
        for word in ["Tokens", "Memory"] {
            assert!(labels.iter().any(|l| l == word), "{word} strip label");
        }
        window.window.close();
        settle();
    });
}

#[test]
fn a_short_window_turns_the_maps_into_strips() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutShortQA", 1280, 800, &cockpit());
        window.map.set_height_sp(560.0);
        settle_until(|| mapped_tokens_and_memory(&window) == (false, false));
        assert_eq!(mapped_tokens_and_memory(&window), (false, false));
        window.map.set_height_sp(900.0);
        settle_until(|| mapped_tokens_and_memory(&window) == (true, true));
        assert_eq!(mapped_tokens_and_memory(&window), (true, true));
        window.window.close();
        settle();
    });
}

/// The strips key on height as well as width: a short, wide window gets
/// them, and with them the compact `strips` class.
#[test]
fn a_short_wide_window_gets_the_strips_class() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.ShortWideStripsQA", 1280, 800, &tipico());
        settle();
        assert!(!window.map.widget().has_css_class("strips"));
        assert!(resize_until(&window, 500, (false, false)));
        assert!(
            window.map.widget().has_css_class("strips"),
            "a 1280 x 500 window shows the strips without the strips class"
        );
        window.window.close();
        settle();
    });
}

/// Resizes the open window to `height` and settles until the maps show
/// `want` (tokens, memory), up to ~3.5 s.
fn resize_until(window: &Window, height: i32, want: (bool, bool)) -> bool {
    window.window.set_default_size(1280, height);
    settle_until(|| mapped_tokens_and_memory(window) == want)
}

#[test]
fn the_maps_follow_the_window_height_across_the_560_sp_threshold() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutHeightFollowQA", 1280, 800, &cockpit());
        assert_eq!(mapped_tokens_and_memory(&window), (true, true));
        assert!(
            resize_until(&window, 500, (false, false)),
            "a window 500 px tall turns the maps into strips"
        );
        assert!(
            resize_until(&window, 800, (true, true)),
            "a window 800 px tall brings the maps back"
        );
        window.window.close();
        settle();
    });
}

/// Changing `gtk-xft-dpi` changes `height_sp` even when the surface pixel
/// height stays constant, so the maps tier must switch without a resize.
#[test]
fn the_maps_follow_text_scale_changes_without_a_window_resize() {
    gtk::test_synced(|| {
        struct DpiGuard {
            settings: gtk::Settings,
            prev: i32,
        }
        impl Drop for DpiGuard {
            fn drop(&mut self) {
                self.settings.set_gtk_xft_dpi(self.prev);
            }
        }
        let window = open(
            "io.agentcenter.LayoutTextScaleFollowQA",
            1800,
            700,
            &cockpit(),
        );
        let settings = gtk::Settings::default().expect("default settings");
        let _guard = DpiGuard {
            prev: settings.gtk_xft_dpi(),
            settings: settings.clone(),
        };
        settings.set_gtk_xft_dpi(96 * 1024);
        assert!(
            settle_until(|| mapped_tokens_and_memory(&window) == (true, true)),
            "at 1.0x text scale an 1800x700 window shows both maps"
        );
        settings.set_gtk_xft_dpi(144 * 1024);
        assert!(
            settle_until(|| mapped_tokens_and_memory(&window) == (false, false)),
            "at 1.5x text scale (1200x467 sp) the maps must switch to strips without resizing"
        );
        settings.set_gtk_xft_dpi(96 * 1024);
        assert!(
            settle_until(|| mapped_tokens_and_memory(&window) == (true, true)),
            "returning to 1.0x text scale must bring both maps back without resizing"
        );
        window.window.close();
        settle();
    });
}

/// The height reaches the maps from a signal, not from a callback run on
/// every frame: that callback kept the GPU clock awake while idle (3.35 %
/// of a core against a 2 % budget). `window.rs` must not register any
/// `add_tick_callback(`.
#[test]
fn the_height_check_registers_no_per_frame_tick_callback() {
    let source = include_str!("window.rs");
    let lines: Vec<&str> = source.lines().collect();
    let sets: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            lines[i].contains("set_height_sp(") && !lines[i].trim_start().starts_with("//")
        })
        .collect();
    assert!(!sets.is_empty(), "window.rs still feeds the maps a height");
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            continue;
        }
        assert!(
            !line.contains("add_tick_callback("),
            "line {}: window.rs must not register a per-frame tick callback",
            i + 1
        );
    }
}

/// Hidden stack pages (Detail and error StatusPage) must not be measured
/// during the initial layout pass before the first frame paints.
#[test]
fn startup_stacks_are_not_homogeneous() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.StartupStacksQA", 1280, 800, &tipico());
        assert!(
            !window.stack.is_hhomogeneous() && !window.stack.is_vhomogeneous(),
            "outer page stack must not measure hidden error status page on first layout"
        );
        let content_stack = descendants(window.split.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Stack>().ok())
            .find(|s| s.child_by_name("overview").is_some() && s.child_by_name("detail").is_some())
            .expect("overview/detail content stack");
        assert!(
            !content_stack.is_hhomogeneous() && !content_stack.is_vhomogeneous(),
            "overview/detail stack must not measure hidden detail page on first layout"
        );
        window.window.close();
        settle();
    });
}

/// Deferred startup work registered via `app::after_first_paint` must not run
/// before the window presents and must execute exactly once after painting.
#[test]
fn after_first_paint_runs_once_after_window_paints() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.AfterFirstPaintQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window = Window::new(&app, false, &Prefs::from_source(None, None), |_| {});
        let calls = Rc::new(Cell::new(0u32));
        let counter = calls.clone();
        crate::app::after_first_paint(&window.window, move || {
            counter.set(counter.get() + 1);
        });
        assert_eq!(calls.get(), 0, "callback must not run before present");
        window.window.present();
        assert!(
            settle_until(|| calls.get() == 1),
            "callback must run after the first frame paints"
        );
        window.window.queue_draw();
        settle();
        assert_eq!(
            calls.get(),
            1,
            "callback must run only once across repaints"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn chips_verdict_and_reclaim_share_one_row_spanning_both_maps() {
    gtk::test_synced(|| {
        let mut snap = cockpit();
        snap.machine = tipico().machine;
        let window = open("io.agentcenter.LayoutRowQA", 1280, 800, &snap);
        let root = &window.window;
        let (chips, reclaim) = (window.map.chips_row(), window.map.reclaim_button());
        let (c, r) = (bounds_in(chips, root), bounds_in(reclaim, root));
        let row = bounds_in(window.map.status_row(), root);
        let (t, m) = (
            bounds_in(window.map.token_map(), root),
            bounds_in(window.map.memory_map(), root),
        );
        assert!(
            r.y() < t.y() && c.y() < t.y(),
            "the row sits above both maps"
        );
        assert!((c.y() - r.y()).abs() < 40.0, "chips and Reclaim on one row");
        assert!(row.x() <= t.x() + 1.0, "row starts over the token map");
        assert!(
            row.x() + row.width() >= m.x() + m.width() - 1.0,
            "row ends over the memory map"
        );
        assert!(
            r.x() + r.width() >= m.x() + m.width() - 24.0,
            "Reclaim sits at the right end"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn memory_column_has_an_eight_px_capacity_bar_under_its_heading() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutCapQA", 1280, 800, &tipico());
        let root = &window.window;
        let bar = window.map.capacity_bar();
        assert!(bar.is_mapped(), "shown in the two-map layout");
        let (b, m) = (
            bounds_in(bar, root),
            bounds_in(window.map.memory_map(), root),
        );
        assert_eq!(b.height().round() as i32, 8);
        assert!(b.y() + b.height() <= m.y() + 1.0, "bar above the map");
        window.window.close();
        settle();
    });
}

#[test]
fn the_detail_replaces_the_maps_and_the_list_stays() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.LayoutDetailQA", 1280, 800, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        assert!(!window.map.memory_map().is_mapped(), "the maps give way");
        assert!(!window.map.token_map().is_mapped());
        assert!(window.detail.toolbar.is_mapped(), "the detail shows");
        let rack = descendants(window.window.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("session-rack"))
            .unwrap();
        assert!(rack.is_mapped(), "the list stays below it");
        window.window.close();
        settle();
    });
}

#[test]
fn escape_returns_focus_to_the_memory_tile_that_opened_the_detail() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.LayoutEscTileQA", 1280, 800, &tipico());
        let map = window.map.memory_map();
        let tile = map
            .tiles()
            .into_iter()
            .find(|t| crate::memory_map::MemoryMap::tile_pid(t).is_some())
            .expect("a session tile");
        assert!(tile.grab_focus());
        let keys = map.observe_controllers();
        let ctl = (0..keys.n_items())
            .filter_map(|i| keys.item(i).and_downcast::<gtk::EventControllerKey>())
            .next()
            .unwrap();
        use gtk::glib::translate::IntoGlib;
        assert!(ctl.emit_by_name::<bool>(
            "key-pressed",
            &[
                &gtk::gdk::Key::Return.into_glib(),
                &0u32,
                &gtk::gdk::ModifierType::empty()
            ],
        ));
        settle();
        assert!(
            window.detail.toolbar.is_mapped(),
            "the tile opened the detail"
        );
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.detail-back", None).unwrap();
        settle();
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(tile),
            "Esc returns to the tile"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn escape_returns_focus_to_the_row_that_opened_the_detail() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.LayoutEscRowQA", 1280, 800, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        window.list.focus_selected();
        let rack = descendants(window.window.upcast_ref())
            .into_iter()
            .find_map(|w| {
                w.has_css_class("session-rack")
                    .then(|| w.downcast::<gtk::ListView>().ok())
                    .flatten()
            })
            .unwrap();
        rack.emit_by_name::<()>("activate", &[&0_u32]);
        settle();
        // Focus is somewhere else when Back runs (the list is always on screen,
        // so without this the row would keep it by itself).
        gtk::prelude::GtkWindowExt::set_focus(&window.window, gtk::Widget::NONE);
        assert!(!focus_is_on_a_list_row(&window));
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.detail-back", None).unwrap();
        settle();
        assert!(focus_is_on_a_list_row(&window));
        window.window.close();
        settle();
    });
}

#[test]
fn every_snapshot_updates_the_spend_tracker_and_feeds_the_token_map() {
    gtk::test_synced(|| {
        let mut snap = tipico();
        let key = (snap.sessions[0].pid, snap.sessions[0].starttime);
        let set = |snap: &mut Snapshot, v: u64| {
            let mut value = serde_json::to_value(&*snap).unwrap();
            value["sessions"][0]["overlay"]["spend_30m"] = serde_json::json!(v);
            *snap = serde_json::from_value(value).unwrap();
        };
        set(&mut snap, 12_345);
        let window = open("io.agentcenter.LayoutSpendQA", 1280, 800, &snap);
        assert_eq!(window.spend.borrow().spend_30m(key), Some(12_345));
        assert_eq!(
            window.map.token_input(),
            crate::token_map::TokenInput::from_snapshot(&snap, &window.spend.borrow()),
            "the map got the input built from the tracker"
        );
        let mut next = snap.clone();
        next.taken_at_ms += 1000;
        set(&mut next, 99_000);
        window.apply(Ok(Frame {
            snapshot: Arc::new(next),
            history: None,
        }));
        assert_eq!(window.spend.borrow().spend_30m(key), Some(99_000));
        window.window.close();
        settle();
    });
}

// ---- Header card (68b4d6bd): File, View and Help as header buttons ----------

/// Every action name a menu model reaches, submenus and sections included.
fn model_actions(model: &gtk::gio::MenuModel, out: &mut Vec<String>) {
    for i in 0..model.n_items() {
        if let Some(action) = model
            .item_attribute_value(i, "action", Some(gtk::glib::VariantTy::STRING))
            .and_then(|v| v.get::<String>())
        {
            let target = model
                .item_attribute_value(i, "target", None)
                .map(|t| t.print(false).to_string())
                .unwrap_or_default();
            out.push(format!("{action}({target})"));
        }
        for link in ["submenu", "section"] {
            if let Some(inner) = model.item_link(i, link) {
                model_actions(&inner, out);
            }
        }
    }
}

fn actions_of(model: &gtk::gio::MenuModel) -> Vec<String> {
    let mut out = Vec::new();
    model_actions(model, &mut out);
    out.sort();
    out
}

fn menu_buttons(window: &Window) -> Vec<gtk::MenuButton> {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::MenuButton>().ok())
        .collect()
}

/// The File/View/Help button of that name, mnemonic underscores ignored.
fn named_button(window: &Window, name: &str) -> Option<gtk::MenuButton> {
    menu_buttons(window)
        .into_iter()
        .find(|b| b.label().is_some_and(|l| l.replace('_', "") == name))
}

fn primary_button(window: &Window) -> Option<gtk::MenuButton> {
    menu_buttons(window)
        .into_iter()
        .find(|b| b.icon_name().as_deref() == Some("open-menu-symbolic"))
}

/// The window's own header bar: the one that holds the page switcher.
fn window_header(window: &Window) -> adw::HeaderBar {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<adw::HeaderBar>().ok())
        .find(|b| {
            descendants(b.upcast_ref())
                .iter()
                .any(|w| w.is::<adw::InlineViewSwitcher>())
        })
        .expect("window header bar")
}

fn shown(w: &impl IsA<gtk::Widget>) -> bool {
    w.is_mapped() && w.is_child_visible()
}

fn old_menu_actions() -> Vec<String> {
    actions_of(crate::menu::model().upcast_ref())
}

fn no_menu_row(window: &Window) {
    assert!(
        !descendants(window.window.upcast_ref())
            .iter()
            .any(|w| w.is::<gtk::PopoverMenuBar>()),
        "the 30 px menu row is gone"
    );
}

#[test]
fn wide_header_has_file_view_help_buttons_and_no_menu_row() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.HdrWideQA", 1600, 800, &tipico());
        no_menu_row(&window);
        let mut reached = Vec::new();
        for name in ["File", "View", "Help"] {
            let button = named_button(&window, name).unwrap_or_else(|| panic!("{name} button"));
            assert!(shown(&button), "{name} is shown at 1600 px");
            assert!(button.has_css_class("flat"), "{name} is flat");
            assert!(
                button.property::<bool>("always-show-arrow"),
                "{name} has an arrow"
            );
            reached.extend(actions_of(&button.menu_model().expect("a menu model")));
        }
        reached.sort();
        assert_eq!(reached, old_menu_actions(), "no action lost");
        assert!(
            primary_button(&window).is_none_or(|b| !shown(&b)),
            "the primary menu is collapsed away"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn header_buttons_sit_after_a_separator_next_to_the_switcher() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.HdrOrderQA", 1600, 800, &tipico());
        let file = named_button(&window, "File").expect("File button");
        let separator = descendants(window.window.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Separator>().ok())
            .find(|s| {
                s.orientation() == gtk::Orientation::Vertical
                    && s.width_request() <= 1
                    && s.height_request() == 20
            })
            .expect("a 1x20 separator");
        let bar = window_header(&window);
        assert!(file.is_ancestor(&bar) && separator.is_ancestor(&bar));
        let at = |w: &gtk::Widget| w.compute_bounds(&bar).unwrap().x();
        assert!(at(separator.upcast_ref()) < at(file.upcast_ref()));
        assert!(
            at(window.switcher_bar.upcast_ref()) >= 0.0 && at(separator.upcast_ref()) > 0.0,
            "the separator follows the page switcher on the left"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn below_1500_sp_one_primary_menu_holds_the_whole_model_and_answers_f10() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.HdrNarrowQA", 1280, 800, &tipico());
        no_menu_row(&window);
        let primary = primary_button(&window).expect("primary menu button");
        assert!(shown(&primary));
        assert!(
            primary.property::<bool>("primary"),
            "primary menus open on F10"
        );
        for name in ["File", "View", "Help"] {
            assert!(
                named_button(&window, name).is_none_or(|b| !shown(&b)),
                "{name} collapses into the primary menu below 1500 sp"
            );
        }
        assert_eq!(
            actions_of(&primary.menu_model().expect("a menu model")),
            old_menu_actions(),
            "the primary menu holds every action"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn the_primary_menu_is_also_the_menu_at_phone_width() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.HdrPhoneQA", 360, 640, &tipico());
        no_menu_row(&window);
        let primary = primary_button(&window).expect("primary menu button");
        assert!(shown(&primary));
        assert!(named_button(&window, "File").is_none_or(|b| !shown(&b)));
        window.window.close();
        settle();
    });
}

#[test]
fn the_header_is_first_in_the_tab_order_and_holds_the_menu_buttons() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.HdrTabQA", 1600, 800, &tipico());
        let bar = window_header(&window);
        gtk::prelude::GtkWindowExt::set_focus(&window.window, gtk::Widget::NONE);
        let mut stops = Vec::new();
        for _ in 0..5 {
            assert!(window.window.child_focus(gtk::DirectionType::TabForward));
            stops.push(gtk::prelude::GtkWindowExt::focus(&window.window).unwrap());
        }
        let first_outside = stops.iter().position(|w| !w.is_ancestor(&bar));
        for name in ["File", "View", "Help"] {
            let button = named_button(&window, name).expect(name);
            let at = stops
                .iter()
                .position(|w| w == button.upcast_ref::<gtk::Widget>() || w.is_ancestor(&button))
                .unwrap_or_else(|| panic!("{name} is a Tab stop in the header"));
            assert!(
                first_outside.is_none_or(|o| at < o),
                "{name} comes before anything outside the header"
            );
        }
        assert!(
            stops[0].is_ancestor(&bar),
            "the first stop is in the header"
        );
        window.window.close();
        settle();
    });
}

/// Opens the detail of the busiest session in a window of `width` sp.
fn open_detail(id: &str, width: i32) -> (Window, gtk::Widget) {
    let snap = tipico();
    let window = open(id, width, 700, &snap);
    assert!(window.list.select_pid(busiest_pid(&snap)));
    let list_view = descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("session-rack"))
        .find_map(|w| w.downcast::<gtk::ListView>().ok())
        .unwrap();
    list_view.emit_by_name::<()>("activate", &[&0_u32]);
    settle();
    let header = descendants(window.detail.toolbar.upcast_ref())
        .into_iter()
        .find(|w| w.is::<adw::HeaderBar>())
        .expect("the detail page's header");
    (window, header)
}

fn mapped_button(root: &gtk::Widget, label: Option<&str>, css: &str) -> Option<gtk::Button> {
    descendants(root)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| {
            b.is_mapped()
                && (label.is_none() || b.label().as_deref() == label)
                && (css.is_empty() || b.has_css_class(css))
        })
}

fn detail_page_has_back_and_handoff_compact(id: &'static str, width: i32) {
    gtk::test_synced(move || {
        let (window, header) = open_detail(id, width);
        assert!(window.narrow.get());
        assert!(
            window.split.shows_content(),
            "the detail is a page over the list"
        );
        assert!(
            mapped_button(&header, None, "back").is_some(),
            "a visible back button in the page header at {width} sp"
        );
        for action in ["Handoff", "Compact"] {
            assert!(
                mapped_button(&header, Some(action), "").is_some(),
                "{action} sits in the page header at {width} sp"
            );
        }
        window.window.close();
        settle();
    });
}

#[test]
fn the_840_sp_detail_is_a_page_with_a_back_button_and_handoff_compact_in_its_header() {
    detail_page_has_back_and_handoff_compact("io.agentcenter.DetailPage840QA", 840);
}

#[test]
fn the_360_sp_detail_is_a_page_with_a_back_button_and_handoff_compact_in_its_header() {
    detail_page_has_back_and_handoff_compact("io.agentcenter.DetailPage360QA", 360);
}

/// The header buttons are a second door to the same controls, so they cannot
/// show once the detail shares the page with the maps (the wide window).
#[test]
fn wide_detail_has_no_page_header_and_returns_on_mouse_back_too() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.DetailWideMouseQA", 1280, 800, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        assert!(
            mapped_button(window.detail.toolbar.upcast_ref(), Some("Handoff"), "").is_none(),
            "no page header, so no header copy of Handoff"
        );
        let controllers = window.window.observe_controllers();
        let mouse_back = (0..controllers.n_items())
            .filter_map(|i| controllers.item(i))
            .filter_map(|c| c.downcast::<gtk::GestureClick>().ok())
            .find(|g| g.button() == 8)
            .expect("mouse button 8 (back) is bound on the window");
        let content = content_stack(&window);
        assert_eq!(content.visible_child_name().as_deref(), Some("detail"));
        mouse_back.emit_by_name::<()>("pressed", &[&1_i32, &0.0_f64, &0.0_f64]);
        settle();
        assert_eq!(content.visible_child_name().as_deref(), Some("overview"));
        window.window.close();
        settle();
    });
}

/// Owner's bug (25/10), end to end: with session X in the detail, the
/// Action button of row Y selects Y; the detail follows in an idle and
/// rediscovers the control. X's ready control is never pressed; Y's is,
/// once it is up.
#[test]
fn the_row_action_presses_the_control_once_its_session_is_shown() {
    gtk::test_synced(|| {
        let cockpit: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/cockpit.json")).unwrap();
        let window = open("io.agentcenter.RowActionQA", 1280, 800, &cockpit);
        let root = &window.window;
        let compact_row = || {
            descendants(root.upcast_ref())
                .into_iter()
                .filter(|w| w.has_css_class("row-action") && w.is_drawable())
                .filter_map(|w| w.downcast::<gtk::Button>().ok())
                .find(|b| b.tooltip_text().as_deref() == Some("Compact context"))
        };
        assert!(
            settle_until(|| compact_row().is_some()),
            "a row asking for Compact in view"
        );
        let action = compact_row().unwrap();
        // Learn Y's pid through its own Action, then show another session X.
        action.emit_clicked();
        assert!(
            settle_until(|| window.detail.shown_pid().is_some()),
            "Y shown"
        );
        let y = window.detail.shown_pid().unwrap();
        let store = window.model.borrow().store().clone();
        let x = (0..store.n_items())
            .filter_map(|i| {
                store
                    .item(i)
                    .and_downcast::<crate::session_object::SessionObject>()
            })
            .map(|o| o.pid())
            .find(|&p| p != y)
            .expect("a second session");
        assert!(window.list.select_pid(x));
        assert!(
            settle_until(|| window.detail.shown_pid() == Some(x)),
            "X in the detail"
        );
        let control = descendants(root.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Compact…"))
            .expect("the detail's Compact control");
        let clicks = Rc::new(Cell::new(0));
        let seen = clicks.clone();
        control.connect_clicked(move |_| seen.set(seen.get() + 1));
        // X's control is up when Y's Action is clicked.
        control.set_sensitive(true);
        action.emit_clicked();
        assert_eq!(clicks.get(), 0, "X's control is not Y's");
        assert!(
            settle_until(|| window.detail.shown_pid() == Some(y)),
            "Y in the detail"
        );
        assert_eq!(clicks.get(), 0, "Y's control is not up yet");
        // Y's capability read returns: its control comes up.
        control.set_sensitive(true);
        assert!(settle_until(|| clicks.get() > 0), "pressed for Y");
        settle();
        assert_eq!(clicks.get(), 1, "pressed once");
        window.window.close();
        settle();
    });
}

fn cockpit_with_subagents() -> Snapshot {
    let mut v: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/snapshots/cockpit.json")).unwrap();
    for (name, live, total) in [
        ("atlas-api-auth-refactor", 3, 5),
        ("quill-flaky-tests", 1, 2),
    ] {
        let s = v["sessions"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["overlay"]["name"] == name)
            .unwrap();
        s["overlay"]["subagents_live"] = serde_json::json!(live);
        s["overlay"]["subagents_total"] = serde_json::json!(total);
    }
    serde_json::from_value(v).unwrap()
}

fn gauge(window: &Window) -> gtk::MenuButton {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::MenuButton>().ok())
        .find(|b| b.has_css_class("session-gauge"))
        .expect("the session gauge")
}

/// (name, value) of each popover row, in order.
fn gauge_rows(button: &gtk::MenuButton) -> Vec<(String, String)> {
    let popover = button.popover().expect("the gauge popover");
    let text = |w: &gtk::Widget, class: &str| {
        descendants(w)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .find(|l| l.has_css_class(class))
            .map(|l| l.label().to_string())
    };
    descendants(popover.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("gauge-row"))
        .map(|row| {
            (
                text(&row, "gauge-name").expect("row name"),
                text(&row, "gauge-value").expect("row value"),
            )
        })
        .collect()
}

fn gauge_number(button: &gtk::MenuButton) -> String {
    descendants(button.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .find(|l| l.has_css_class("gauge-number"))
        .expect("the number inside the gauge")
        .label()
        .to_string()
}

fn row<'a>(rows: &'a [(String, String)], name: &str) -> &'a str {
    rows.iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no row {name}: {rows:?}"))
        .1
        .as_str()
}

#[test]
fn the_gauge_sits_in_the_machine_strip_and_counts_open_agent_sessions() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.GaugeHdrQA",
            1280,
            800,
            &cockpit_with_subagents(),
        );
        let button = gauge(&window);
        assert!(
            button.is_ancestor(&window.strip.widget),
            "in the machine strip"
        );
        assert!(
            !button.is_ancestor(&window_header(&window)),
            "no longer in the header bar"
        );
        assert!(shown(&button));
        assert_eq!(gauge_number(&button), "7", "the herdr multiplexer is out");
        let label = "7 open sessions, 4 live sub-sessions; 11 of 40";
        assert_eq!(button.tooltip_text().as_deref(), Some(label));
        window.window.close();
        settle();
    });
}

/// The strip's own cell, drawn inside the strip and beside the other cells
/// in the row, and inside it in the 2x2 layout under 600 px.
fn gauge_cell_in_strip_at(id: &str, width: i32, height: i32) {
    let window = open(id, width, height, &cockpit_with_subagents());
    let button = gauge(&window);
    assert!(
        settle_until(|| button.is_mapped() && button.width() > 10),
        "the gauge is drawn"
    );
    let root = &window.window;
    let (b, strip) = (
        bounds_in(&button, root),
        bounds_in(&window.strip.widget, root),
    );
    assert!(
        b.x() >= strip.x()
            && b.x() + b.width() <= strip.x() + strip.width() + 0.5
            && b.y() >= strip.y()
            && b.y() + b.height() <= strip.y() + strip.height() + 0.5,
        "inside the strip at {width} px: {b:?} in {strip:?}"
    );
    window.window.close();
    settle();
}

#[test]
fn the_gauge_cell_fits_the_strip_in_a_row() {
    gtk::test_synced(|| gauge_cell_in_strip_at("io.agentcenter.GaugeRowQA", 1280, 800));
}

#[test]
fn the_gauge_cell_fits_the_strip_in_the_2x2_layout() {
    gtk::test_synced(|| {
        gauge_cell_in_strip_at("io.agentcenter.GaugeCompactQA", 360, 640);
    });
}

#[test]
fn the_popover_breaks_the_load_down_per_tool_and_per_session() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.GaugePopQA",
            1280,
            800,
            &cockpit_with_subagents(),
        );
        let button = gauge(&window);
        button.popup();
        assert!(settle_until(|| button.popover().unwrap().is_visible()));
        let rows = gauge_rows(&button);
        assert_eq!(row(&rows, "Claude"), "3");
        assert_eq!(row(&rows, "pi"), "2");
        assert_eq!(row(&rows, "Codex"), "1");
        assert_eq!(row(&rows, "gemini"), "1");
        assert_eq!(row(&rows, "Live now"), "4");
        assert_eq!(row(&rows, "atlas-api-auth-refactor"), "3");
        assert_eq!(row(&rows, "quill-flaky-tests"), "1");
        assert!(
            rows.iter().all(|(n, _)| n != "ledger-migration-v4"),
            "a session with no live sub-session is not listed"
        );
        assert_eq!(row(&rows, "Spawned in total"), "7");
        let at = |n: &str| rows.iter().position(|(r, _)| r == n).unwrap();
        assert!(at("atlas-api-auth-refactor") < at("quill-flaky-tests"));
        button.popdown();
        window.window.close();
        settle();
    });
}

#[test]
fn unreported_sub_sessions_show_a_dash_never_zero() {
    gtk::test_synced(|| {
        let cockpit: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/cockpit.json")).unwrap();
        let window = open("io.agentcenter.GaugeDashQA", 1280, 800, &cockpit);
        let button = gauge(&window);
        let rows = gauge_rows(&button);
        assert_eq!(row(&rows, "Live now"), "–");
        assert_eq!(row(&rows, "Spawned in total"), "–");
        assert_eq!(row(&rows, "Claude"), "3");
        assert_eq!(
            button.tooltip_text().as_deref(),
            Some("7 open sessions, live sub-sessions unknown; at least 7 of 40")
        );
        window.window.close();
        settle();
    });
}

#[test]
fn the_gauge_colour_follows_the_ceiling() {
    gtk::test_synced(|| {
        // 38 agent sessions of 40: past 90 %.
        let window = open("io.agentcenter.GaugeLevelQA", 1280, 800, &tipico());
        let button = gauge(&window);
        assert_eq!(gauge_number(&button), "38");
        assert!(button.has_css_class("level-error"));
        window.apply(Ok(Frame {
            snapshot: Arc::new(cockpit_with_subagents()),
            history: None,
        }));
        assert!(settle_until(|| button.has_css_class("level-normal")));
        assert!(!button.has_css_class("level-error"));
        window.window.close();
        settle();
    });
}

#[test]
fn the_popover_opens_from_the_keyboard() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.GaugeKeyQA",
            1280,
            800,
            &cockpit_with_subagents(),
        );
        let button = gauge(&window);
        // A MenuButton hands focus to its inner toggle: that one is on Tab.
        let toggle = descendants(button.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<gtk::ToggleButton>().ok())
            .expect("the inner toggle");
        assert!(toggle.is_focusable(), "reachable by Tab");
        assert!(button.grab_focus());
        assert!(button.activate(), "Enter or Space");
        assert!(settle_until(|| button.popover().unwrap().is_visible()));
        window.window.close();
        settle();
    });
}

#[test]
fn an_unchanged_snapshot_keeps_the_popover_rows_and_a_change_rebuilds_them() {
    gtk::test_synced(|| {
        let snap = cockpit_with_subagents();
        let window = open("io.agentcenter.GaugeQuietQA", 1280, 800, &snap);
        let button = gauge(&window);
        let first = |b: &gtk::MenuButton| {
            descendants(b.popover().unwrap().upcast_ref())
                .into_iter()
                .find(|w| w.has_css_class("gauge-row"))
                .unwrap()
        };
        let before = first(&button);
        let mut later = snap.clone();
        later.taken_at_ms += 1_000;
        window.apply(Ok(Frame {
            snapshot: Arc::new(later.clone()),
            history: None,
        }));
        assert_eq!(first(&button), before, "same counts: same widgets");
        later.sessions[1].overlay.as_mut().unwrap().subagents_live = Some(2);
        window.apply(Ok(Frame {
            snapshot: Arc::new(later),
            history: None,
        }));
        assert_ne!(first(&button), before, "new counts: rows rebuilt");
        window.window.close();
        settle();
    });
}

/// The RAM bar gauge sits in the machine strip's RAM cell, drawn and inside
/// that cell, with absolute and percent values for tipico-40; the dashed
/// RAM-available column is gone from the memory map.
fn ram_gauge_in_strip_at(id: &str, width: i32, height: i32) {
    let window = open(id, width, height, &tipico());
    let bar = window.strip.ram_gauge_widget().clone();
    assert!(
        settle_until(|| bar.is_mapped() && bar.width() > 20),
        "the gauge is drawn"
    );
    let root = &window.window;
    assert!(
        bar.is_ancestor(&window.strip.widget),
        "in the machine strip"
    );
    assert_eq!(
        bar.tooltip_text().as_deref(),
        Some(
            "RAM 29.3 / 38.0 GiB used (77 %) \u{b7} 8.7 GiB available (23 %) \u{b7} memory stall over limit"
        )
    );
    // The numbers are on screen, not only in the tooltip, in every layout.
    let line = window.strip.ram_gauge_text().clone();
    assert!(
        settle_until(|| line.is_mapped() && line.width() > 20),
        "the numbers line is drawn"
    );
    assert_eq!(
        line.label(),
        "29.3 / 38.0 GiB \u{b7} 77 % used \u{b7} 8.7 GiB (23 %) free"
    );
    assert!(!line.layout().is_ellipsized(), "never cut");
    let l = bounds_in(&line, root);
    let strip_b = bounds_in(&window.strip.widget, root);
    assert!(
        l.x() >= strip_b.x() && l.x() + l.width() <= strip_b.x() + strip_b.width() + 0.5,
        "the line stays inside the strip: {l:?}"
    );
    assert!(
        (bar.value() - 0.771).abs() < 0.001,
        "fill is in use / total"
    );
    let (b, strip) = (bounds_in(&bar, root), bounds_in(&window.strip.widget, root));
    assert!(
        b.x() >= strip.x() && b.x() + b.width() <= strip.x() + strip.width() + 0.5,
        "inside the strip at {width} px: {b:?} in {strip:?}"
    );
    window.window.close();
    settle();
}

#[test]
fn the_ram_gauge_is_in_the_machine_strip_wide() {
    gtk::test_synced(|| ram_gauge_in_strip_at("io.agentcenter.RamGaugeWideQA", 1280, 800));
}

#[test]
fn the_ram_gauge_is_in_the_machine_strip_2x2_when_narrow() {
    gtk::test_synced(|| {
        ram_gauge_in_strip_at("io.agentcenter.RamGaugeNarrowQA", 360, 640);
    });
}

/// Card 93dc0213: the context gauge's cell shows the fullest session's % and
/// name on screen (tipico-40: sable-export-csv at 96.4 %), drawn inside the
/// strip, and states the level in words.
fn context_gauge_in_strip_at(id: &str, width: i32, height: i32) {
    let window = open(id, width, height, &tipico());
    let gauge = window.strip.context();
    let (value, name, button) = (
        gauge.value_label().clone(),
        gauge.name_label().clone(),
        gauge.button.clone(),
    );
    assert!(
        settle_until(|| value.is_mapped()
            && value.width() > 10
            && name.is_mapped()
            && name.width() > 10),
        "the readout and the name are drawn at {width} px"
    );
    assert_eq!(value.label(), "96%");
    assert_eq!(name.label(), "sable-export-csv");
    assert!(!name.layout().is_ellipsized(), "the name is never cut");
    assert!(!value.layout().is_ellipsized());
    assert!(button.is_mapped(), "the ring is drawn");
    assert_eq!(
        button.tooltip_text().as_deref(),
        Some(
            "Context: highest 96% in sable-export-csv, critical (90% or more); \
             10 sessions at or above 75%, 3 at or above 90%"
        )
    );
    let root = &window.window;
    let strip = bounds_in(&window.strip.widget, root);
    for (what, w) in [
        ("value", value.upcast_ref::<gtk::Widget>()),
        ("name", name.upcast_ref()),
        ("ring", button.upcast_ref()),
    ] {
        let b = bounds_in(w, root);
        assert!(
            b.x() >= strip.x()
                && b.x() + b.width() <= strip.x() + strip.width() + 0.5
                && b.y() >= strip.y()
                && b.y() + b.height() <= strip.y() + strip.height() + 0.5,
            "{what} inside the strip at {width} px: {b:?} in {strip:?}"
        );
    }
    window.window.close();
    settle();
}

#[test]
fn the_context_gauge_shows_percent_and_session_name_wide() {
    gtk::test_synced(|| context_gauge_in_strip_at("io.agentcenter.CtxGaugeWideQA", 1280, 800));
}

#[test]
fn the_context_gauge_shows_percent_and_session_name_2x2_when_narrow() {
    gtk::test_synced(|| context_gauge_in_strip_at("io.agentcenter.CtxGaugeNarrowQA", 360, 640));
}

/// Como o `open`, mas com AGENTCENTER_DETAIL=busiest ja armado antes do
/// primeiro quadro: o caminho da captura `capture-gui.sh --detail`.
fn open_detail_at_start(id: &str, width: i32) -> Window {
    adw::init().expect("isolated Broadway display required");
    let app = adw::Application::builder()
        .application_id(id)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = Window::new(&app, false, &Prefs::from_source(None, None), |_| {});
    window.open_at_start.set(Some("busiest".into()));
    window.window.set_default_size(width, 800);
    window.apply(Ok(Frame {
        snapshot: Arc::new(tipico()),
        history: None,
    }));
    window.window.present();
    settle();
    window
}

/// Bug da captura: o detalhe aberto na partida empurrava a pagina vazia do
/// split (recolhido sempre) mesmo com a janela larga, onde o detalhe mora no
/// lugar dos mapas; a janela saia so com a faixa da maquina.
#[test]
fn wide_detail_opened_at_start_is_drawn_in_place_of_the_maps() {
    gtk::test_synced(|| {
        let window = open_detail_at_start("io.agentcenter.DetailStartWideQA", 1280);
        assert!(!window.narrow.get());
        assert!(
            !window.split.shows_content(),
            "wide, no empty page is pushed over the list"
        );
        assert_eq!(
            content_stack(&window).visible_child_name().as_deref(),
            Some("detail")
        );
        let tb = &window.detail.toolbar;
        assert!(
            settle_until(|| tb.is_mapped() && tb.height() > 100),
            "the detail is drawn"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn narrow_detail_opened_at_start_is_the_pushed_page() {
    gtk::test_synced(|| {
        let window = open_detail_at_start("io.agentcenter.DetailStartNarrowQA", 360);
        assert!(window.narrow.get());
        assert!(window.split.shows_content());
        let tb = &window.detail.toolbar;
        assert!(
            settle_until(|| tb.is_mapped() && tb.height() > 100),
            "the detail is drawn"
        );
        window.window.close();
        settle();
    });
}

/// O detalhe aberto na partida larga nao deixa pendencia: depois de
/// estreitar e voltar, selecionar outra sessao nao empurra o detalhe.
#[test]
fn wide_start_detail_leaves_nothing_that_pushes_a_later_selection() {
    gtk::test_synced(|| {
        let window = open_detail_at_start("io.agentcenter.DetailStartLeakQA", 1280);
        let snap = tipico();
        window.window.set_default_size(360, 800);
        assert!(settle_until(|| window.narrow.get()));
        window.split.set_show_content(false);
        settle();
        let other = snap
            .sessions
            .iter()
            .map(|s| s.pid)
            .find(|&p| p != busiest_pid(&snap))
            .unwrap();
        assert!(window.list.select_pid(other));
        settle();
        assert!(
            !window.split.shows_content(),
            "a selection alone does not push the detail"
        );
        window.window.close();
        settle();
    });
}

// ---- 360 px overflow (bug 8b4af569) ------------------------------------------

/// `inner` lies inside `outer` (px, half a px of rounding allowed).
fn inside(inner: &gtk::graphene::Rect, outer: &gtk::graphene::Rect) -> bool {
    inner.x() >= outer.x() - 0.5
        && inner.y() >= outer.y() - 0.5
        && inner.x() + inner.width() <= outer.x() + outer.width() + 0.5
        && inner.y() + inner.height() <= outer.y() + outer.height() + 0.5
}

fn mapped_with_class(window: &Window, class: &str) -> Vec<gtk::Widget> {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.is_mapped() && w.has_css_class(class))
        .collect()
}

/// What the desktop captures run with, for the length of a test: the app's
/// stylesheet (the widths and paddings are CSS) and an 11 pt DejaVu Sans,
/// named outright and installed by CI (`fonts-dejavu-core`) so the pixel
/// bounds below measure the same glyphs on every machine; `set` checks that
/// the family resolves. The Broadway
/// defaults (no stylesheet, Sans 10) hide the overflow. Tests run one at a
/// time on the main thread; the drop puts both back.
const DESKTOP_FONT: &str = "DejaVu Sans 11";

struct DesktopLook {
    provider: gtk::CssProvider,
    font: Option<gtk::glib::GString>,
}

impl DesktopLook {
    fn set() -> Self {
        adw::init().expect("isolated Broadway display required");
        let provider = gtk::CssProvider::new();
        provider.load_from_string(crate::app::STYLESHEET);
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("display"),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let settings = gtk::Settings::default().expect("default settings");
        let font = settings.gtk_font_name();
        settings.set_gtk_font_name(Some(DESKTOP_FONT));
        let desc = gtk::pango::FontDescription::from_string(DESKTOP_FONT);
        let family = gtk::Label::new(None)
            .pango_context()
            .load_font(&desc)
            .and_then(|f| f.describe().family())
            .map(|f| f.to_string());
        assert_eq!(
            family.as_deref(),
            Some("DejaVu Sans"),
            "{DESKTOP_FONT} does not resolve here: install fonts-dejavu-core"
        );
        Self { provider, font }
    }
}

impl Drop for DesktopLook {
    fn drop(&mut self) {
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_remove_provider_for_display(&display, &self.provider);
        }
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_font_name(self.font.as_deref());
        }
    }
}

/// Waits for the paned to lay its top out at the position it was given. A
/// breakpoint that flips the maps to strips lands inside a layout pass, so the
/// top and the labels take their final size one frame later, which Broadway
/// (no browser acknowledging frames) delays by about a second.
fn settle_paned(window: &Window) {
    let paned = descendants(window.window.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Paned>().ok())
        .expect("the window has a paned");
    settle_until(|| {
        paned.start_child().is_some_and(|c| {
            c.height()
                == if scrolled(&window.list).is_visible() {
                    paned.position()
                } else {
                    paned.height()
                }
        })
    });
    settle();
}

/// The content's least width at 360 px: a minimum above the window's makes
/// GTK allocate past the edge, which clips the header chip and the dropdowns.
#[test]
fn at_360_the_window_content_does_not_overflow_sideways() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360WidthQA", 360, 640, &tipico());
        settle_paned(&window);
        let content = window.window.content().expect("window content");
        let (least, _, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            least <= 360,
            "content needs {least} px at the least, 360 given"
        );
        assert!(
            content.width() <= 360,
            "content allocated {} px in a 360 px window",
            content.width()
        );
        let problems = crate::measure::overflow(window.window.upcast_ref(), Some(360));
        assert!(problems.is_empty(), "overflow: {problems:?}");
        window.window.close();
        settle();
    });
}

#[test]
fn at_360_the_waiting_chip_and_both_dropdowns_lie_inside_the_window() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360ChipsQA", 360, 640, &tipico());
        settle_paned(&window);
        let root = window.window.clone();
        let whole = gtk::graphene::Rect::new(0.0, 0.0, 360.0, 640.0);
        let stack = content_stack(&window);
        let region = bounds_in(&stack, &root);
        let chips = mapped_with_class(&window, "chip");
        assert!(!chips.is_empty(), "the waiting chips are shown");
        let mut clipped = Vec::new();
        for chip in &chips {
            let b = bounds_in(chip, &root);
            if !inside(&b, &whole) || !inside(&b, &region) {
                clipped.push(format!(
                    "chip {b:?} outside the window {whole:?} or the maps region {region:?}"
                ));
            }
        }
        let drops: Vec<gtk::Widget> = descendants(root.upcast_ref())
            .into_iter()
            .filter(|w| w.is_mapped() && w.is::<gtk::DropDown>())
            .collect();
        assert_eq!(drops.len(), 2, "sort and agent dropdowns are shown");
        for d in &drops {
            let b = bounds_in(d, &root);
            if !inside(&b, &whole) {
                clipped.push(format!("dropdown {b:?} outside the window {whole:?}"));
            }
            let bar = bounds_in(&window.switcher_bar, &root);
            if window.switcher_bar.reveals() && b.y() + b.height() > bar.y() {
                clipped.push(format!("dropdown {b:?} under the switcher bar {bar:?}"));
            }
        }
        assert!(clipped.is_empty(), "{}", clipped.join("; "));
        window.window.close();
        settle();
    });
}

/// The detail's header bar (Back, the empty title, Handoff and Compact copies)
/// belongs to the pushed page: the wide pane keeps it hidden, so the empty
/// title never shows beside the list.
#[test]
fn the_wide_detail_pane_hides_the_page_header() {
    gtk::test_synced(|| {
        let window = open_detail_at_start("io.agentcenter.WideDetailHeaderQA", 1280);
        let tb = &window.detail.toolbar;
        assert!(
            settle_until(|| tb.is_mapped() && tb.height() > 100),
            "the detail is drawn"
        );
        assert!(
            !tb.reveals_top_bars(),
            "the wide detail pane shows the pushed page's header bar"
        );
        window.window.close();
        settle();
    });
}

/// The pushed detail page at 360 px: its least width is what the window asks
/// for, so a minimum above 360 pushes the whole window past its edge.
#[test]
fn at_360_the_detail_page_does_not_overflow_sideways() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open_detail_at_start("io.agentcenter.Narrow360DetailQA", 360);
        let tb = &window.detail.toolbar;
        assert!(
            settle_until(|| tb.is_mapped() && tb.height() > 100),
            "the detail is drawn"
        );
        // The push slides the page in; checked mid-slide it lies off the edge.
        let root = window.window.clone();
        assert!(
            settle_until(|| tb.compute_bounds(&root).is_some_and(|b| b.x().abs() < 0.5)),
            "the detail page came to rest on the window"
        );
        // The bin lays the page out a frame after it comes to rest; until then
        // everything in it is 0 px wide and the walk below sees nothing.
        let page = descendants(tb.upcast_ref())
            .into_iter()
            .find(|w| w.is::<adw::BreakpointBin>())
            .expect("the detail's breakpoint bin");
        assert!(
            settle_until(|| page.width() > 0),
            "the detail page is laid out"
        );
        let (least, _, _, _) = tb.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            least <= 360,
            "detail page needs {least} px at the least, 360 given"
        );
        let content = window.window.content().expect("window content");
        let (least, _, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            least <= 360,
            "content needs {least} px at the least with the detail shown, 360 given"
        );
        let problems = crate::measure::overflow(window.window.upcast_ref(), Some(360));
        assert!(problems.is_empty(), "overflow: {problems:?}");
        window.window.close();
        settle();
    });
}

/// The memory strip is reachable at 360 x 640: whole inside what the paned
/// top shows, or in the overview's vertical scroller, which then has range and
/// brings it into view at the end. The list keeps 3 whole rows at this size
/// (owner, 2026-11-16), so tipico-40's strips, taller than what is left, scroll
/// as they already do under 40 waiting chips (#28).
fn assert_memory_strip_reachable(window: &Window) {
    let root = window.window.clone();
    let shown = shown_by_paned_top(window);
    assert!(
        settle_until(|| mapped_with_class(window, "memory-bar").len() == 1),
        "the memory strip is mapped"
    );
    let bars = mapped_with_class(window, "memory-bar");
    let b = bounds_in(&bars[0], &root);
    assert!(b.height() > 0.0, "the memory strip has a height");
    if inside(&b, &shown) {
        return;
    }
    let scroller = std::iter::successors(bars[0].parent(), |w| w.parent())
        .take_while(|w| w != content_stack(window).upcast_ref::<gtk::Widget>())
        .find_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
        .unwrap_or_else(|| {
            panic!("memory strip {b:?} clipped by the {shown:?} the paned top shows, no scroller")
        });
    let adj = scroller.vadjustment();
    settle_until(|| adj.upper() > adj.page_size() + 1.0);
    assert!(
        adj.upper() > adj.page_size() + 1.0,
        "the scroller has no range: upper {} for a page of {}",
        adj.upper(),
        adj.page_size()
    );
    adj.set_value(adj.upper() - adj.page_size());
    settle_until(|| inside(&bounds_in(&bars[0], &root), &shown));
    let b = bounds_in(&bars[0], &root);
    assert!(
        inside(&b, &shown),
        "scrolled to the end the memory strip {b:?} is outside the {shown:?} the paned top shows"
    );
}

#[test]
fn at_360_the_memory_strip_is_visible() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360MemoryQA", 360, 640, &tipico());
        settle_paned(&window);
        assert_memory_strip_reachable(&window);
        window.window.close();
        settle();
    });
}

/// The strips' height follows the chips: a snapshot that brings three chips
/// and an alert line after the window settled on a lighter one must still
/// leave the memory strip whole (the capture's tipico-40 lost it).
#[test]
fn at_360_the_memory_strip_stays_visible_when_a_busier_snapshot_arrives() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let calm: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/vazio.json")).unwrap();
        let window = open("io.agentcenter.Narrow360BusyQA", 360, 640, &calm);
        settle_paned(&window);
        window.apply(Ok(Frame {
            snapshot: Arc::new(tipico()),
            history: None,
        }));
        settle_paned(&window);
        assert_memory_strip_reachable(&window);
        window.window.close();
        settle();
    });
}

/// With no token spend the Tokens strip says "no sessions" and nothing else,
/// and at 360 x 640 its row is the height the memory strip loses in the
/// capture's real fonts: the strip is left out until there is spend to show.
#[test]
fn at_360_the_tokens_strip_is_left_out_while_it_has_no_sessions() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360NoTokensQA", 360, 640, &tipico());
        settle_paned(&window);
        let titled = |text: &str| {
            descendants(window.window.upcast_ref())
                .into_iter()
                .filter(|w| w.is_mapped())
                .filter_map(|w| w.downcast::<gtk::Label>().ok())
                .any(|l| l.label() == text)
        };
        assert!(!titled("Tokens"), "the empty Tokens strip takes a row");
        assert!(titled("Memory"), "the Memory strip stays");
        window.window.close();
        settle();
    });
}

/// The breakpoint bin hands its child the height of its reference (wide)
/// layout, which the stacked strips outgrow: Adwaita warns "requested 177 px,
/// 108 px available" and the bin clips the Memory heading and bar while the
/// paned leaves blank room below. The child gets what it asks for.
#[test]
fn at_360_the_maps_content_gets_the_height_it_asks_for() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360AskedQA", 360, 640, &tipico());
        settle_paned(&window);
        let bin = window
            .map
            .widget()
            .first_child()
            .expect("the breakpoint bin");
        let inner = bin
            .downcast::<adw::BreakpointBin>()
            .unwrap()
            .child()
            .unwrap();
        let asked = inner.measure(gtk::Orientation::Vertical, inner.width()).1;
        assert!(
            inner.height() >= asked,
            "the maps content is {} px tall and asks for {asked}",
            inner.height()
        );
        window.window.close();
        settle();
    });
}

fn paned_of(window: &Window) -> gtk::Paned {
    descendants(window.window.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Paned>().ok())
        .expect("the window has a paned")
}

/// The top of the paned is what the strips ask for (never the 64 px default
/// the narrow mode starts from), and the list keeps its chrome. Checked after
/// a busier snapshot, the case the re-clamp on every map render is for.
#[test]
fn at_360_the_paned_top_is_at_least_what_the_maps_need() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let calm: Snapshot =
            serde_json::from_str(include_str!("../tests/fixtures/snapshots/vazio.json")).unwrap();
        let window = open("io.agentcenter.Narrow360PanedQA", 360, 640, &calm);
        settle_paned(&window);
        window.apply(Ok(Frame {
            snapshot: Arc::new(tipico()),
            history: None,
        }));
        settle_paned(&window);
        let paned = paned_of(&window);
        let need = window.map.needed_height(content_stack(&window).width());
        assert!(
            need > STRIPS_TOP_PX,
            "the strips need {need} px, no more than the {STRIPS_TOP_PX} px default"
        );
        // The top takes what the strips need up to what leaves the list its
        // chrome and 3 whole rows; the page scrolls for the rest.
        let want =
            need.min((paned.height() - LIST_STRIPS_PX).max(STRIPS_TOP_PX.min(paned.height())));
        assert!(
            paned.position() >= want,
            "the paned top is {} px, the maps need {need} ({want} with the list's rows kept)",
            paned.position()
        );
        if paned.position() < need {
            // Cut short of what the strips need: the page scrolls for the rest.
            let scroller = window
                .map
                .widget()
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
                .expect("the maps page sits in a scroller");
            let adj = scroller.vadjustment();
            settle_until(|| adj.upper() > adj.page_size() + 1.0);
            assert!(
                adj.upper() > adj.page_size() + 1.0,
                "the top is cut short of the strips and the page has no range: upper {} for a page of {}",
                adj.upper(),
                adj.page_size()
            );
        }
        assert!(
            paned.position() <= paned.height() - LIST_CHROME_PX,
            "the paned top {} px leaves the list less than its {LIST_CHROME_PX} px chrome of {}",
            paned.position(),
            paned.height()
        );
        window.window.close();
        settle();
    });
}

/// tipico-40 with names and an agent type no 360 px window has room for:
/// long names unbreakable at any point, so only ellipsizing keeps them in.
fn long_names() -> Snapshot {
    let mut snap = tipico();
    for (i, s) in snap.sessions.iter_mut().enumerate() {
        if let Some(o) = s.overlay.as_mut() {
            o.name = Some(format!("{}{i}", "n".repeat(90)));
        }
        if i == 0 {
            s.agent = "a".repeat(70);
        }
    }
    snap
}

/// Names of any length: the chip's name and the dropdown's items give way,
/// since a minimum above the window's makes GTK allocate past the edge.
#[test]
fn at_360_long_names_do_not_widen_the_window() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360LongQA", 360, 640, &long_names());
        settle_paned(&window);
        let root = window.window.clone();
        let whole = gtk::graphene::Rect::new(0.0, 0.0, 360.0, 640.0);
        let content = window.window.content().expect("window content");
        let (least, _, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            least <= 360,
            "content needs {least} px at the least, 360 given"
        );
        // The longest list heading, beside the order and the subheading.
        window.list.set_sort_key(SortKey::SinceStart);
        settle_paned(&window);
        let (least, _, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            least <= 360,
            "content needs {least} px at the least with the since-start heading, 360 given"
        );
        assert!(
            !mapped_with_class(&window, "chip").is_empty(),
            "the waiting chips are shown"
        );
        // The stock item factory sizes the button to its longest item (155 and
        // 122 px here, 57 and 53 with the ellipsizing label); the two together
        // keep to half the window, or the order bar has no room for its label.
        let least_widths: i32 = descendants(root.upcast_ref())
            .into_iter()
            .filter(|w| w.is_mapped() && w.is::<gtk::DropDown>())
            .map(|d| d.measure(gtk::Orientation::Horizontal, -1).0)
            .sum();
        assert!(
            least_widths <= 180,
            "the dropdowns need {least_widths} px at the least, half the window is 180"
        );
        let mut clipped = Vec::new();
        for w in descendants(root.upcast_ref())
            .into_iter()
            .filter(|w| w.is_mapped() && (w.has_css_class("chip") || w.is::<gtk::DropDown>()))
        {
            let b = bounds_in(&w, &root);
            if !inside(&b, &whole) {
                clipped.push(format!("{} {b:?} outside {whole:?}", w.type_().name()));
            }
        }
        assert!(clipped.is_empty(), "{}", clipped.join("; "));
        window.window.close();
        settle();
    });
}

/// The compact cells take 6 px all round: the 2 x 2 grid has no room for the
/// 12 px sides of the wide row.
#[test]
fn at_360_the_machine_strip_cells_take_the_compact_padding() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360PaddingQA", 360, 640, &tipico());
        settle_paned(&window);
        let strip = descendants(window.window.upcast_ref())
            .into_iter()
            .find(|w| w.is_mapped() && w.has_css_class("machine-strip"))
            .expect("the machine strip");
        assert!(strip.has_css_class("compact"), "the strip is compact");
        // A widget's width() is its content box; the allocation adds the padding.
        let cell = strip.first_child().expect("a strip cell");
        let outer = cell.compute_bounds(&strip).expect("laid out");
        let (across, down) = (
            outer.width() - cell.width() as f32,
            outer.height() - cell.height() as f32,
        );
        assert!(
            (across - 12.0).abs() < 0.5 && (down - 12.0).abs() < 0.5,
            "the cell's padding takes {across} x {down} px, the compact padding is 6 + 6 each way"
        );
        window.window.close();
        settle();
    });
}

/// Session rows that lie whole inside the list's scrolled viewport.
fn whole_list_rows(window: &Window) -> usize {
    let rows: Vec<gtk::Widget> = mapped_with_class(window, "session-row");
    let Some(scrolled) = rows
        .first()
        .and_then(|r| r.ancestor(gtk::ScrolledWindow::static_type()))
    else {
        return 0;
    };
    let viewport = bounds_in(&scrolled, &window.window);
    rows.iter()
        .filter(|r| inside(&bounds_in(*r, &window.window), &viewport))
        .count()
}

/// The list's scrolled viewport (the widget that holds the session rows) and
/// the height of one row, both read from the real widgets.
fn list_viewport_and_row(window: &Window) -> (gtk::graphene::Rect, f32) {
    let rows: Vec<gtk::Widget> = mapped_with_class(window, "session-row");
    let row = rows.first().expect("the list has a mapped session row");
    let scrolled = row
        .ancestor(gtk::ScrolledWindow::static_type())
        .expect("the rows sit in a scroller");
    (bounds_in(&scrolled, &window.window), row.height() as f32)
}

/// The list keeps `rows` whole session rows at `w` x `h` with tipico-40, and
/// its viewport is at least that many row heights tall. Owner, 2026-11-16:
/// 3 at 360 x 640, 5 at 640 x 640.
fn assert_list_min_rows(id: &'static str, w: i32, h: i32, rows: usize) {
    gtk::test_synced(move || {
        let _font = DesktopLook::set();
        let window = open(id, w, h, &tipico());
        settle_paned(&window);
        settle_until(|| whole_list_rows(&window) >= rows);
        let whole = whole_list_rows(&window);
        let (viewport, row) = list_viewport_and_row(&window);
        // Rows sit on a pitch of the row plus the 1 px gap.
        let need = rows as f32 * row + (rows - 1) as f32;
        assert!(
            viewport.height() >= need,
            "{w} x {h}: the list viewport is {} px, {rows} rows of {row} px need {need}",
            viewport.height()
        );
        assert!(
            whole >= rows,
            "{w} x {h}: the list shows {whole} whole session rows, {rows} are required"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn at_360x640_the_list_shows_3_whole_rows() {
    assert_list_min_rows("io.agentcenter.ListMinRows360", 360, 640, 3);
}

/// The strips' cap must not take the maps page to 0 px on a short window:
/// the window's own minimum is 360 x 400, and base kept the page there.
#[test]
fn at_360x400_the_strips_page_keeps_its_top() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360ShortQA", 360, 400, &tipico());
        settle_paned(&window);
        let top = paned_of(&window).position();
        assert!(top > 0, "the paned top is {top} px at 360 x 400");
        window.window.close();
        settle();
    });
}

/// The pure side of the same rule: on a short paned the top keeps a floor of
/// the chrome's height, never 0.
#[test]
fn strips_top_cap_leaves_the_list_its_rows_then_the_top_keeps_a_floor() {
    // Room for the rows: the list keeps them.
    assert_eq!(strips_top_cap(379), 379 - LIST_STRIPS_PX);
    // Too short for the rows: the top keeps 115 px (never 0), the list the rest.
    assert_eq!(strips_top_cap(LIST_STRIPS_PX - 1), LIST_CHROME_PX);
    assert_eq!(strips_top_cap(240), LIST_CHROME_PX);
    // Shorter than that: the top takes the whole paned, never negative.
    assert_eq!(strips_top_cap(LIST_CHROME_PX - 1), LIST_CHROME_PX - 1);
    assert_eq!(strips_top_cap(0), 0);
}

#[test]
fn at_640x640_the_list_shows_5_whole_rows() {
    assert_list_min_rows("io.agentcenter.ListMinRows640", 640, 640, 5);
}

/// tipico-40 with every session that reports a state waiting for its user:
/// a chip each, more than a 360 x 640 top has room for.
fn all_waiting() -> Snapshot {
    let mut snap = tipico();
    for s in &mut snap.sessions {
        if let Some(o) = s.overlay.as_mut() {
            o.status = Some(agentcenter_core::overlay::OverlayStatus::Blocked);
        }
    }
    snap
}

/// A chip per waiting session asks the strips for more height than the window has:
/// the top stops where the list's chrome begins, and the list scrolls its rows.
#[test]
fn at_360_many_waiting_chips_leave_the_list_its_chrome() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open(
            "io.agentcenter.Narrow360WaitingQA",
            360,
            640,
            &all_waiting(),
        );
        settle_paned(&window);
        let paned = paned_of(&window);
        let cap = paned.height() - LIST_CHROME_PX;
        let need = window.map.needed_height(content_stack(&window).width());
        assert!(
            need > cap,
            "the chips ask for {need} px, no more than the {cap} px the top may take"
        );
        assert!(
            paned.position() <= cap,
            "the paned top is {} px, past the {cap} px that leave the list its {LIST_CHROME_PX} px chrome",
            paned.position()
        );
        window.window.close();
        settle();
    });
}

/// With the list hidden the top gets the entire pane. Otherwise the divider
/// clips the content stack at `position`, even if its child measures taller.
fn shown_by_paned_top(window: &Window) -> gtk::graphene::Rect {
    let paned = paned_of(window);
    let b = bounds_in(&paned, &window.window);
    if scrolled(&window.list).is_visible() {
        gtk::graphene::Rect::new(b.x(), b.y(), b.width(), paned.position() as f32)
    } else {
        b
    }
}

/// The memory strip under 40 waiting chips at 360 x 640 is reachable: the
/// maps page lies whole inside what the paned top shows, or sits in a vertical
/// scroller. Today the page asks for 1241 px, the top is capped at the list's
/// chrome, and the overflow is cut off above the status line and the chips.
#[test]
fn at_360_many_waiting_chips_leave_the_memory_strip_reachable() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open(
            "io.agentcenter.Narrow360WaitingStripQA",
            360,
            640,
            &all_waiting(),
        );
        settle_paned(&window);
        let root = window.window.clone();
        let shown = shown_by_paned_top(&window);
        assert!(
            settle_until(|| mapped_with_class(&window, "memory-bar").len() == 1),
            "the memory strip is mapped"
        );
        let bars = mapped_with_class(&window, "memory-bar");
        let bar = bounds_in(&bars[0], &root);
        assert!(bar.height() > 0.0, "the memory strip has a height");
        let page = bounds_in(&content_stack(&window), &root);
        if inside(&bar, &shown) && inside(&page, &shown) {
            window.window.close();
            settle();
            return;
        }
        // Cut off, so a vertical scroller must hold the page and be able to
        // bring the strip into view: one present but sized to the full child
        // has no range to scroll and fails here.
        let scroller = std::iter::successors(bars[0].parent(), |w| w.parent())
            .take_while(|w| w != content_stack(&window).upcast_ref::<gtk::Widget>())
            .find_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
            .unwrap_or_else(|| {
                panic!(
                    "the maps page {page:?} (memory strip {bar:?}) is cut off by the {shown:?} the paned top shows, and no scroller holds it"
                )
            });
        assert_ne!(scroller.vscrollbar_policy(), gtk::PolicyType::Never);
        let adj = scroller.vadjustment();
        settle_until(|| adj.upper() > adj.page_size() + 1.0);
        assert!(
            adj.upper() > adj.page_size() + 1.0,
            "the scroller has no range: upper {} for a page of {}",
            adj.upper(),
            adj.page_size()
        );
        adj.set_value(adj.upper() - adj.page_size());
        settle_until(|| inside(&bounds_in(&bars[0], &root), &shown));
        let bar = bounds_in(&bars[0], &root);
        assert!(
            inside(&bar, &shown),
            "scrolled to the end the memory strip {bar:?} is still outside the {shown:?} the paned top shows"
        );
        window.window.close();
        settle();
    });
}

/// The wider windows show the maps whole inside what the paned top shows,
/// whatever the narrow fix does about the chips.
#[test]
fn at_1280x800_and_840x700_the_memory_map_is_inside_the_paned_top() {
    for (w, h) in [(1280, 800), (840, 700)] {
        gtk::test_synced(move || {
            let _font = DesktopLook::set();
            let window = open(
                &format!("io.agentcenter.WideStripQA{w}"),
                w,
                h,
                &all_waiting(),
            );
            settle_paned(&window);
            // The maps page itself, not the content stack: the stack is sized
            // to the paned top whatever the page inside it asks for.
            let page = bounds_in(window.map.widget(), &window.window);
            let shown = shown_by_paned_top(&window);
            assert!(
                inside(&page, &shown),
                "{w} x {h}: maps page {page:?} outside the {shown:?} the paned top shows"
            );
            let scroller = std::iter::successors(window.map.widget().parent(), |w| w.parent())
                .take_while(|w| w != content_stack(&window).upcast_ref::<gtk::Widget>())
                .find_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
                .expect("the maps page sits in a scroller");
            let adj = scroller.vadjustment();
            assert!(
                adj.upper() <= adj.page_size() + 1.0,
                "{w} x {h}: a bar shows for a page that fits: upper {} for a page of {}",
                adj.upper(),
                adj.page_size()
            );
            window.window.close();
            settle();
        });
    }
}

/// Back to a wide window the strips let go: no strips class, and the bin
/// drops the height the strips had it ask for, or the maps keep a floor
/// as tall as the stacked strips.
#[test]
fn from_360_to_1280x800_the_strips_let_go_of_the_bin() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.Narrow360GrowQA", 360, 640, &tipico());
        settle_paned(&window);
        let page = window.map.widget().clone();
        let bin = page.first_child().expect("the breakpoint bin");
        assert!(page.has_css_class("strips"), "360 x 640 has the strips");
        assert!(bin.size_request().1 > 1, "the strips raised the bin");
        window.window.set_default_size(1280, 800);
        assert!(
            settle_until(|| !page.has_css_class("strips")),
            "1280 x 800 keeps the strips class"
        );
        settle_paned(&window);
        assert_eq!(bin.size_request(), (280, 1), "the bin's size request");
        window.window.close();
        settle();
    });
}

fn snapshot_with_context(ctx_pct: f64) -> Snapshot {
    let mut fixture: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/snapshots/uma.json")).unwrap();
    fixture["sessions"][0]["overlay"]["context_pct"] = serde_json::json!(ctx_pct);
    serde_json::from_value(fixture).unwrap()
}

fn first_visible_row_height(window: &Window) -> f32 {
    descendants(window.window.upcast_ref())
        .into_iter()
        .find(|w| w.is_mapped() && w.has_css_class("session-row"))
        .map(|w| bounds_in(&w, &window.window).height())
        .expect("mapped session row")
}

#[test]
fn cockpit_75_percent_shows_handoff_due_chip_with_pid_and_icon_absent_at_74_9() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let snap_75 = snapshot_with_context(75.0);
        let pid = snap_75.sessions[0].pid;
        let window = open("io.agentcenter.HandoffDueChipQA", 900, 640, &snap_75);
        assert!(
            settle_until(|| !mapped_with_class(&window, "handoff-due-chip").is_empty()),
            "expected mapped handoff-due-chip at 75.0% context"
        );
        let chips = mapped_with_class(&window, "handoff-due-chip");
        assert_eq!(chips.len(), 1);
        let chip = &chips[0];
        let texts: Vec<String> = descendants(chip)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Label>().ok())
            .map(|l| l.label().to_string())
            .collect();
        assert!(
            texts.iter().any(|t| t == "Handoff due"),
            "chip labels missing 'Handoff due': {texts:?}"
        );
        let has_icon = descendants(chip)
            .into_iter()
            .any(|w| w.is_mapped() && w.downcast::<gtk::Image>().is_ok());
        assert!(
            has_icon,
            "handoff-due chip must include an icon, not colour alone"
        );
        let tip = chip
            .tooltip_text()
            .map(|s| s.to_string())
            .unwrap_or_default();
        assert!(
            tip.contains(&pid.to_string()),
            "chip tooltip missing pid {pid}: {tip}"
        );
        assert!(
            crate::session_list::handoff_due_a11y_label(pid).contains(&pid.to_string()),
            "accessible name must include pid"
        );

        let snap_below = snapshot_with_context(74.9);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap_below),
            history: None,
        }));
        assert!(
            settle_until(|| mapped_with_class(&window, "handoff-due-chip").is_empty()),
            "handoff-due-chip must hide at 74.9% context"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn cockpit_memory_95_fixture_shows_warning_in_machine_strip() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let mut snap = tipico();
        snap.machine.mem_total_bytes = Some(20_000_000_000);
        snap.machine.mem_available_bytes = Some(1_000_000_000);
        let window = open("io.agentcenter.Memory95StripQA", 1280, 720, &snap);
        settle();
        let ram_text = window.strip.ram_gauge_text().label().to_string();
        assert!(
            ram_text.contains("95%"),
            "machine strip RAM gauge missing 95% warning: {ram_text}"
        );
        assert!(
            window.strip.ram_gauge_widget().has_css_class("pressure"),
            "machine strip RAM gauge should carry pressure class at 95%"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn at_360_and_text_scale_1_5_handoff_due_chip_is_not_clipped_and_row_grows_at_most_one_line() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let settings = gtk::Settings::default().expect("default settings");
        settings.set_gtk_font_name(Some("DejaVu Sans 16.5"));

        let snap_below = snapshot_with_context(74.9);
        let window = open("io.agentcenter.HandoffDue360ScaleQA", 360, 640, &snap_below);
        settle_paned(&window);
        let base_height = first_visible_row_height(&window);

        let snap_75 = snapshot_with_context(75.0);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap_75),
            history: None,
        }));
        assert!(
            settle_until(|| !mapped_with_class(&window, "handoff-due-chip").is_empty()),
            "expected mapped handoff-due-chip at 360 px and scale 1.5"
        );
        let chip = &mapped_with_class(&window, "handoff-due-chip")[0];
        let chip_bounds = bounds_in(chip, &window.window);
        let win_bounds = gtk::graphene::Rect::new(
            0.0,
            0.0,
            window.window.width() as f32,
            window.window.height() as f32,
        );
        assert!(
            inside(&chip_bounds, &win_bounds),
            "handoff-due-chip {chip_bounds:?} clipped outside 360 px window {win_bounds:?}"
        );
        let with_chip_height = first_visible_row_height(&window);
        let delta = with_chip_height - base_height;
        assert!(
            delta <= 32.0,
            "row grew by {delta:.1} px (base {base_height:.1}, with chip {with_chip_height:.1}), more than 1 line"
        );
        window.window.close();
        settle();
    });
}

fn session_rack(window: &Window) -> gtk::Widget {
    descendants(window.window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("session-rack"))
        .expect("the session rack")
}

fn within(w: &gtk::Widget, region: &gtk::Widget) -> bool {
    w == region || w.is_ancestor(region)
}

/// The Tab ring from the window: every stop, until the first one repeats.
fn tab_cycle(window: &Window, direction: gtk::DirectionType) -> Vec<gtk::Widget> {
    gtk::prelude::GtkWindowExt::set_focus(&window.window, gtk::Widget::NONE);
    window.window.set_focus_visible(true);
    let mut stops: Vec<gtk::Widget> = Vec::new();
    for _ in 0..600 {
        assert!(
            window.window.child_focus(direction),
            "Tab always lands on a widget"
        );
        let focus = gtk::prelude::GtkWindowExt::focus(&window.window).expect("a focused widget");
        if stops.first() == Some(&focus) {
            return stops;
        }
        assert!(
            !stops.contains(&focus),
            "focus reaches the same widget twice before the ring closes"
        );
        stops.push(focus);
    }
    panic!("the Tab ring does not close in 600 stops");
}

/// The Tab ring reaches `region` and leaves it again: no container or custom
/// widget keeps the focus for itself.
fn tab_reaches_and_leaves(stops: &[gtk::Widget], region: &gtk::Widget, name: &str) {
    let at = stops
        .iter()
        .position(|w| within(w, region))
        .unwrap_or_else(|| panic!("{name} is in the Tab ring"));
    let leaves = stops
        .iter()
        .cycle()
        .skip(at + 1)
        .take(stops.len())
        .any(|w| !within(w, region));
    assert!(leaves, "Tab leaves {name}");
}

/// The Escape shortcuts the window itself and the pages under it bind.
fn escape_shortcuts(
    window: &Window,
) -> Vec<(gtk::ShortcutAction, gtk::Widget, Option<gtk::glib::Variant>)> {
    let mut out = Vec::new();
    for w in descendants(window.window.upcast_ref()) {
        let controllers = w.observe_controllers();
        for i in 0..controllers.n_items() {
            let Some(c) = controllers
                .item(i)
                .and_downcast::<gtk::ShortcutController>()
            else {
                continue;
            };
            for j in 0..c.n_items() {
                let Some(s) = c.item(j).and_downcast::<gtk::Shortcut>() else {
                    continue;
                };
                let escape = s
                    .trigger()
                    .is_some_and(|t| t.to_string().to_lowercase().contains("scape"));
                let (Some(action), true) = (s.action(), escape) else {
                    continue;
                };
                out.push((action, w.clone(), s.arguments()));
            }
        }
    }
    out
}

/// Activates the Escape binding, as the key would. `true` when one of them
/// took the key.
fn press_escape(window: &Window) -> bool {
    use gtk::prelude::ShortcutActionExt;
    for (action, target, args) in escape_shortcuts(window) {
        if action.activate(gtk::ShortcutActionFlags::EXCLUSIVE, &target, args.as_ref()) {
            return true;
        }
    }
    false
}

#[test]
fn tab_order_walks_header_strips_maps_and_list_without_a_trap() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.TabRingQA", 1280, 800, &tipico());
        let stops = tab_cycle(&window, gtk::DirectionType::TabForward);
        assert!(stops.len() >= 8, "the ring has {} stops", stops.len());
        assert!(
            stops.iter().all(|w| w.is_mapped()),
            "a hidden page or an unmapped widget is never a Tab stop"
        );
        let header = window_header(&window).upcast::<gtk::Widget>();
        let strip = window.strip.widget.clone().upcast::<gtk::Widget>();
        let maps = window.map.widget().clone().upcast::<gtk::Widget>();
        let list = session_rack(&window);
        for (name, region) in [
            ("header", &header),
            ("strip", &strip),
            ("maps", &maps),
            ("list", &list),
        ] {
            tab_reaches_and_leaves(&stops, region, name);
        }
        let backward = tab_cycle(&window, gtk::DirectionType::TabBackward);
        assert_eq!(
            backward.len(),
            stops.len(),
            "Shift+Tab visits the same ring"
        );
        assert_eq!(
            Some(&backward[0]),
            stops.last(),
            "Shift+Tab starts at the last stop"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn tab_order_reaches_the_open_detail_and_returns_to_the_list() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.TabDetailQA", 840, 700, &snap);
        assert!(window.narrow.get());
        assert!(window.list.select_pid(busiest_pid(&snap)));
        window.list.focus_selected();
        session_rack(&window).emit_by_name::<()>("activate", &[&0_u32]);
        let list = session_rack(&window);
        let detail = window.detail.toolbar.clone().upcast::<gtk::Widget>();
        assert!(
            settle_until(|| window.split.shows_content()
                && !list.is_mapped()
                && descendants(window.window.upcast_ref())
                    .iter()
                    .filter(|w| w.css_name() == "headerbar" && !within(w, &detail))
                    .all(|w| !w.is_mapped())),
            "the push finishes: the list page and the window header leave the screen"
        );
        assert!(window.split.shows_content());
        let stops = tab_cycle(&window, gtk::DirectionType::TabForward);
        assert!(
            stops.iter().all(|w| w.is_mapped()),
            "a stop outside the mapped detail is never in the ring"
        );
        assert!(
            stops.iter().all(|w| within(w, &detail)),
            "the pushed detail is the only page in the ring"
        );
        assert!(
            stops.iter().all(|w| !within(w, &list)),
            "the list behind the pushed page is out of the Tab ring"
        );
        assert!(
            stops.len() >= 4,
            "the ring walks the detail's controls, not one widget: {}",
            stops.len()
        );
        assert!(press_escape(&window), "Esc is bound");
        settle();
        assert!(!window.split.shows_content(), "Esc closes the detail");
        let after = tab_cycle(&window, gtk::DirectionType::TabForward);
        tab_reaches_and_leaves(&after, &list, "the list after Esc");
        window.window.close();
        settle();
    });
}

#[test]
fn tab_order_walks_the_wide_detail_and_the_list_without_a_trap() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.TabWideDetailQA", 1280, 800, &snap);
        assert!(!window.narrow.get());
        assert!(window.list.select_pid(busiest_pid(&snap)));
        window.list.focus_selected();
        session_rack(&window).emit_by_name::<()>("activate", &[&0_u32]);
        settle();
        assert_eq!(
            content_stack(&window).visible_child_name().as_deref(),
            Some("detail")
        );
        let detail = window.detail.toolbar.clone().upcast::<gtk::Widget>();
        let list = session_rack(&window);
        let maps = window.map.widget().clone().upcast::<gtk::Widget>();
        let stops = tab_cycle(&window, gtk::DirectionType::TabForward);
        assert!(
            stops.iter().all(|w| w.is_mapped()),
            "a hidden page or an unmapped widget is never a detail stop"
        );
        tab_reaches_and_leaves(&stops, &detail, "the detail");
        tab_reaches_and_leaves(&stops, &list, "the list below it");
        assert!(
            stops.iter().all(|w| !within(w, &maps)),
            "the maps the detail replaced are out of the Tab ring"
        );
        let backward = tab_cycle(&window, gtk::DirectionType::TabBackward);
        tab_reaches_and_leaves(&backward, &detail, "the detail, backwards");
        tab_reaches_and_leaves(&backward, &list, "the list, backwards");
        window.window.close();
        settle();
    });
}

/// A recorded snapshot with one explicitly identified herdr pane and the one
/// herdr server, which is what the terminal focus action needs.
fn herdr_fixture() -> Snapshot {
    let mut snap = tipico();
    let target = snap.sessions[0].clone();
    snap.sessions[0].agent = "pi".into();
    snap.sessions[0].starttime = Some(1);
    snap.sessions[0].overlay = Some(agentcenter_core::overlay::SessionOverlay {
        agent_session_id: Some("pi-session".into()),
        herdr: Some(agentcenter_core::overlay::HerdrOverlay {
            workspace_id: Some("w1".into()),
            tab_id: Some("w1:t1".into()),
            pane_id: Some("w1:p1".into()),
            title: target.overlay.as_ref().and_then(|o| o.name.clone()),
            status: Some("idle".into()),
        }),
        ..Default::default()
    });
    let mut server = target;
    server.pid = snap.sessions[0].pid.wrapping_add(1);
    server.agent = "herdr".into();
    server.cmdline = Some("herdr server".into());
    server.starttime = Some(2);
    server.overlay = None;
    snap.sessions.push(server);
    snap
}

#[test]
fn async_action_returns_window_focus_to_the_control_that_started_it() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.AsyncFocusQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let snap = herdr_fixture();
        let pid = snap.sessions[0].pid;
        let window = Window::new(&app, true, &Prefs::from_source(None, None), |_| {});
        window.window.set_default_size(1280, 800);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap.clone()),
            history: None,
        }));
        window.window.present();
        assert!(settle_until(|| window.list.select_pid(pid)));
        settle();
        let button = descendants(window.detail.toolbar.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some("Focus terminal"))
            .expect("the terminal focus control");
        assert!(
            settle_until(|| button.is_sensitive()),
            "the pinned pane enables the control"
        );
        assert!(button.grab_focus());
        button.emit_clicked();
        assert!(!button.is_sensitive(), "the read runs off the GTK thread");
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap),
            history: None,
        }));
        assert!(
            settle_until(|| {
                button.is_sensitive()
                    && gtk::prelude::GtkWindowExt::focus(&window.window)
                        == Some(button.clone().upcast::<gtk::Widget>())
            }),
            "window focus returns to the control that started the action"
        );
        window.window.close();
        settle();
    });
}

fn focus_button(window: &Window) -> gtk::Button {
    descendants(window.detail.toolbar.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .find(|b| b.label().as_deref() == Some("Focus terminal"))
        .expect("the terminal focus control")
}

#[test]
fn async_focus_keeps_the_focus_the_user_moved_mid_flight() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.AsyncFocusMovedQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let snap = herdr_fixture();
        let pid = snap.sessions[0].pid;
        let window = Window::new(&app, true, &Prefs::from_source(None, None), |_| {});
        window.window.set_default_size(1280, 800);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap.clone()),
            history: None,
        }));
        window.window.present();
        assert!(settle_until(|| window.list.select_pid(pid)));
        settle();
        let button = focus_button(&window);
        assert!(settle_until(|| button.is_sensitive()));
        assert!(button.grab_focus());
        button.emit_clicked();
        assert!(!button.is_sensitive(), "the read runs off the GTK thread");
        assert!(session_rack(&window).grab_focus());
        settle();
        assert!(session_rack(&window).grab_focus());
        assert!(
            settle_until(|| focus_is_on_a_list_row(&window)),
            "the user moved the focus"
        );
        assert!(
            settle_until(|| button.is_sensitive()),
            "the read completes while the focus is elsewhere"
        );
        settle();
        assert!(
            focus_is_on_a_list_row(&window),
            "the completion leaves the focus where the user moved it"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn async_focus_does_not_follow_a_session_switch_mid_flight() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.AsyncFocusSwitchQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let mut snap = herdr_fixture();
        let pid = snap.sessions[0].pid;
        let other = snap.sessions[1].pid;
        let target = snap
            .sessions
            .iter_mut()
            .find(|s| s.pid == other)
            .expect("the switched session");
        target.starttime = Some(3);
        let window = Window::new(&app, true, &Prefs::from_source(None, None), |_| {});
        window.window.set_default_size(1280, 800);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap.clone()),
            history: None,
        }));
        window.window.present();
        assert!(settle_until(|| window.list.select_pid(pid)));
        settle();
        let button = focus_button(&window);
        assert!(settle_until(|| button.is_sensitive()));
        assert!(button.grab_focus());
        button.emit_clicked();
        assert!(!button.is_sensitive(), "the read runs off the GTK thread");
        assert!(session_rack(&window).grab_focus());
        assert!(settle_until(|| window.list.select_pid(other)));
        settle();
        assert_eq!(window.detail.shown_pid(), Some(other));
        assert!(
            focus_is_on_a_list_row(&window),
            "the rack holds the focus the user moved after the switch"
        );
        gtk::prelude::GtkWindowExt::set_focus(&window.window, gtk::Widget::NONE);
        for _ in 0..12 {
            settle();
            window.apply(Ok(Frame {
                snapshot: Arc::new(snap.clone()),
                history: None,
            }));
        }
        assert!(
            settle_until(|| button.is_sensitive()),
            "the switched session enables its own focus control"
        );
        settle();
        assert_ne!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(button.clone().upcast::<gtk::Widget>()),
            "the completion never pulls the focus onto the switched session"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn escape_closes_the_detail_mid_flight_without_a_focus_return() {
    gtk::test_synced(|| {
        adw::init().expect("isolated Broadway display required");
        let app = adw::Application::builder()
            .application_id("io.agentcenter.AsyncFocusEscapeQA")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let snap = herdr_fixture();
        let pid = snap.sessions[0].pid;
        let window = Window::new(&app, true, &Prefs::from_source(None, None), |_| {});
        window.window.set_default_size(1280, 800);
        window.apply(Ok(Frame {
            snapshot: Arc::new(snap.clone()),
            history: None,
        }));
        window.window.present();
        settle();
        assert!(settle_until(|| window.list.select_pid(pid)));
        settle();
        assert_eq!(
            content_stack(&window).visible_child_name().as_deref(),
            Some("detail"),
            "the detail is open"
        );
        let button = focus_button(&window);
        assert!(settle_until(|| button.is_sensitive()));
        assert!(button.grab_focus());
        button.emit_clicked();
        assert!(!button.is_sensitive(), "the read runs off the GTK thread");
        window.window.set_focus_visible(true);
        assert!(press_escape(&window), "Esc is bound");
        gtk::prelude::GtkWindowExt::set_focus(&window.window, gtk::Widget::NONE);
        settle();
        assert_eq!(
            content_stack(&window).visible_child_name().as_deref(),
            Some("overview"),
            "Esc closes the detail"
        );
        assert!(!window.detail.toolbar.is_mapped(), "the page is off screen");
        assert!(
            settle_until(|| button.is_sensitive()),
            "the read completes with the detail gone"
        );
        settle();
        assert_ne!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(button.clone().upcast::<gtk::Widget>()),
            "an unmapped detail never takes the focus back"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn escape_from_the_open_detail_returns_to_the_session_row() {
    for (id, width) in [
        ("io.agentcenter.EscRowWideQA", 1280),
        ("io.agentcenter.EscRowNarrowQA", 840),
    ] {
        gtk::test_synced(move || {
            let snap = tipico();
            let window = open(id, width, 700, &snap);
            let pid = busiest_pid(&snap);
            assert!(window.list.select_pid(pid));
            window.list.focus_selected();
            session_rack(&window).emit_by_name::<()>("activate", &[&0_u32]);
            settle();
            assert!(window.detail.toolbar.is_mapped(), "the detail is open");
            window.window.set_focus_visible(true);
            settle();
            assert!(press_escape(&window), "Esc is bound");
            settle();
            assert_eq!(
                content_stack(&window).visible_child_name().as_deref(),
                Some("overview"),
                "the detail closes with Esc"
            );
            if window.narrow.get() {
                assert!(!window.split.shows_content(), "the pushed page pops");
            }
            assert_eq!(
                window.detail.shown_pid(),
                Some(pid),
                "the selection is preserved"
            );
            let focus = gtk::prelude::GtkWindowExt::focus(&window.window)
                .expect("focus lands on the row, never on None");
            assert!(focus_is_on_a_list_row(&window), "focus returns to the row");
            assert!(
                focus.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE),
                "the row keeps the visible keyboard ring"
            );
            window.window.close();
            settle();
        });
    }
}

#[test]
fn focused_rows_and_async_controls_have_a_visible_ring() {
    for rule in [
        "listview.session-rack > row:focus-visible",
        ".session-detail .detail-title:focus-visible",
        ".session-detail .detail-controls button:focus-visible",
    ] {
        assert!(
            crate::app::STYLESHEET.contains(rule),
            "{rule} keeps the keyboard ring"
        );
    }
    assert!(
        crate::app::STYLESHEET.contains("var(--ac-mark-focus)"),
        "the ring uses the focus token"
    );
}

/// A loopback server answering one chat completion with `answer` as its content.
/// Returns the port; the thread ends after the first request.
fn router_stub(answer: &'static str) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("loopback listener");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let body = serde_json::json!({"choices": [{"message": {"content": answer}}]}).to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
    });
    port
}

fn loopback_endpoint(port: u16) -> Endpoint {
    Endpoint::parse(&format!("http://127.0.0.1:{port}")).expect("loopback endpoint")
}

/// Presses Escape on the window's own key controller, the one the bar handles
/// while it is open. The window's shortcut controller also answers `key-pressed`
/// and would mask the bar's answer, so only the plain key controllers are asked.
fn press_bar_escape(window: &Window) -> bool {
    let controllers = window.window.observe_controllers();
    (0..controllers.n_items())
        .filter_map(|i| controllers.item(i))
        .filter(|c| c.downcast_ref::<gtk::ShortcutController>().is_none())
        .filter_map(|c| c.downcast::<gtk::EventControllerKey>().ok())
        .any(|keys| {
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[
                    &gtk::gdk::Key::Escape,
                    &0u32,
                    &gtk::gdk::ModifierType::empty(),
                ],
            )
        })
}

#[test]
fn ctrl_k_opens_the_command_bar_and_escape_returns_the_cockpit_focus() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.CmdBarKeysQA", 1280, 800, &snap);
        let app = window.window.application().expect("application");
        let accels: Vec<String> = app
            .accels_for_action("win.command-bar")
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(accels, ["<Control>k"], "Ctrl+K is the window action");
        let view = named_button(&window, "View").expect("View button");
        let actions = actions_of(&view.menu_model().expect("View menu"));
        assert!(
            actions.contains(&"win.command-bar()".to_string()),
            "View holds the command bar entry: {actions:?}"
        );
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        window.list.focus_selected();
        settle();
        let opener = gtk::prelude::GtkWindowExt::focus(&window.window).expect("a cockpit row");
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("the Ctrl+K action");
        settle();
        assert!(window.command_bar.is_open(), "the bar is shown");
        let focused = gtk::prelude::GtkWindowExt::focus(&window.window).expect("a focused widget");
        assert!(
            focused.is_ancestor(window.command_bar.entry()),
            "the entry takes the focus"
        );
        assert!(press_bar_escape(&window), "Escape is handled while open");
        settle();
        assert!(!window.command_bar.is_open(), "the bar is gone");
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(opener),
            "focus returns to the row that opened it"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn a_handoff_of_the_fullest_session_routes_by_rules_without_a_model() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.CmdBarRulesQA", 1280, 800, &snap);
        window.command_bar.set_endpoint(None);
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("open the bar");
        settle();
        window
            .command_bar
            .set_command("handoff the fullest session");
        settle();
        assert_eq!(window.command_bar.source_text(), "rules");
        assert_eq!(
            window.command_bar.action_text(),
            "Handoff — sable-export-csv",
            "the highest-context session of the fixture"
        );
        assert!(window.command_bar.run_sensitive(), "a valid target runs");
        window.window.close();
        settle();
    });
}

#[test]
fn a_reclaim_command_closes_the_bar_and_opens_the_reclaim_page() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.CmdBarReclaimQA", 1280, 800, &snap);
        window.command_bar.set_endpoint(None);
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("open the bar");
        settle();
        window.command_bar.set_command("reclaim the idle session");
        settle();
        assert_eq!(window.command_bar.source_text(), "rules");
        assert_eq!(
            window.command_bar.action_text(),
            "Reclaim idle sessions",
            "the rule resolves the idlest session, so the route carries a pid"
        );
        assert!(window.command_bar.run_sensitive(), "Reclaim runs");
        window.command_bar.click_run();
        settle();
        assert!(!window.command_bar.is_open(), "the bar closed on dispatch");
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_RECLAIM),
            "Run on a Reclaim route opens the Reclaim page"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn an_open_dialog_keeps_ctrl_k_and_escape_to_itself() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.CmdBarDialogQA", 1280, 800, &tipico());
        let first = adw::AlertDialog::builder().heading("Busy").build();
        first.present(Some(&window.window));
        settle();
        assert!(window.window.visible_dialog().is_some(), "a dialog is open");
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("activate Ctrl+K");
        settle();
        assert!(
            !window.command_bar.is_open(),
            "Ctrl+K does not open the bar over a dialog"
        );
        first.close();
        settle();
        assert!(
            window.window.visible_dialog().is_none(),
            "the dialog closed"
        );

        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("open the bar");
        settle();
        assert!(
            window.command_bar.is_open(),
            "the bar opens on a clear window"
        );
        let second = adw::AlertDialog::builder().heading("Confirm").build();
        second.present(Some(&window.window));
        settle();
        assert!(
            window.window.visible_dialog().is_some(),
            "a dialog opened over the bar"
        );
        assert!(
            !press_bar_escape(&window),
            "Escape is left to the dialog instead of being eaten by the bar"
        );
        assert!(
            window.command_bar.is_open(),
            "the bar stays behind the dialog"
        );
        assert!(
            window.window.visible_dialog().is_some(),
            "the dialog is still the one on top"
        );
        second.close();
        settle();
        assert!(
            press_bar_escape(&window),
            "Escape reaches the bar again once the dialog is gone"
        );
        settle();
        assert!(!window.command_bar.is_open(), "the bar closes on Escape");
        window.window.close();
        settle();
    });
}

#[test]
fn a_refused_model_answer_falls_back_to_rules_and_names_the_reason() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.CmdBarRefusedQA", 1280, 800, &snap);
        let port = router_stub(r#"{"action": "destroy", "target": "kiln-cache-layer"}"#);
        window
            .command_bar
            .set_endpoint(Some(loopback_endpoint(port)));
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("open the bar");
        settle();
        window
            .command_bar
            .set_command("kiln-cache-layer needs a clean restart");
        assert!(
            settle_until(|| window
                .command_bar
                .status_text()
                .contains("model answer refused")),
            "the refusal is shown: {:?}",
            window.command_bar.status_text()
        );
        assert_eq!(
            window.command_bar.status_text(),
            "model answer refused: label_not_allowed"
        );
        assert_eq!(window.command_bar.source_text(), "rules", "rules fallback");
        assert!(
            !window.command_bar.run_sensitive(),
            "nothing to run after the refusal"
        );
        window.window.close();
        settle();
    });
}

fn fixture_session_name(session: &agentcenter_core::Session) -> String {
    session
        .overlay
        .as_ref()
        .and_then(|overlay| overlay.name.clone())
        .unwrap_or_else(|| format!("pid-{}", session.pid))
}

fn fake_claude_discovery(
    native: &agentcenter_core::Session,
) -> Result<
    (
        crate::actions_ui::session_control::Backend,
        crate::actions_ui::session_control::Session,
    ),
    &'static str,
> {
    use crate::actions_ui::session_control::{Agent, Session};
    assert!(
        !gtk::glib::MainContext::default().is_owner(),
        "discovery runs off the GTK thread"
    );
    let herdr = agentcenter_core::control::herdr::Endpoint {
        socket: "/nonexistent".into(),
        server_pid: 0,
        server_starttime: 0,
    };
    let ui = Session {
        agent: Agent::Claude,
        identity: format!("native-{}", native.pid),
        revision: "1".into(),
        name: fixture_session_name(native),
        handoff_destination: "/private".into(),
        expected: serde_json::json!({
            "managerId": "m",
            "sessionId": native.pid.to_string(),
            "sessionFile": "/session.jsonl",
            "revision": "1",
            "leafId": null
        }),
        handoff_disabled: None,
        compact_disabled: None,
        pickup_disabled: None,
        cancel_supported: true,
    };
    Ok((
        crate::actions_ui::session_control::Backend::Claude(herdr),
        ui,
    ))
}

/// A live-mode window over a fixture snapshot: the controls behave as the
/// production path, with discovery injected instead of a socket.
fn open_live(id: &str, snapshot: &Snapshot) -> Window {
    adw::init().expect("isolated Broadway display required");
    let app = adw::Application::builder()
        .application_id(id)
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = Window::new(&app, true, &Prefs::from_source(None, None), |_| {});
    window
        .detail
        .controls()
        .set_discovery(fake_claude_discovery);
    window.window.set_default_size(1280, 800);
    window.apply(Ok(Frame {
        snapshot: Arc::new(snapshot.clone()),
        history: None,
    }));
    window.window.present();
    settle();
    window
}

#[test]
fn a_model_route_runs_through_the_existing_confirmation_dialog() {
    gtk::test_synced(|| {
        let mut snap = tipico();
        for session in &mut snap.sessions {
            session.starttime = Some(1);
        }
        let window = open_live("io.agentcenter.CmdBarModelQA", &snap);
        let port = router_stub(r#"{"action": "handoff", "target": "sable-export-csv"}"#);
        window
            .command_bar
            .set_endpoint(Some(loopback_endpoint(port)));
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.command-bar", None)
            .expect("open the bar");
        settle();
        window
            .command_bar
            .set_command("sable-export-csv needs a clean restart");
        assert!(
            settle_until(|| window.command_bar.source_text() == "model"),
            "the model answered: {:?} {:?}",
            window.command_bar.source_text(),
            window.command_bar.status_text()
        );
        assert_eq!(
            window.command_bar.action_text(),
            "Handoff — sable-export-csv"
        );
        assert!(window.command_bar.run_sensitive());
        window.command_bar.click_run();
        assert!(
            settle_until(|| window.window.visible_dialog().is_some()),
            "the existing confirmation dialog opens"
        );
        let dialog = window
            .window
            .visible_dialog()
            .and_downcast::<adw::AlertDialog>()
            .expect("one confirmation dialog");
        assert_eq!(dialog.heading().as_deref(), Some("Handoff session?"));
        assert!(
            !window.detail.controls().has_operation(),
            "no control action runs before the confirmation"
        );
        assert!(!window.command_bar.is_open(), "the bar closed on dispatch");
        dialog.close();
        settle();
        assert!(window.window.visible_dialog().is_none(), "one dialog only");
        assert!(
            !window.detail.controls().has_operation(),
            "closing without confirming sends nothing"
        );
        window.window.close();
        settle();
    });
}

/// View > Training (`win.view-training`) puts the Training page where the maps
/// were, inside the Sessions view, so the header switcher and its tab order are
/// exactly the ones the header tests hold.
#[test]
fn the_view_training_action_shows_the_training_page_in_the_sessions_view() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.TrainingViewQA", 1280, 800, &tipico());
        let content = content_stack(&window);
        assert_eq!(content.visible_child_name().as_deref(), Some("overview"));
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_SESSIONS)
        );
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.view-training", None)
            .expect("win.view-training is the View > Training action");
        settle();
        assert_eq!(
            window.view.visible_child_name().as_deref(),
            Some(VIEW_SESSIONS),
            "the page lives inside Sessions, not in a new header page"
        );
        assert_eq!(content.visible_child_name().as_deref(), Some(VIEW_TRAINING));
        assert!(
            settle_until(|| window.training.widget.is_mapped()),
            "the Training page is drawn in the maps' place"
        );
        assert!(window.training.shows_empty_state(), "no report injected");
        window.window.close();
        settle();
    });
}

/// Escape, Alt+Left, the back button and mouse button 8 leave the Training page
/// for the maps, the same path they take out of the detail.
fn training_back_scenario(id: &'static str, width: i32) {
    gtk::test_synced(move || {
        let window = open(id, width, 800, &tipico());
        let content = content_stack(&window);
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.view-training", None)
            .expect("win.view-training is the View > Training action");
        assert!(
            settle_until(|| content.visible_child_name().as_deref() == Some(VIEW_TRAINING)),
            "{width} sp: the Training page is on screen"
        );
        let action = gtk::gio::prelude::ActionMapExt::lookup_action(&window.window, "detail-back")
            .and_downcast::<gtk::gio::SimpleAction>()
            .expect("the back action of Esc and Alt+Left");
        assert!(
            action.is_enabled(),
            "{width} sp: back is armed on the Training page"
        );
        gtk::prelude::WidgetExt::activate_action(&window.window, "win.detail-back", None)
            .expect("Escape and Alt+Left reach the action");
        settle();
        assert_eq!(
            content.visible_child_name().as_deref(),
            Some("overview"),
            "{width} sp: back returns to the maps"
        );
        assert!(
            !action.is_enabled(),
            "{width} sp: on the maps Esc is left to others"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn escape_leaves_the_training_page_for_the_overview_wide() {
    training_back_scenario("io.agentcenter.TrainingBackWideQA", 1280);
}

#[test]
fn escape_leaves_the_training_page_for_the_overview_narrow() {
    training_back_scenario("io.agentcenter.TrainingBackNarrowQA", 360);
}

/// The application's own accelerator registry as `(action, accelerator)`
/// pairs: every detailed action name it lists, with every accelerator bound.
fn registered_accels(app: &gtk::Application) -> std::collections::BTreeSet<(String, String)> {
    let mut out = std::collections::BTreeSet::new();
    for description in app.list_action_descriptions() {
        for accel in app.accels_for_action(description.as_str()) {
            out.insert((
                description.to_string(),
                crate::shortcuts::canonical_accel(accel.as_str()),
            ));
        }
    }
    out
}

#[test]
fn ctrl_question_and_f1_are_bound_to_win_shortcuts_and_open_the_dialog() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.ShortcutsKeysQA", 1280, 800, &tipico());
        let app = window.window.application().expect("application");
        let bound: std::collections::BTreeSet<String> = app
            .accels_for_action(crate::shortcuts::ACTION)
            .iter()
            .map(|accel| crate::shortcuts::canonical_accel(accel.as_str()))
            .collect();
        assert_eq!(
            bound,
            std::collections::BTreeSet::from(["<Primary>question".to_string(), "F1".to_string()]),
            "Ctrl+? and F1 open the dialog"
        );

        gtk::prelude::WidgetExt::activate_action(&window.window, crate::shortcuts::ACTION, None)
            .expect("the Ctrl+? action");
        settle();
        let dialog = window
            .window
            .visible_dialog()
            .and_downcast::<adw::ShortcutsDialog>()
            .expect("the shortcuts dialog");

        gtk::prelude::WidgetExt::activate_action(&window.window, crate::shortcuts::ACTION, None)
            .expect("a second Ctrl+?");
        settle();
        assert!(
            window.window.visible_dialog().is_some(),
            "a repeated shortcut keeps one dialog"
        );
        dialog.close();
        settle();
        assert!(
            window.window.visible_dialog().is_none(),
            "no duplicate dialog was stacked behind the first"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn every_application_accelerator_is_listed_in_the_shortcuts_table() {
    gtk::test_synced(|| {
        let window = open("io.agentcenter.ShortcutsParityQA", 1280, 800, &tipico());
        let app = window.window.application().expect("application");
        crate::app::install_accels(&app);
        settle();
        assert_eq!(
            registered_accels(&app),
            crate::shortcuts::listed_accelerators(),
            "app accelerators and shortcuts.rs must name the same set"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn escape_closes_the_shortcuts_dialog_and_restores_the_opener_focus() {
    gtk::test_synced(|| {
        let snap = tipico();
        let window = open("io.agentcenter.ShortcutsEscapeQA", 1280, 800, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        settle();
        window.list.focus_selected();
        settle();
        let opener = gtk::prelude::GtkWindowExt::focus(&window.window).expect("a cockpit row");

        gtk::prelude::WidgetExt::activate_action(&window.window, crate::shortcuts::ACTION, None)
            .expect("open the shortcuts dialog");
        settle();
        let dialog = window
            .window
            .visible_dialog()
            .and_downcast::<adw::ShortcutsDialog>()
            .expect("the shortcuts dialog");

        let controllers = dialog.observe_controllers();
        let pressed = (0..controllers.n_items())
            .filter_map(|i| controllers.item(i))
            .filter_map(|c| c.downcast::<gtk::EventControllerKey>().ok())
            .any(|keys| {
                keys.emit_by_name::<bool>(
                    "key-pressed",
                    &[
                        &gtk::gdk::Key::Escape,
                        &0u32,
                        &gtk::gdk::ModifierType::empty(),
                    ],
                )
            });
        assert!(pressed, "Escape is handled by the dialog");
        assert!(
            settle_until(|| window.window.visible_dialog().is_none()),
            "Escape closes the dialog"
        );
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window.window),
            Some(opener),
            "focus returns to the row that opened it"
        );
        window.window.close();
        settle();
    });
}

#[test]
fn the_shortcuts_dialog_fits_at_360_and_1280() {
    for (id, width) in [
        ("io.agentcenter.ShortcutsNarrowQA", 360),
        ("io.agentcenter.ShortcutsWideQA", 1280),
    ] {
        gtk::test_synced(move || {
            let _font = DesktopLook::set();
            let window = open(id, width, 800, &tipico());
            gtk::prelude::WidgetExt::activate_action(
                &window.window,
                crate::shortcuts::ACTION,
                None,
            )
            .expect("open the shortcuts dialog");
            settle();
            let dialog = window
                .window
                .visible_dialog()
                .and_downcast::<adw::ShortcutsDialog>()
                .expect("the shortcuts dialog");
            assert!(
                settle_until(|| dialog.is_mapped() && dialog.width() > 0),
                "{width} px: the dialog is laid out"
            );
            assert!(
                dialog.width() <= width,
                "{width} px: the dialog is {} px wide",
                dialog.width()
            );
            let (least, _, _, _) = dialog.measure(gtk::Orientation::Horizontal, -1);
            assert!(
                least <= width,
                "{width} px: the dialog asks {least} px at the least"
            );
            dialog.close();
            settle();
            window.window.close();
            settle();
        });
    }
}

fn vazio() -> Snapshot {
    serde_json::from_str(include_str!("../tests/fixtures/snapshots/vazio.json")).unwrap()
}

/// The first-run title, description and docs link, found by their content so
/// the test never reaches into the map page's private widgets.
fn first_run_parts(window: &Window) -> (gtk::Widget, gtk::Widget, gtk::LinkButton) {
    let all = descendants(window.window.upcast_ref());
    let title = all
        .iter()
        .find(|w| {
            w.downcast_ref::<gtk::Label>()
                .is_some_and(|l| l.label() == "No AI sessions yet")
        })
        .cloned()
        .expect("the first-run title");
    let description = all
        .iter()
        .find(|w| {
            w.downcast_ref::<gtk::Label>().is_some_and(|l| {
                let text = l.label();
                text.contains("Claude Code") && text.contains("Pi") && text.contains("Codex")
            })
        })
        .cloned()
        .expect("the first-run description");
    let link = all
        .iter()
        .find_map(|w| {
            w.downcast_ref::<gtk::LinkButton>()
                .filter(|l| l.uri().as_str() == crate::map_page::DOCS_URL)
                .cloned()
        })
        .expect("the first-run docs link");
    (title, description, link)
}

fn scroll_ancestor(w: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    let mut at = w.parent();
    while let Some(x) = at {
        if let Some(s) = x.downcast_ref::<gtk::ScrolledWindow>() {
            return Some(s.clone());
        }
        at = x.parent();
    }
    None
}

fn map_page_stack(window: &Window) -> gtk::Stack {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Stack>().ok())
        .find(|s| s.child_by_name("empty").is_some())
        .expect("the map page stack")
}

fn detail_back_action(window: &Window) -> gtk::gio::SimpleAction {
    gtk::gio::prelude::ActionMapExt::lookup_action(&window.window, "detail-back")
        .and_downcast::<gtk::gio::SimpleAction>()
        .expect("win.detail-back")
}

/// The empty state in the full window: no overflow, and the title, the
/// description (naming Claude Code, Pi and Codex) and the docs link all lie
/// whole inside what the paned's top shows, with no vertical scroll needed.
fn assert_empty_state_fits(window: &Window, width: i32, height: i32) {
    settle_paned(window);
    assert!(mapped_with_class(window, "session-controls").is_empty());
    let root = window.window.clone();
    let problems = crate::measure::overflow(root.upcast_ref(), Some(width));
    assert!(
        problems.is_empty(),
        "{width}x{height}: overflow: {problems:?}"
    );
    let shown = shown_by_paned_top(window);
    let (title, description, link) = first_run_parts(window);
    assert!(title.is_mapped(), "{width}x{height}: the title is drawn");
    assert!(
        description.is_mapped(),
        "{width}x{height}: the description is drawn"
    );
    assert!(link.is_mapped(), "{width}x{height}: the docs link is drawn");
    let link_widget: &gtk::Widget = link.upcast_ref();
    for (name, widget) in [
        ("title", &title),
        ("description", &description),
        ("docs link", link_widget),
    ] {
        let b = bounds_in(widget, &root);
        assert!(
            b.height() > 0.0 && b.width() > 0.0,
            "{width}x{height}: {name} has no size ({b:?})"
        );
        assert!(
            inside(&b, &shown),
            "{width}x{height}: {name} at {b:?} is clipped by the paned top {shown:?}"
        );
    }
    let scroll = scroll_ancestor(&title).expect("the overview scroller");
    let v = scroll.vadjustment();
    assert!(
        v.upper() <= v.page_size() + 0.5,
        "{width}x{height}: the guidance scrolls (upper {} page {})",
        v.upper(),
        v.page_size()
    );
}

fn assert_empty_state_keyboard(window: &Window, width: i32, height: i32) {
    let (_, _, link) = first_run_parts(window);
    assert!(
        !detail_back_action(window).is_enabled(),
        "{width}x{height}: Esc has nothing to close on the empty state"
    );
    assert!(
        link.is_focusable(),
        "{width}x{height}: the docs link is reachable by keyboard"
    );
    let mut tabs = 0;
    while !link.has_focus() && tabs < 32 {
        assert!(
            window.window.child_focus(gtk::DirectionType::TabForward),
            "{width}x{height}: Tab ran out of stops before the docs link"
        );
        settle();
        tabs += 1;
    }
    assert!(
        link.has_focus(),
        "{width}x{height}: Tab reaches the docs link within {tabs} stops"
    );
}

#[test]
fn first_run_fits_the_full_window_at_360x640_without_clipping() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.EmptyState360QA", 360, 640, &vazio());
        assert_eq!(
            map_page_stack(&window).visible_child_name().as_deref(),
            Some("empty")
        );
        assert_empty_state_fits(&window, 360, 640);
        assert_empty_state_keyboard(&window, 360, 640);
        window.window.close();
        settle();
    });
}

#[test]
fn first_run_fits_the_full_window_at_1280x800_without_clipping() {
    gtk::test_synced(|| {
        let _font = DesktopLook::set();
        let window = open("io.agentcenter.EmptyState1280QA", 1280, 800, &vazio());
        assert_eq!(
            map_page_stack(&window).visible_child_name().as_deref(),
            Some("empty")
        );
        assert_empty_state_fits(&window, 1280, 800);
        assert_empty_state_keyboard(&window, 1280, 800);
        window.apply(Ok(Frame {
            snapshot: Arc::new(crate::machine_history::tests::fixture("uma")),
            history: None,
        }));
        assert_eq!(mapped_with_class(&window, "session-controls").len(), 1);
        assert_eq!(mapped_with_class(&window, "order-menu").len(), 1);
        window.window.close();
        settle();
    });
}

/// A session with its detail open, then the empty snapshot: the detail
/// closes, the back action turns off, and the guidance stands in its place.
fn detail_then_empty(id: &str, width: i32, height: i32) {
    let _font = DesktopLook::set();
    let uma: Snapshot =
        serde_json::from_str(include_str!("../tests/fixtures/snapshots/uma.json")).unwrap();
    let window = open(id, width, height, &uma);
    settle_paned(&window);
    let pid = uma.sessions[0].pid;
    assert!(window.list.select_pid(pid), "the session is selected");
    if window.narrow.get() {
        window.split.set_show_content(true);
        settle();
        assert!(
            window.split.shows_content(),
            "{width}x{height}: the detail page is pushed"
        );
    } else {
        settle();
        assert!(
            detail_back_action(&window).is_enabled(),
            "{width}x{height}: the detail is open"
        );
    }
    window.apply(Ok(Frame {
        snapshot: Arc::new(vazio()),
        history: None,
    }));
    settle();
    assert!(
        !detail_back_action(&window).is_enabled(),
        "{width}x{height}: Esc has nothing to close after the sessions end"
    );
    assert!(
        !window.split.shows_content(),
        "{width}x{height}: no blank detail page stays over the list"
    );
    assert_eq!(
        map_page_stack(&window).visible_child_name().as_deref(),
        Some("empty"),
        "{width}x{height}: the guidance is back"
    );
    let (title, ..) = first_run_parts(&window);
    assert!(
        title.is_mapped(),
        "{width}x{height}: the guidance is on screen"
    );
    assert_empty_state_fits(&window, width, height);
    window.window.close();
    settle();
}

#[test]
fn detail_closes_into_the_first_run_at_360x640() {
    gtk::test_synced(|| detail_then_empty("io.agentcenter.EmptyFromDetail360QA", 360, 640));
}

#[test]
fn detail_closes_into_the_first_run_at_1280x800() {
    gtk::test_synced(|| detail_then_empty("io.agentcenter.EmptyFromDetail1280QA", 1280, 800));
}

/// Restores `gtk-xft-dpi` and `gtk-enable-animations` when a test ends, even
/// by panic, so one test's text scale or reduced motion never leaks into the
/// next.
struct SettingsGuard {
    dpi: i32,
    animations: bool,
}

impl SettingsGuard {
    fn new() -> Self {
        adw::init().expect("isolated Broadway display required");
        let settings = gtk::Settings::default().expect("default settings");
        Self {
            dpi: settings.gtk_xft_dpi(),
            animations: settings.is_gtk_enable_animations(),
        }
    }
}

impl Drop for SettingsGuard {
    fn drop(&mut self) {
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_xft_dpi(self.dpi);
            settings.set_gtk_enable_animations(self.animations);
        }
    }
}

fn set_text_scale(scale: f64) {
    let dpi = crate::app::text_scale_dpi(&scale.to_string()).expect("scale in range");
    gtk::Settings::default()
        .expect("default settings")
        .set_gtk_xft_dpi(dpi);
}

#[test]
fn the_text_scale_setting_scales_rendered_text_height() {
    gtk::test_synced(|| {
        let _restore = SettingsGuard::new();
        let _font = DesktopLook::set();
        let height_at = |scale: f64| {
            set_text_scale(scale);
            gtk::Label::new(Some("Handoff session?"))
                .layout()
                .pixel_size()
                .1 as f64
        };
        let base = height_at(1.0);
        for scale in [1.5, 2.0] {
            let ratio = height_at(scale) / base;
            assert!(
                (ratio - scale).abs() <= 0.2 * scale,
                "text scale {scale}: label height ratio {ratio:.2}"
            );
        }
    });
}

fn long_prompt() -> crate::actions_ui::PromptText {
    use crate::actions_ui::{PromptText, VictimLine};
    let long = "nomes-longos-sessao-de-agente-com-um-nome-que-nao-cabe-em-360-px";
    PromptText {
        heading: format!("Handoff session {long}?"),
        body: format!(
            "{long} will be asked to write a handoff and then end. Every process below \
             receives the signal, and the working directory \
             /home/someone/dev/organisation/{long}/crates/{long} stays untouched."
        ),
        confirm_label: "Handoff session".into(),
        destructive: true,
        default_confirm: false,
        victims: (0..14)
            .map(|i| VictimLine {
                pid: (40_000 + i).to_string(),
                comm: format!("{long}-{i}"),
                memory: "1234.5 MiB".into(),
            })
            .collect(),
        skipped: (0..4)
            .map(|i| {
                format!(
                    "pid {} {long}: belongs to another user, so the signal is not sent and \
                     the process keeps running",
                    50_000 + i
                )
            })
            .collect(),
    }
}

fn dialog_scrollers(dialog: &adw::AlertDialog) -> Vec<gtk::ScrolledWindow> {
    descendants(dialog.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::ScrolledWindow>().ok())
        .collect()
}

fn confirmation_at_360_reads_by_scrolling(scale: f64, id: &str) {
    let _restore = SettingsGuard::new();
    let _font = DesktopLook::set();
    set_text_scale(scale);
    let window = open(id, 360, 640, &tipico());
    let dialog = crate::actions_ui::dialog(&long_prompt());
    dialog.present(Some(&window.window));
    assert!(
        settle_until(|| window.window.visible_dialog().is_some() && dialog.is_mapped()),
        "scale {scale}: the confirmation dialog opens"
    );
    settle();
    let found = crate::measure::overflow(window.window.upcast_ref(), Some(360));
    assert!(
        found.is_empty(),
        "scale {scale}: confirmation overflows 360 px: {found:?}"
    );
    let win = gtk::graphene::Rect::new(
        0.0,
        0.0,
        window.window.width() as f32,
        window.window.height() as f32,
    );
    let buttons: Vec<gtk::Button> = descendants(dialog.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .filter(|b| b.is_mapped())
        .collect();
    for label in ["Cancel", "Handoff session"] {
        let button = buttons
            .iter()
            .find(|b| b.label().as_deref() == Some(label))
            .unwrap_or_else(|| panic!("scale {scale}: response button {label:?} is mapped"));
        let bounds = bounds_in(button, &window.window);
        assert!(
            inside(&bounds, &win),
            "scale {scale}: {label:?} button {bounds:?} is outside the window {win:?}"
        );
    }
    let notes: Vec<gtk::Widget> = descendants(dialog.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("ac-dialog-note"))
        .collect();
    assert_eq!(notes.len(), 4, "scale {scale}: every skipped note is built");
    let last = notes.last().unwrap();
    let scrollers = dialog_scrollers(&dialog);
    assert!(
        !scrollers.is_empty(),
        "scale {scale}: the dialog body scrolls"
    );
    let owner = scrollers
        .iter()
        .find(|s| last.is_ancestor(*s))
        .expect("the last note sits in a scrolled window");
    for s in &scrollers {
        let a = s.vadjustment();
        a.set_value(a.upper() - a.page_size());
    }
    settle();
    let viewport = bounds_in(owner, &window.window);
    let tail = bounds_in(last, &window.window);
    assert!(
        tail.y() + tail.height() <= viewport.y() + viewport.height() + 1.0
            && tail.y() >= viewport.y() - 1.0
            && inside(&tail, &win),
        "scale {scale}: scrolled to the bottom the last note {tail:?} is not inside its viewport {viewport:?}"
    );
    for s in &scrollers {
        let a = s.vadjustment();
        a.set_value(a.lower());
    }
    settle();
    let first = descendants(dialog.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .find(|l| l.is_mapped() && l.label().contains("Handoff session nomes-longos"))
        .unwrap_or_else(|| panic!("scale {scale}: the heading is mapped at the top"));
    let head = bounds_in(&first, &window.window);
    assert!(
        inside(&head, &win),
        "scale {scale}: heading {head:?} clipped outside {win:?}"
    );
    let found = crate::measure::overflow(window.window.upcast_ref(), Some(360));
    assert!(
        found.is_empty(),
        "scale {scale}: scrolled back to the top the confirmation overflows: {found:?}"
    );
    dialog.force_close();
    window.window.close();
    settle();
}

#[test]
fn the_confirmation_at_360_px_reads_by_scrolling_at_text_scale_1() {
    gtk::test_synced(|| {
        confirmation_at_360_reads_by_scrolling(1.0, "io.agentcenter.Confirm360S10QA")
    });
}

#[test]
fn the_confirmation_at_360_px_reads_by_scrolling_at_text_scale_1_5() {
    gtk::test_synced(|| {
        confirmation_at_360_reads_by_scrolling(1.5, "io.agentcenter.Confirm360S15QA")
    });
}

#[test]
fn the_confirmation_at_360_px_reads_by_scrolling_at_text_scale_2() {
    gtk::test_synced(|| {
        confirmation_at_360_reads_by_scrolling(2.0, "io.agentcenter.Confirm360S20QA")
    });
}

/// Left edge of the detail view in window coordinates while it is mapped.
fn detail_left(window: &Window) -> Option<f32> {
    descendants(window.window.upcast_ref())
        .into_iter()
        .find(|w| w.has_css_class("detail-view") && w.is_mapped())
        .and_then(|w| w.compute_bounds(&window.window))
        .map(|r| r.x())
}

#[test]
fn with_reduced_motion_the_narrow_detail_push_and_pop_never_slide() {
    gtk::test_synced(|| {
        let _restore = SettingsGuard::new();
        let _font = DesktopLook::set();
        assert!(
            std::env::var_os("AGENTCENTER_SCREENSHOT").is_none(),
            "the capture switch must not be what turns the motion off"
        );
        gtk::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let snap = tipico();
        let window = open("io.agentcenter.ReducedMotion360QA", 360, 640, &snap);
        assert!(window.list.select_pid(busiest_pid(&snap)));
        let list_view = descendants(window.window.upcast_ref())
            .into_iter()
            .filter(|w| w.has_css_class("session-rack"))
            .find_map(|w| w.downcast::<gtk::ListView>().ok())
            .unwrap();
        let frames = |seen: &mut Vec<f32>, window: &Window| {
            let context = gtk::glib::MainContext::default();
            for _ in 0..20 {
                while context.pending() {
                    context.iteration(false);
                }
                if let Some(x) = detail_left(window) {
                    seen.push(x);
                }
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
        };
        let mut pushed = Vec::new();
        list_view.emit_by_name::<()>("activate", &[&0_u32]);
        assert!(
            window.split.shows_content(),
            "the push lands in the same call, with no transition pending"
        );
        frames(&mut pushed, &window);
        assert!(!pushed.is_empty(), "the detail page was drawn");
        assert!(
            pushed.iter().all(|x| x.abs() <= 1.5),
            "a frame of the push slid the page: left edges {pushed:?}"
        );
        let mut popped = Vec::new();
        window
            .detail
            .page
            .activate_action("navigation.pop", None)
            .unwrap();
        assert!(
            !window.split.shows_content(),
            "the pop lands in the same call, with no transition pending"
        );
        frames(&mut popped, &window);
        assert!(
            popped.iter().all(|x| x.abs() <= 1.5 || *x >= 360.0),
            "a frame of the pop slid the page: left edges {popped:?}"
        );
        assert!(
            detail_left(&window).is_none(),
            "the detail page is gone after the pop"
        );
        window.window.close();
        settle();
    });
}
