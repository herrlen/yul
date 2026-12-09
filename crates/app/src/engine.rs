//! Engine B: System-WebView über `wry` (WebView2 unter Windows, WKWebView unter macOS).
//!
//! Jede WebView wird als Kindfenster in das Yul-Fenster eingebettet; egui zeichnet nur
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
#[cfg(not(windows))]
use wry::NewWindowResponse;
use wry::{PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use yul_core::compiler::{self, Compiler};
use yul_core::cookies::Cookie;
use yul_core::router::{EngineKind, HEALTH_JS};
use yul_core::snapshot::{PageState, SNAPSHOT_JS};

use crate::keys::Action;

pub use yul_core::compiler::ViewId;

/// Ereignisse, die eine WebView an die Shell meldet.
#[derive(Debug)]
pub enum EngineEvent {
    LoadStarted(String),
    LoadFinished(String),
    Title(String),
    /// Seite wollte ein neues Fenster öffnen. Yul hat keine Tabs: wir laden die URL selbst.
    OpenUrl(String),
    /// Tastenkürzel, das innerhalb der Seite gedrückt wurde.
    Shortcut(Action),
    /// Ergebnis von [`WebEngine::capture`].
    Captured(Box<Capture>),
    /// Gesundheitswerte für den Router (JSON aus `health.js`).
    Health(String),
    /// Ergebnis von [`WebEngine::read_cookies`]: alle Cookies des Profils (WebView2) bzw.
    /// die für das Ziel geltenden (Servo).
    Cookies(Vec<Cookie>),
    /// Nachricht einer Seite in Servo (`window.ipc.postMessage`); wird auf dem UI-Thread
    /// mit [`WebEngine::on_ipc`] verarbeitet (dort liegt der Seiten-Compiler).
    Ipc(String),
    /// Servo ist abgestürzt (Ansicht 0: der ganze Servo-Prozess).
    Crashed(String),
    /// Zahlen des Seiten-Compilers aus dem Servo-Prozess (dort wird gefiltert):
    /// Seite der Ansicht und Zuwachs der Sitzungssummen.
    FilterStats(Box<(compiler::PageStats, compiler::SessionStats)>),
    /// Maus verharrt über einem Link (Live-Signal für die Vorhersage).
    Hover(String),
    /// Links im sichtbaren Bereich (Live-Signal).
    Links(Vec<String>),
    /// Klick in die Seite (geteilte Ansicht: ihr Feld wird aktiv).
    Pointer,
    /// Die Seite wollte zu einer vorgeladenen URL – Navigation abgebrochen, Yul schaltet um.
    UsePrerender(String),
    /// „Zurück“ ging nicht: die Ansicht hat keinen früheren Eintrag (Servo meldet das
    /// nachträglich, WebView2 sofort über den Rückgabewert von [`WebEngine::back`]).
    NoBack,
}

/// Vorgeladene Seiten: normalisierte URL → Ansicht, die sie zeigt. Der Navigations-Handler
/// jeder WebView fängt Sprünge dorthin ab (siehe [`EngineEvent::UsePrerender`]).
pub type Pool = Rc<RefCell<std::collections::HashMap<String, ViewId>>>;

/// Live-Signale für die Vorhersage (Punkt 2): Maus > 150 ms über einem Link (oder Tastaturfokus
/// darauf), sichtbare Links
/// nach dem Laden und nach dem Scrollen. Nur Links, die im selben Fenster öffnen.
const PREDICT_SCRIPT: &str = r#"
(() => {
  const link = (el) => {
    const a = el && el.closest ? el.closest('a[href]') : null;
    if (!a || a.hasAttribute('download') || (a.target && a.target !== '_self')) return null;
    return /^https?:/.test(a.href) ? a.href : null;
  };
  let timer = null, current = null;
  const dwell = (e) => {
    const u = link(e.target);
    if (u === current) return;
    current = u;
    clearTimeout(timer);
    if (u) timer = setTimeout(() => window.ipc.postMessage('hover:' + u), 150);
  };
  document.addEventListener('mouseover', dwell, true);
  // Tastatur und Bildschirmleser: Fokus auf einem Link zählt wie Verharren der Maus.
  document.addEventListener('focusin', dwell, true);
  let st = null;
  const report = () => {
    const out = new Set(), h = innerHeight, w = innerWidth;
    for (const a of document.links) {
      if (out.size >= 100) break;
      if (!/^https?:/.test(a.href) || (a.target && a.target !== '_self')) continue;
      const r = a.getBoundingClientRect();
      if (r.width > 0 && r.bottom > 0 && r.top < h && r.right > 0 && r.left < w) out.add(a.href.split('#')[0]);
    }
    window.ipc.postMessage('links:' + JSON.stringify([...out]));
  };
  addEventListener('load', () => setTimeout(report, 500));
  addEventListener('scroll', () => { clearTimeout(st); st = setTimeout(report, 1000); }, { passive: true });
  // Geteilte Ansicht: Klick in die Seite macht ihr Feld zum aktiven.
  addEventListener('pointerdown', () => window.ipc.postMessage('pane'), true);
})();
"#;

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

/// Fängt Yul-Tastenkürzel ab, solange die Seite den Fokus hat, und meldet sie per IPC.
#[cfg(not(windows))]
const SHORTCUT_SCRIPT: &str = r#"
(() => {
  window.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    const key = (e.key || '').toLowerCase();
    let a = null;
    if (mod && e.shiftKey && key === 'd') a = 'debug';
    else if (mod && !e.shiftKey && !e.altKey) {
      a = ({ l: 'omnibox', k: 'stack', e: 'engine', j: 'summarize', ',': 'settings', t: 'newpage' })[key] || null;
    } else if (!mod && !e.altKey && e.key === 'F6') a = 'omnibox';
    if (a) {
      e.preventDefault();
      e.stopImmediatePropagation();
      window.ipc.postMessage('key:' + a);
    }
  }, true);
})();
"#;

