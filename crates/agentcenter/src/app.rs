//! AdwApplication: sobe o sampler, monta a janela e liga o feed ao laco do GTK.

use crate::feed;
use crate::measure::Probe;
use crate::prefs::Prefs;
use crate::window::Window;
use adw::prelude::*;
use agentcenter_core::{ProcRoot, Registry, Sampler, SamplerConfig};
use futures_util::StreamExt;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// Id da aplicacao (D-Bus, .desktop, metainfo, icone).
pub const APP_ID: &str = "io.github.eduardopin.AgentCenter";

/// Com `1`, nao procura instancia ja aberta (medicao, captura, testes manuais).
const NON_UNIQUE_ENV: &str = "AGENTCENTER_NON_UNIQUE";

/// `AGENTCENTER_TEXT_SCALE=<fator>`: fixa a escala de texto do processo (1.0 =
/// 96 dpi) sem tocar no GSettings do usuario. Usado pelas capturas.
pub(crate) const TEXT_SCALE_ENV: &str = "AGENTCENTER_TEXT_SCALE";

/// Folhas da GUI num provedor so, tokens primeiro (as outras leem as
/// variaveis). Direcao em docs/DESIGN.md; contraste em scripts/contrast.py.
pub(crate) const STYLESHEET: &str = concat!(
    include_str!("../resources/tokens.css"),
    include_str!("../resources/sessions.css"),
    include_str!("../resources/memory_map.css"),
    include_str!("../resources/token_map.css"),
    include_str!("../resources/map_page.css"),
    include_str!("../resources/timeline.css"),
    include_str!("../resources/reclaim.css"),
    include_str!("../resources/detail.css"),
    include_str!("../resources/training.css"),
);

/// Carrega as folhas acima das do libadwaita. Desde o GTK 4.20 cada provedor
/// tem o proprio `prefers-color-scheme`, e o libadwaita so liga o dele: aqui o
/// nosso segue o AdwStyleManager (tema do sistema, ou ADW_DEBUG_COLOR_SCHEME
/// na captura), e tokens.css troca a camada semantica no `@media`.
fn load_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.connect_parsing_error(|_, section, error| {
        eprintln!("agentcenter: css {}: {error}", section.to_str());
    });
    let style = adw::StyleManager::default();
    follow_style(&provider, &style);
    let p = provider.clone();
    style.connect_dark_notify(move |s| follow_style(&p, s));
    let p = provider.clone();
    style.connect_high_contrast_notify(move |s| follow_style(&p, s));
    provider.load_from_string(STYLESHEET);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn follow_style(provider: &gtk::CssProvider, style: &adw::StyleManager) {
    provider.set_prefers_color_scheme(if style.is_dark() {
        gtk::InterfaceColorScheme::Dark
    } else {
        gtk::InterfaceColorScheme::Light
    });
    provider.set_prefers_contrast(if style.is_high_contrast() {
        gtk::InterfaceContrast::More
    } else {
        gtk::InterfaceContrast::NoPreference
    });
}

/// The `gtk-xft-dpi` value (1/1024 dpi) for a text scale factor, or `None` when
/// the value is not a number between 0.5 and 4.
pub(crate) fn text_scale_dpi(value: &str) -> Option<i32> {
    let scale: f64 = value.trim().parse().ok()?;
    (0.5..=4.0)
        .contains(&scale)
        .then(|| (scale * 96.0 * 1024.0).round() as i32)
}

/// Applies [`TEXT_SCALE_ENV`] to this process's GTK settings.
fn apply_text_scale() {
    let Some(raw) = std::env::var(TEXT_SCALE_ENV).ok().filter(|v| !v.is_empty()) else {
        return;
    };
    let Some(dpi) = text_scale_dpi(&raw) else {
        eprintln!("agentcenter: {TEXT_SCALE_ENV}={raw:?} ignored: want a number from 0.5 to 4");
        return;
    };
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_xft_dpi(dpi);
    }
}

type OnceCallback = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

fn attach_after_paint(window: &adw::ApplicationWindow, callback: OnceCallback) {
    if callback.borrow().is_none() {
        return;
    }
    let Some(clock) = window.frame_clock() else {
        if let Some(cb) = callback.borrow_mut().take() {
            glib::idle_add_local_once(cb);
        }
        return;
    };
    let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
    let handler_cb = Rc::clone(&handler);
    let id = clock.connect_after_paint(move |clock| {
        if let Some(id) = handler_cb.borrow_mut().take() {
            clock.disconnect(id);
        }
        if let Some(cb) = callback.borrow_mut().take() {
            glib::idle_add_local_once(cb);
        }
    });
    *handler.borrow_mut() = Some(id);
}

