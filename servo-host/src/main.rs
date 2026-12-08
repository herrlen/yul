//! yul-servo: Servo als Engine A für Yul, in einem eigenen Prozess.
//!
//! Yul startet diesen Prozess einmal und spricht mit ihm über stdin/stdout, eine
//! JSON-Nachricht pro Zeile. Jede Yul-Ansicht ist hier ein randloses Kindfenster des
//! Yul-Fensters mit einer eigenen Servo-WebView; Eingaben (Maus, Tastatur) landen direkt
//! in diesem Kindfenster. Stürzt Servo ab, endet nur dieser Prozess – Yul merkt das am
//! geschlossenen stdout und schaltet auf Engine B um.
//!
//! Befehle (Yul → hier), Feld `t`:
//!   scripts {list}                 Init-Skripte für alle künftigen Seiten
//!   create {id, url?, visible}     neue Ansicht
//!   bounds {id, x, y, w, h}        Lage in physischen Pixeln relativ zum Yul-Fenster
//!   reparented {id}                (AppContainer) Yul hat das Fenster umgehängt; erst
//!                                  danach wird `bounds` angewandt
//!   files {token, paths}           (AppContainer) Yuls Antwort auf `pick_files`
//!   visible {id, v} | focus {id} | close {id}
//!   navigate {id, url} | back {id} | forward {id} | reload {id}
//!   eval {id, js, req?}            mit `req` kommt das Ergebnis zurück
//!   cookies {id, req, urls}        Cookies für diese URLs lesen
//!   set_cookies {id, req, cookies, removed}
//!   screenshot {id, req, thumb_w}  WebP (Base64), voll und verkleinert
//!   compiler {enabled, budget_kb, full_load, filters, built_at}
//!   pool {map: {url: id}}           vorgeladene Seiten – Sprünge dorthin meldet `use_prerender`
//!                                  Seiten-Compiler einstellen; neue `built_at` = Engine-Cache
//!                                  aus dem Ordner `filters` (neu) laden
//!   clear_data | quit
//! Ereignisse (hier → Yul): ready, load_started, load_finished, title, open_url, ipc,
//!   eval, cookies, cookies_set, screenshot, crashed, closed, media {id, playing},
//!   use_prerender {id, url}, reparent {id, hwnd}, pick_files {token, filters, multi, dir},
//!   filter_stats {id, page, session}  Zahlen der Seite, Zuwachs der Sitzungssummen
//!
//! Der Netzwerkfilter läuft hier im Prozess (gleicher Code wie in Yul, Crate
//! `yul-compiler`): jede Anfrage einer Ansicht geht durch `load_web_resource`, ohne
//! Umweg über Yul. Kosmetik und Consent laufen als Seiten-Skripte über IPC in Yul.
//!
//! macOS: keine Kindfenster (gibt es prozessübergreifend nicht). Jede Ansicht zeichnet in
//! eine Core-Animation-Ebene, die Yul anzeigt (`created {id, ctx}`, siehe `mac.rs`).
//! Eingaben kommen von Yul: `mouse {id, kind, button, x, y}`, `wheel {id, dx, dy, mode, x, y}`,
//! `key {id, down, key, code, repeat, shift, ctrl, alt, meta, caps}`, `blur {id}`; `bounds`
//! hat zusätzlich `scale`. Dialoge und Menüs zeigt Yul an: Ereignis `control {id, token,
//! kind, …}`, Antwort `answer {token, ok | text | index | paths}`. Mauszeiger: `cursor`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Aus servoshell übernommen (MPL-2.0), dort nicht öffentlich.
#[cfg(windows)]
#[allow(dead_code)]
mod keyutils;

// Dialoge, Auswahllisten, Dateiauswahl, Kontextmenü (Windows: native UI, Mac: über Yul).
mod controls;
// Niedrige Integritätsstufe für den ganzen Prozess.
#[cfg(windows)]
mod sandbox;
// Zeichnen in eine Core-Animation-Ebene für Yul.
#[cfg(target_os = "macos")]
mod mac;
// Deutsche Fehlerseiten statt Servos eingebauter.
mod resources;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;

use base64::Engine as _;
use content_security_policy::Destination;
use euclid::{Point2D, Scale};
use yul_compiler::{Compiler, FilterEngine, ListStore, ListsInfo, ResourceType, SessionStats, ViewId};
#[cfg(windows)]
use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use serde_json::{Value, json};
use servo::{
    AllowOrDenyRequest, ConsoleLogLevel, CookieSource, CreateNewWebViewRequest, Cursor, DevicePoint,
    EmbedderControl, EmbedderControlId, EventLoopWaker, MediaSessionEvent, MediaSessionPlaybackState,
    NavigationRequest,
    InputEvent, JSValue, LoadStatus, MouseButton as ServoMouseButton, MouseButtonAction,
    MouseButtonEvent, MouseLeftViewportEvent, MouseMoveEvent, Opts, Preferences, RenderingContext,
    Servo, ServoBuilder, StorageType, UserContentManager, UserScript, WebResourceLoad,
    WebResourceResponse, WebView, WebViewBuilder, WebViewDelegate, WheelDelta, WheelEvent,
    WheelMode,
};
#[cfg(windows)]
use servo::WindowRenderingContext;
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
#[cfg(windows)]
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
#[cfg(windows)]
use winit::keyboard::ModifiersState;
#[cfg(windows)]
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
#[cfg(windows)]
use winit::window::CursorIcon;
use winit::window::{Window, WindowId};

/// Vorgeladene Seiten: URL ohne Fragment → Ansicht.
type Pool = Rc<RefCell<HashMap<String, u64>>>;

/// Präfix, mit dem `window.ipc.postMessage` über die Konsole hier ankommt.
const IPC_PREFIX: &str = "\u{1}yul-ipc\u{1}";

/// Stellt `window.ipc.postMessage` bereit wie in WebView2/wry – so laufen Yuls
/// Seiten-Skripte (Kürzel, Cosmetic-Filter, Health) unverändert auch in Servo.
const IPC_POLYFILL: &str = r#"
(() => {
  if (window.ipc) return;
  const log = console.debug.bind(console);
  Object.defineProperty(window, 'ipc', {
    value: Object.freeze({ postMessage: (m) => log('\u0001yul-ipc\u0001' + String(m)) }),
  });
})();
"#;

/// Yul-Tastenkürzel (Name wie in Yuls `Action::from_ipc`): Strg+Shift+D, Strg+L/K/E/J/,/T, F6.
/// (Auf dem Mac erkennt Yul die Kürzel selbst, bevor es Tasten weiterreicht.)
#[cfg(windows)]
fn yul_shortcut(event: &winit::event::KeyEvent, m: ModifiersState) -> Option<&'static str> {
    use winit::keyboard::{Key, NamedKey};
    if m.alt_key() {
        return None;
    }
    match &event.logical_key {
        Key::Named(NamedKey::F6) if !m.control_key() && !m.shift_key() => Some("omnibox"),
        Key::Character(c) if m.control_key() => match (c.to_lowercase().as_str(), m.shift_key()) {
            ("d", true) => Some("debug"),
            ("l", false) => Some("omnibox"),
            ("k", false) => Some("stack"),
            ("e", false) => Some("engine"),
            ("j", false) => Some("summarize"),
            (",", false) => Some("settings"),
            ("t", false) => Some("newpage"),
            _ => None,
        },
        _ => None,
    }
}