/// Fenster-Handle des Yul-Fensters, damit später weitere WebViews angelegt werden können.
#[derive(Clone, Copy)]
pub struct Parent(RawWindowHandle);

impl Parent {
    pub fn of(w: &impl HasWindowHandle) -> Result<Self, HandleError> {
        Ok(Self(w.window_handle()?.as_raw()))
    }

    #[cfg(target_os = "macos")]
    pub fn raw(&self) -> RawWindowHandle {
        self.0
    }

    /// Fenster-Handle (HWND) unter Windows – für Servo, das im eigenen Prozess läuft.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn hwnd(&self) -> Option<isize> {
        match self.0 {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        }
    }

    /// Titelleiste passend zur Oberfläche (hell oder dunkel). Ist Windows anders eingestellt,
    /// zeichnet Windows nach einem Wechsel sonst nur Text und Knöpfe neu, der Hintergrund
    /// bleibt, bis man ins Fenster klickt – Minimieren/Schließen waren so unsichtbar. Deshalb
    /// Farben fest setzen und den Rahmen neu zeichnen lassen. Mac: siehe `set_window_theme`.
    #[cfg_attr(not(windows), allow(unused_variables))]
    pub fn title_bar(&self, light: bool) {
        #[cfg(windows)]
        if let Some(h) = self.hwnd() {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Dwm::{
                DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE,
                DwmSetWindowAttribute,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
            };
            let hwnd = HWND(h as *mut _);
            let set = |attr: DWMWINDOWATTRIBUTE, v: u32| {
                // SAFETY: Zeiger auf einen lokalen u32, Größe passt zum Attribut.
                unsafe { DwmSetWindowAttribute(hwnd, attr, (&raw const v).cast(), 4) }
            };
            let _ = set(DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(!light));
            // COLORREF = 0x00BBGGRR, Farben aus `theme`: schwarze bzw. weiße Titelleiste,
            // passender Text, orangener Fensterrahmen. Windows 10 kennt diese Attribute nicht –
            // der Fehler wird ignoriert, dort reicht der Hell-/Dunkelmodus.
            let (caption, text) = if light { (0x00ff_ffff, 0x001a_1a1a) } else { (0x0000_0000, 0x00e6_e6e6) };
            let _ = set(DWMWA_CAPTION_COLOR, caption);
            let _ = set(DWMWA_TEXT_COLOR, text);
            let _ = set(DWMWA_BORDER_COLOR, 0x0000_8aff);
            // SAFETY: Das Hauptfenster lebt so lange wie die App.
            let _ = unsafe {
                SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
            };
        }
    }

    /// Holt den Tastaturfokus ins Yul-Fenster zurück (z. B. aus dem Servo-Kindfenster).
    pub fn focus(&self) {
        #[cfg(windows)]
        if let Some(h) = self.hwnd() {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
            // SAFETY: Das Hauptfenster lebt so lange wie die App.
            let _ = unsafe { SetFocus(Some(HWND(h as *mut _))) };
        }
        // Mac: winits Inhalts-View wieder zum Empfänger der Tastatur machen.
        #[cfg(target_os = "macos")]
        if let RawWindowHandle::AppKit(h) = self.0 {
            // SAFETY: Yuls Inhalts-View lebt so lange wie die App; Aufruf auf dem Hauptthread.
            let view: &objc2_app_kit::NSView = unsafe { h.ns_view.cast().as_ref() };
            if let Some(w) = view.window() {
                w.makeFirstResponder(Some(view));
            }
        }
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
    pub pool: Pool,
}

