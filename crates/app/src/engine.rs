//! Engine B: System-WebView über `wry` (WebView2 unter Windows, WKWebView unter macOS).
//!
//! Jede WebView wird als Kindfenster in das Lenny-Fenster eingebettet; egui zeichnet nur
//! die Leiste darüber. Normalerweise gibt es genau eine; live geparkte Seiten (Audio,
//! WebSocket, ungespeicherte Eingaben) behalten ihre eigene, unsichtbare WebView.
//! Ereignisse laufen mit der Kennung der WebView über einen Kanal zurück in die App.

use std::cell::{OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{Context as _, Result};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use lenny_core::compiler::{self, Compiler};
use lenny_core::cookies::Cookie;
use lenny_core::router::{EngineKind, HEALTH_JS};
use lenny_core::snapshot::{PageState, SNAPSHOT_JS};

use crate::keys::Action;

pub use lenny_core::compiler::ViewId;

/// Ereignisse, die eine WebView an die Shell meldet.
#[derive(Debug)]
pub enum EngineEvent {
    LoadStarted(String),
    LoadFinished(String),
    Title(String),
    /// Seite wollte ein neues Fenster öffnen. Lenny hat keine Tabs: wir laden die URL selbst.
    OpenUrl(String),
    /// Tastenkürzel, das innerhalb der Seite gedrückt wurde.
    Shortcut(Action),
    /// Ergebnis von [`WebEngine::capture`].
    Captured(Box<Capture>),
    /// Gesundheitswerte für den Router (JSON aus `health.js`).
    Health(String),
    /// Ergebnis von [`WebEngine::read_cookies`]: alle Cookies des Profils.
    Cookies(Vec<Cookie>),
}

pub type Events = Sender<(ViewId, EngineEvent)>;

/// Zustand einer Seite zum Parken: Bilder (WebP) und Seitenzustand.
#[derive(Debug, Default)]
pub struct Capture {
    pub url: String,
    pub state: Option<PageState>,
    /// Viewport in Gerätepixeln.
    pub full: Option<Vec<u8>>,
    /// Vorschaubild für den Stapel.
    pub thumb: Option<Vec<u8>>,
    pub playing_audio: bool,
    pub took: Duration,
}

/// Fängt Lenny-Tastenkürzel ab, solange die Seite den Fokus hat, und meldet sie per IPC.
const SHORTCUT_SCRIPT: &str = r#"
(() => {
  window.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    const key = (e.key || '').toLowerCase();
    let a = null;
    if (mod && e.shiftKey && key === 'd') a = 'debug';
    else if (mod && !e.shiftKey && !e.altKey) {
      a = ({ l: 'omnibox', k: 'stack', e: 'engine', j: 'summarize', ',': 'settings' })[key] || null;
    } else if (!mod && !e.altKey && e.key === 'F6') a = 'omnibox';
    if (a) {
      e.preventDefault();
      e.stopImmediatePropagation();
      window.ipc.postMessage('key:' + a);
    }
  }, true);
})();
"#;

/// Fenster-Handle des Lenny-Fensters, damit später weitere WebViews angelegt werden können.
#[derive(Clone, Copy)]
pub struct Parent(RawWindowHandle);

impl Parent {
    pub fn of(w: &impl HasWindowHandle) -> Result<Self, HandleError> {
        Ok(Self(w.window_handle()?.as_raw()))
    }
}

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: Das Hauptfenster lebt so lange wie die App und damit wie jede WebView.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

/// Gemeinsames für alle WebViews.
pub struct Shared {
    pub events: Events,
    pub repaint: egui::Context,
    pub compiler: Rc<RefCell<Compiler>>,
}

pub struct WebEngine {
    pub id: ViewId,
    /// Engine A ist (bis Servo gebaut werden kann) eine WebView2 mit eigenem, isoliertem
    /// Profil – damit lassen sich Router und Cookie-Sync schon jetzt echt testen.
    pub kind: EngineKind,
    view: Rc<WebView>,
    events: Events,
    repaint: egui::Context,
}