/// Zeilen pro Mausrad-Raste wie in servoshell.
const LINE_HEIGHT: f32 = 76.0;
const LINE_WIDTH: f32 = 76.0;

static OUT: Mutex<()> = Mutex::new(());

/// Servo legt IndexedDB & Co. seit Dezember 2026 unter `client-storage-v1` statt
/// `clientstorage\default_v1` ab (gleiches Format). Alte Profile ziehen einmal um, damit
/// Website-Daten aus Engine A ein Update überleben.
fn migrate_client_storage(profile: &std::path::Path) {
    let old = profile.join("clientstorage").join("default_v1");
    let new = profile.join("client-storage-v1");
    if !old.is_dir() || new.exists() {
        return;
    }
    if let Err(e) = std::fs::rename(&old, &new) {
        emit(json!({"t": "error", "msg": format!("Website-Daten umziehen: {e}")}));
        return;
    }
    // Leeren Rest (ggf. mit „temporary“) entfernen; Fehler sind hier egal.
    let _ = std::fs::remove_dir_all(profile.join("clientstorage"));
}

/// Schreibt ein Ereignis für Yul (eine JSON-Zeile).
fn emit(v: Value) {
    let _g = OUT.lock();
    let mut out = std::io::stdout().lock();
    // Yul weg = stdout zu; dann beenden wir uns beim nächsten stdin-EOF ohnehin.
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

enum UserEvent {
    Wake,
    Command(Value),
    StdinClosed,
    /// Filter-Engine aus Yuls Cache, im Hintergrund geladen.
    Filters(Box<FilterEngine>, ListsInfo),
    /// Antwort eines Dialogs (siehe `controls`).
    #[cfg_attr(not(windows), allow(dead_code))]
    Control(u64, controls::Answer),
    /// macOS: Servo hat ein neues Bild für diese Ansicht (es gibt kein Fenster, das
    /// `RedrawRequested` schicken könnte).
    #[cfg(target_os = "macos")]
    Redraw(u64),
}

/// Servo meldet keine Antwortgrößen; geladene Drittanbieter-Skripte zählen deshalb mit
/// diesem Schätzwert ins Budget (WebView2: echte Content-Length).
const SCRIPT_ESTIMATE: u64 = 30_000;

/// Yuls Seiten-Compiler für alle Ansichten dieses Prozesses.
struct Filter {
    comp: RefCell<Compiler>,
    /// So weit sind die Sitzungssummen schon an Yul gemeldet.
    reported: RefCell<SessionStats>,
    /// `built_at` der geladenen (oder gerade ladenden) Engine.
    built_at: Cell<u64>,
}

impl Filter {
    fn new() -> Self {
        Self { comp: RefCell::new(Compiler::default()), reported: RefCell::default(), built_at: Cell::new(0) }
    }

    /// Entscheidet über eine Anfrage der Ansicht `id`; blockiert = Netzwerkfehler für die Seite.
    fn check(&self, id: u64, load: WebResourceLoad) {
        let view = id as ViewId;
        let req = load.request();
        let url = req.url.as_str().to_owned();
        let main = req.is_for_main_frame && req.destination == Destination::Document;
        let kind = resource_type(req.destination, main);
        let verdict = {
            let Ok(mut c) = self.comp.try_borrow_mut() else { return };
            if main {
                c.begin_page(view, &url);
            }
            let v = c.check_request(view, &url, kind);
            if !v.is_block() && kind == ResourceType::Script {
                c.on_response(view, &url, Some(SCRIPT_ESTIMATE));
            }
            v
        };
        if verdict.is_block() {
            let resp = WebResourceResponse::new(req.url.as_url().clone())
                .status_code(http::StatusCode::FORBIDDEN)
                .status_message(b"Blocked by Yul".to_vec());
            load.intercept(resp).cancel();
        }
        if main || verdict.is_block() {
            self.report(id);
        }
    }

    /// Schickt Yul die Zahlen der Seite in `id` (für Leiste und Debug-Panel).
    fn report(&self, id: u64) {
        let Ok(c) = self.comp.try_borrow() else { return };
        let Some(page) = c.page_of(id as ViewId) else { return };
        let delta = c.session.since(&self.reported.borrow());
        self.reported.replace(c.session.clone());
        emit(json!({"t": "filter_stats", "id": id, "page": page, "session": delta}));
    }
}

fn resource_type(d: Destination, main: bool) -> ResourceType {
    match d {
        Destination::Document if main => ResourceType::Document,
        Destination::Document | Destination::IFrame | Destination::Frame => ResourceType::Subdocument,
        Destination::Style | Destination::Xslt => ResourceType::Stylesheet,
        Destination::Image => ResourceType::Image,
        Destination::Audio | Destination::Video | Destination::Track => ResourceType::Media,
        Destination::Font => ResourceType::Font,
        Destination::Script
        | Destination::Worker
        | Destination::SharedWorker
        | Destination::ServiceWorker
        | Destination::AudioWorklet
        | Destination::PaintWorklet => ResourceType::Script,
        Destination::None | Destination::Json | Destination::Text => ResourceType::Xhr,
        Destination::Report => ResourceType::Ping,
        _ => ResourceType::Other,
    }
}

#[derive(Clone)]
struct Waker(EventLoopProxy<UserEvent>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        let _ = self.0.send_event(UserEvent::Wake);
    }
}

/// Eine Yul-Ansicht: Kindfenster (Windows) bzw. Ebene (Mac) + Servo-WebView.
struct View {
    id: u64,
    #[cfg(windows)]
    window: Rc<Window>,
    #[cfg(target_os = "macos")]
    layer: Rc<mac::LayerContext>,
    context: Rc<dyn RenderingContext>,
    webview: WebView,
    delegate: Rc<ViewDelegate>,
    #[cfg(windows)]
    mouse: Cell<DevicePoint>,
    #[cfg(windows)]
    modifiers: Cell<ModifiersState>,
    /// Hängt das Fenster schon in Yuls Fenster? Im AppContainer erst nach `reparented` –
    /// bis dahin wartet die Lage in `bounds`, sonst bezöge sie sich aufs Hilfsfenster.
    #[cfg(windows)]
    attached: Cell<bool>,
    #[cfg(windows)]
    bounds: Cell<Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>>,
}

impl View {
    #[cfg(windows)]
    fn apply_bounds(&self) {
        let Some((pos, size)) = self.bounds.get() else { return };
        self.window.set_outer_position(pos);
        let _ = self.window.request_inner_size(size);
        self.webview.resize(size);
    }
}

thread_local! {
    /// Hilfs-WebViews für window.open, bis ihre Ziel-URL feststeht.
    static POPUPS: RefCell<Vec<WebView>> = const { RefCell::new(Vec::new()) };
}