pub struct WebEngine {
    pub id: ViewId,
    /// Engine A ist Servo (eigener Prozess); ohne `yul-servo.exe` optional eine WebView2
    /// mit eigenem, isoliertem Profil als Platzhalter.
    pub kind: EngineKind,
    backend: Backend,
    events: Events,
    repaint: egui::Context,
    compiler: Rc<RefCell<Compiler>>,
}

enum Backend {
    Wry(Rc<WebView>),
    Servo(crate::servo_host::ServoView),
}

/// Ladezeiten der Seite (Navigation Timing, ms ab Navigationsbeginn der Engine) fürs Log:
/// zeigt, ob Zeit in DNS, Verbindung, Server oder im Seitenaufbau steckt.
const TIMING_SCRIPT: &str = r#"
(() => {
  if (window.top !== window) return;
  addEventListener('load', () => setTimeout(() => {
    const n = performance.getEntriesByType('navigation')[0];
    if (!n) return;
    const r = (x) => Math.round(x);
    const fcp = performance.getEntriesByName('first-contentful-paint')[0];
    window.ipc.postMessage('timing:' + JSON.stringify({
      redirect: r(n.redirectEnd - n.redirectStart),
      dns: r(n.domainLookupEnd - n.domainLookupStart),
      connect: r(n.connectEnd - n.connectStart),
      tls: n.secureConnectionStart > 0 ? r(n.connectEnd - n.secureConnectionStart) : 0,
      ttfb: r(n.responseStart),
      response: r(n.responseEnd),
      fcp: fcp ? r(fcp.startTime) : null,
      dcl: r(n.domContentLoadedEventEnd),
      load: r(n.loadEventStart),
      kb: r((n.transferSize || 0) / 1024),
      proto: n.nextHopProtocol || '',    }));
  }, 0));
})();
"#;

/// Init-Skripte, die jede Seite bekommt (in beiden Engines gleich). Unter Windows erkennen
/// die Engines die Tastenkürzel selbst – dort ohne Kürzel-Skript.
#[cfg(not(windows))]
pub const PAGE_SCRIPTS: [&str; 6] =
    [SHORTCUT_SCRIPT, compiler::COSMETIC_JS, SNAPSHOT_JS, HEALTH_JS, PREDICT_SCRIPT, TIMING_SCRIPT];
