//! Command bar: `Ctrl+K` turns a typed command into one action on a live session.
//!
//! The bar reads session metadata only, through [`Hooks::sessions`]; pane text and
//! transcripts never reach it. Deterministic rules answer synchronously for an instant
//! preview. When a loopback endpoint is configured and the rules leave the command
//! unresolved, [`route`] runs on a blocking worker and a generation counter drops any
//! answer older than the last keystroke, so the GTK thread never waits on the model.
//!
//! Mutating actions run through the detail's own control ([`Hooks::mutate`]), the path a
//! list row already uses: the confirmation dialog, the transport checks and the focus
//! return stay in one place. `Open` selects the session and shows its detail; `Reclaim`
//! opens the Reclaim page.

use crate::actions_ui::RowOp;
use adw::prelude::*;
use agentcenter_core::slm::{
    Endpoint, RouteAction, RouteDecision, RouterSession, Source, route, route_by_rules,
};
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// Total budget of one model answer, the same as the pane-state job.
const MODEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Window action that opens and focuses the bar, on `Ctrl+K`.
pub const OPEN_ACTION: &str = "win.command-bar";

/// The window work the bar cannot do itself.
pub struct Hooks {
    /// Live session metadata for the router; never pane or transcript content.
    pub sessions: Rc<dyn Fn() -> Vec<RouterSession>>,
    /// The loopback endpoint, when one is configured for this run.
    pub endpoint: Rc<dyn Fn() -> Option<Endpoint>>,
    /// Select the session and show its detail.
    pub open: Rc<dyn Fn(u32)>,
    /// Switch the window to the Reclaim page.
    pub reclaim: Rc<dyn Fn()>,
    /// Run a mutating action through the detail's own control.
    pub mutate: Rc<dyn Fn(u32, Mutation)>,
    /// Cockpit row (or window) focus when the opener cannot take it back.
    pub fallback_focus: Rc<dyn Fn()>,
}

/// The mutating action a command bar route asks the window to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mutation {
    Handoff,
    HandoffNewSession,
    Compact,
}

impl Mutation {
    /// The list operation whose control opens the confirmation dialog.
    pub fn row_op(self) -> RowOp {
        match self {
            Mutation::Handoff => RowOp::Handoff,
            Mutation::HandoffNewSession => RowOp::Pickup,
            Mutation::Compact => RowOp::Compact,
        }
    }
}

/// The command bar's widgets and state. Built once, hidden and shown per command.
pub struct CommandBar {
    pub widget: gtk::Box,
    entry: gtk::Entry,
    action: gtk::Label,
    source: gtk::Label,
    status: gtk::Label,
    run: gtk::Button,
    decision: RefCell<Option<RouteDecision>>,
    generation: Cell<u64>,
    endpoint: RefCell<Option<Endpoint>>,
    opener: glib::WeakRef<gtk::Widget>,
    window: glib::WeakRef<adw::ApplicationWindow>,
    hooks: Hooks,
}

/// The action name of the proposed route, or the standing explanation.
fn action_text(decision: &RouteDecision) -> String {
    let label = match decision.action {
        RouteAction::None => return "No action".to_string(),
        RouteAction::Open => "Open",
        RouteAction::Handoff => "Handoff",
        RouteAction::HandoffNewSession => "Handoff + new session",
        RouteAction::Compact => "Compact",
        RouteAction::Reclaim => return "Reclaim idle sessions".to_string(),
    };
    match decision.target.as_deref() {
        Some(target) if !target.is_empty() => format!("{label} — {target}"),
        _ => label.to_string(),
    }
}

/// The chip that says where the proposal came from.
fn source_text(decision: &RouteDecision) -> &'static str {
    match decision.source {
        Source::Rules => "rules",
        Source::Model => "model",
    }
}

/// The status line: a model refusal names its reason, a rule refusal says so plainly.
fn status_text(decision: &RouteDecision, model_tried: bool) -> String {
    match &decision.refused {
        Some(reason) if model_tried => format!("model answer refused: {reason}"),
        Some(reason) => format!("Command refused: {reason}"),
        None if decision.action == RouteAction::None => {
            "No session action for this command.".to_string()
        }
        None => String::new(),
    }
}