struct PopupDelegate {
    opener: u64,
}

impl WebViewDelegate for PopupDelegate {
    fn notify_url_changed(&self, webview: WebView, url: Url) {
        if url.scheme() == "about" {
            return;
        }
        emit(json!({"t": "open_url", "id": self.opener, "url": url.as_str()}));
        POPUPS.with_borrow_mut(|p| p.retain(|w| w.id() != webview.id()));
    }
}

struct ViewDelegate {
    id: u64,
    #[cfg(windows)]
    window: Rc<Window>,
    /// macOS: hierüber kommt `Redraw` in die Event-Loop.
    #[cfg(target_os = "macos")]
    proxy: EventLoopProxy<UserEvent>,
    context: Rc<dyn RenderingContext>,
    /// Zuletzt gemeldeter Ladezustand, damit Yul jedes Ereignis nur einmal bekommt.
    loading: Cell<bool>,
    /// Erste Seite fertig? Vorher verschluckt Servo `load()` – solche Ziele warten hier.
    ready: Cell<bool>,
    pending: RefCell<Option<Url>>,
    filter: Rc<Filter>,
    controls: Rc<controls::Controls>,
    /// Spielen Medien (letzte Meldung der Media-Session)?
    media: Cell<bool>,
    pool: Pool,
    /// Letzter echter Klick bzw. Tastendruck im Fenster (nicht vortäuschbar für die Seite).
    last_input: Cell<Option<std::time::Instant>>,
}

/// So lange nach einem echten Klick/Tastendruck darf eine Seite ein Pop-up öffnen.
const POPUP_AFTER_INPUT: std::time::Duration = std::time::Duration::from_secs(1);

impl ViewDelegate {
    /// Fenster-Handle für native Dialoge (Windows); auf dem Mac zeigt Yul sie an.
    fn owner(&self) -> isize {
        #[cfg(windows)]
        return hwnd_of(&self.window);
        #[cfg(not(windows))]
        0
    }

    fn load(&self, webview: &WebView, url: Url) {
        if self.ready.get() {
            webview.load(url);
        } else {
            *self.pending.borrow_mut() = Some(url);
        }
    }

    /// Host der Seite für Dialogtitel („example.org meldet“).
    fn site(webview: &WebView) -> String {
        webview
            .url()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "Diese Seite".to_owned())
    }

    /// Meldet Yul, ob Medien spielen (für „live bleiben“ beim Parken).
    fn set_media(&self, playing: bool) {
        if self.media.replace(playing) != playing {
            emit(json!({"t": "media", "id": self.id, "playing": playing}));
        }
    }
}

impl WebViewDelegate for ViewDelegate {
    /// `<video>`/`<audio>` startet oder pausiert – auch in iframes. Ob mit Ton, sagt Servo
    /// nicht; Yul gleicht das beim Parken mit dem Seitenzustand ab.
    fn notify_media_session_event(&self, _: WebView, event: MediaSessionEvent) {
        if let MediaSessionEvent::PlaybackStateChange(state) = event {
            self.set_media(matches!(state, MediaSessionPlaybackState::Playing));
        }
    }

    fn notify_new_frame_ready(&self, _: WebView) {
        #[cfg(windows)]
        self.window.request_redraw();
        #[cfg(target_os = "macos")]
        let _ = self.proxy.send_event(UserEvent::Redraw(self.id));
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        let url = webview.url().map(|u| u.to_string()).unwrap_or_default();
        // Beim ersten Laden meldet Servo nicht immer `Started` – dann holen wir es nach,
        // damit Yul jede Seite als „gestartet → fertig“ sieht.
        let started = |d: &Self| {
            if !d.loading.replace(true) {
                d.set_media(false);
                emit(json!({"t": "load_started", "id": d.id, "url": url}));
            }
        };
        match status {
            LoadStatus::Started | LoadStatus::HeadParsed => started(self),
            LoadStatus::Complete | LoadStatus::Stopped => {
                started(self);
                self.loading.set(false);
                self.filter.report(self.id);
                emit(json!({"t": "load_finished", "id": self.id, "url": url}));
                if !self.ready.replace(true)
                    && let Some(next) = self.pending.borrow_mut().take()
                {
                    webview.load(next);
                }
            },
        }
    }

    fn notify_url_changed(&self, _: WebView, url: Url) {
        emit(json!({"t": "url", "id": self.id, "url": url.as_str()}));
    }

    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        emit(json!({"t": "title", "id": self.id, "title": title.unwrap_or_default()}));
    }

    fn notify_cursor_changed(&self, _: WebView, cursor: Cursor) {
        #[cfg(windows)]
        match cursor_icon(cursor) {
            Some(icon) => {
                self.window.set_cursor_visible(true);
                self.window.set_cursor(icon);
            },
            None => self.window.set_cursor_visible(false),
        }
        // Mac: Yul setzt den Zeiger über seiner Ansicht (Name wie Servos `Cursor`).
        #[cfg(target_os = "macos")]
        emit(json!({"t": "cursor", "id": self.id, "cursor": format!("{cursor:?}")}));
    }

    fn load_web_resource(&self, _: WebView, load: WebResourceLoad) {
        self.filter.check(self.id, load);
    }

    fn show_embedder_control(&self, webview: WebView, control: EmbedderControl) {
        self.controls.show(self.owner(), self.id, &Self::site(&webview), control);
    }

    fn hide_embedder_control(&self, _: WebView, id: EmbedderControlId) {
        self.controls.hide(id);
    }

    fn request_unload(&self, webview: WebView, request: AllowOrDenyRequest) {
        self.controls.unload(self.owner(), self.id, &Self::site(&webview), request);
    }

    /// Sprung zu einer vorgeladenen Seite: ablehnen, Yul blendet die fertige Ansicht ein.
    /// Die vorgeladene Ansicht selbst darf ihre URL natürlich laden.
    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        let url = request.url.as_str();
        let key = url.split('#').next().unwrap_or(url);
        let pooled = self.pool.borrow().get(key).copied();
        match pooled {
            Some(v) if v != self.id => {
                emit(json!({"t": "use_prerender", "id": self.id, "url": url}));
                request.deny();
            },
            _ => request.allow(),
        }
    }

    fn notify_crashed(&self, _: WebView, reason: String, backtrace: Option<String>) {
        // Backtrace gekürzt mitschicken – Yul schreibt ihn ins Log (Fehlersuche).
        let backtrace = backtrace.map(|b| b.chars().take(16 * 1024).collect::<String>());
        emit(json!({"t": "crashed", "id": self.id, "reason": reason, "backtrace": backtrace}));
    }

    fn notify_closed(&self, _: WebView) {
        emit(json!({"t": "closed", "id": self.id}));
    }

    /// Yul hat keine Tabs: neue Fenster (window.open, target=_blank) lädt Yul selbst.
    /// Servo nennt die Ziel-URL erst, wenn die neue WebView navigiert – deshalb entsteht
    /// eine unsichtbare Hilfs-WebView, deren erste URL an Yul geht und die dann verschwindet.
    fn request_create_new(&self, _: WebView, request: CreateNewWebViewRequest) {
        // Nur nach echter Nutzeraktion – sonst könnte jede Seite einen umleiten. Ohne Antwort
        // auf die Anfrage liefert `window.open` der Seite einfach `null`.
        if !self.last_input.get().is_some_and(|t| t.elapsed() < POPUP_AFTER_INPUT) {
            emit(json!({"t": "popup_blocked", "id": self.id}));
            return;
        }
        let popup = request
            .builder(self.context.clone())
            .delegate(Rc::new(PopupDelegate { opener: self.id }))
            .build();
        popup.hide();
        POPUPS.with_borrow_mut(|p| p.push(popup));
    }

    fn show_console_message(&self, _: WebView, level: ConsoleLogLevel, message: String) {
        if let ConsoleLogLevel::Debug = level
            && let Some(msg) = message.strip_prefix(IPC_PREFIX)
            && msg.len() < 64 * 1024
        {
            emit(json!({"t": "ipc", "id": self.id, "msg": msg}));
        }
    }
}