#[cfg(windows)]
pub const PAGE_SCRIPTS: [&str; 5] = [compiler::COSMETIC_JS, SNAPSHOT_JS, HEALTH_JS, PREDICT_SCRIPT, TIMING_SCRIPT];

/// Hat die WebView einen früheren Eintrag? Im Zweifel `true` (dann entscheidet `history.back()`).
fn can_go_back(view: &WebView) -> bool {
    #[cfg(windows)]
    {
        use wry::WebViewExtWindows;
        let mut can = windows::core::BOOL(1);
        // SAFETY: CanGoBack schreibt nur in die übergebene Variable.
        if unsafe { view.webview().CanGoBack(&mut can) }.is_ok() {
            return can.as_bool();
        }
        true
    }
    #[cfg(target_os = "macos")]
    {
        use wry::WebViewExtMacOS;
        // SAFETY: einfache Abfrage auf dem Hauptthread (Yul ruft das nur aus der UI auf).
        #[allow(unused_unsafe)]
        unsafe {
            view.webview().canGoBack()
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = view;
        true
    }
}

/// WebView2-Ereignisse, die eine Seite nicht vortäuschen kann:
/// - Yul-Kürzel aus `AcceleratorKeyPressed` (kommt vom Browserprozess, nicht aus der Seite;
///   die Seite bekommt die Taste nicht mehr zu sehen).
/// - Pop-ups aus `NewWindowRequested`: öffnen im selben Fenster, aber nur nach einem echten
///   Klick (`IsUserInitiated`) – sonst könnte jede Seite einen woandershin umleiten.
#[cfg(windows)]
fn events_win(view: &WebView, send: impl Fn(EngineEvent) + Clone + 'static) -> windows::core::Result<()> {
    use webview2_com::{AcceleratorKeyPressedEventHandler, NewWindowRequestedEventHandler};
    use windows::core::PWSTR;

    let open = send.clone();
    let popups = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut uri = PWSTR::null();
        let mut user = windows::core::BOOL::default();
        // SAFETY: Ausgabezeiger auf lokale Variablen; der String wird unten freigegeben.
        let url = unsafe {
            args.Uri(&mut uri)?;
            args.IsUserInitiated(&mut user)?;
            args.SetHandled(true)?;
            let s = uri.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(uri.0 as *const _));
            s
        };
        if user.as_bool() {
            open(EngineEvent::OpenUrl(url));
        } else {
            log::info!("Pop-up ohne Klick blockiert: {url:.200}");
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: Handler wird von der WebView gehalten, solange sie lebt.
    unsafe { view.webview().add_NewWindowRequested(&popups, &mut token)? };

    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
        COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
    use wry::WebViewExtWindows;

    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut vk = 0u32;
        let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        // SAFETY: Ausgabezeiger auf lokale Variablen; `args` gilt für die Dauer des Aufrufs.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut vk)?;
            args.PhysicalKeyStatus(&mut status)?;
        }
        if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
            return Ok(());
        }
        // Zustand der Zusatztasten zum Zeitpunkt dieses Tastendrucks (wie im WebView2-Beispiel
        // von Microsoft), nicht „jetzt“ – sonst gehen schnell getippte Kürzel verloren.
        // SAFETY: reine Abfragen ohne Zeiger.
        let held = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| unsafe { GetKeyState(i32::from(k.0)) } < 0;
        let Some(action) = crate::keys::from_vk(vk, held(VK_CONTROL), held(VK_SHIFT), held(VK_MENU)) else {
            return Ok(());
        };
        // SAFETY: wie oben.
        unsafe { args.SetHandled(true)? };
        // Gedrückt halten wiederholt die Taste – nur der erste Druck zählt.
        if !status.WasKeyDown.as_bool() {
            send(EngineEvent::Shortcut(action));
        }
        Ok(())
    }));
    // SAFETY: Handler wird vom Controller gehalten, solange die WebView lebt.
    unsafe { view.controller().add_AcceleratorKeyPressed(&handler, &mut token) }
}

