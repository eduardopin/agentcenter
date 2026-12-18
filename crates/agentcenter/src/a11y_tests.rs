//! Accessible name and role audit of a live GTK widget tree.
//!
//! [`audit`] walks every mapped widget under a root and reports each
//! interactive control, and each standalone non-decorative image, that a screen
//! reader would announce without a name. GTK 4.20 exposes no public getter for
//! the computed accessible name, so the auditor reads what the public test API
//! can answer: whether `GTK_ACCESSIBLE_PROPERTY_LABEL` is set and non-empty,
//! whether `GTK_ACCESSIBLE_RELATION_LABELLED_BY` is set, and whether a visible
//! label or a labelled descendant supplies the name from content. A tooltip is
//! the accessible description in GTK 4, never the name, so it does not count.
//!
//! The negative tests build the exact mistakes the audit exists to catch and
//! assert it reports them; the Broadway tests then audit the real window and
//! require zero findings.
use crate::prefs::Prefs;
use crate::window::Window;
use adw::prelude::*;
use agentcenter_core::{Frame, Snapshot};
use std::sync::Arc;

/// One control or image the audit could not give a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    /// GTK type name of the offending widget.
    pub kind: &'static str,
    /// What is wrong, in one sentence.
    pub problem: &'static str,
    /// Widget type and CSS classes along the path from the audit root.
    pub path: String,
}

/// Widgets below `root` that make up its own content: popovers hang off a
/// control but are not what it shows, so they are left out.
fn content_of(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut out = vec![root.clone()];
    let mut child = root.first_child();
    while let Some(widget) = child {
        if !widget.is::<gtk::Popover>() {
            out.extend(content_of(&widget));
        }
        child = widget.next_sibling();
    }
    out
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

/// The stored `label` property of `w`, `None` while it is unset.
///
/// GTK has no public getter, but `check_property` answers a mismatch with the
/// stored value, so asking for a value no label holds reads it back.
fn label_value(w: &gtk::Widget) -> Option<String> {
    use gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
    if !gtk::test_accessible_has_property(w, gtk::AccessibleProperty::Label) {
        return None;
    }
    let sentinel = std::ffi::CString::new("\u{1}a11y-audit-sentinel").unwrap();
    let msg = unsafe {
        gtk::ffi::gtk_test_accessible_check_property(
            w.upcast_ref::<gtk::Accessible>().to_glib_none().0,
            gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL,
            sentinel.as_ptr(),
        )
    };
    if msg.is_null() {
        return None;
    }
    Some(unsafe { gtk::glib::GString::from_glib_full(msg) }.to_string())
}

fn has_label_property(w: &gtk::Widget) -> bool {
    label_value(w).is_some_and(|l| !l.trim().is_empty())
}

/// Whether the stored label contains `visible`, ignoring case (WCAG 2.5.3).
fn label_contains(w: &gtk::Widget, visible: &str) -> bool {
    label_value(w).is_some_and(|l| l.to_lowercase().contains(&visible.trim().to_lowercase()))
}

/// Whether `w` is labelled by exactly one label that sits outside it.
///
/// A drop-down is labelled by its own selected-item label out of the box,
/// which names the value and not the purpose, so only a relation to a widget
/// elsewhere counts for it.
fn labelled_by_outside(w: &gtk::Widget) -> bool {
    use gtk::glib::translate::ToGlibPtr;
    let Some(root) = w.root().map(|r| r.upcast::<gtk::Widget>()) else {
        return false;
    };
    let inside = descendants(w);
    descendants(&root)
        .into_iter()
        .filter(|c| c.is::<gtk::Label>() && !inside.contains(c))
        .any(|candidate| {
            let msg = unsafe {
                gtk::ffi::gtk_test_accessible_check_relation(
                    w.upcast_ref::<gtk::Accessible>().to_glib_none().0,
                    gtk::ffi::GTK_ACCESSIBLE_RELATION_LABELLED_BY,
                    ToGlibPtr::<*mut gtk::ffi::GtkAccessible>::to_glib_none(
                        candidate.upcast_ref::<gtk::Accessible>(),
                    )
                    .0,
                    std::ptr::null_mut::<gtk::ffi::GtkAccessible>(),
                )
            };
            let matches = msg.is_null();
            if !matches {
                unsafe { gtk::glib::ffi::g_free(msg as *mut _) };
            }
            matches
        })
}

fn has_labelled_by(w: &gtk::Widget) -> bool {
    gtk::test_accessible_has_relation(w, gtk::AccessibleRelation::LabelledBy)
}

/// The text a control shows: its own label, else the mapped labels below it.
fn visible_text(w: &gtk::Widget) -> String {
    let own = if let Some(b) = w.downcast_ref::<gtk::Button>() {
        b.label().map(|l| l.to_string())
    } else if let Some(m) = w.downcast_ref::<gtk::MenuButton>() {
        m.label().map(|l| l.to_string())
    } else if let Some(c) = w.downcast_ref::<gtk::CheckButton>() {
        c.label().map(|l| l.to_string())
    } else {
        None
    };
    if let Some(text) = own
        .map(|t| t.replace('_', ""))
        .filter(|t| !t.trim().is_empty())
    {
        return text;
    }
    content_of(w)
        .into_iter()
        .skip(1)
        .filter(|d| d.is_mapped())
        .filter_map(|d| d.downcast::<gtk::Label>().ok())
        .map(|l| l.text().to_string())
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default()
}

/// True when a child of `w` carries its own non-empty accessible label, the
/// way an icon with a label names its button.
fn labelled_descendant(w: &gtk::Widget) -> bool {
    content_of(w)
        .into_iter()
        .skip(1)
        .any(|d| d.is_mapped() && has_label_property(&d))
}

fn is_control(w: &gtk::Widget) -> Option<&'static str> {
    Some(if w.is::<gtk::MenuButton>() {
        "MenuButton"
    } else if w.is::<gtk::ToggleButton>() {
        "ToggleButton"
    } else if w.is::<gtk::LinkButton>() {
        "LinkButton"
    } else if w.is::<gtk::Button>() {
        "Button"
    } else if w.is::<gtk::CheckButton>() {
        "CheckButton"
    } else if w.is::<gtk::Switch>() {
        "Switch"
    } else if w.is::<gtk::DropDown>() {
        "DropDown"
    } else if w.is::<gtk::SpinButton>() {
        "SpinButton"
    } else if w.is::<gtk::SearchEntry>() {
        "SearchEntry"
    } else if w.is::<gtk::Entry>() {
        "Entry"
    } else {
        return None;
    })
}

