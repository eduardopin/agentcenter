//! Keyboard shortcuts dialog, opened by `Ctrl+?` and `F1`.
//!
//! One table ([`SHORTCUTS`]) feeds both the Adwaita dialog and
//! [`listed_accelerators`], which the QA suite compares with
//! `gtk::Application::list_action_descriptions` and `accels_for_action`: any
//! accelerator registered on the app and missing from this file fails the
//! parity test, and so does a row whose action no longer carries the keys.
//!
//! The dialog remembers the widget focused when it opened and gives the focus
//! back when it closes, unless another dialog took the window in the meantime.

use adw::prelude::*;
use gtk::{gio, glib};
use std::collections::BTreeSet;

/// Window action that opens the dialog.
pub const ACTION: &str = "win.shortcuts";

/// Accelerators bound to [`ACTION`]: `Ctrl+?` and `F1`.
pub const ACCELS: [&str; 2] = ["<Primary>question", "F1"];

/// One row of the dialog and of the parity contract.
pub struct Shortcut {
    /// Section title in the dialog.
    pub section: &'static str,
    /// Plain-English name of the action.
    pub title: &'static str,
    /// Key combinations that run it.
    pub accels: &'static [&'static str],
    /// The action registered with `set_accels_for_action`, or `None` when the
    /// keys belong to a widget shortcut controller instead.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the parity test"))]
    pub action: Option<&'static str>,
}

/// Every shortcut the app answers to. Adding an action accelerator without a
/// row here breaks the parity test on purpose.
pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        section: "Application",
        title: "Quit",
        accels: &["<Primary>q"],
        action: Some("app.quit"),
    },
    Shortcut {
        section: "Application",
        title: "Close window",
        accels: &["<Primary>w"],
        action: Some("window.close"),
    },
    Shortcut {
        section: "Navigation",
        title: "Command bar",
        accels: &["<Primary>k"],
        action: Some("win.command-bar"),
    },
    Shortcut {
        section: "Navigation",
        title: "Back to the maps",
        accels: &["Escape", "<Alt>Left"],
        action: None,
    },
    Shortcut {
        section: "Sessions",
        title: "Re-check the sort order",
        accels: &["F5"],
        action: None,
    },
    Shortcut {
        section: "Help",
        title: "Keyboard shortcuts",
        accels: &["<Primary>question", "F1"],
        action: Some(ACTION),
    },
];

/// The accelerator with one spelling of the primary modifier: GTK returns
/// `<Control>` for keys bound as `<Primary>`, and the table names the same
/// modifier `<Primary>`, so the parity test compares one form.
#[cfg_attr(not(test), expect(dead_code, reason = "read by the parity test"))]
pub fn canonical_accel(accel: &str) -> String {
    match accel.strip_prefix("<Control>") {
        Some(rest) => format!("<Primary>{rest}"),
        None => accel.to_string(),
    }
}

/// The action-bound accelerators in the table, as `(action, accelerator)`
/// pairs, ready to compare with the application's own registry.
#[cfg_attr(not(test), expect(dead_code, reason = "read by the parity test"))]
pub fn listed_accelerators() -> BTreeSet<(String, String)> {
    SHORTCUTS
        .iter()
        .filter(|s| s.action.is_some())
        .flat_map(|s| {
            let action = s.action.expect("filtered above");
            s.accels
                .iter()
                .map(|a| (action.to_string(), canonical_accel(a)))
        })
        .collect()
}

/// The dialog: one section per [`Shortcut::section`], one item per accelerator.
pub fn dialog() -> adw::ShortcutsDialog {
    let dialog = adw::ShortcutsDialog::new();
    let mut sections: Vec<(&'static str, adw::ShortcutsSection)> = Vec::new();
    for shortcut in SHORTCUTS {
        let index = match sections
            .iter()
            .position(|(title, _)| *title == shortcut.section)
        {
            Some(index) => index,
            None => {
                sections.push((
                    shortcut.section,
                    adw::ShortcutsSection::new(Some(shortcut.section)),
                ));
                sections.len() - 1
            }
        };
        for accel in shortcut.accels {
            sections[index]
                .1
                .add(adw::ShortcutsItem::new(shortcut.title, accel));
        }
    }
    for (_, section) in sections {
        dialog.add(section);
    }
    dialog
}

/// Installs the window action and its accelerators.
pub fn install(window: &adw::ApplicationWindow) {
    let open = gio::SimpleAction::new("shortcuts", None);
    let weak = window.downgrade();
    open.connect_activate(move |_, _| {
        if let Some(window) = weak.upgrade() {
            show(&window);
        }
    });
    gtk::prelude::ActionMapExt::add_action(window, &open);
    if let Some(app) = window.application() {
        app.set_accels_for_action(ACTION, &ACCELS);
    }
}

/// Shows the dialog over `window`, one at a time, and gives the focus back to
/// whoever opened it when it closes.
pub fn show(window: &adw::ApplicationWindow) {
    if window.visible_dialog().is_some() {
        return;
    }
    let opener: glib::WeakRef<gtk::Widget> = glib::WeakRef::new();
    opener.set(gtk::prelude::GtkWindowExt::focus(window).as_ref());
    let dialog = dialog();

    let close = dialog.downgrade();
    let escape = gtk::EventControllerKey::new();
    escape.set_propagation_phase(gtk::PropagationPhase::Capture);
    escape.connect_key_pressed(move |_, key, _, _| {
        if key != gtk::gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
        glib::Propagation::Stop
    });
    dialog.add_controller(escape);

    let window_ref = glib::WeakRef::new();
    window_ref.set(Some(window));
    let opener_ref = opener.clone();
    dialog.connect_closed(move |_| {
        let Some(window) = window_ref.upgrade() else {
            return;
        };
        if window.visible_dialog().is_some() {
            return;
        }
        let Some(widget) = opener_ref.upgrade() else {
            return;
        };
        if widget.is_mapped()
            && widget.is_visible()
            && widget.is_sensitive()
            && widget.is_focusable()
        {
            widget.grab_focus();
        }
    });

    dialog.present(Some(window));
}