struct State {
    servo: Servo,
    content: Rc<UserContentManager>,
    parent: Option<NonZeroIsize>,
    /// Im AppContainer darf Servo kein Kindfenster in Yuls Fenster anlegen (Windows
    /// verweigert das prozessübergreifend). Die Ansichten entstehen dann als Kinder dieses
    /// unsichtbaren eigenen Fensters; Yul hängt sie danach in sein Fenster um (`reparent`).
    anchor: Option<Window>,
    views: RefCell<HashMap<u64, Rc<View>>>,
    by_window: RefCell<HashMap<WindowId, u64>>,
    filter: Rc<Filter>,
    controls: Rc<controls::Controls>,
    /// Vorgeladene Seiten (normalisierte URL → Ansicht), von Yul gemeldet.
    pool: Pool,
    proxy: EventLoopProxy<UserEvent>,
}

enum App {
    /// `early`: Befehle, die vor dem Start von Servo ankamen (Yul sendet sofort).
    Starting { waker: Waker, parent: Option<NonZeroIsize>, contained: bool, profile: Option<PathBuf>, early: Vec<Value> },
    Running(Rc<State>),
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Self::Starting { waker, parent, contained, profile, early } = self else { return };
        let early = std::mem::take(early);
        let anchor = if *contained && parent.is_some() {
            let attrs = Window::default_attributes()
                .with_title("Yul – Servo")
                .with_decorations(false)
                .with_visible(false);
            match event_loop.create_window(attrs) {
                Ok(w) => Some(w),
                Err(e) => {
                    emit(json!({"t": "error", "msg": format!("Hilfsfenster: {e}")}));
                    None
                },
            }
        } else {
            None
        };
        if let Some(p) = profile {
            migrate_client_storage(p);
        }
        // Cookies, localStorage und IndexedDB direkt im Profil (wie früher `config_dir`),
        // Cache in einem Unterordner. Ohne Profil nimmt Servo temporäre Ordner.
        let opts = Opts {
            storage_directory: profile.clone(),
            cache_directory: profile.as_ref().map(|p| p.join("cache")),
            ..Opts::default()
        };
        // Von Servos experimentellen Funktionen nur IntersectionObserver: viele Seiten setzen
        // ihn voraus (Wikipedia: ganze Skriptpakete brechen sonst mit ReferenceError ab), er
        // gibt Seiten nur Lage-Informationen ihrer eigenen Elemente.
        let preferences = Preferences {
            dom_intersection_observer_enabled: true,
            ..Preferences::default()
        };
        let servo = ServoBuilder::default()
            .opts(opts)
            .preferences(preferences)
            .event_loop_waker(Box::new(waker.clone()))
            .build();
        servo.setup_logging();
        let content = Rc::new(UserContentManager::new(&servo));
        content.add_script(Rc::new(UserScript::new(IPC_POLYFILL.to_owned(), None)));
        *self = Self::Running(Rc::new(State {
            servo,
            content,
            parent: *parent,
            anchor,
            views: RefCell::default(),
            by_window: RefCell::default(),
            filter: Rc::new(Filter::new()),
            controls: Rc::new(controls::Controls::new(waker.0.clone(), *contained)),
            pool: Rc::default(),
            proxy: waker.0.clone(),
        }));
        emit(json!({"t": "ready", "pid": std::process::id()}));
        for cmd in early {
            self.user_event(event_loop, UserEvent::Command(cmd));
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let state = match self {
            Self::Running(state) => state.clone(),
            Self::Starting { early, .. } => {
                if let UserEvent::Command(cmd) = event {
                    early.push(cmd);
                }
                return;
            },
        };
        match event {
            UserEvent::Wake => state.servo.spin_event_loop(),
            UserEvent::Command(cmd) => {
                if !state.command(event_loop, &cmd) {
                    event_loop.exit();
                }
                state.servo.spin_event_loop();
            },
            UserEvent::StdinClosed => event_loop.exit(),
            UserEvent::Control(token, answer) => {
                state.controls.answer(token, answer);
                state.servo.spin_event_loop();
            },
            UserEvent::Filters(engine, info) => {
                emit(json!({"t": "filters_loaded", "rules": info.total_rules(), "ms": info.load_ms}));
                state.filter.comp.borrow_mut().set_engine(*engine, info);
            },
            #[cfg(target_os = "macos")]
            UserEvent::Redraw(id) => {
                let view = state.views.borrow().get(&id).cloned();
                if let Some(view) = view {
                    view.webview.paint();
                    view.context.present();
                }
            },
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        let Self::Running(state) = self else { return };
        state.servo.spin_event_loop();
        let Some(view) = state.view_of(window_id) else { return };
        #[cfg(windows)]
        view.handle(event);
        #[cfg(not(windows))]
        let _ = (view, event);
    }
}

impl State {
    fn view_of(&self, window: WindowId) -> Option<Rc<View>> {
        let id = *self.by_window.borrow().get(&window)?;
        self.views.borrow().get(&id).cloned()
    }

    fn view(&self, cmd: &Value) -> Option<Rc<View>> {
        let id = cmd["id"].as_u64()?;
        self.views.borrow().get(&id).cloned()
    }