impl WebEngine {
    /// Neue WebView. `url = None` zeigt die leere Startseite.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: ViewId,
        kind: EngineKind,
        parent: &impl HasWindowHandle,
        context: &mut WebContext,
        url: Option<&str>,
        visible: bool,
        shared: &Shared,
    ) -> Result<Self> {
        let send = {
            let (tx, ctx) = (shared.events.clone(), shared.repaint.clone());
            move |ev: EngineEvent| {
                // Die App ist evtl. schon beendet – dann ist der Kanal zu, das ist ok.
                let _ = tx.send((id, ev));
                ctx.request_repaint();
            }
        };

        let s = send.clone();
        let on_load = move |ev: PageLoadEvent, url: String| {
            s(match ev {
                PageLoadEvent::Started => EngineEvent::LoadStarted(url),
                PageLoadEvent::Finished => EngineEvent::LoadFinished(url),
            });
        };
        let s = send.clone();
        let on_title = move |title: String| s(EngineEvent::Title(title));
        let s = send.clone();
        let on_new_window = move |url: String, _features| {
            s(EngineEvent::OpenUrl(url));
            NewWindowResponse::Deny
        };

        // Die WebView existiert erst nach `build`; der IPC-Handler braucht sie aber, um CSS
        // zurückzuschicken. Deshalb ein schwacher Verweis, der danach gesetzt wird.
        let view_slot: Rc<OnceCell<Weak<WebView>>> = Rc::new(OnceCell::new());

        let (comp, slot, ctx) = (shared.compiler.clone(), view_slot.clone(), shared.repaint.clone());
        let on_ipc = move |req: wry::http::Request<String>| {
            // Jede Seite kann IPC senden – nur bekannte Nachrichten annehmen, Eingaben begrenzen.
            let body = req.body();
            if let Some(action) = body.strip_prefix("key:").and_then(Action::from_ipc) {
                send(EngineEvent::Shortcut(action));
                return;
            }
            if let Some(json) = body.strip_prefix("health:") {
                if json.len() < 4096 {
                    send(EngineEvent::Health(json.to_owned()));
                }
                return;
            }
            let Ok(mut c) = comp.try_borrow_mut() else { return };
            let css = if let Some(url) = body.strip_prefix("cosmetic-url:") {
                c.cosmetic_css_for(id, url)
            } else if let Some(json) = body.strip_prefix("cosmetic-classes:") {
                compiler::parse_class_message(json).and_then(|(cl, ids)| c.cosmetic_generic_css(id, &cl, &ids))
            } else if let Some(what) = body.strip_prefix("consent:") {
                if what.len() < 64 {
                    c.record_consent(id, what);
                    ctx.request_repaint();
                }
                None
            } else {
                None
            };
            drop(c);
            if let Some(css) = css
                && let Some(view) = slot.get().and_then(Weak::upgrade)
            {
                let _ = view.evaluate_script(&compiler::inject_css_script(&css));
            }
        };

        let builder = WebViewBuilder::new_with_web_context(context)
            .with_bounds(Rect {
                position: LogicalPosition::new(0, 0).into(),
                size: LogicalSize::new(0, 0).into(),
            })
            .with_visible(visible)
            .with_initialization_script_for_main_only(SHORTCUT_SCRIPT, true)
            .with_initialization_script_for_main_only(compiler::COSMETIC_JS, true)
            .with_initialization_script_for_main_only(SNAPSHOT_JS, true)
            .with_initialization_script_for_main_only(HEALTH_JS, true)
            .with_on_page_load_handler(on_load)
            .with_document_title_changed_handler(on_title)
            .with_new_window_req_handler(on_new_window)
            .with_ipc_handler(on_ipc)
            .with_devtools(cfg!(debug_assertions))
            .with_hotkeys_zoom(true)
            .with_clipboard(true)
            // Leere Startseite: Fokus bleibt in der Omnibox, damit man sofort tippen kann.
            .with_focused(url.is_some() && visible);

        let builder = match url {
            Some(url) => builder.with_url(url),
            None => builder.with_html(BLANK_PAGE),
        };

        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            // Browser-Kürzel wie Strg+J (Downloads) oder Strg+P bleiben aktiv, Lenny-eigene
            // Kürzel werden per Skript vorher abgefangen.
            builder.with_browser_accelerator_keys(true)
        };

        let view = Rc::new(
            builder
                .build_as_child(parent)
                .context("System-WebView (Engine B) konnte nicht erstellt werden")?,
        );
        let _ = view_slot.set(Rc::downgrade(&view));

        #[cfg(windows)]
        if let Err(e) = crate::compiler_win::install(&view, id, shared.compiler.clone()) {
            log::error!("Seiten-Compiler konnte nicht installiert werden: {e}");
        }

        Ok(Self { id, kind, view, events: shared.events.clone(), repaint: shared.repaint.clone() })
    }

    /// Liest alle Cookies dieser Engine; Ergebnis kommt als [`EngineEvent::Cookies`].
    pub fn read_cookies(&self) {
        let (tx, ctx, id) = (self.events.clone(), self.repaint.clone(), self.id);
        let done = Box::new(move |cookies: Vec<Cookie>| {
            let _ = tx.send((id, EngineEvent::Cookies(cookies)));
            ctx.request_repaint();
        });
        #[cfg(windows)]
        crate::cookies_win::read_all(&self.view, done);
        #[cfg(not(windows))]
        done(Vec::new());
    }

    /// Setzt Cookies (und löscht `removed`); gibt zurück, wie viele gesetzt wurden.
    pub fn write_cookies(&self, cookies: &[Cookie], removed: &[Cookie]) -> usize {
        #[cfg(windows)]
        return crate::cookies_win::write(&self.view, cookies, removed);
        #[cfg(not(windows))]
        {
            let _ = (cookies, removed);
            0
        }
    }

    pub fn navigate(&self, url: &str) {
        if let Err(e) = self.view.load_url(url) {
            log::warn!("load_url({url}) fehlgeschlagen: {e}");
        }
    }

    pub fn eval(&self, js: &str) {
        if let Err(e) = self.view.evaluate_script(js) {
            log::warn!("evaluate_script: {e}");
        }
    }

    /// Nimmt Screenshot und Seitenzustand auf; das Ergebnis kommt als
    /// [`EngineEvent::Captured`] zurück.
    pub fn capture(&self, with_images: bool) {
        let (tx, ctx, id) = (self.events.clone(), self.repaint.clone(), self.id);
        let done = Box::new(move |cap: Capture| {
            let _ = tx.send((id, EngineEvent::Captured(Box::new(cap))));
            ctx.request_repaint();
        });
        #[cfg(windows)]
        crate::snapshot_win::capture(&self.view, with_images, done);
        #[cfg(not(windows))]
        {
            let _ = with_images;
            done(Capture { url: self.view.url().unwrap_or_default(), ..Capture::default() });
        }
    }

    /// Setzt Position und Größe in logischen Pixeln (relativ zum Fenster-Inhalt).
    pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
        let r = Rect {
            position: LogicalPosition::new(x as f64, y as f64).into(),
            size: LogicalSize::new(w.max(0.0) as f64, h.max(0.0) as f64).into(),
        };
        if let Err(e) = self.view.set_bounds(r) {
            log::warn!("set_bounds fehlgeschlagen: {e}");
        }
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.view.set_visible(visible);
    }

    pub fn focus(&self) {
        let _ = self.view.focus();
    }

    /// Gibt den Tastaturfokus an das Lenny-Fenster (egui) zurück.
    pub fn focus_shell(&self) {
        let _ = self.view.focus_parent();
    }

    pub fn back(&self) {
        let _ = self.view.evaluate_script("history.back()");
    }

    pub fn forward(&self) {
        let _ = self.view.evaluate_script("history.forward()");
    }

    pub fn reload(&self) {
        let _ = self.view.reload();
    }

    pub fn clear_browsing_data(&self) -> Result<()> {
        self.view
            .clear_all_browsing_data()
            .context("Browserdaten löschen")
    }
}

/// Leere Startseite – lädt sofort, passt zum dunklen Lenny-Design.
const BLANK_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Lenny</title>\
<style>html{background:#1b1b1b;color-scheme:dark}</style>";