/// Controls that GTK names from their content.
fn names_from_content(kind: &str) -> bool {
    matches!(
        kind,
        "MenuButton" | "ToggleButton" | "LinkButton" | "Button" | "CheckButton"
    )
}

fn describe(w: &gtk::Widget, root: &gtk::Widget) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(w.clone());
    while let Some(c) = cur {
        let classes = c.css_classes();
        let classes = classes
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .join(".");
        parts.push(format!("{}[{}]", c.type_().name(), classes));
        if &c == root {
            break;
        }
        cur = c.parent();
    }
    parts.reverse();
    parts.join(" > ")
}

fn is_named_container(w: &gtk::Widget) -> bool {
    matches!(
        w.accessible_role(),
        gtk::AccessibleRole::ListItem
            | gtk::AccessibleRole::Row
            | gtk::AccessibleRole::Tab
            | gtk::AccessibleRole::Button
            | gtk::AccessibleRole::Link
    ) && (has_label_property(w) || has_labelled_by(w))
}

/// Widgets that are not GTK's own control types but claim a control role.
fn custom_role(w: &gtk::Widget) -> Option<&'static str> {
    if w.type_().name().starts_with("Gtk") {
        return None;
    }
    use gtk::AccessibleRole as R;
    Some(match w.accessible_role() {
        R::Button => "CustomButton",
        R::Link => "CustomLink",
        R::Checkbox => "CustomCheckbox",
        R::Switch => "CustomSwitch",
        R::Img => "CustomImg",
        _ => return None,
    })
}