    /// Führt einen Befehl aus; `false` = beenden.
    fn command(&self, event_loop: &ActiveEventLoop, cmd: &Value) -> bool {
        let t = cmd["t"].as_str().unwrap_or_default();
        let req = cmd["req"].clone();
        match t {
            "quit" => return false,
            "scripts" => {
                for s in cmd["list"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    self.content.add_script(Rc::new(UserScript::new(s.to_owned(), None)));
                }
            },
            "compiler" => self.configure_filter(cmd),
            // Antwort auf `control` (Dialog/Menü, das Yul angezeigt hat).
            "answer" => {
                let token = cmd["token"].as_u64().unwrap_or_default();
                self.controls.answer(token, controls::Answer::from_json(cmd));
            },
            "files" => {
                let paths = cmd["paths"].as_array().into_iter().flatten().filter_map(Value::as_str);
                let paths = paths.map(PathBuf::from).collect();
                self.controls.files_from_yul(cmd["token"].as_u64().unwrap_or_default(), paths);
            },
            "pool" => {
                let map = cmd["map"].as_object().into_iter().flatten();
                *self.pool.borrow_mut() = map.filter_map(|(u, v)| Some((u.clone(), v.as_u64()?))).collect();
            },
            "create" => {
                if let Err(e) = self.create(event_loop, cmd) {
                    emit(json!({"t": "error", "id": cmd["id"], "msg": e}));
                }
            },
            "clear_data" => {
                let sm = self.servo.site_data_manager();
                sm.clear_cookies(None);
                let sites: Vec<String> = sm.site_data(StorageType::all()).into_iter().map(|s| s.name().to_owned()).collect();
                let sites: Vec<&str> = sites.iter().map(String::as_str).collect();
                sm.clear_site_data(&sites, StorageType::all());
            },
            _ => {
                let Some(view) = self.view(cmd) else { return true };
                self.view_command(&view, t, cmd, req);
            },
        }
        true
    }

    fn view_command(&self, view: &Rc<View>, t: &str, cmd: &Value, req: Value) {
        let id = view.id;
        let wv = &view.webview;
        match t {
            #[cfg(windows)]
            "bounds" => {
                let num = |k: &str| cmd[k].as_f64().unwrap_or(0.0);
                let (w, h) = (num("w").max(1.0) as u32, num("h").max(1.0) as u32);
                let pos = PhysicalPosition::new(num("x") as i32, num("y") as i32);
                view.bounds.set(Some((pos, PhysicalSize::new(w, h))));
                if view.attached.get() {
                    view.apply_bounds();
                }
            },
            // Mac: Lage hält Yul (seine NSView); hier zählen Größe und Skalierung.
            #[cfg(target_os = "macos")]
            "bounds" => {
                let num = |k: &str| cmd[k].as_f64().unwrap_or(0.0);
                let size = PhysicalSize::new(num("w").max(1.0) as u32, num("h").max(1.0) as u32);
                let scale = cmd["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(2.0);
                if (wv.hidpi_scale_factor().get() as f64 - scale).abs() > 0.001 {
                    wv.set_hidpi_scale_factor(Scale::new(scale as f32));
                }
                view.layer.set_scale(scale);
                if view.layer.size() != size {
                    wv.resize(size);
                }
            },
            #[cfg(windows)]
            "reparented" => {
                view.attached.set(true);
                view.apply_bounds();
            },
            "visible" => {
                let v = cmd["v"].as_bool().unwrap_or(true);
                #[cfg(windows)]
                view.window.set_visible(v);
                #[cfg(target_os = "macos")]
                view.layer.set_hidden(!v);
                if v { wv.show() } else { wv.hide() }
            },
            "focus" => {
                #[cfg(windows)]
                view.window.focus_window();
                wv.set_focused(true);
            },
            "close" => {
                self.filter.comp.borrow_mut().drop_view(id as ViewId);
                self.views.borrow_mut().remove(&id);
                #[cfg(windows)]
                self.by_window.borrow_mut().remove(&view.window.id());
            },
            #[cfg(target_os = "macos")]
            "mouse" | "wheel" | "key" | "blur" => view.input(t, cmd),
            "navigate" => {
                if let Some(url) = cmd["url"].as_str().and_then(|u| Url::parse(u).ok()) {
                    view.delegate.load(wv, url);
                }
            },
            "back" => {
                if wv.can_go_back() {
                    drop(wv.go_back(1));
                } else {
                    // Yul holt dann die Seite zurück, von der aus diese Ansicht geöffnet wurde.
                    emit(json!({"t": "no_back", "id": id}));
                }
            },
            "forward" => drop(wv.go_forward(1)),
            "reload" => wv.reload(),
            "eval" => {
                let js = cmd["js"].as_str().unwrap_or_default().to_owned();
                wv.evaluate_javascript(js, move |res| {
                    if req.is_null() {
                        return;
                    }
                    let msg = match res {
                        Ok(v) => json!({"t": "eval", "id": id, "req": req, "ok": js_to_json(v)}),
                        Err(e) => json!({"t": "eval", "id": id, "req": req, "err": format!("{e:?}")}),
                    };
                    emit(msg);
                });
            },
            "cookies" => {
                let sm = self.servo.site_data_manager();
                let mut seen = std::collections::HashSet::new();
                let mut list = Vec::new();
                for u in cmd["urls"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    let Ok(url) = Url::parse(u) else { continue };
                    for c in sm.cookies_for_url(url.clone(), CookieSource::HTTP) {
                        let j = cookie_to_json(&c, &url);
                        let key = format!("{}\0{}\0{}", j["name"], j["domain"], j["path"]);
                        if seen.insert(key) {
                            list.push(j);
                        }
                    }
                }
                emit(json!({"t": "cookies", "id": id, "req": req, "cookies": list}));
            },
            "set_cookies" => {
                let sm = self.servo.site_data_manager();
                let mut n = 0;
                for c in cmd["cookies"].as_array().into_iter().flatten() {
                    if let Some((url, cookie)) = cookie_from_json(c, false) {
                        sm.set_cookie_for_url(url, cookie, None);
                        n += 1;
                    }
                }
                for c in cmd["removed"].as_array().into_iter().flatten() {
                    if let Some((url, cookie)) = cookie_from_json(c, true) {
                        sm.set_cookie_for_url(url, cookie, None);
                    }
                }
                emit(json!({"t": "cookies_set", "id": id, "req": req, "n": n}));
            },
            "screenshot" => {
                let thumb_w = cmd["thumb_w"].as_u64().unwrap_or(0) as u32;
                wv.take_screenshot(None, move |res| {
                    let msg = match res {
                        Ok(img) => {
                            let full = webp(&img);
                            let thumb = (thumb_w > 0 && img.width() > 0).then(|| {
                                let h = (img.height() as u64 * thumb_w as u64 / img.width() as u64).max(1) as u32;
                                webp(&image::imageops::thumbnail(&img, thumb_w, h))
                            });
                            json!({"t": "screenshot", "id": id, "req": req, "full": full, "thumb": thumb})
                        },
                        Err(e) => json!({"t": "screenshot", "id": id, "req": req, "err": format!("{e:?}")}),
                    };
                    emit(msg);
                });
            },
            _ => log::warn!("Unbekannter Befehl {t}"),
        }
    }

    /// Übernimmt Yuls Compiler-Einstellungen; eine neu gebaute Engine wird im Hintergrund
    /// aus Yuls Cache gelesen (gleiche `adblock`-Version, siehe crates/compiler).
    fn configure_filter(&self, cmd: &Value) {
        {
            let mut c = self.filter.comp.borrow_mut();
            c.enabled = cmd["enabled"].as_bool().unwrap_or(true);
            if let Some(kb) = cmd["budget_kb"].as_u64() {
                c.set_budget_kb(u32::try_from(kb).unwrap_or(u32::MAX));
            }
            let sites = cmd["full_load"].as_array().into_iter().flatten().filter_map(Value::as_str);
            c.set_full_load_sites(sites.map(str::to_owned).collect::<Vec<_>>());
        }
        let built_at = cmd["built_at"].as_u64().unwrap_or(0);
        let Some(dir) = cmd["filters"].as_str().map(PathBuf::from) else { return };
        if built_at == 0 || built_at == self.filter.built_at.replace(built_at) {
            return;
        }
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("yul-filters".into()).spawn(move || {
            match ListStore::new(dir).ok().and_then(|s| s.load_cached()) {
                Some((engine, info)) => drop(proxy.send_event(UserEvent::Filters(Box::new(engine), info))),
                None => emit(json!({"t": "error", "msg": "Filter-Cache nicht lesbar"})),
            }
        });
        if let Err(e) = spawned {
            emit(json!({"t": "error", "msg": format!("Filter-Thread: {e}")}));
        }
    }

    /// Mac: Ansicht ohne Fenster; Yul zeigt ihre Ebene (`ctx`) in seiner eigenen NSView an.
    #[cfg(target_os = "macos")]
    fn create(&self, _event_loop: &ActiveEventLoop, cmd: &Value) -> Result<(), String> {
        let id = cmd["id"].as_u64().ok_or("id fehlt")?;
        let visible = cmd["visible"].as_bool().unwrap_or(true);
        let scale = cmd["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(2.0);
        let layer = Rc::new(mac::LayerContext::new(PhysicalSize::new(16, 16), scale)?);
        let _ = layer.make_current();
        let context: Rc<dyn RenderingContext> = layer.clone();
        let delegate = Rc::new(ViewDelegate {
            id,
            proxy: self.proxy.clone(),
            context: context.clone(),
            loading: Cell::new(false),
            ready: Cell::new(false),
            pending: RefCell::new(None),
            filter: self.filter.clone(),
            controls: self.controls.clone(),
            media: Cell::new(false),
            pool: self.pool.clone(),
            last_input: Cell::new(None),
        });
        let url = cmd["url"]
            .as_str()
            .and_then(|u| Url::parse(u).ok())
            .unwrap_or_else(|| Url::parse(BLANK_PAGE).expect("feste URL"));
        let webview = WebViewBuilder::new(&self.servo, context.clone())
            .url(url)
            .hidpi_scale_factor(Scale::new(scale as f32))
            .user_content_manager(self.content.clone())
            .delegate(delegate.clone())
            .build();
        if !visible {
            webview.hide();
            layer.set_hidden(true);
        }
        let ctx = layer.context_id();
        let view = Rc::new(View { id, layer, context, webview, delegate });
        self.views.borrow_mut().insert(id, view);
        emit(json!({"t": "created", "id": id, "ctx": ctx}));
        Ok(())
    }

    #[cfg(windows)]
    fn create(&self, event_loop: &ActiveEventLoop, cmd: &Value) -> Result<(), String> {
        let id = cmd["id"].as_u64().ok_or("id fehlt")?;
        let visible = cmd["visible"].as_bool().unwrap_or(true);
        let mut attrs = Window::default_attributes()
            .with_title("Yul – Servo")
            .with_decorations(false)
            .with_visible(false)
            .with_inner_size(PhysicalSize::new(16, 16));
        let anchor = self.anchor.as_ref().and_then(|a| match a.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd),
            _ => None,
        });
        if let Some(hwnd) = anchor.or(self.parent) {
            let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
            // SAFETY: Yul hält sein Fenster offen, solange es uns gibt; endet Yul,
            // schließt sich stdin und wir beenden uns. Das Hilfsfenster lebt so lange wie `self`.
            attrs = unsafe { attrs.with_parent_window(Some(raw)) };
        }
        let window = Rc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        if anchor.is_some()
            && let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw())
        {
            emit(json!({"t": "reparent", "id": id, "hwnd": h.hwnd.get()}));
        }
        let display = event_loop.display_handle().map_err(|e| e.to_string())?;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        let context: Rc<dyn RenderingContext> = Rc::new(
            WindowRenderingContext::new(display, handle, window.inner_size())
                .map_err(|e| format!("Rendering-Kontext: {e:?}"))?,
        );
        let _ = context.make_current();