/// Runs `f` once on the main loop right after `window` finishes painting its
/// first frame, disconnecting the frame-clock handler immediately.
pub(crate) fn after_first_paint(window: &adw::ApplicationWindow, f: impl FnOnce() + 'static) {
    let callback: OnceCallback = Rc::new(RefCell::new(Some(Box::new(f))));
    if window.is_realized() {
        attach_after_paint(window, callback);
    } else {
        window.connect_realize(move |w| attach_after_paint(w, Rc::clone(&callback)));
    }
}

/// Accelerators every window answers to. Shared with the shortcuts parity test,
/// which reads them back from the application's own registry.
pub(crate) fn install_accels(app: &gtk::Application) {
    app.set_accels_for_action("app.quit", &["<Control>q"]);
    app.set_accels_for_action("window.close", &["<Control>w"]);
}

pub fn run(main_start: Instant) -> glib::ExitCode {
    let prefs = Prefs::load();
    let fixture = match feed::Fixture::from_env() {
        Some(Ok(fixture)) => Some(fixture),
        Some(Err(e)) => {
            eprintln!("agentcenter: {}: {e}", feed::SNAPSHOT_ENV);
            return glib::ExitCode::from(2);
        }
        None => None,
    };
    let live = fixture.is_none();
    let fixture = RefCell::new(fixture);

    let probe = Probe::from_env(main_start);
    let mut flags = gio::ApplicationFlags::empty();
    if probe.active() || std::env::var_os(NON_UNIQUE_ENV).is_some_and(|v| v == "1") {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();

    let quit = gio::ActionEntry::builder("quit")
        .activate(|app: &adw::Application, _, _| app.quit())
        .build();
    app.add_action_entries([quit]);
    install_accels(app.upcast_ref());

    // A capture forces its scheme by ADW_DEBUG_COLOR_SCHEME: keep it, save nothing.
    let capturing = std::env::var_os("ADW_DEBUG_COLOR_SCHEME").is_some()
        || std::env::var_os("AGENTCENTER_SCREENSHOT").is_some();
    let p = prefs.clone();
    app.connect_startup(move |app| {
        apply_text_scale();
        load_css();
        crate::menu::install(app, &p, capturing);
    });

    let activated = Cell::new(false);
    app.connect_activate(move |app| {
        if let Some(w) = app
            .active_window()
            .or_else(|| app.windows().into_iter().next())
        {
            w.present();
            return;
        }
        if activated.replace(true) {
            return;
        }
        let selection = live.then(|| Arc::new(feed::Selection::default()));
        if let Some(s) = &selection {
            let s = Arc::clone(s);
            prefs.connect_interval(move |d| s.request_interval(d));
        }
        let selection_for_win = selection.clone();
        let win = Rc::new(Window::new(app, live, &prefs, move |pid| {
            if let Some(s) = &selection_for_win {
                s.request(pid);
            }
        }));
        let probe = probe.clone();
        probe.attach(&win.window, app);
        let pending_fixture = fixture.take();
        let interval = prefs.interval();
        let probe_for_feed = probe.clone();
        let window_handle = win.window.clone();
        after_first_paint(&window_handle, move || {
            if win.window.application().is_none() {
                return;
            }
            let (latest, mut wake) = match pending_fixture {
                Some(f) => feed::spawn(f, feed::Fixture::next),
                None => {
                    let config = SamplerConfig {
                        interval,
                        ..SamplerConfig::default()
                    };
                    let handle = Sampler::with_config(Registry::from_env(), config)
                        .spawn(ProcRoot::default(), true);
                    let live_feed = feed::Live::with_selection(
                        handle,
                        selection.expect("live mode allocates selection"),
                    );
                    feed::spawn(live_feed, feed::Live::next)
                }
            };
            glib::spawn_future_local(async move {
                while wake.next().await.is_some() {
                    if let Some(frame) = latest.take() {
                        win.apply(frame);
                        probe_for_feed.data_applied();
                    }
                }
            });
        });
        window_handle.present();
    });
    app.run()
}

#[cfg(test)]
mod tests {
    use super::text_scale_dpi;

    #[test]
    fn text_scale_maps_to_xft_dpi_in_1024ths() {
        assert_eq!(text_scale_dpi("1.0"), Some(96 * 1024));
        assert_eq!(text_scale_dpi(" 1.5 "), Some(144 * 1024));
        assert_eq!(text_scale_dpi("2.0"), Some(192 * 1024));
    }

    #[test]
    fn text_scale_rejects_junk_and_out_of_range() {
        for bad in ["", "abc", "0", "0.4", "4.1", "-1", "NaN", "inf"] {
            assert_eq!(text_scale_dpi(bad), None, "{bad:?}");
        }
    }
}