fn walk(w: &gtk::Widget, root: &gtk::Widget, named_above: bool, out: &mut Audit) {
    if !w.is_mapped() {
        return;
    }
    if let Some(kind) = is_control(w) {
        out.controls += 1;
        let label = has_label_property(w);
        let by = if kind == "DropDown" {
            labelled_by_outside(w)
        } else {
            has_labelled_by(w)
        };
        let text = if names_from_content(kind) {
            visible_text(w)
        } else {
            String::new()
        };
        let from_child = names_from_content(kind) && labelled_descendant(w);
        let push = |problem: &'static str, out: &mut Audit| {
            out.findings.push(Finding {
                kind,
                problem,
                path: describe(w, root),
            });
        };
        if !label && !by && text.is_empty() && !from_child {
            push("control has no accessible name", out);
        } else if label && !text.is_empty() && !label_contains(w, &text) {
            push(
                "accessible label does not contain the visible text (WCAG 2.5.3)",
                out,
            );
        }
        return;
    }
    if w.is::<gtk::Image>() {
        out.images += 1;
        let role = w.accessible_role();
        let decorative = matches!(
            role,
            gtk::AccessibleRole::Presentation | gtk::AccessibleRole::None
        );
        if !decorative && !has_label_property(w) && !has_labelled_by(w) && !named_above {
            out.findings.push(Finding {
                kind: "Image",
                problem: "standalone image is neither presentation nor labelled",
                path: describe(w, root),
            });
        }
        return;
    }
    let mut custom_named = false;
    if let Some(kind) = custom_role(w) {
        out.controls += 1;
        custom_named = has_label_property(w) || has_labelled_by(w) || labelled_descendant(w);
        if !custom_named {
            out.findings.push(Finding {
                kind,
                problem: "custom widget with a control role has no accessible name",
                path: describe(w, root),
            });
        }
    }
    let named = named_above || custom_named || is_named_container(w);
    let mut child = w.first_child();
    while let Some(c) = child {
        walk(&c, root, named, out);
        child = c.next_sibling();
    }
}

/// What one audit pass saw: the findings and how many controls and images it
/// looked at, so a test can prove the walk reached the part of the tree it
/// meant to.
#[derive(Debug, Default)]
pub(crate) struct Audit {
    pub findings: Vec<Finding>,
    pub controls: usize,
    pub images: usize,
}

/// Audits every mapped control and image under `root`.
pub(crate) fn audit_tree(root: &impl IsA<gtk::Widget>) -> Audit {
    let root = root.as_ref().clone();
    let mut out = Audit::default();
    walk(&root, &root, false, &mut out);
    out
}

/// Every control or image under `root` that has no accessible name.
pub(crate) fn audit(root: &impl IsA<gtk::Widget>) -> Vec<Finding> {
    audit_tree(root).findings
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

/// Closes the window and drains, the way every GTK test here must end.
fn close_and_drain(window: &Window) {
    window.window.close();
    settle();
}

/// Presents `child` in a plain window and returns it, mapped.
fn presented(child: &impl IsA<gtk::Widget>) -> gtk::Window {
    adw::init().expect("isolated Broadway display required");
    let win = gtk::Window::new();
    win.set_default_size(400, 300);
    win.set_child(Some(child));
    win.present();
    settle();
    win
}

fn bad_control(child: &impl IsA<gtk::Widget>, kind: &str) {
    let win = presented(child);
    let findings = audit(&win);
    assert!(
        findings.iter().any(|f| f.kind == kind),
        "audit must flag the unlabelled {kind}, got {findings:?}"
    );
    win.destroy();
    settle();
}

fn good_control(child: &impl IsA<gtk::Widget>) {
    let win = presented(child);
    let findings = audit(&win);
    assert!(findings.is_empty(), "audit must pass: {findings:?}");
    win.destroy();
    settle();
}

#[test]
fn audit_flags_an_icon_only_button() {
    gtk::test_synced(|| {
        let b = gtk::Button::from_icon_name("system-run-symbolic");
        bad_control(&b, "Button");
        let tip = gtk::Button::from_icon_name("system-run-symbolic");
        tip.set_tooltip_text(Some("Run"));
        bad_control(&tip, "Button");
    });
}

#[test]
fn audit_flags_an_unlabelled_toggle_button() {
    gtk::test_synced(|| bad_control(&gtk::ToggleButton::new(), "ToggleButton"));
}

#[test]
fn audit_flags_an_unlabelled_drop_down() {
    gtk::test_synced(|| bad_control(&gtk::DropDown::from_strings(&["one", "two"]), "DropDown"));
}

#[test]
fn audit_flags_an_unlabelled_standalone_image() {
    gtk::test_synced(|| {
        bad_control(
            &gtk::Image::from_icon_name("dialog-warning-symbolic"),
            "Image",
        )
    });
}

#[test]
fn audit_flags_an_unlabelled_menu_button_entry_and_switch() {
    gtk::test_synced(|| {
        let m = gtk::MenuButton::new();
        m.set_icon_name("open-menu-symbolic");
        bad_control(&m, "MenuButton");
        bad_control(&gtk::Entry::new(), "Entry");
        bad_control(&gtk::SearchEntry::new(), "SearchEntry");
        bad_control(&gtk::Switch::new(), "Switch");
    });
}

#[test]
fn audit_flags_a_label_that_hides_the_visible_text() {
    gtk::test_synced(|| {
        let b = gtk::Button::with_label("Reclaim");
        b.update_property(&[gtk::accessible::Property::Label("Free memory")]);
        bad_control(&b, "Button");
    });
}

#[test]
fn audit_passes_labelled_controls_and_decorative_images() {
    gtk::test_synced(|| {
        let icon = gtk::Button::from_icon_name("system-run-symbolic");
        icon.update_property(&[gtk::accessible::Property::Label("Run")]);
        good_control(&icon);
        good_control(&gtk::Button::with_label("Run"));
        let toggle = gtk::ToggleButton::new();
        toggle.update_property(&[gtk::accessible::Property::Label("Pin")]);
        good_control(&toggle);
        let dd = gtk::DropDown::from_strings(&["one"]);
        dd.update_property(&[gtk::accessible::Property::Label("Sort")]);
        good_control(&dd);
        let img = gtk::Image::from_icon_name("dialog-warning-symbolic");
        img.set_accessible_role(gtk::AccessibleRole::Presentation);
        good_control(&img);
        let named = gtk::Image::from_icon_name("dialog-warning-symbolic");
        named.update_property(&[gtk::accessible::Property::Label("Warning")]);
        good_control(&named);
        let both = gtk::Button::with_label("Reclaim");
        both.update_property(&[gtk::accessible::Property::Label("Reclaim")]);
        good_control(&both);
    });
}

#[test]
fn audit_honours_labelled_by() {
    gtk::test_synced(|| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let label = gtk::Label::new(Some("Sort by"));
        let dd = gtk::DropDown::from_strings(&["one"]);
        dd.update_relation(&[gtk::accessible::Relation::LabelledBy(&[label
            .upcast_ref::<gtk::Accessible>(
        )])]);
        row.append(&label);
        row.append(&dd);
        good_control(&row);
    });
}