/// Verarbeitet eine `window.ipc`-Nachricht einer Seite. `inject` spielt CSS zurück.
fn handle_ipc(id: ViewId, body: &str, comp: &RefCell<Compiler>, ctx: &egui::Context, send: &dyn Fn(EngineEvent), inject: &dyn Fn(&str)) {
    // Jede Seite kann IPC senden – nur bekannte Nachrichten annehmen, Eingaben begrenzen.
    // Tastenkürzel: unter Windows liefert sie die Engine selbst (siehe `keys`), eine
    // `key:`-Nachricht kann also nur von der Seite stammen. Auf dem Mac nur, wenn die Tasten
    // wirklich gedrückt sind.
    if let Some(name) = body.strip_prefix("key:") {
        #[cfg(target_os = "macos")]
        if let Some(action) = Action::from_ipc(name)
            && crate::keys::physically_pressed(action)
        {
            send(EngineEvent::Shortcut(action));
            return;
        }
        log::warn!("Seite [{id}] wollte ein Yul-Kürzel auslösen ({name:.20}) – ignoriert");
        return;
    }
    if body == "pane" {
        send(EngineEvent::Pointer);
        return;
    }
    if let Some(json) = body.strip_prefix("health:") {
        if json.len() < 4096 {
            send(EngineEvent::Health(json.to_owned()));
        }
        return;
    }
    if let Some(json) = body.strip_prefix("timing:") {
        if json.len() < 1024 {
            log::info!("Ladezeiten [{id}] in ms: {json}");
        }
        return;
    }
    if let Some(url) = body.strip_prefix("hover:") {
        if url.len() < 2048 {
            send(EngineEvent::Hover(url.to_owned()));
        }
        return;
    }
    if let Some(json) = body.strip_prefix("links:") {
        if let Ok(mut links) = serde_json::from_str::<Vec<String>>(json) {
            links.retain(|u| u.len() < 2048);
            links.truncate(100);
            send(EngineEvent::Links(links));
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
    if let Some(css) = css {
        inject(&compiler::inject_css_script(&css));
    }
}

impl WebEngine {
    /// Neue Ansicht in Servo (Engine A).
    pub fn new_servo(
        id: ViewId,
        host: Rc<crate::servo_host::ServoHost>,
        parent: &Parent,
        url: Option<&str>,
        visible: bool,
        shared: &Shared,
    ) -> Self {
        let view = crate::servo_host::ServoView::new(
            id,
            host,
            parent,
            url,
            visible,
            shared.events.clone(),
            shared.repaint.clone(),
        );
        Self {
            id,
            kind: EngineKind::A,
            backend: Backend::Servo(view),
            events: shared.events.clone(),
            repaint: shared.repaint.clone(),
            compiler: shared.compiler.clone(),
        }
    }

    /// `true`, wenn diese Ansicht in Servo läuft (und nicht im WebView2-Platzhalter).
    pub fn is_servo(&self) -> bool {
        matches!(self.backend, Backend::Servo(_))
    }

    /// Nachricht einer Servo-Seite (siehe [`EngineEvent::Ipc`]).
    pub fn on_ipc(&self, body: &str) {
        let (tx, ctx, id) = (self.events.clone(), self.repaint.clone(), self.id);
        let send = move |ev: EngineEvent| {
            let _ = tx.send((id, ev));
            ctx.request_repaint();
        };
        handle_ipc(self.id, body, &self.compiler, &self.repaint, &send, &|js| self.eval(js));
    }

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
        // Unter Windows meldet `compiler_win` neue Seiten schon bei NavigationStarting.
        #[cfg(not(windows))]
        let comp = shared.compiler.clone();
        let on_load = move |ev: PageLoadEvent, url: String| {
            #[cfg(not(windows))]
            if matches!(ev, PageLoadEvent::Started)
                && let Ok(mut c) = comp.try_borrow_mut()
            {
                c.begin_page(id, &url);
            }
            s(match ev {
                PageLoadEvent::Started => EngineEvent::LoadStarted(url),
                PageLoadEvent::Finished => EngineEvent::LoadFinished(url),
            });
        };
        let s = send.clone();
        let on_title = move |title: String| s(EngineEvent::Title(title));
        // Sprung zu einer vorgeladenen Seite: abbrechen, Yul blendet die fertige Seite ein.
        // Die vorgeladene Ansicht selbst darf ihre URL natürlich laden.
        let (s, pool) = (send.clone(), shared.pool.clone());
        let on_navigate = move |url: String| -> bool {
            let key = yul_core::predict::normalize(&url);
            match pool.try_borrow().ok().and_then(|p| p.get(&key).copied()) {
                Some(v) if v != id => {
                    s(EngineEvent::UsePrerender(url));
                    false
                }
                _ => true,
            }
        };
        // Pop-ups öffnen im selben Fenster. Unter Windows übernimmt das `events_win` (nur nach
        // echtem Klick); auf dem Mac lässt WebKit Pop-ups ohne Klick ohnehin nicht zu.
        #[cfg(not(windows))]
        let on_new_window = {
            let s = send.clone();
            move |url: String, _features| {
                s(EngineEvent::OpenUrl(url));
                NewWindowResponse::Deny
            }
        };

        // Die WebView existiert erst nach `build`; der IPC-Handler braucht sie aber, um CSS
        // zurückzuschicken. Deshalb ein schwacher Verweis, der danach gesetzt wird.
        let view_slot: Rc<OnceCell<Weak<WebView>>> = Rc::new(OnceCell::new());
        #[cfg(windows)]
        let send_keys = send.clone();

        let (comp, slot, ctx) = (shared.compiler.clone(), view_slot.clone(), shared.repaint.clone());
        let on_ipc = move |req: wry::http::Request<String>| {
            let inject = |js: &str| {
                if let Some(view) = slot.get().and_then(Weak::upgrade) {
                    let _ = view.evaluate_script(js);
                }
            };
            handle_ipc(id, req.body(), &comp, &ctx, &send, &inject);
        };

        let mut builder = WebViewBuilder::new_with_web_context(context)
            .with_bounds(Rect {
                position: LogicalPosition::new(0, 0).into(),
                size: LogicalSize::new(0, 0).into(),
            })
            .with_visible(visible);
        for script in PAGE_SCRIPTS {
            builder = builder.with_initialization_script_for_main_only(script, true);
        }
        let builder = builder
            .with_on_page_load_handler(on_load)
            .with_document_title_changed_handler(on_title)
            .with_navigation_handler(on_navigate)
            .with_ipc_handler(on_ipc)
            .with_devtools(cfg!(debug_assertions))
            .with_hotkeys_zoom(true)
            .with_clipboard(true)
            // Leere Startseite: Fokus bleibt in der Omnibox, damit man sofort tippen kann.
            .with_focused(url.is_some() && visible);
        #[cfg(not(windows))]
        let builder = builder.with_new_window_req_handler(on_new_window);
        // Mac-Inkognito: eigener WebKit-Speicher statt des normalen (siehe `private::mac`).
        #[cfg(target_os = "macos")]
        let builder = {
            use crate::private::mac::{store, Store};
            use wry::WebViewBuilderExtDarwin;
            match store() {
                Store::Default => builder,
                Store::Session(id) => builder.with_data_store_identifier(id),
                Store::Ephemeral => builder.with_incognito(true),
            }
        };

        let builder = match url {
            Some(url) => builder.with_url(url),
            None => builder.with_html(if crate::theme::is_light() { BLANK_PAGE_LIGHT } else { BLANK_PAGE }),
        };

        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            // Browser-Kürzel wie Strg+P bleiben aktiv; Yul-eigene fängt `events_win` vorher ab.
            builder.with_browser_accelerator_keys(true)
        };

        let view = Rc::new(
            builder
                .build_as_child(parent)
                .context("System-WebView (Engine B) konnte nicht erstellt werden")?,
        );
        let _ = view_slot.set(Rc::downgrade(&view));

        #[cfg(windows)]
        if let Err(e) = events_win(&view, send_keys) {
            log::error!("Tastenkürzel und Pop-ups in Engine B: {e}");
        }

        #[cfg(windows)]
        if let Err(e) = crate::compiler_win::install(&view, id, shared.compiler.clone()) {
            log::error!("Seiten-Compiler konnte nicht installiert werden: {e}");
        }
        #[cfg(target_os = "macos")]
        crate::compiler_mac::install(&view);

        Ok(Self {
            id,
            kind,
            backend: Backend::Wry(view),
            events: shared.events.clone(),
            repaint: shared.repaint.clone(),
            compiler: shared.compiler.clone(),
        })
    }

    /// Liest die Cookies dieser Engine (WebView2: alle, Servo: die für `target` geltenden);
    /// Ergebnis kommt als [`EngineEvent::Cookies`].
    pub fn read_cookies(&self, target: &str) {
        let view = match &self.backend {
            Backend::Servo(s) => return s.read_cookies(target),
            Backend::Wry(v) => v,
        };
        let (tx, ctx, id) = (self.events.clone(), self.repaint.clone(), self.id);
        let done = Box::new(move |cookies: Vec<Cookie>| {
            let _ = tx.send((id, EngineEvent::Cookies(cookies)));
            ctx.request_repaint();
        });
        #[cfg(windows)]
        crate::cookies_win::read_all(view, done);
        #[cfg(not(windows))]
        {
            let _ = view;
            done(Vec::new());
        }
    }

    /// Setzt Cookies (und löscht `removed`); gibt zurück, wie viele gesetzt wurden.
    pub fn write_cookies(&self, cookies: &[Cookie], removed: &[Cookie]) -> usize {
        let view = match &self.backend {
            Backend::Servo(s) => return s.write_cookies(cookies, removed),
            Backend::Wry(v) => v,
        };
        #[cfg(windows)]
        return crate::cookies_win::write(view, cookies, removed);
        #[cfg(not(windows))]
        {
            let _ = (view, cookies, removed);
            0
        }
    }

    pub fn navigate(&self, url: &str) {
        match &self.backend {
            Backend::Wry(v) => {
                if let Err(e) = v.load_url(url) {
                    log::warn!("load_url({url}) fehlgeschlagen: {e}");
                }
            }
            Backend::Servo(s) => s.navigate(url),
        }
    }

    pub fn eval(&self, js: &str) {
        match &self.backend {
            Backend::Wry(v) => {
                if let Err(e) = v.evaluate_script(js) {
                    log::warn!("evaluate_script: {e}");
                }
            }
            Backend::Servo(s) => s.eval(js),
        }
    }

    /// Nimmt Screenshot und Seitenzustand auf; das Ergebnis kommt als
    /// [`EngineEvent::Captured`] zurück.
    pub fn capture(&self, with_images: bool) {
        let view = match &self.backend {
            Backend::Servo(s) => return s.capture(with_images),
            Backend::Wry(v) => v,
        };
        let (tx, ctx, id) = (self.events.clone(), self.repaint.clone(), self.id);
        let done = move |cap: Capture| {
            let _ = tx.send((id, EngineEvent::Captured(Box::new(cap))));
            ctx.request_repaint();
        };
        #[cfg(windows)]
        crate::snapshot_win::capture(view, with_images, Box::new(done));
        #[cfg(target_os = "macos")]
        crate::snapshot_mac::capture(view, with_images, Box::new(done));
        // Andere Systeme: nur der Seitenzustand, ohne Bilder.
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = with_images;
            let url = view.url().unwrap_or_default();
            let started = std::time::Instant::now();
            let once = std::sync::Mutex::new(Some(done));
            let send = move |state: Option<PageState>| {
                if let Some(done) = once.lock().ok().and_then(|mut d| d.take()) {
                    done(Capture { url: url.clone(), state, took: started.elapsed(), ..Capture::default() });
                }
            };
            let send = std::sync::Arc::new(send);
            let cb = std::sync::Arc::clone(&send);
            if let Err(e) = view.evaluate_script_with_callback(yul_core::snapshot::CAPTURE_JS, move |json| cb(PageState::parse(&json))) {
                log::warn!("Snapshot: Seitenzustand nicht lesbar: {e}");
                send(None);
            }
        }
    }

    /// Setzt Position und Größe in logischen Pixeln (relativ zum Fenster-Inhalt).
    pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
        match &self.backend {
            Backend::Wry(v) => {
                let r = Rect {
                    position: LogicalPosition::new(x as f64, y as f64).into(),
                    size: LogicalSize::new(w.max(0.0) as f64, h.max(0.0) as f64).into(),
                };
                if let Err(e) = v.set_bounds(r) {
                    log::warn!("set_bounds fehlgeschlagen: {e}");
                }
            }
            Backend::Servo(s) => s.set_bounds(x, y, w, h),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        match &self.backend {
            Backend::Wry(v) => drop(v.set_visible(visible)),
            Backend::Servo(s) => s.set_visible(visible),
        }
    }

    pub fn focus(&self) {
        match &self.backend {
            Backend::Wry(v) => drop(v.focus()),
            Backend::Servo(s) => s.focus(),
        }
    }

    /// Gibt den Tastaturfokus an das Yul-Fenster (egui) zurück.
    pub fn focus_shell(&self, parent: Option<Parent>) {
        match &self.backend {
            Backend::Wry(v) => drop(v.focus_parent()),
            Backend::Servo(_) => {
                if let Some(p) = parent {
                    p.focus();
                }
            }
        }
    }

    /// Einen Schritt zurück. `false` = die Ansicht hat sicher keinen früheren Eintrag
    /// (Servo prüft das selbst und meldet dann [`EngineEvent::NoBack`]).
    pub fn back(&self) -> bool {
        match &self.backend {
            Backend::Wry(v) => {
                if !can_go_back(v) {
                    return false;
                }
                drop(v.evaluate_script("history.back()"));
                true
            }
            Backend::Servo(s) => {
                s.back();
                true
            }
        }
    }

    pub fn forward(&self) {
        match &self.backend {
            Backend::Wry(v) => drop(v.evaluate_script("history.forward()")),
            Backend::Servo(s) => s.forward(),
        }
    }

    pub fn reload(&self) {
        match &self.backend {
            Backend::Wry(v) => drop(v.reload()),
            Backend::Servo(s) => s.reload(),
        }
    }

    pub fn clear_browsing_data(&self) -> Result<()> {
        match &self.backend {
            Backend::Wry(v) => v.clear_all_browsing_data().context("Browserdaten löschen"),
            Backend::Servo(s) => {
                s.clear_browsing_data();
                Ok(())
            }
        }
    }
}

/// Leere Startseite – lädt sofort, passt zur Ansicht (dunkel bzw. hell, siehe `theme`).
const BLANK_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Yul</title>\
<style>html{background:#000;color-scheme:dark}</style>";
const BLANK_PAGE_LIGHT: &str = "<!doctype html><meta charset=utf-8><title>Yul</title>\
<style>html{background:#fff;color-scheme:light}</style>";