        let delegate = Rc::new(ViewDelegate {
            id,
            window: window.clone(),
            context: context.clone(),
            loading: Cell::new(false),
            ready: Cell::new(false),
            pending: RefCell::new(None),
            filter: self.filter.clone(),
            controls: self.controls.clone(),
            media: Cell::new(false),
            pool: self.pool.clone(),
            last_input: Cell::new(None),
        });
        let url = cmd["url"]
            .as_str()
            .and_then(|u| Url::parse(u).ok())
            .unwrap_or_else(|| Url::parse(BLANK_PAGE).expect("feste URL"));
        let webview = WebViewBuilder::new(&self.servo, context.clone())
            .url(url)
            .hidpi_scale_factor(Scale::new(window.scale_factor() as f32))
            .user_content_manager(self.content.clone())
            .delegate(delegate.clone())
            .build();
        if visible {
            window.set_visible(true);
        } else {
            webview.hide();
        }

        let view = Rc::new(View {
            id,
            window: window.clone(),
            context,
            webview,
            delegate,
            mouse: Cell::new(DevicePoint::zero()),
            modifiers: Cell::new(ModifiersState::empty()),
            attached: Cell::new(anchor.is_none()),
            bounds: Cell::new(None),
        });
        self.by_window.borrow_mut().insert(window.id(), id);
        self.views.borrow_mut().insert(id, view);
        emit(json!({"t": "created", "id": id, "hwnd": hwnd_of(&window)}));
        Ok(())
    }
}

/// Mac: Eingaben aus Yuls NSView (Lage in physischen Pixeln relativ zur Ansicht).
#[cfg(target_os = "macos")]
impl View {
    fn input(&self, t: &str, v: &Value) {
        let wv = &self.webview;
        let num = |k: &str| v[k].as_f64().unwrap_or(0.0);
        let point = DevicePoint::new(num("x") as f32, num("y") as f32);
        match t {
            "mouse" => match v["kind"].as_str().unwrap_or_default() {
                "move" => wv.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point.into()))),
                "leave" => {
                    wv.notify_input_event(InputEvent::MouseLeftViewport(MouseLeftViewportEvent::default()));
                },
                kind @ ("down" | "up") => {
                    let action = if kind == "down" {
                        self.delegate.last_input.set(Some(std::time::Instant::now()));
                        wv.set_focused(true);
                        MouseButtonAction::Down
                    } else {
                        MouseButtonAction::Up
                    };
                    let button = match v["button"].as_u64().unwrap_or(0) {
                        0 => ServoMouseButton::Primary,
                        1 => ServoMouseButton::Secondary,
                        2 => ServoMouseButton::Auxiliary,
                        3 => ServoMouseButton::Back,
                        4 => ServoMouseButton::Forward,
                        n => ServoMouseButton::Other(u16::try_from(n).unwrap_or(u16::MAX)),
                    };
                    wv.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(action, button, point.into())));
                },
                _ => {},
            },
            "wheel" => {
                let (mut x, mut y) = (num("dx"), num("dy"));
                if v["mode"].as_str() == Some("line") {
                    x *= LINE_WIDTH as f64;
                    y *= LINE_HEIGHT as f64;
                }
                wv.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x, y, z: 0.0, mode: WheelMode::DeltaPixel },
                    point.into(),
                    mac::modifiers(v),
                )));
            },
            "key" => {
                if v["down"].as_bool() != Some(false) {
                    self.delegate.last_input.set(Some(std::time::Instant::now()));
                }
                wv.notify_input_event(InputEvent::Keyboard(mac::key_event(v)));
            },
            "blur" => wv.set_focused(false),
            _ => {},
        }
    }
}