#[test]
fn audit_skips_unmapped_widgets() {
    gtk::test_synced(|| {
        let b = gtk::Button::from_icon_name("system-run-symbolic");
        b.set_visible(false);
        good_control(&b);
    });
}

fn fixture(name: &str) -> Snapshot {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/snapshots")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A window of `width` x `height` that has taken `snapshot` and settled.
fn open(id: &str, width: i32, height: i32, snapshot: &Snapshot) -> Window {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = format!(
        "{id}{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    adw::init().expect("isolated Broadway display required");
    let app = adw::Application::builder()
        .application_id(&id)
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

/// Panics unless a mapped widget with CSS class `class` is on screen, so a
/// navigation that did nothing cannot pass by re-auditing the cockpit.
fn assert_shown(window: &Window, class: &str, what: &str) {
    let shown = descendants(window.window.upcast_ref())
        .into_iter()
        .any(|w| w.is_mapped() && w.has_css_class(class));
    if !shown {
        close_and_drain(window);
        panic!("{what}: no mapped `.{class}` widget, the view never opened");
    }
}

/// Audits the window and returns one report line per unnamed control. The
/// window must also hold at least `min_controls` controls, or the walk missed
/// the tree it was meant to cover and the report says so.
fn report(window: &Window, what: &str, min_controls: usize) -> Vec<String> {
    let seen = audit_tree(&window.window);
    let mut lines: Vec<String> = seen
        .findings
        .iter()
        .map(|f| format!("{what}: {} ({}): {}", f.kind, f.problem, f.path))
        .collect();
    if seen.controls < min_controls {
        lines.push(format!(
            "{what}: audit reached {} controls, expected at least {min_controls}",
            seen.controls
        ));
    }
    lines
}

/// Fails with every collected report line, so one run shows all findings.
fn assert_none(reports: Vec<String>) {
    assert!(
        reports.is_empty(),
        "{} unnamed control(s):\n{}",
        reports.len(),
        reports.join("\n")
    );
}

fn activate(window: &Window, action: &str) {
    gtk::prelude::WidgetExt::activate_action(&window.window, action, None)
        .unwrap_or_else(|e| panic!("{action}: {e}"));
    settle();
}

fn open_first_detail(window: &Window) {
    let list_view = descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("session-rack"))
        .find_map(|w| w.downcast::<gtk::ListView>().ok())
        .expect("the session list");
    list_view.emit_by_name::<()>("activate", &[&0_u32]);
    settle();
}

/// Fills the Reclaim window with `snapshot` ticks so the page lists sessions,
/// then switches to it through its header tab.
fn show_reclaim(window: &Window, snapshot: &Snapshot) {
    for _ in 0..crate::reclaim_page::WINDOW_TICKS {
        window.apply(Ok(Frame {
            snapshot: Arc::new(snapshot.clone()),
            history: None,
        }));
    }
    let tab = descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.is_mapped())
        .filter_map(|w| w.downcast::<gtk::ToggleButton>().ok())
        .find(|b| visible_text(b.upcast_ref()).starts_with("Reclaim"))
        .expect("the Reclaim tab");
    tab.emit_clicked();
    settle();
}

const FIXTURES: [&str; 3] = ["vazio.json", "uma.json", "tipico-40.json"];
const SIZES: [(i32, i32); 2] = [(1280, 800), (360, 640)];

#[test]
fn cockpit_has_no_unnamed_control() {
    gtk::test_synced(|| {
        let mut reports = Vec::new();
        for fx in FIXTURES {
            for (w, h) in SIZES {
                let window = open("io.agentcenter.A11yCockpit", w, h, &fixture(fx));
                reports.extend(report(&window, &format!("cockpit {fx} {w}x{h}"), 2));
                close_and_drain(&window);
            }
        }
        assert_none(reports);
    });
}

#[test]
fn detail_has_no_unnamed_control() {
    gtk::test_synced(|| {
        let mut reports = Vec::new();
        for fx in ["uma.json", "tipico-40.json"] {
            for (w, h) in SIZES {
                let window = open("io.agentcenter.A11yDetail", w, h, &fixture(fx));
                open_first_detail(&window);
                assert_shown(&window, "detail-view", "detail");
                reports.extend(report(&window, &format!("detail {fx} {w}x{h}"), 3));
                close_and_drain(&window);
            }
        }
        assert_none(reports);
    });
}

#[test]
fn reclaim_has_no_unnamed_control() {
    gtk::test_synced(|| {
        let mut reports = Vec::new();
        for fx in ["tipico-40.json", "vazio.json"] {
            let window = open("io.agentcenter.A11yReclaim", 1280, 800, &fixture(fx));
            show_reclaim(&window, &fixture(fx));
            assert_shown(&window, "reclaim-page", &format!("reclaim {fx}"));
            reports.extend(report(&window, &format!("reclaim {fx}"), 3));
            close_and_drain(&window);
        }
        assert_none(reports);
    });
}

#[test]
fn training_view_has_no_unnamed_control() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.A11yTraining",
            1280,
            800,
            &fixture("tipico-40.json"),
        );
        activate(&window, "win.view-training");
        assert_shown(&window, "training-page", "training view");
        let reports = report(&window, "training view", 3);
        close_and_drain(&window);
        assert_none(reports);
    });
}