/// Whether the Run button and Enter can dispatch this decision.
fn runnable(decision: &RouteDecision) -> bool {
    match decision.action {
        RouteAction::None => false,
        RouteAction::Reclaim => true,
        RouteAction::Open
        | RouteAction::Handoff
        | RouteAction::HandoffNewSession
        | RouteAction::Compact => decision.target_pid.is_some(),
    }
}

impl CommandBar {
    /// Builds the bar, inserts it nowhere and installs its window actions and
    /// accelerator on `window`. The caller appends [`CommandBar::widget`] to the
    /// window body.
    pub fn new(window: &adw::ApplicationWindow, hooks: Hooks) -> Rc<Self> {
        let entry = gtk::Entry::builder()
            .placeholder_text("Command: handoff the fullest session")
            .hexpand(true)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Command")]);
        let action = gtk::Label::new(None);
        action.set_xalign(0.0);
        action.set_hexpand(true);
        action.set_ellipsize(gtk::pango::EllipsizeMode::End);
        action.set_label("No action");
        let source = gtk::Label::new(None);
        source.add_css_class("ac-pill");
        source.set_visible(false);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        status.set_visible(false);
        let run = gtk::Button::with_label("Run");
        run.set_sensitive(false);
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.append(&action);
        head.append(&source);
        head.append(&run);
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 6);
        widget.add_css_class("command-bar");
        widget.set_margin_top(6);
        widget.set_margin_bottom(6);
        widget.set_margin_start(12);
        widget.set_margin_end(12);
        widget.append(&entry);
        widget.append(&head);
        widget.append(&status);
        widget.set_visible(false);

        let window_ref = glib::WeakRef::new();
        window_ref.set(Some(window));
        let endpoint = (hooks.endpoint)();
        let bar = Rc::new(Self {
            widget,
            entry,
            action,
            source,
            status,
            run,
            decision: RefCell::default(),
            generation: Cell::new(0),
            endpoint: RefCell::new(endpoint),
            opener: glib::WeakRef::new(),
            window: window_ref,
            hooks,
        });