#[cfg(windows)]
impl View {
    fn handle(&self, event: WindowEvent) {
        let wv = &self.webview;
        match event {
            WindowEvent::RedrawRequested => {
                wv.paint();
                self.context.present();
            },
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    wv.resize(size);
                }
            },
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                wv.set_hidpi_scale_factor(Scale::new(scale_factor as f32));
            },
            WindowEvent::ModifiersChanged(m) => self.modifiers.set(m.state()),
            WindowEvent::KeyboardInput { event, .. } => {
                // Yul-Kürzel gehen an Yul, nicht an die Seite (die sie dann auch nicht
                // vortäuschen kann – Yul nimmt sie nur aus diesem Ereignis an).
                if event.state == ElementState::Pressed {
                    self.delegate.last_input.set(Some(std::time::Instant::now()));
                }
                if let Some(action) = yul_shortcut(&event, self.modifiers.get()) {
                    if event.state == ElementState::Pressed && !event.repeat {
                        emit(json!({"t": "shortcut", "id": self.id, "action": action}));
                    }
                    return;
                }
                let ev = keyutils::keyboard_event_from_winit(&event, self.modifiers.get());
                wv.notify_input_event(InputEvent::Keyboard(ev));
            },
            WindowEvent::CursorMoved { position, .. } => {
                let p = Point2D::new(position.x as f32, position.y as f32);
                self.mouse.set(p);
                wv.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(p.into())));
            },
            WindowEvent::CursorLeft { .. } => {
                wv.notify_input_event(InputEvent::MouseLeftViewport(MouseLeftViewportEvent::default()));
            },
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed {
                    self.delegate.last_input.set(Some(std::time::Instant::now()));
                    // Klick in die Seite holt den Tastaturfokus (wie bei WebView2).
                    self.window.focus_window();
                    wv.set_focused(true);
                }
                let button = match button {
                    MouseButton::Left => ServoMouseButton::Primary,
                    MouseButton::Right => ServoMouseButton::Secondary,
                    MouseButton::Middle => ServoMouseButton::Auxiliary,
                    MouseButton::Back => ServoMouseButton::Back,
                    MouseButton::Forward => ServoMouseButton::Forward,
                    MouseButton::Other(v) => ServoMouseButton::Other(v),
                };
                let action = match state {
                    ElementState::Pressed => MouseButtonAction::Down,
                    ElementState::Released => MouseButtonAction::Up,
                };
                wv.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                    action,
                    button,
                    self.mouse.get().into(),
                )));
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => ((x * LINE_WIDTH) as f64, (y * LINE_HEIGHT) as f64),
                    MouseScrollDelta::PixelDelta(d) => (d.x, d.y),
                };
                wv.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x, y, z: 0.0, mode: WheelMode::DeltaPixel },
                    self.mouse.get().into(),
                    keyutils::keyboard_modifiers_from_winit_modifiers(self.modifiers.get()),
                )));
            },
            WindowEvent::Focused(f) => wv.set_focused(f),
            _ => {},
        }
    }
}

const BLANK_PAGE: &str = "data:text/html,<!doctype html><meta charset=utf-8><title>Yul</title>\
<style>html{background:%231b1b1b;color-scheme:dark}</style>";

#[cfg(windows)]
fn hwnd_of(window: &Window) -> isize {
    match window.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

fn webp(img: &image::RgbaImage) -> String {
    let mut buf = Vec::new();
    let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut buf);
    if enc.encode(img.as_raw(), img.width(), img.height(), image::ExtendedColorType::Rgba8).is_err() {
        return String::new();
    }
    base64::engine::general_purpose::STANDARD.encode(buf)
}

fn js_to_json(v: JSValue) -> Value {
    match v {
        JSValue::Undefined | JSValue::Null => Value::Null,
        JSValue::Boolean(b) => json!(b),
        JSValue::Number(n) => json!(n),
        JSValue::String(s) => json!(s),
        JSValue::Array(a) => Value::Array(a.into_iter().map(js_to_json).collect()),
        JSValue::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, js_to_json(v))).collect()),
        _ => Value::Null,
    }
}

fn cookie_to_json(c: &cookie::Cookie<'static>, url: &Url) -> Value {
    // Servo verrät nicht, ob ein Cookie nur für den Host gilt; ohne Punkt (Host-Cookie) ist
    // die sichere Lesart – so melden auch WebView2 und Chromium Cookies ohne Domain-Attribut.
    let domain = c.domain().map(|d| d.trim_start_matches('.').to_owned()).unwrap_or_else(|| url.host_str().unwrap_or_default().to_owned());
    let expires = c.expires_datetime().map(|t| t.unix_timestamp() as f64);
    let same_site = match c.same_site() {
        Some(cookie::SameSite::Lax) => "lax",
        Some(cookie::SameSite::Strict) => "strict",
        _ => "none",
    };
    json!({
        "name": c.name(), "value": c.value(), "domain": domain,
        "path": c.path().unwrap_or("/"), "expires": expires,
        "secure": c.secure().unwrap_or(false), "http_only": c.http_only().unwrap_or(false),
        "same_site": same_site,
    })
}

/// Baut aus Yuls Cookie-JSON ein Servo-Cookie samt passender URL. `expire` = löschen.
fn cookie_from_json(v: &Value, expire: bool) -> Option<(Url, cookie::Cookie<'static>)> {
    let name = v["name"].as_str()?.to_owned();
    let domain = v["domain"].as_str()?;
    let host = domain.trim_start_matches('.');
    let path = v["path"].as_str().unwrap_or("/").to_owned();
    let secure = v["secure"].as_bool().unwrap_or(false);
    let url = Url::parse(&format!("{}://{host}{path}", if secure { "https" } else { "http" })).ok()?;
    let mut b = cookie::Cookie::build((name, v["value"].as_str().unwrap_or_default().to_owned()))
        .path(path)
        .secure(secure)
        .http_only(v["http_only"].as_bool().unwrap_or(false));
    if domain.starts_with('.') {
        b = b.domain(host.to_owned());
    }
    b = b.same_site(match v["same_site"].as_str() {
        Some("lax") => cookie::SameSite::Lax,
        Some("strict") => cookie::SameSite::Strict,
        _ => cookie::SameSite::None,
    });
    if expire {
        b = b.expires(time::OffsetDateTime::UNIX_EPOCH);
    } else if let Some(t) = v["expires"].as_f64()
        && let Ok(t) = time::OffsetDateTime::from_unix_timestamp(t as i64)
    {
        b = b.expires(t);
    }
    Some((url, b.build()))
}