#[test]
fn command_bar_has_no_unnamed_control() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.A11yBar",
            1280,
            800,
            &fixture("tipico-40.json"),
        );
        activate(&window, "win.command-bar");
        assert_shown(&window, "command-bar", "command bar");
        let reports = report(&window, "command bar", 3);
        close_and_drain(&window);
        assert_none(reports);
    });
}

/// Mapped widgets under the window whose GTK type name is `type_name`.
fn mapped_of_type(window: &Window, type_name: &str) -> Vec<gtk::Widget> {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.is_mapped() && w.type_().name() == type_name)
        .collect()
}

/// Mapped widgets under the window that carry CSS class `class`.
fn mapped_with_class(window: &Window, class: &str) -> Vec<gtk::Widget> {
    descendants(window.window.upcast_ref())
        .into_iter()
        .filter(|w| w.is_mapped() && w.has_css_class(class))
        .collect()
}

/// Asserts `chart` speaks once: it holds a non-empty summary label of its own,
/// and nothing below it is an unnamed control or image that would repeat the
/// chart in pieces.
fn assert_one_summary(chart: &gtk::Widget, name: &str, problems: &mut Vec<String>) {
    match label_value(chart) {
        Some(l) if !l.trim().is_empty() => {}
        other => problems.push(format!("{name}: summary label is {other:?}")),
    }
    for f in audit(chart) {
        problems.push(format!("{name}: {} ({}): {}", f.kind, f.problem, f.path));
    }
    let own = descendants(chart)
        .into_iter()
        .skip(1)
        .filter(|d| d.is_mapped() && has_label_property(d))
        .filter(|d| {
            !matches!(
                d.accessible_role(),
                gtk::AccessibleRole::Button | gtk::AccessibleRole::Presentation
            )
        })
        .count();
    if own > 0 {
        problems.push(format!(
            "{name}: {own} non-button descendant(s) speak a label of their own"
        ));
    }
}