        let weak = Rc::downgrade(&bar);
        bar.entry.connect_changed(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.evaluate();
            }
        });
        let weak = Rc::downgrade(&bar);
        bar.entry.connect_activate(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.run();
            }
        });
        let weak = Rc::downgrade(&bar);
        bar.run.connect_clicked(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.run();
            }
        });

        let escape = gtk::EventControllerKey::new();
        escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&bar);
        escape.connect_key_pressed(move |_, key, _, _| {
            let Some(bar) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if bar
                .window
                .upgrade()
                .is_some_and(|window| window.visible_dialog().is_some())
            {
                return glib::Propagation::Proceed;
            }
            if key == gtk::gdk::Key::Escape && bar.widget.is_visible() {
                bar.close(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(escape);

        let open = gio::SimpleAction::new("command-bar", None);
        let weak = Rc::downgrade(&bar);
        open.connect_activate(move |_, _| {
            if let Some(bar) = weak.upgrade() {
                bar.open();
            }
        });
        gtk::prelude::ActionMapExt::add_action(window, &open);

        if let Some(app) = window.application() {
            app.set_accels_for_action(OPEN_ACTION, &["<Primary>k"]);
        }
        bar
    }

    /// Shows the bar with an empty entry and remembers who had the focus.
    pub fn open(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.visible_dialog().is_some() {
            return;
        }
        if self.widget.is_visible() {
            self.entry.grab_focus();
            return;
        }
        self.opener
            .set(gtk::prelude::GtkWindowExt::focus(&window).as_ref());
        self.entry.set_text("");
        self.decision.replace(None);
        self.action.set_label("No action");
        self.source.set_visible(false);
        self.status.set_visible(false);
        self.run.set_sensitive(false);
        self.widget.set_visible(true);
        self.entry.grab_focus();
    }

    /// Whether the bar is on screen.
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.widget.is_visible()
    }

    /// Hides the bar and, when the user did not dispatch, returns the focus.
    fn close(&self, restore: bool) {
        if !self.widget.is_visible() {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        self.widget.set_visible(false);
        self.decision.replace(None);
        if restore {
            self.restore_focus();
        }
    }

    /// The opener keeps the focus it had; when it cannot take it, the cockpit
    /// row does. A dialog that opened meanwhile keeps its own focus.
    fn restore_focus(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.visible_dialog().is_some() {
            return;
        }
        if let Some(opener) = self.opener.upgrade()
            && opener.is_mapped()
            && opener.is_visible()
            && opener.is_sensitive()
            && opener.is_focusable()
            && opener.is_ancestor(&window)
        {
            opener.grab_focus();
            return;
        }
        (self.hooks.fallback_focus)();
    }

    /// Re-routes the typed command and shows what the Run button would do.
    fn evaluate(self: &Rc<Self>) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let command = self.entry.text().to_string();
        if command.trim().is_empty() {
            self.decision.replace(None);
            self.action.set_label("No action");
            self.source.set_visible(false);
            self.status.set_visible(false);
            self.run.set_sensitive(false);
            return;
        }
        let sessions = (self.hooks.sessions)();
        let rules = route_by_rules(&command, &sessions);
        let endpoint = self.endpoint.borrow().clone();
        let unresolved = rules.action == RouteAction::None && rules.refused.is_none();
        let (Some(endpoint), true) = (endpoint, unresolved) else {
            self.show(&rules, false);
            return;
        };
        self.show(&rules, false);
        self.status.set_text("Asking the local model…");
        self.status.set_visible(true);
        self.run.set_sensitive(false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let answer = gio::spawn_blocking(move || {
                route(Some(&endpoint), &command, &sessions, MODEL_TIMEOUT)
            })
            .await;
            let Some(bar) = weak.upgrade() else {
                return;
            };
            if bar.generation.get() != generation || !bar.widget.is_visible() {
                return;
            }
            match answer {
                Ok(decision) => bar.show(&decision, true),
                Err(_) => bar.show(&rules, true),
            }
        });
    }

    /// Draws one decision and arms or disarms Run.
    fn show(&self, decision: &RouteDecision, model_tried: bool) {
        self.decision.replace(Some(decision.clone()));
        self.action.set_label(&action_text(decision));
        self.source.set_label(source_text(decision));
        self.source
            .set_visible(decision.action != RouteAction::None || decision.refused.is_some());
        let note = status_text(decision, model_tried);
        self.status.set_text(&note);
        self.status.set_visible(!note.is_empty());
        self.run.set_sensitive(runnable(decision));
    }

    /// Dispatches the proposed route, or does nothing when it cannot run.
    fn run(self: &Rc<Self>) {
        let Some(decision) = self.decision.borrow().clone() else {
            return;
        };
        if !runnable(&decision) {
            return;
        }
        if decision.action == RouteAction::Reclaim {
            self.close(false);
            (self.hooks.reclaim)();
            return;
        }
        let Some(pid) = decision.target_pid else {
            return;
        };
        let mutation = match decision.action {
            RouteAction::Handoff => Mutation::Handoff,
            RouteAction::HandoffNewSession => Mutation::HandoffNewSession,
            RouteAction::Compact => Mutation::Compact,
            RouteAction::Open => {
                self.close(false);
                (self.hooks.open)(pid);
                return;
            }
            RouteAction::Reclaim | RouteAction::None => return,
        };
        self.close(false);
        (self.hooks.mutate)(pid, mutation);
    }

    /// Points the bar at a loopback stub (tests) or removes the model.
    #[cfg(test)]
    pub fn set_endpoint(&self, endpoint: Option<Endpoint>) {
        *self.endpoint.borrow_mut() = endpoint;
    }

    /// Types a command as the user would, which re-routes it.
    #[cfg(test)]
    pub fn set_command(&self, command: &str) {
        self.entry.set_text(command);
    }

    #[cfg(test)]
    pub fn entry(&self) -> &gtk::Entry {
        &self.entry
    }

    #[cfg(test)]
    pub fn action_text(&self) -> String {
        self.action.label().to_string()
    }

    #[cfg(test)]
    pub fn source_text(&self) -> String {
        self.source.label().to_string()
    }

    #[cfg(test)]
    pub fn status_text(&self) -> String {
        self.status.label().to_string()
    }

    #[cfg(test)]
    pub fn run_sensitive(&self) -> bool {
        self.run.is_sensitive()
    }

    #[cfg(test)]
    pub fn click_run(&self) {
        self.run.emit_clicked();
    }
}