#[cfg(windows)]
fn cursor_icon(c: Cursor) -> Option<CursorIcon> {
    Some(match c {
        Cursor::None => return None,
        Cursor::Pointer => CursorIcon::Pointer,
        Cursor::ContextMenu => CursorIcon::ContextMenu,
        Cursor::Help => CursorIcon::Help,
        Cursor::Progress => CursorIcon::Progress,
        Cursor::Wait => CursorIcon::Wait,
        Cursor::Cell => CursorIcon::Cell,
        Cursor::Crosshair => CursorIcon::Crosshair,
        Cursor::Text => CursorIcon::Text,
        Cursor::VerticalText => CursorIcon::VerticalText,
        Cursor::Alias => CursorIcon::Alias,
        Cursor::Copy => CursorIcon::Copy,
        Cursor::Move => CursorIcon::Move,
        Cursor::NoDrop => CursorIcon::NoDrop,
        Cursor::NotAllowed => CursorIcon::NotAllowed,
        Cursor::Grab => CursorIcon::Grab,
        Cursor::Grabbing => CursorIcon::Grabbing,
        Cursor::EResize => CursorIcon::EResize,
        Cursor::NResize => CursorIcon::NResize,
        Cursor::NeResize => CursorIcon::NeResize,
        Cursor::NwResize => CursorIcon::NwResize,
        Cursor::SResize => CursorIcon::SResize,
        Cursor::SeResize => CursorIcon::SeResize,
        Cursor::SwResize => CursorIcon::SwResize,
        Cursor::WResize => CursorIcon::WResize,
        Cursor::EwResize => CursorIcon::EwResize,
        Cursor::NsResize => CursorIcon::NsResize,
        Cursor::NeswResize => CursorIcon::NeswResize,
        Cursor::NwseResize => CursorIcon::NwseResize,
        Cursor::ColResize => CursorIcon::ColResize,
        Cursor::RowResize => CursorIcon::RowResize,
        Cursor::AllScroll => CursorIcon::AllScroll,
        Cursor::ZoomIn => CursorIcon::ZoomIn,
        Cursor::ZoomOut => CursorIcon::ZoomOut,
        _ => CursorIcon::Default,
    })
}

fn main() {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Krypto-Provider");

    let mut parent = None;
    let mut profile = None;
    let mut shaders: Option<PathBuf> = None;
    let mut sandbox = true;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--parent" => parent = args.next().and_then(|v| v.parse::<isize>().ok()).and_then(NonZeroIsize::new),
            "--profile" => profile = args.next().map(PathBuf::from),
            "--shader-cache" => shaders = args.next().map(PathBuf::from),
            // Nur zur Fehlersuche: volle Benutzerrechte behalten.
            "--no-sandbox" => sandbox = false,
            _ => {},
        }
    }
    if let Some(p) = &profile {
        let _ = std::fs::create_dir_all(p);
    }
    // Übersetzte Shader (Servo-Patch `shader-cache`): überdauert Inkognito-Sitzungen, damit
    // nicht jeder Servo-Start die ersten Bilder ~0,35 s lang mit Übersetzen verbringt.
    // Enthält keine Surf-Daten.
    if let Some(dir) = &shaders
        && std::fs::create_dir_all(dir).is_ok()
    {
        // SAFETY: Noch läuft kein weiterer Thread, der Umgebungsvariablen liest.
        unsafe { std::env::set_var("SERVO_SHADER_CACHE", dir) };
    }
    // GStreamer puffert Videos/Audio in Zwischendateien im GLib-Cache-Ordner – unter Windows
    // sonst INetCache, wo Servo in der Sandbox nicht schreiben darf (Wiedergabe scheitert mit
    // „Could not create temp file“). Daher `profil\tmp`, wie TEMP.
    #[cfg(windows)]
    if let Some(p) = &profile
        && std::env::var_os("XDG_CACHE_HOME").is_none()
    {
        let tmp = p.join("tmp");
        if std::fs::create_dir_all(&tmp).is_ok() {
            // SAFETY: Noch läuft kein weiterer Thread, der Umgebungsvariablen liest.
            unsafe { std::env::set_var("XDG_CACHE_HOME", tmp) };
        }
    }
    // macOS: noch ohne Sandbox (Seatbelt-Profil steht aus).
    #[cfg(not(windows))]
    let contained = {
        let _ = sandbox;
        emit(json!({"t": "sandbox", "ok": false, "msg": "macOS: noch keine Sandbox"}));
        false
    };
    // Vor allem anderen: ab hier läuft fremder Code nur noch mit niedrigen Rechten.
    #[cfg(windows)]
    let contained = sandbox && sandbox::in_appcontainer();
    #[cfg(windows)]
    if contained {
        emit(json!({"t": "sandbox", "ok": true, "mode": "appcontainer"}));
    } else if sandbox {
        // Shader-Cache nur, wenn er beschreibbar bleibt – ein Fehler hier darf das Absenken
        // nicht verhindern.
        if let Some(dir) = &shaders
            && sandbox::allow_writes(dir).is_err()
        {
            // SAFETY: wie oben, noch kein weiterer Thread.
            unsafe { std::env::remove_var("SERVO_SHADER_CACHE") };
        }
        let res = match &profile {
            Some(p) => sandbox::allow_writes(p),
            None => Ok(()),
        }
        .and_then(|()| sandbox::lower_integrity());
        match res {
            Ok(()) => emit(json!({"t": "sandbox", "ok": true, "mode": "low"})),
            Err(e) => emit(json!({"t": "sandbox", "ok": false, "msg": e})),
        }
    } else {
        emit(json!({"t": "sandbox", "ok": false, "msg": "abgeschaltet (--no-sandbox)"}));
    }

    #[cfg(windows)]
    let event_loop = EventLoop::<UserEvent>::with_user_event().build().expect("Event-Loop");
    // Mac: kein Dock-Symbol, kein Menü – dieser Prozess zeigt nichts selbst an.
    #[cfg(target_os = "macos")]
    let event_loop = {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        EventLoop::<UserEvent>::with_user_event()
            .with_activation_policy(ActivationPolicy::Prohibited)
            .with_default_menu(false)
            .build()
            .expect("Event-Loop")
    };
    let proxy = event_loop.create_proxy();

    // Befehle von Yul lesen; EOF heißt: Yul ist weg.
    let p = proxy.clone();
    std::thread::Builder::new()
        .name("yul-stdin".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<Value>(&line) {
                    Ok(cmd) => {
                        if p.send_event(UserEvent::Command(cmd)).is_err() {
                            return;
                        }
                    },
                    Err(e) => log::warn!("Ungültiger Befehl: {e}"),
                }
            }
            let _ = p.send_event(UserEvent::StdinClosed);
        })
        .expect("stdin-Thread");

    let mut app = App::Starting { waker: Waker(proxy), parent, contained, profile, early: Vec::new() };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("Event-Loop: {e}");
    }
}