#[test]
fn every_chart_exposes_one_summary_label() {
    gtk::test_synced(|| {
        let mut problems = Vec::new();
        for fx in ["tipico-40.json", "cockpit.json", "uma.json", "vazio.json"] {
            for (w, h) in SIZES {
                let window = open("io.agentcenter.A11yCharts", w, h, &fixture(fx));
                let tag = |n: &str| format!("{fx} {w}x{h} {n}");
                let mut seen = 0;
                for (ty, name) in [
                    ("AcTokenMap", "token map"),
                    ("AcMemoryMap", "memory map"),
                    ("AcMemoryBarStrip", "memory strip"),
                ] {
                    for chart in mapped_of_type(&window, ty) {
                        seen += 1;
                        assert_one_summary(&chart, &tag(name), &mut problems);
                    }
                }
                for chart in mapped_of_type(&window, "AcTimeline") {
                    seen += 1;
                    assert_one_summary(&chart, &tag("machine strip timeline"), &mut problems);
                }
                for chart in mapped_of_type(&window, "GtkLevelBar") {
                    seen += 1;
                    assert_one_summary(&chart, &tag("machine strip gauge"), &mut problems);
                }
                for (class, name) in [
                    ("session-gauge", "session gauge"),
                    ("context-gauge", "context gauge"),
                ] {
                    let gauges = mapped_with_class(&window, class)
                        .into_iter()
                        .filter(|g| g.is::<gtk::MenuButton>())
                        .collect::<Vec<_>>();
                    if gauges.len() != 1 {
                        problems.push(format!("{}: {} gauges", tag(name), gauges.len()));
                    }
                    for g in gauges {
                        seen += 1;
                        assert_one_summary(&g, &tag(name), &mut problems);
                    }
                }
                if seen < 5 {
                    problems.push(format!("{fx} {w}x{h}: only {seen} charts reached"));
                }
                close_and_drain(&window);
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    });
}

#[test]
fn reclaim_page_is_the_page_under_audit() {
    gtk::test_synced(|| {
        let window = open(
            "io.agentcenter.A11yPage",
            1280,
            800,
            &fixture("tipico-40.json"),
        );
        show_reclaim(&window, &fixture("tipico-40.json"));
        let on_page = !mapped_with_class(&window, "reclaim-list").is_empty();
        close_and_drain(&window);
        assert!(on_page, "the second view tab shows the Reclaim page");
    });
}

mod custom_role_audit {
    use super::*;
    use gtk::glib;
    use gtk::subclass::prelude::*;

    mod imp {
        use super::*;

        #[derive(Default)]
        pub struct Probe;

        #[glib::object_subclass]
        impl ObjectSubclass for Probe {
            const NAME: &'static str = "AcA11yProbe";
            type Type = super::Probe;
            type ParentType = gtk::Widget;
        }

        impl ObjectImpl for Probe {}
        impl WidgetImpl for Probe {
            fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
                (20, 20, -1, -1)
            }
        }
    }

    glib::wrapper! {
        pub struct Probe(ObjectSubclass<imp::Probe>) @extends gtk::Widget,
            @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
    }

    fn probe(role: gtk::AccessibleRole, label: Option<&str>) -> Probe {
        let p: Probe = glib::Object::new();
        p.set_accessible_role(role);
        if let Some(l) = label {
            p.update_property(&[gtk::accessible::Property::Label(l)]);
        }
        p
    }

    #[test]
    fn audit_flags_an_unlabelled_custom_button_and_img() {
        gtk::test_synced(|| {
            bad_control(&probe(gtk::AccessibleRole::Button, None), "CustomButton");
            bad_control(&probe(gtk::AccessibleRole::Img, None), "CustomImg");
        });
    }

    #[test]
    fn audit_passes_a_labelled_custom_button_and_img() {
        gtk::test_synced(|| {
            good_control(&probe(gtk::AccessibleRole::Button, Some("Run")));
            good_control(&probe(gtk::AccessibleRole::Img, Some("Chart")));
        });
    }
}
