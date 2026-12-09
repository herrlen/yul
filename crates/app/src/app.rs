//! Die Yul-Shell: ein Fenster, eine Omnibox, darunter die Seite.
//!
//! Keine Tabs (Punkt 4): Wer über die Omnibox, ein Popup oder den Stapel woanders hingeht,
//! parkt die aktuelle Seite als Snapshot. Ein Eintrag im Stapel entspricht einem „Tab“;
//! Link-Klicks innerhalb der Seite bleiben im selben Eintrag.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use egui::{Color32, Key, Modifiers, RichText};
use yul_core::compiler::party::site_of_url;
use yul_core::compiler::{self, Compiler, FilterUpdate, ListStore};
use yul_core::cookies::{self, Cookie, CookieVault};
use yul_core::router::{self, EngineKind, Fallback, Health, Route, Router};
use yul_core::snapshot::{self, LiveReason, MAX_LIVE, SnapshotFiles};
use yul_core::{HistoryEntry, Settings, Snapshot, Store, omnibox};
use wry::WebContext;

use crate::engine::{Capture, EngineEvent, Parent, Pool, Shared, ViewId, WebEngine};

// Vorlade-Pool (Phase 5).
mod ai;
mod dwell;
mod index;
mod localai;
mod power;
mod prerender;
mod split;
use ai::{AiKind, AiPanel};
use power::PowerWatch;
use prerender::{Adopt, PoolStats, Prerender, Signals};
use crate::keys::{self, Action};
use crate::servo_host::ServoHost;
use crate::stack::{self, Stack, StackAction};
use crate::theme;
use crate::updater::Updater;

const BAR_HEIGHT: f32 = 40.0;
const SUGGESTION_HEIGHT: f32 = 28.0;
const MAX_SUGGESTIONS: usize = 6;
/// Knöpfe mit gezeichnetem Symbol (Zurück, Vor, „+“, „4 Fenster“, „☰“).
const ICON_SIZE: f32 = 28.0;
const MENU_WIDTH: f32 = 300.0;
const MENU_ITEM_HEIGHT: f32 = 30.0;
const MENU_ITEMS: usize = 6;
const MENU_PADDING: f32 = 4.0;
/// Zeile mit der Versionsnummer unter den Menüeinträgen.
const MENU_VERSION_HEIGHT: f32 = 20.0;

/// Eintrag im Menü „☰“.
enum MenuPick {
    NewPage,
    Action(Action),
    /// Fenster im anderen Modus (privat ↔ normal) öffnen.
    OtherWindow,
    /// Vier Fenster auf dem Bildschirm verteilen bzw. zurück zu einem.
    FourWindows,
    Help,
}

/// Setting-Schlüssel: Eintrag, der zuletzt angezeigt wurde (für den Start).
const K_CURRENT: &str = "current_snapshot";
/// Nach dem Laden einer Seite wird ihr Snapshot einmal und dann regelmäßig aufgefrischt,
/// damit auch beim Beenden ein aktueller Stand da ist.
const AUTO_CAPTURE_FIRST: Duration = Duration::from_millis(1500);
const AUTO_CAPTURE_EVERY: Duration = Duration::from_secs(30);
const LIVE_CHECK_EVERY: Duration = Duration::from_secs(60);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);
/// Überblendung auf die Live-Seite: so lange nach dem Zurückschreiben des Zustands warten.
const REVEAL_SETTLE: Duration = Duration::from_millis(120);
/// Spätestens dann wird die Live-Seite gezeigt, auch wenn sie noch lädt.
const REVEAL_DEADLINE: Duration = Duration::from_secs(6);
/// Setting-Schlüssel: Engine A durch eine isolierte WebView2 ersetzen (bis Servo baubar ist).
const K_STAND_IN: &str = "engine_a_stand_in";
/// So lange wird beim Engine-Wechsel höchstens auf die Cookies der bisherigen Engine gewartet.
const COOKIE_READ_TIMEOUT: Duration = Duration::from_millis(1500);

/// Was statt der Seite angezeigt wird. Die WebView ist ein natives Kindfenster und liegt
/// immer über egui – Overlays blenden sie deshalb aus.
enum Overlay {
    None,
    Settings(Box<Settings>),
    Debug,
    Stack(Box<Stack>),
    /// Kurzer Hinweis.
    Notice(&'static str),
    /// Zusammenfassung oder Antwort der KI.
    Ai(Box<AiPanel>),
    /// Einmaliger Hinweis vor dem ersten Senden im Web-Modus.
    AiConsent(AiKind),
    /// Lokales Modell herunterladen und einrichten.
    LocalAi(Box<localai::SetupView>),
    /// Hilfe aus dem Menü: Leiste, Engines, Tastenkürzel.
    Help,
}

/// Eine WebView und der Stapel-Eintrag, den sie zeigt.
struct Page {
    engine: WebEngine,
    snap: Option<i64>,
    url: String,
    title: String,
    loading: bool,
    /// Live geparkt (unsichtbar, läuft weiter).
    live: Option<LiveReason>,
    live_checked: Instant,
    /// Warum die Seite in ihrer Engine läuft.
    route: Route,
    /// Wann die Heuristik prüft, ob die Seite in Engine A funktioniert.
    health_at: Option<Instant>,
    /// Unsichtbar vorgeladen (noch kein Stapel-Eintrag, zählt nicht im Verlauf).
    prerender: Option<Prerender>,
    /// Stapel-Eintrag der Seite, von der aus diese Ansicht eingeblendet wurde (Vorladung):
    /// Die Ansicht hat deren Verlauf nicht – „Zurück“ am Anfang holt diesen Eintrag zurück.
    back_to: Option<i64>,
}

/// Ergebnis der letzten Aufnahme der sichtbaren Seite.
struct Fresh {
    view: ViewId,
    at: Instant,
    live: Option<LiveReason>,
}

/// Was nach dem Auffrischen des Snapshots passieren soll.
enum Then {
    Open(String),
    /// Neue leere Seite („+“, Strg+T).
    Blank,
    /// Aktuellen Eintrag in der anderen Engine neu laden (Strg+E oder Heuristik).
    Switch(EngineKind, Route),
}

/// Eine Navigation mit feststehender Engine. Wechselt sie die Engine, wartet sie erst auf die
/// Cookies der bisherigen (siehe [`PendingGo`]).
struct Go {
    url: String,
    kind: EngineKind,
    route: Route,
    entry: GoEntry,
    started: Instant,
}

enum GoEntry {
    /// Neuer Stapel-Eintrag.
    New,
    /// Eintrag aus dem Stapel zurückholen.
    Restore(i64),
    /// Aktuellen Eintrag in der anderen Engine neu laden (wird nicht geparkt).
    Switch(i64),
}

struct PendingGo {
    go: Go,
    /// WebView, deren Cookies gerade gelesen werden.
    source: ViewId,
}

/// Letzter Cookie-Sync (Debug-Panel).
struct SyncInfo {
    site: String,
    read: usize,
    set: usize,
    removed: usize,
    took: Duration,
}

/// Screenshot, der beim Wiederherstellen sofort gezeigt wird, bis die Seite fertig ist.
struct Reveal {
    texture: egui::TextureHandle,
    started: Instant,
    shown: bool,
    /// Beim Programmstart (zählt als Kaltstart-Metrik, nicht als Wiederherstellung).
    startup: bool,
    ready_at: Option<Instant>,
}

pub struct Yul {
    /// Surf-Daten: Verlauf, Stapel, Cookies, Lernlisten. Im Inkognito-Modus nur im Arbeitsspeicher.
    store: Store,
    /// Einstellungen – immer in der Profildatei (ohne Inkognito dieselbe Datei wie `store`).
    profile: Store,
    settings: Settings,
    /// Inkognito-Modus dieser Sitzung (Umschalten gilt erst ab dem nächsten Start).
    private: bool,
    data_dir: PathBuf,
    /// Website-Daten (WebView2, Servo, Snapshots): `data_dir`, im Inkognito-Modus ein
    /// Ordner, der beim Beenden gelöscht wird (siehe [`crate::private`]).
    web_dir: PathBuf,
    /// Menü „☰“ ist aufgeklappt.
    menu_open: bool,
    /// Rechte Kante des Menüknopfs (dort richtet sich das Menü aus).
    menu_anchor: f32,
    egui_ctx: egui::Context,

    /// Geteilte Ansicht: Ansichten in Feld-Reihenfolge (leer = eine Seite, sonst 2–4,
    /// darunter immer `active`). Siehe `split.rs`.
    split: Vec<ViewId>,
    /// Inhaltsbereich je Feld (ohne Kopfzeile), im letzten Frame berechnet.
    pane_rects: Vec<(ViewId, egui::Rect)>,
    /// Zuletzt gesetzte Lage und Sichtbarkeit der nicht aktiven Felder.
    side_state: HashMap<ViewId, ([f32; 4], bool)>,

    // Reihenfolge wichtig: WebViews vor ihrem WebContext freigeben.
    pages: Vec<Page>,
    web_context: Option<Box<WebContext>>,
    /// Profil von Engine A (Platzhalter), erst bei Bedarf angelegt.
    web_context_a: Option<Box<WebContext>>,
    /// Engine A: `yul-servo.exe`, falls vorhanden; der Prozess startet beim ersten Bedarf.
    servo_exe: Option<std::path::PathBuf>,
    servo: Option<Rc<ServoHost>>,
    /// WebView2-Platzhalter statt Servo (Debug-Schalter).
    stand_in: bool,
    servo_crashes: u32,
    parent: Option<Parent>,
    active: ViewId,
    next_view: ViewId,
    engine_error: Option<String>,
    events_tx: Sender<(ViewId, EngineEvent)>,
    events_rx: Receiver<(ViewId, EngineEvent)>,

    omnibox: String,
    omnibox_id: egui::Id,
    editing: bool,
    select_all_pending: bool,
    suggestions: Vec<HistoryEntry>,
    selected: Option<usize>,

    // Spiegel der sichtbaren Seite.
    current_url: String,
    title: String,
    loading: bool,

    overlay: Overlay,
    last_bounds: Option<[f32; 4]>,
    webview_visible: bool,
    window_focused: bool,
    /// Seit wann das Yul-Fenster (nicht die Seite) den Fokus hat.
    shell_focus_since: Option<Instant>,

    // Snapshots (Phase 3).
    snap_files: Option<SnapshotFiles>,
    current: Option<i64>,
    fresh: Option<Fresh>,
    capturing: HashMap<ViewId, Instant>,
    then: Option<Then>,
    /// Stapel ist offen, aber die Seite bleibt sichtbar, bis ihr Screenshot fertig ist.
    hold_page: bool,
    reveal: Option<Reveal>,
    pending_restore: Option<(ViewId, String)>,
    startup_snapshot: Option<Snapshot>,
    auto_capture_at: Option<Instant>,
    last_expire: Option<Instant>,

    // Zwei Engines (Phase 4).
    router: Router,
    vault: CookieVault,
    pending_go: Option<PendingGo>,
    last_sync: Option<SyncInfo>,
    switches: u32,

    // Seiten-Compiler (Phase 2).
    compiler: Rc<RefCell<Compiler>>,
    filter_rx: Receiver<FilterUpdate>,
    filter_force: Sender<()>,
    filter_status: String,
    /// Gibt es eine kompilierte Engine vom letzten Lauf? Dann wartet der Start kurz darauf.
    filter_cache: bool,
    filters_ready: Option<Duration>,

    // Vorlade-Pool (Phase 5).
    pool: Pool,
    signals: Signals,
    pool_dirty: bool,
    pool_stats: PoolStats,
    /// Lage der Seite (ohne Vorschlagsliste) – für unsichtbar vorgeladene Ansichten.
    page_bounds: Option<[f32; 4]>,
    /// Ansichten, die im nächsten Frame geschlossen werden.
    close_later: Vec<ViewId>,
    /// Gerade eingeblendete Vorladung (Buchführung folgt nach dem Sichtbarschalten).
    adopt: Option<Adopt>,
    /// Akku, Energiesparmodus, getaktete Verbindung → Pool = 0.
    power: PowerWatch,
    /// Verweildauer der sichtbaren Seite (für den Stapel).
    dwell: yul_core::dwell::Dwell,

    /// Auto-Update; nach Klick auf „Update“ startet Yul beim Beenden neu.
    updater: Updater,
    restart_on_exit: bool,

    /// Eingabefeld für den API-Key (Web-Modus); wird beim Speichern in die Keychain geschrieben.
    ai_key_input: String,
    ai_key_saved: bool,
    /// Suchindex des Stapels (Embeddings im Hintergrund).
    indexer: index::Indexer,
    /// Server des von Yul heruntergeladenen Modells (nur im Lokal-Modus).
    local_servers: localai::LocalServers,

    // Messwerte für das Debug-Panel.
    t0: Instant,
    frames: u64,
    /// Fenstergröße einmalig an den Bildschirm angepasst (siehe `fit_window_to_monitor`).
    window_fitted: bool,
    omnibox_ready: Option<Duration>,
    engine_ready: Option<Duration>,
    first_paint_snapshot: Option<Duration>,
    navigations: u64,
    nav_started: Option<Instant>,
    last_load: Option<Duration>,
    last_restore: Option<Duration>,
    last_capture: Option<Duration>,
    restores: u32,
    /// Mit `--tile` gestartet: im ersten Frame in dieses Viertel des Bildschirms rücken.
    tile_at: Option<crate::tile::Area>,
    /// Gehört zu den 4 Fenstern einer Aufteilung (Knopf zeigt dann „zurück zu einem“).
    tile_group: Option<crate::tile::Group>,
    /// Zuletzt angewandte Ansicht (Einstellung, Systemfarbe) – bei Änderung neu einfärben.
    applied_look: (yul_core::Appearance, bool),
}

impl Yul {
    pub fn new(cc: &eframe::CreationContext<'_>, t0: Instant) -> Self {
        let data_dir = data_dir();
        let db = yul_core::profile::db_file(&data_dir);
        let open_db = || {
            Store::open(&db).unwrap_or_else(|e| {
                log::error!("Datenbank nicht verfügbar, nutze In-Memory: {e:#}");
                Store::open_in_memory().expect("In-Memory-SQLite")
            })
        };
        let profile = open_db();
        let mut settings = Settings::load(&profile).unwrap_or_default();
        // `--private`/`--normal` (Schild „privat“ öffnet so ein Fenster im anderen Modus),
        // sonst die Einstellung.
        let private = window_mode_arg().unwrap_or(settings.private_mode);
        if private {
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Title("Yul – privat".into()));
        }
        // Reste abgestürzter Inkognito-Sitzungen weg, egal in welchem Modus Yul jetzt startet.
        crate::private::remove_stale(&data_dir);
        #[cfg(target_os = "macos")]
        crate::private::mac::init(private);
        let (store, web_dir) = if private {
            // Gespeicherte Daten aus Sitzungen ohne Inkognito bleiben liegen, werden aber nicht
            // benutzt – auch nicht die zuletzt geöffnete Seite.
            settings.last_url.clear();
            let dir = crate::private::session_dir(&data_dir);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                log::error!("Inkognito-Ordner {} anlegen: {e}", dir.display());
            }
            log::info!("Inkognito: Surf-Daten nur bis zum Beenden ({})", dir.display());
            (Store::open_in_memory().expect("In-Memory-SQLite"), dir)
        } else {
            (open_db(), data_dir.clone())
        };
        let settings_appearance = settings.appearance;
        theme::apply(&cc.egui_ctx, wants_light(settings_appearance, &cc.egui_ctx));
        set_window_theme(&cc.egui_ctx, settings_appearance);

        let (events_tx, events_rx) = mpsc::channel();

        let mut comp = Compiler::new(settings.compiler_enabled, settings.script_budget_kb);
        comp.set_full_load_sites(store.full_load_sites().unwrap_or_default());
        let (filter_tx, filter_rx) = mpsc::channel();
        let (filter_force, force_rx) = mpsc::channel();
        let mut filter_cache = false;
        match ListStore::new(data_dir.join("filters")) {
            Ok(lists) => {
                filter_cache = lists.has_cache();
                let ctx = cc.egui_ctx.clone();
                compiler::lists::spawn_updater(lists, filter_tx, force_rx, move || ctx.request_repaint());
            }
            Err(e) => log::error!("Filterlisten-Ordner: {e:#}"),
        }
        #[cfg(target_os = "macos")]
        {
            let ctx = cc.egui_ctx.clone();
            crate::compiler_mac::init(data_dir.join("filters"), std::sync::Arc::new(move || ctx.request_repaint()));
        }

        let snap_files = SnapshotFiles::new(web_dir.join("snapshots"))
            .map_err(|e| log::error!("Snapshot-Ordner: {e:#}"))
            .ok();
        // Neues Fenster aus „4 Fenster“: startet leer statt mit der zuletzt offenen Seite
        // (die zeigt schon das Fenster, aus dem es kam).
        let tile_at = crate::tile::arg();
        let tile_group = crate::tile::group_arg().and_then(|id| crate::tile::Group::join(&data_dir, &id, &cc.egui_ctx));
        if tile_at.is_some() {
            settings.last_url.clear();
        }
        // Beim Start den zuletzt angezeigten Eintrag zurückholen (mit Screenshot).
        let startup_snapshot = if settings.restore_last_page && tile_at.is_none() {
            store
                .get_setting(K_CURRENT)
                .ok()
                .flatten()
                .and_then(|v| v.parse().ok())
                .and_then(|id| store.snapshot(id).ok().flatten())
        } else {
            None
        };
        let current_url = match &startup_snapshot {
            Some(s) => s.url.clone(),
            None => settings.start_url().unwrap_or_default().to_owned(),
        };

        // Engine-Router: Engine A ist Servo (yul-servo.exe neben Yul) oder – per
        // Debug-Schalter – der WebView2-Platzhalter. Ohne beides geht alles an Engine B.
        let stand_in = profile.get_setting(K_STAND_IN).ok().flatten().as_deref() == Some("1");
        let servo_exe = crate::servo_host::find_exe();
        match &servo_exe {
            Some(p) => log::info!("Engine A: Servo ({})", p.display()),
            None => log::info!("Engine A: yul-servo.exe nicht gefunden"),
        }
        let extra_compat = std::fs::read_to_string(data_dir.join("compat.json")).ok();
        let router = Router::new(stand_in || servo_exe.is_some(), &store, extra_compat.as_deref());
        // Cookie-Master-Store: Sitzungs-Cookies gelten nur für eine Sitzung.
        let _ = store.delete_session_cookies();
        let vault = match crate::keychain::cookie_key() {
            Ok(key) => CookieVault::new(&key),
            Err(e) => {
                log::error!("Keychain: {e:#} – Cookie-Master-Store gilt nur für diese Sitzung");
                CookieVault::new(&CookieVault::generate_key())
            }
        };

        Self {
            compiler: Rc::new(RefCell::new(comp)),
            filter_rx,
            filter_force,
            filter_status: String::new(),
            filter_cache,
            filters_ready: None,
            pool: Pool::default(),
            signals: Signals::default(),
            pool_dirty: false,
            pool_stats: PoolStats::default(),
            page_bounds: None,
            close_later: Vec::new(),
            adopt: None,
            power: PowerWatch::start(cc.egui_ctx.clone()),
            dwell: yul_core::dwell::Dwell::new(),
            updater: Updater::start(cc.egui_ctx.clone()),
            restart_on_exit: false,
            ai_key_input: String::new(),
            ai_key_saved: crate::keychain::has_ai_key(),
            indexer: index::Indexer::default(),
            local_servers: localai::LocalServers::default(),
            omnibox: current_url.clone(),
            current_url,
            store,
            profile,
            settings,
            private,
            data_dir,
            web_dir,
            menu_open: false,
            menu_anchor: 0.0,
            egui_ctx: cc.egui_ctx.clone(),
            split: Vec::new(),
            pane_rects: Vec::new(),
            side_state: HashMap::new(),
            pages: Vec::new(),
            web_context: None,
            web_context_a: None,
            servo_exe,
            servo: None,
            stand_in,
            servo_crashes: 0,
            parent: None,
            active: 0,
            next_view: 1,
            engine_error: None,
            events_tx,
            events_rx,
            omnibox_id: egui::Id::unique("yul-omnibox"),
            editing: false,
            select_all_pending: false,
            suggestions: Vec::new(),
            selected: None,
            title: String::new(),
            loading: false,
            overlay: Overlay::None,
            last_bounds: None,
            webview_visible: true,
            window_focused: true,
            shell_focus_since: Some(Instant::now()),
            snap_files,
            current: None,
            fresh: None,
            capturing: HashMap::new(),
            then: None,
            hold_page: false,
            reveal: None,
            pending_restore: None,
            startup_snapshot,
            auto_capture_at: None,
            last_expire: None,
            router,
            vault,
            pending_go: None,
            last_sync: None,
            switches: 0,
            t0,
            frames: 0,
            window_fitted: false,
            omnibox_ready: None,
            engine_ready: None,
            first_paint_snapshot: None,
            navigations: 0,
            nav_started: None,
            last_load: None,
            last_restore: None,
            last_capture: None,
            restores: 0,
            tile_at,
            tile_group,
            applied_look: (settings_appearance, theme::is_light()),
        }
    }

    // ---------- WebViews ----------

    fn page(&self, view: ViewId) -> Option<&Page> {
        self.pages.iter().find(|p| p.engine.id == view)
    }

    fn page_mut(&mut self, view: ViewId) -> Option<&mut Page> {
        self.pages.iter_mut().find(|p| p.engine.id == view)
    }

    fn active_page(&self) -> Option<&Page> {
        self.page(self.active)
    }

    fn with_engine(&self, f: impl FnOnce(&WebEngine)) {
        if let Some(p) = self.active_page() {
            f(&p.engine);
        }
    }

    /// Tastaturfokus von der Seite zurück ins Yul-Fenster.
    fn focus_shell(&self) {
        let parent = self.parent;
        self.with_engine(|e| e.focus_shell(parent));
    }

    fn engine_ready(&self) -> bool {
        !self.pages.is_empty()
    }

    fn shared(&self) -> Shared {
        Shared {
            events: self.events_tx.clone(),
            repaint: self.egui_ctx.clone(),
            compiler: self.compiler.clone(),
            pool: self.pool.clone(),
        }
    }

    /// Legt eine weitere WebView in Engine `kind` an.
    fn create_view(&mut self, url: Option<&str>, visible: bool, kind: EngineKind, route: Route) -> anyhow::Result<ViewId> {
        let shared = self.shared();
        let parent = self.parent.ok_or_else(|| anyhow::anyhow!("kein Fenster"))?;
        if kind == EngineKind::A && !self.stand_in {
            let host = self.servo_host(parent)?;
            let id = self.next_view;
            let engine = WebEngine::new_servo(id, host, &parent, url, visible, &shared);
            return Ok(self.push_page(engine, url, route));
        }
        let context = match kind {
            EngineKind::B => self.web_context.as_mut().ok_or_else(|| anyhow::anyhow!("kein WebContext"))?,
            // Platzhalter: eigenes WebView2-Profil – getrennte Cookies wie bei einer echten
            // zweiten Engine.
            EngineKind::A => self
                .web_context_a
                .get_or_insert_with(|| Box::new(WebContext::new(Some(self.web_dir.join("webview-a"))))),
        };
        let id = self.next_view;
        let engine = WebEngine::new(id, kind, &parent, context, url, visible, &shared)?;
        Ok(self.push_page(engine, url, route))
    }

    fn push_page(&mut self, engine: WebEngine, url: Option<&str>, route: Route) -> ViewId {
        let id = engine.id;
        self.next_view += 1;
        self.pages.push(Page {
            engine,
            snap: None,
            url: url.unwrap_or_default().to_owned(),
            title: String::new(),
            loading: url.is_some(),
            live: None,
            live_checked: Instant::now(),
            route,
            health_at: None,
            prerender: None,
            back_to: None,
        });
        id
    }

    /// Der laufende Servo-Prozess; startet ihn bei Bedarf (neu).
    fn servo_host(&mut self, parent: Parent) -> anyhow::Result<Rc<ServoHost>> {
        if let Some(h) = self.servo.as_ref().filter(|h| h.alive()) {
            return Ok(h.clone());
        }
        let exe = self.servo_exe.clone().ok_or_else(|| anyhow::anyhow!("yul-servo.exe fehlt"))?;
        // Mac: kein Elternfenster für den Servo-Prozess (0) – die Ansichten hängt Yul selbst ein.
        #[cfg(target_os = "macos")]
        let hwnd = {
            let _ = parent;
            0
        };
        #[cfg(not(target_os = "macos"))]
        let hwnd = parent.hwnd().ok_or_else(|| anyhow::anyhow!("kein Fenster-Handle"))?;
        // Dieselben Seiten-Skripte wie in WebView2, dazu das Consent-Ablehnen (dort über den
        // Compiler eingehängt).
        // Servo führt Nutzerskripte im selben Dokument mehrfach aus (gemessen: 24× auf einer
        // DuckDuckGo-Seite) – sonst kämen z. B. Tastenkürzel vielfach an. Daher je Skript ein
        // Merker, der nur den ersten Lauf durchlässt (die Skripte sind IIFEs, der Block ändert
        // ihre Bedeutung nicht).
        let scripts: Vec<String> = crate::engine::PAGE_SCRIPTS
            .iter()
            .chain([&compiler::CONSENT_JS])
            .enumerate()
            .map(|(i, s)| format!("if (!window.__yulOnce{i}) {{ window.__yulOnce{i} = true;\n{s}\n}}"))
            .collect();
        let scripts: Vec<&str> = scripts.iter().map(String::as_str).collect();
        let host = ServoHost::spawn(
            &exe,
            hwnd,
            &self.web_dir.join("servo"),
            &self.data_dir,
            self.events_tx.clone(),
            self.egui_ctx.clone(),
            &scripts,
        )?;
        // Filter vor der ersten Ansicht einstellen (danach gleicht jeder Frame ab).
        host.sync_compiler(&self.compiler.borrow(), &self.data_dir.join("filters"));
        self.servo = Some(host.clone());
        Ok(host)
    }

    /// Servo ist abgestürzt: betroffene Seiten verlieren ihre Ansicht, die sichtbare wechselt
    /// zu Engine B (wie bei der Heuristik, mit Lerneintrag).
    fn on_servo_crashed(&mut self, view: ViewId, reason: &str) {
        self.servo_crashes += 1;
        log::error!("Servo abgestürzt [{view}]: {reason}");
        let host_dead = view == crate::servo_host::HOST_VIEW;
        if host_dead {
            self.servo = None;
        }
        // Andere Felder der geteilten Ansicht mit Servo sind jetzt leer: schließen.
        let dead: Vec<ViewId> = self
            .split
            .iter()
            .copied()
            .filter(|v| *v != self.active && (host_dead || *v == view))
            .filter(|v| self.page(*v).is_some_and(|p| p.engine.is_servo()))
            .collect();
        for v in dead {
            self.close_pane(v);
        }
        let Some(p) = self.active_page() else { return };
        let hit = p.engine.is_servo() && (host_dead || p.engine.id == view);
        if !hit {
            return;
        }
        let url = p.url.clone();
        if is_web(&url)
            && let Err(e) = self.router.learn(&self.store, &url, EngineKind::B)
        {
            log::warn!("Lernliste: {e:#}");
        }
        self.pending_go = None;
        self.leave_then(Then::Switch(EngineKind::B, Route::Fallback(Fallback::Crash)));
    }

    fn close_page(&mut self, view: ViewId) {
        // Felder der geteilten Ansicht schließt nur `close_pane`.
        if view == self.active || self.split.contains(&view) {
            return;
        }
        self.pages.retain(|p| p.engine.id != view);
        self.capturing.remove(&view);
        self.compiler.borrow_mut().drop_view(view);
        log::debug!("WebView {view} geschlossen");
    }

    /// Macht `view` zur sichtbaren WebView.
    fn activate(&mut self, view: ViewId) {
        if view == self.active {
            return;
        }
        // Geteilte Ansicht: Eine neue Ansicht (Navigation, Engine-Wechsel, Vorladung) übernimmt
        // das Feld der bisherigen. Ist sie schon ein Feld, wechselt nur das aktive Feld – die
        // bisherige bleibt dann sichtbar.
        let old_stays = match self.split.iter().position(|v| *v == self.active) {
            Some(k) if !self.split.contains(&view) => {
                self.split[k] = view;
                false
            }
            Some(_) => true,
            None => false,
        };
        self.side_state.remove(&self.active);
        self.side_state.remove(&view);
        if let Some(old) = self.active_page()
            && !old_stays
        {
            // Fokus vorher abgeben: Windows gibt ihn sonst beim nächsten Aktivieren des Fensters
            // an die unsichtbare WebView zurück, und Tastatureingaben verschwinden dort.
            old.engine.focus_shell(self.parent);
            old.engine.set_visible(false);
        }
        self.active = view;
        self.compiler.borrow_mut().set_current_view(view);
        self.webview_visible = false;
        self.last_bounds = None;
        if let Some(p) = self.page(view) {
            let (url, title, loading) = (p.url.clone(), p.title.clone(), p.loading);
            self.title = title;
            self.loading = loading;
            self.set_current_url(url);
        }
    }

    /// Die erste WebView wird erst nach dem ersten gezeichneten Frame erzeugt: so ist die
    /// Omnibox sofort benutzbar, und das Hochfahren von WebView2 kostet keine Startzeit.
    fn ensure_engine(&mut self, frame: &eframe::Frame) {
        if self.engine_ready() || self.engine_error.is_some() || self.frames < 2 {
            return;
        }
        let snap = self.startup_snapshot.clone();
        let start = match &snap {
            Some(s) => Some(s.url.clone()),
            None => self.settings.start_url().map(str::to_owned),
        };
        // Liegt eine kompilierte Filter-Engine bereit, kurz auf sie warten, damit schon die
        // erste Seite gefiltert wird. Ohne Cache (Erststart) wird nicht gewartet.
        let waiting_for_filters = start.is_some()
            && self.filter_cache
            && self.filters_ready.is_none()
            && self.t0.elapsed() < Duration::from_millis(1500);
        if waiting_for_filters {
            return;
        }
        let (kind, route) = match &start {
            Some(url) => self.router.choose(url),
            None => (EngineKind::B, Route::Default),
        };
        let result = Parent::of(frame)
            .map_err(|e| anyhow::anyhow!("Fenster-Handle: {e}"))
            .and_then(|parent| {
                parent.title_bar(theme::is_light());
                self.parent = Some(parent);
                self.web_context = Some(Box::new(WebContext::new(Some(self.web_dir.join("webview")))));
                // Mit Snapshot bleibt die WebView verdeckt, bis der Zustand zurückgeschrieben ist.
                self.create_view(start.as_deref(), snap.is_none(), kind, route)
            });
        match result {
            Ok(view) => {
                self.engine_ready = Some(self.t0.elapsed());
                self.active = view;
                self.compiler.borrow_mut().set_current_view(view);
                self.last_bounds = None;
                self.webview_visible = snap.is_none();
                // Mac: erst jetzt ist WebKit bereit, alte Inkognito-Speicher aufzuräumen.
                #[cfg(target_os = "macos")]
                crate::private::mac::after_first_view();
                if let Some(url) = &start {
                    self.nav_started = Some(Instant::now());
                    match &snap {
                        Some(s) => {
                            let _ = self.store.add_snapshot_visit(s.id);
                            self.pending_restore = Some((view, s.restore_script()));
                            self.set_entry(view, Some(s.id), &s.title);
                        }
                        None => {
                            // Startseite schon im Stapel (vom letzten Start)? Dann diesen Eintrag
                            // weiterführen statt bei jedem Start einen neuen anzulegen.
                            let existing = self.store.snapshot_by_url(url).ok().flatten();
                            let id = match existing {
                                Some(id) => {
                                    let _ = self.store.add_snapshot_visit(id);
                                    let _ = self.store.set_snapshot_parked_ms(id, now_ms());
                                    Some(id)
                                }
                                None => self.store.create_snapshot(url, kind.letter()).ok(),
                            };
                            let title = existing
                                .and_then(|id| self.store.snapshot(id).ok().flatten())
                                .map(|s| s.title)
                                .unwrap_or_default();
                            self.set_entry(view, id, &title);
                        }
                    }
                }
                self.expire_snapshots();
            }
            Err(e) => {
                log::error!("{e:#}");
                self.engine_error = Some(format!("{e:#}"));
                self.reveal = None;
            }
        }
    }

    // ---------- Ereignisse ----------

    fn handle_engine_events(&mut self) {
        while let Ok((view, ev)) = self.events_rx.try_recv() {
            if !matches!(ev, EngineEvent::Captured(_) | EngineEvent::Cookies(_)) {
                log::debug!("engine event [{view}]: {ev:?}");
            }
            let active = view == self.active;
            match ev {
                EngineEvent::LoadStarted(url) => {
                    let mut from = None;
                    if let Some(p) = self.page_mut(view) {
                        p.loading = true;
                        if is_web(&url) {
                            from = Some(std::mem::replace(&mut p.url, url.clone()));
                        }
                    }
                    if active {
                        // Link-Klick in der Seite: fürs Vorhersage-Modell und die Hit-Rate.
                        if let Some(from) = from {
                            self.note_navigation(&from, &url);
                        }
                        self.loading = true;
                        self.nav_started.get_or_insert_with(Instant::now);
                        self.set_current_url(url);
                    }
                }
                EngineEvent::LoadFinished(url) => self.on_load_finished(view, url),
                EngineEvent::Title(t) => {
                    let Some(p) = self.page_mut(view) else { continue };
                    p.title.clone_from(&t);
                    let (url, snap) = (p.url.clone(), p.snap);
                    if is_web(&url) {
                        let _ = self.store.set_title(&url, &t);
                        if let Some(id) = snap {
                            let _ = self.store.set_snapshot_page(id, &url, &t);
                        }
                    }
                    if active {
                        self.title = t;
                    }
                }
                EngineEvent::OpenUrl(url) if active => self.leave_then(Then::Open(url)),
                // Popup aus einem anderen Feld der geteilten Ansicht: dort öffnen.
                EngineEvent::OpenUrl(url) if self.split.contains(&view) => {
                    self.focus_pane(view);
                    self.leave_then(Then::Open(url));
                }
                EngineEvent::OpenUrl(url) => log::debug!("Popup einer Hintergrundseite ignoriert: {url}"),
                EngineEvent::Pointer => {
                    if !active && self.split.contains(&view) {
                        self.focus_pane(view);
                    }
                }
                // Kürzel zählen auch aus einer unsichtbaren WebView – sie kommen vom Nutzer.
                EngineEvent::Shortcut(a) => self.run_action(a),
                EngineEvent::Captured(cap) => self.on_captured(view, *cap),
                EngineEvent::Health(json) => self.on_health(view, &json),
                EngineEvent::Cookies(list) => self.on_cookies(view, list),
                EngineEvent::Ipc(msg) => {
                    if let Some(p) = self.page(view) {
                        p.engine.on_ipc(&msg);
                    }
                }
                EngineEvent::Crashed(reason) => self.on_servo_crashed(view, &reason),
                EngineEvent::FilterStats(s) => {
                    let (page, session) = *s;
                    let mut c = self.compiler.borrow_mut();
                    c.set_page_stats(view, page);
                    c.add_session(&session);
                }
                EngineEvent::NoBack => self.back_out(view),
                EngineEvent::Hover(url) => self.on_hover(view, url),
                EngineEvent::Links(links) => self.on_links(view, links),
                EngineEvent::UsePrerender(url) if active => {
                    if !self.use_prerender(&url) {
                        // Vorladung inzwischen weg: ganz normal laden.
                        self.with_engine(|e| e.navigate(&url));
                    }
                }
                EngineEvent::UsePrerender(url) => log::debug!("Sprung einer Hintergrundseite ignoriert: {url}"),
            }
        }
    }

    fn on_load_finished(&mut self, view: ViewId, url: String) {
        // Die leere Startseite einer neuen WebView (vor der eigentlichen Navigation) zählt nicht.
        if !is_web(&url) && !url.starts_with("file:") {
            return;
        }
        let Some(p) = self.page_mut(view) else { return };
        p.loading = false;
        p.url.clone_from(&url);
        // Vorgeladen und noch nicht gezeigt: zählt (noch) nicht als Besuch.
        if p.prerender.is_some() {
            return;
        }
        // Engine A, nach Standardregel gewählt: kurz danach prüfen, ob die Seite dort läuft.
        if p.engine.kind == EngineKind::A && p.route == Route::Default {
            p.health_at = Some(Instant::now() + router::CHECK_AFTER);
        }
        let (title, snap) = (p.title.clone(), p.snap);
        if is_web(&url) {
            if let Err(e) = self.store.record_visit(&url) {
                log::warn!("Verlauf: {e:#}");
            }
            if !title.is_empty() {
                let _ = self.store.set_title(&url, &title);
            }
            if let Some(id) = snap {
                let _ = self.store.set_snapshot_page(id, &url, &title);
            }
        }
        if view != self.active {
            return;
        }
        self.loading = false;
        if let Some(t) = self.nav_started.take() {
            self.last_load = Some(t.elapsed());
            log::info!("Seite fertig [{view}] nach {} ms (Yul, ab Start der Navigation): {url}", t.elapsed().as_millis());
        }
        self.set_current_url(url.clone());
        if is_web(&url) {
            let _ = self.settings.save_last_url(&self.store, &url);
            self.auto_capture_at = Some(Instant::now() + AUTO_CAPTURE_FIRST);
            // Neue Seite: Kandidaten aus dem Verlaufsmodell vorladen.
            self.pool_dirty = true;
        }
        // Wiederherstellen: Scroll-Position und Formulare zurückschreiben, dann überblenden.
        if let Some((v, script)) = self.pending_restore.take() {
            if v == view {
                self.with_engine(|e| e.eval(&script));
                if let Some(r) = &mut self.reveal {
                    r.ready_at = Some(Instant::now() + REVEAL_SETTLE);
                }
            } else {
                self.pending_restore = Some((v, script));
            }
        }
    }

    fn handle_filter_updates(&mut self) {
        while let Ok(u) = self.filter_rx.try_recv() {
            match u {
                FilterUpdate::Ready(engine, info) => {
                    log::info!(
                        "Filter bereit: {} Regeln, {} ms ({})",
                        info.total_rules(),
                        info.load_ms,
                        if info.from_cache { "Cache" } else { "kompiliert" }
                    );
                    self.filters_ready.get_or_insert(self.t0.elapsed());
                    self.compiler.borrow_mut().set_engine(*engine, info);
                }
                FilterUpdate::Status(s) => {
                    if !s.is_empty() {
                        log::info!("Filter: {s}");
                    }
                    self.filter_status = s;
                }
            }
        }
    }

    // ---------- Snapshots ----------

    fn set_current(&mut self, id: Option<i64>) {
        self.current = id;
        if let Some(id) = id {
            let _ = self.store.set_setting(K_CURRENT, &id.to_string());
        }
    }

    /// `view` zeigt ab jetzt den Eintrag `id`.
    fn set_entry(&mut self, view: ViewId, id: Option<i64>, title: &str) {
        if let Some(p) = self.page_mut(view) {
            p.snap = id;
            p.title = title.to_owned();
        }
        if view == self.active {
            self.title = title.to_owned();
        }
        self.set_current(id);
    }

    /// Screenshot + Zustand der Seite in `view` aufnehmen (asynchron).
    fn begin_capture(&mut self, view: ViewId, with_images: bool) {
        if self.capturing.contains_key(&view) {
            return;
        }
        let Some(p) = self.page(view) else { return };
        if !is_web(&p.url) || p.snap.is_none() {
            return;
        }
        p.engine.capture(with_images);
        self.capturing.insert(view, Instant::now());
    }

    fn on_captured(&mut self, view: ViewId, cap: Capture) {
        self.capturing.remove(&view);
        self.ai_on_captured(view, &cap);
        let live = cap
            .state
            .as_ref()
            .and_then(|s| s.live_reason(cap.playing_audio))
            .or(cap.playing_audio.then_some(LiveReason::Media));
        log::debug!(
            "Snapshot [{view}] {} in {} ms, Bild {} KB, scroll {:?}, {} Felder, live: {live:?}",
            cap.url,
            cap.took.as_millis(),
            cap.full.as_ref().map_or(0, |b| b.len() / 1024),
            cap.state.as_ref().map(|s| s.y),
            cap.state.as_ref().and_then(|s| s.forms.as_array().map(Vec::len)).unwrap_or(0),
        );
        if let Some(p) = self.page(view)
            && let Some(id) = p.snap
            && is_web(&cap.url)
        {
            let (title, kind) = (p.title.clone(), p.engine.kind);
            self.save_capture(id, &cap, &title, kind);
            self.indexer.wake();
        }

        if view == self.active {
            if cap.full.is_some() {
                self.last_capture = Some(cap.took);
            }
            self.fresh = Some(Fresh { view, at: Instant::now(), live });
            if let Some(t) = self.then.take() {
                self.run_then(t);
            }
        } else if live.is_none() {
            // Live-Seite im Hintergrund braucht keine eigene WebView mehr.
            self.close_page(view);
        } else if let Some(p) = self.page_mut(view) {
            p.live = live;
            p.live_checked = Instant::now();
        }
    }

    fn save_capture(&self, id: i64, cap: &Capture, title: &str, kind: EngineKind) {
        let Ok(Some(mut snap)) = self.store.snapshot(id) else { return };
        snap.url.clone_from(&cap.url);
        snap.engine = kind.letter();
        if let Some(s) = &cap.state {
            snap.title = if s.title.is_empty() { title.to_owned() } else { s.title.clone() };
            snap.favicon.clone_from(&s.icon);
            snap.scroll_x = s.x;
            snap.scroll_y = s.y;
            snap.forms = s.forms_json();
            snap.category = yul_core::category::classify(&cap.url, &s.kind);
        }
        if let Err(e) = self.store.save_snapshot(&snap) {
            log::warn!("Snapshot speichern: {e:#}");
        }
        // Ohne Seitenzustand (Skript lief nicht) bleibt der alte Text im Suchindex.
        if cap.state.is_some() {
            self.index_capture(id, cap, &snap.title);
        }
        if let (Some(files), Some(full)) = (&self.snap_files, &cap.full)
            && let Err(e) = files.write(id, full, cap.thumb.as_deref())
        {
            log::warn!("Snapshot-Bild speichern: {e:#}");
        }
    }

    /// Ist der letzte Snapshot der sichtbaren Seite noch aktuell? Ja, wenn er gerade erst
    /// entstand oder der Nutzer seitdem nur in der Yul-Leiste war (Seite unverändert).
    fn fresh_enough(&self) -> bool {
        self.fresh.as_ref().is_some_and(|f| {
            f.view == self.active
                && (f.at.elapsed() < Duration::from_secs(2) || self.shell_focus_since.is_some_and(|t| t <= f.at))
        })
    }

    /// Aktuelle Seite verlassen: erst den Snapshot auffrischen, dann `then` ausführen.
    fn leave_then(&mut self, then: Then) {
        let needs_capture = self.current.is_some() && self.active_page().is_some_and(|p| is_web(&p.url));
        if !needs_capture || self.fresh_enough() {
            self.run_then(then);
            return;
        }
        self.then = Some(then);
        self.begin_capture(self.active, true);
        if !self.capturing.contains_key(&self.active)
            && let Some(t) = self.then.take()
        {
            self.run_then(t);
        }
    }

    fn run_then(&mut self, then: Then) {
        match then {
            Then::Open(url) => self.open_entry(&url),
            Then::Blank => self.open_blank(),
            Then::Switch(kind, route) => {
                let Some(id) = self.current else { return };
                let url = self.active_page().map_or_else(|| self.current_url.clone(), |p| p.url.clone());
                self.reveal = None;
                self.pending_restore = None;
                self.switches += 1;
                log::info!("Engine-Wechsel nach {} für {url}: {}", kind.letter(), route.describe());
                self.go(Go { url, kind, route, entry: GoEntry::Switch(id), started: Instant::now() });
            }
        }
    }

    // ---------- Zwei Engines ----------

    /// Startet eine Navigation. Wechselt sie die Engine, werden zuerst die Cookies der
    /// bisherigen Engine gelesen und in den Master-Store geschrieben (Sitzung bleibt erhalten).
    fn go(&mut self, go: Go) {
        // Ein abgestürztes Servo kann keine Cookies mehr liefern – dann gilt nur der Master-Store.
        let servo_dead = self.servo.as_ref().is_none_or(|h| !h.alive());
        let source = self
            .active_page()
            .filter(|p| p.engine.kind != go.kind && is_web(&p.url))
            .filter(|p| !(p.engine.is_servo() && servo_dead))
            .map(|p| p.engine.id);
        match source {
            Some(src) => {
                if let Some(p) = self.page(src) {
                    p.engine.read_cookies(&go.url);
                }
                self.loading = true;
                self.pending_go = Some(PendingGo { go, source: src });
            }
            None => self.run_go(go, Vec::new()),
        }
    }

    fn run_go(&mut self, go: Go, removed: Vec<Cookie>) {
        match go.entry {
            GoEntry::New => self.open_entry_in(go, &removed),
            GoEntry::Restore(_) | GoEntry::Switch(_) => self.restore_entry_in(go, &removed),
        }
    }

    /// Cookies der bisherigen Engine sind da: Domain des Ziels in den Master-Store, weiter.
    fn on_cookies(&mut self, view: ViewId, all: Vec<Cookie>) {
        let Some(p) = self.pending_go.take_if(|p| p.source == view) else { return };
        let mut removed = Vec::new();
        if let Some(site) = site_of_url(&p.go.url) {
            let mine = cookies::for_site(all, &site);
            let read = mine.len();
            match self.vault.replace_site(&self.store, &site, &mine) {
                Ok(r) => removed = r,
                Err(e) => log::warn!("Cookie-Master-Store: {e:#}"),
            }
            self.last_sync = Some(SyncInfo { site, read, set: 0, removed: removed.len(), took: p.go.started.elapsed() });
        }
        self.run_go(p.go, removed);
    }

    /// Schreibt die Cookies der Domain von `url` aus dem Master-Store in die WebView `view`.
    fn inject_cookies(&mut self, view: ViewId, url: &str, removed: &[Cookie]) {
        let Some(site) = site_of_url(url) else { return };
        let list = self.vault.site_cookies(&self.store, &site).unwrap_or_default();
        let set = self.page(view).map_or(0, |p| p.engine.write_cookies(&list, removed));
        log::info!("Cookie-Sync {site}: {set} von {} gesetzt, {} gelöscht", list.len(), removed.len());
        match &mut self.last_sync {
            Some(s) if s.site == site => s.set = set,
            _ => {
                self.last_sync =
                    Some(SyncInfo { site, read: list.len(), set, removed: removed.len(), took: Duration::ZERO })
            }
        }
    }

    /// Strg+E: aktuelle Seite in der anderen Engine laden und das für die Domain merken.
    fn switch_engine(&mut self) {
        if !self.router.a_available() {
            self.toggle_notice(
                "Engine A (Servo) ist in diesem Build noch nicht enthalten – alle Seiten laufen in Engine B.\n\
                 Zum Testen von Router und Cookie-Sync: Debug-Panel (Strg+Shift+D) → „Engine A: Platzhalter“.",
            );
            return;
        }
        let Some(p) = self.active_page() else { return };
        if !is_web(&p.url) || self.current.is_none() || self.pending_go.is_some() {
            return;
        }
        let (target, url) = (p.engine.kind.other(), p.url.clone());
        if let Err(e) = self.router.learn(&self.store, &url, target) {
            log::warn!("Lernliste: {e:#}");
        }
        self.overlay = Overlay::None;
        self.leave_then(Then::Switch(target, Route::Manual));
    }

    /// Heuristik nach dem Laden in Engine A.
    fn on_health(&mut self, view: ViewId, json: &str) {
        let Some(p) = self.page(view) else { return };
        if view != self.active || p.engine.kind != EngineKind::A || p.route != Route::Default {
            return;
        }
        let Some(health) = Health::parse(json) else { return };
        log::debug!("Health [{view}] {}: {health:?}", p.url);
        let Some(reason) = health.verdict() else { return };
        let url = p.url.clone();
        log::info!("{url} funktioniert in Engine A nicht ({}) – wechsle zu B", reason.describe());
        if let Err(e) = self.router.learn(&self.store, &url, EngineKind::B) {
            log::warn!("Lernliste: {e:#}");
        }
        self.leave_then(Then::Switch(EngineKind::B, Route::Fallback(reason)));
    }

    /// Entscheidet, was mit der sichtbaren Seite beim Verlassen passiert. `true` = sie bleibt
    /// live (unsichtbar) und die nächste Seite braucht eine eigene WebView.
    fn park_active(&mut self) -> bool {
        let active = self.active;
        let live = self.fresh.take().filter(|f| f.view == active).and_then(|f| f.live);
        let others_live = self.pages.iter().filter(|p| p.live.is_some() && p.engine.id != active).count();
        let keep = self.current.is_some() && live.is_some() && others_live < MAX_LIVE;
        if let Some(p) = self.page_mut(active) {
            p.live = if keep { live } else { None };
            p.live_checked = Instant::now();
        }
        if keep {
            log::info!("Seite bleibt live: {:?}", live);
        }
        keep
    }

    /// Lädt `url` in die WebView für die nächste Seite: die bisherige, wenn sie die richtige
    /// Engine hat und nicht live bleibt – sonst eine neue (mit Cookies aus dem Master-Store).
    /// `park = false` beim Engine-Wechsel: die bisherige WebView zeigt denselben Eintrag und
    /// wird geschlossen.
    fn load_in_next_view(&mut self, url: &str, kind: EngineKind, route: Route, removed: &[Cookie], park: bool) -> Option<ViewId> {
        // Sonst fängt der Navigations-Handler diese Navigation als Sprung in den Pool ab.
        self.unpool(url);
        let keep = if park {
            self.park_active()
        } else {
            self.fresh = None;
            false
        };
        let same = self.active_page().is_some_and(|p| p.engine.kind == kind);
        if keep || !same {
            let old = self.active;
            // Andere Engine: erst leer anlegen, Cookies setzen, dann laden.
            let initial = if same { Some(url) } else { None };
            match self.create_view(initial, false, kind, route.clone()) {
                Ok(v) => {
                    if !same {
                        self.inject_cookies(v, url, removed);
                        if let Some(p) = self.page_mut(v) {
                            p.engine.navigate(url);
                            p.url = url.to_owned();
                            p.loading = true;
                        }
                    }
                    self.activate(v);
                    if !keep {
                        self.close_page(old);
                    }
                    return Some(v);
                }
                Err(e) => {
                    log::error!("Weitere WebView ({}): {e:#}", kind.letter());
                    if let Some(p) = self.page_mut(old) {
                        p.live = None;
                    }
                }
            }
        }
        let p = self.page_mut(self.active)?;
        p.route = route;
        p.health_at = None;
        p.engine.navigate(url);
        Some(self.active)
    }

    /// Neue Seite als neuer Stapel-Eintrag öffnen (Omnibox, Popup).
    fn open_entry(&mut self, url: &str) {
        if matches!(&self.overlay, Overlay::Stack(s) if s.is_new_page()) {
            self.overlay = Overlay::None;
        }
        self.navigations += 1;
        self.nav_started = Some(Instant::now());
        self.reveal = None;
        self.pending_restore = None;
        if !self.engine_ready() {
            // Engine noch nicht bereit: als Start-URL vormerken.
            self.startup_snapshot = None;
            self.settings.last_url = url.to_owned();
            self.settings.restore_last_page = true;
            self.current_url = url.to_owned();
            self.omnibox = url.to_owned();
            return;
        }
        // Dieselbe Adresse wie jetzt: einfach neu laden, kein neuer Eintrag.
        if url == self.current_url && self.current.is_some() {
            self.with_engine(|e| e.navigate(url));
            return;
        }
        // Vorgeladen? Dann nur noch einblenden.
        if self.use_prerender(url) {
            return;
        }
        // Schon geparkt? Dann diesen Eintrag zurückholen statt einen zweiten anzulegen.
        if let Ok(Some(id)) = self.store.snapshot_by_url(url)
            && Some(id) != self.current
        {
            self.restore_entry(id);
            return;
        }
        let (kind, route) = self.router.choose(url);
        let from = std::mem::replace(&mut self.current_url, url.to_owned());
        self.note_navigation(&from, url);
        self.omnibox = url.to_owned();
        self.go(Go { url: url.to_owned(), kind, route, entry: GoEntry::New, started: Instant::now() });
    }

    fn open_entry_in(&mut self, go: Go, removed: &[Cookie]) {
        let url = go.url.as_str();
        let Some(view) = self.load_in_next_view(url, go.kind, go.route.clone(), removed, true) else { return };
        let id = self
            .store
            .create_snapshot(url, go.kind.letter())
            .map_err(|e| log::warn!("Snapshot anlegen: {e:#}"))
            .ok();
        self.set_entry(view, id, "");
        if let Some(p) = self.page_mut(view) {
            p.url = url.to_owned();
            p.loading = true;
        }
        self.loading = true;
        self.current_url = url.to_owned();
        self.omnibox = url.to_owned();
        self.title.clear();
        self.with_engine(WebEngine::focus);
    }

    /// Neue leere Seite: die bisherige wandert in den Stapel (wie ein neuer Tab, aber ohne
    /// Tab-Leiste – Punkt 4). Danach steht der Cursor in der Omnibox.
    fn open_blank(&mut self) {
        let already_blank = self.current.is_none() && self.active_page().is_none_or(|p| !is_web(&p.url));
        if !self.engine_ready() || already_blank {
            self.show_new_page();
            self.begin_editing();
            return;
        }
        self.reveal = None;
        self.pending_restore = None;
        self.pending_go = None;
        let old = self.active;
        let keep = self.park_active();
        match self.create_view(None, false, EngineKind::B, Route::Default) {
            Ok(v) => {
                self.activate(v);
                if !keep {
                    self.close_page(old);
                }
            }
            Err(e) => {
                log::error!("Neue Seite: {e:#}");
                if let Some(p) = self.page_mut(old) {
                    p.live = None;
                }
                return;
            }
        }
        // Beim nächsten Start (ohne Inkognito) die leere Seite zeigen, nicht die geparkte.
        self.current = None;
        let _ = self.store.set_setting(K_CURRENT, "");
        let _ = self.settings.save_last_url(&self.store, "");
        self.current_url.clear();
        self.title.clear();
        self.loading = false;
        self.show_new_page();
        self.begin_editing();
        self.omnibox.clear();
    }

    /// Inhalt der leeren Seite: Hinweis, wo die vorige Seite ist, und der Stapel darunter.
    /// Die Tastatur bleibt in der Adressleiste.
    fn show_new_page(&mut self) {
        let semantic = self.semantic();
        self.overlay = Overlay::Stack(Box::new(Stack::new_page(&self.store, semantic, index::local_offset_min())));
    }

    /// „Zurück“ am Anfang des Verlaufs einer Ansicht: War sie eine Vorladung, die Seite
    /// zurückholen, von der aus sie geöffnet wurde (wie ein normales Zurück).
    fn back_out(&mut self, view: ViewId) {
        if view != self.active {
            return;
        }
        let Some(id) = self.page(view).and_then(|p| p.back_to) else { return };
        if !self.store.snapshot_ids().unwrap_or_default().contains(&id) {
            return; // Eintrag inzwischen aus dem Stapel entfernt
        }
        log::info!("Zurück über den Anfang der Ansicht [{view}] → Stapel-Eintrag {id}");
        self.restore_entry(id);
    }

    /// Eintrag aus dem Stapel zurückholen.
    fn restore_entry(&mut self, id: i64) {
        // Schon sichtbar (die Seite selbst oder ein Feld der geteilten Ansicht)? Dorthin.
        if let Some(v) = self.pane_of(id) {
            self.focus_pane(v);
            self.with_engine(WebEngine::focus);
            return;
        }
        if Some(id) == self.current {
            self.with_engine(WebEngine::focus);
            return;
        }
        let t = Instant::now();
        if let Err(e) = self.store.add_snapshot_visit(id) {
            log::warn!("Besuch zählen: {e:#}");
        }
        self.reveal = None;
        self.pending_restore = None;
        self.restores += 1;

        // Live geparkt? Dann nur umschalten – die Seite lief die ganze Zeit weiter.
        if let Some(v) = self.pages.iter().find(|p| p.snap == Some(id) && p.live.is_some()).map(|p| p.engine.id) {
            let old = self.active;
            let keep_old = self.park_active();
            self.activate(v);
            if let Some(p) = self.page_mut(v) {
                p.live = None;
            }
            if !keep_old {
                self.close_page(old);
            }
            self.set_current(Some(id));
            let _ = self.store.set_snapshot_parked_ms(id, now_ms());
            self.last_restore = Some(t.elapsed());
            log::info!("Wiederhergestellt [{v}] live nach {} µs", t.elapsed().as_micros());
            self.with_engine(WebEngine::focus);
            return;
        }

        let Ok(Some(snap)) = self.store.snapshot(id) else { return };
        let (kind, route) = self.router.choose(&snap.url);
        self.go(Go { url: snap.url, kind, route, entry: GoEntry::Restore(id), started: t });
    }

    /// Zweiter Teil von [`Self::restore_entry`] (und vom Engine-Wechsel): Screenshot zeigen,
    /// Seite laden, danach den Zustand zurückschreiben.
    fn restore_entry_in(&mut self, go: Go, removed: &[Cookie]) {
        let (id, park) = match go.entry {
            GoEntry::Restore(id) => (id, true),
            GoEntry::Switch(id) => (id, false),
            GoEntry::New => return,
        };
        let Ok(Some(snap)) = self.store.snapshot(id) else { return };
        // 1. Screenshot sofort zeigen.
        let texture = self
            .snap_files
            .as_ref()
            .and_then(|f| stack::load_texture(&self.egui_ctx, "yul-restore", &f.full_path(id)));
        // 2. Seite im Hintergrund neu laden.
        let Some(view) = self.load_in_next_view(&go.url, go.kind, go.route, removed, park) else { return };
        self.reveal =
            texture.map(|texture| Reveal { texture, started: go.started, shown: false, startup: false, ready_at: None });
        // 3. Zustand nach dem Laden zurückschreiben, dann überblenden.
        self.pending_restore = Some((view, snap.restore_script()));
        self.set_entry(view, Some(id), &snap.title);
        if let Some(p) = self.page_mut(view) {
            p.url.clone_from(&go.url);
            p.loading = true;
        }
        let _ = self.store.set_snapshot_parked_ms(id, now_ms());
        self.loading = true;
        self.nav_started = Some(Instant::now());
        self.set_current_url(go.url);
        if self.reveal.is_none() {
            self.last_restore = None; // ohne Bild nicht messbar
        }
        self.with_engine(WebEngine::focus);
    }

    fn show_stack(&mut self) {
        self.ensure_local(localai::Server::Embed);
        let semantic = self.semantic();
        self.overlay =
            Overlay::Stack(Box::new(Stack::new(&self.store, self.current, semantic, index::local_offset_min())));
        self.focus_shell();
    }

    /// Regelmäßiges: Snapshot der sichtbaren Seite auffrischen, Live-Seiten prüfen,
    /// alte Snapshots altern lassen, hängende Aufnahmen abbrechen.
    fn snapshot_housekeeping(&mut self) {
        let now = Instant::now();
        // Nach dem Einblenden einer Vorladung: erst wenn sie sichtbar ist, aufräumen.
        if self.pool_stats.swap_started.is_none() {
            for v in std::mem::take(&mut self.close_later) {
                self.close_page(v);
            }
            self.finish_adopt();
        }
        if let Some(at) = self.auto_capture_at
            && now >= at
            && matches!(self.overlay, Overlay::None)
            && self.reveal.is_none()
            && !self.loading
        {
            self.auto_capture_at = Some(now + AUTO_CAPTURE_EVERY);
            {
                let c = self.compiler.borrow();
                let (p, s) = (c.page(), &c.session);
                log::info!(
                    "Filter [{}]: Seite {} von {} Drittanbieter-Requests blockiert, Sitzung {} von {}",
                    self.active,
                    p.blocked_third_party,
                    p.third_party,
                    s.blocked_third_party,
                    s.third_party
                );
            }
            self.begin_capture(self.active, true);
        }

        let due: Vec<ViewId> = self
            .pages
            .iter()
            .filter(|p| p.live.is_some() && p.engine.id != self.active && p.live_checked.elapsed() >= LIVE_CHECK_EVERY)
            .map(|p| p.engine.id)
            .collect();
        for v in due {
            if let Some(p) = self.page_mut(v) {
                p.live_checked = now;
            }
            self.begin_capture(v, false);
        }

        let stuck: Vec<ViewId> =
            self.capturing.iter().filter(|(_, t)| t.elapsed() > CAPTURE_TIMEOUT).map(|(v, _)| *v).collect();
        for v in stuck {
            log::warn!("Snapshot [{v}] hängt – abgebrochen");
            self.capturing.remove(&v);
            self.ai_capture_failed(v);
            if v == self.active
                && let Some(t) = self.then.take()
            {
                self.fresh = None;
                self.run_then(t);
            }
        }

        // Router-Heuristik: Seite in Engine A prüfen.
        let active = self.active;
        if let Some(p) = self.page_mut(active)
            && p.health_at.is_some_and(|t| now >= t)
        {
            p.health_at = None;
            p.engine.eval(router::HEALTH_REPORT_JS);
        }
        // Engine-Wechsel wartet zu lange auf Cookies: ohne frische Cookies weiter.
        if self.pending_go.as_ref().is_some_and(|p| p.go.started.elapsed() > COOKIE_READ_TIMEOUT)
            && let Some(p) = self.pending_go.take()
        {
            log::warn!("Cookies der bisherigen Engine kamen nicht rechtzeitig – Wechsel ohne Sync");
            self.run_go(p.go, Vec::new());
        }

        if self.hold_page && (!self.capturing.contains_key(&self.active) || !matches!(self.overlay, Overlay::Stack(_))) {
            self.hold_page = false;
        }

        if self.last_expire.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            self.expire_snapshots();
        }
        self.expire_pool();
        if self.power.changed() {
            self.pool_dirty = true;
        }

        if let Some(r) = &self.reveal {
            let done = r.ready_at.is_some_and(|t| now >= t) || r.started.elapsed() > REVEAL_DEADLINE;
            if done {
                self.reveal = None;
            }
        }
    }

    fn expire_snapshots(&mut self) {
        self.last_expire = Some(Instant::now());
        let Some(files) = &self.snap_files else { return };
        let mut keep: Vec<i64> = self.pages.iter().filter_map(|p| p.snap).collect();
        keep.extend(self.current);
        match snapshot::expire(&self.store, files, snapshot::MAX_AGE, &keep) {
            Ok(0) => {}
            Ok(n) => log::info!("{n} Snapshots älter als 7 Tage entfernt (bleiben im Verlauf)"),
            Err(e) => log::warn!("Snapshots altern: {e:#}"),
        }
        files.remove_orphans(&self.store.snapshot_ids().unwrap_or_default());
    }

    // ---------- Aktionen ----------

    /// „Diese Seite vollständig laden“ für die aktuelle Domain umschalten und neu laden.
    fn toggle_full_load(&mut self) {
        let toggled = self.compiler.borrow_mut().toggle_full_load_current();
        if let Some((site, on)) = toggled {
            if let Err(e) = self.store.set_full_load(&site, on) {
                log::error!("Ausnahme speichern: {e:#}");
            }
            self.with_engine(WebEngine::reload);
        }
    }

    fn set_current_url(&mut self, url: String) {
        if !is_web(&url) && !url.starts_with("file:") {
            return; // interne leere Startseite
        }
        if !self.editing {
            self.omnibox.clone_from(&url);
        }
        self.current_url = url;
    }

    fn run_action(&mut self, action: Action) {
        log::debug!("action: {action:?}");
        self.menu_open = false;
        match action {
            Action::FocusOmnibox => {
                self.overlay = Overlay::None;
                self.begin_editing();
            }
            Action::Settings => {
                self.overlay = match self.overlay {
                    Overlay::Settings(_) => Overlay::None,
                    _ => Overlay::Settings(Box::new(self.settings.clone())),
                };
            }
            Action::Debug => {
                self.overlay = match self.overlay {
                    Overlay::Debug => Overlay::None,
                    _ => Overlay::Debug,
                };
            }
            Action::Stack => {
                if matches!(self.overlay, Overlay::Stack(_)) {
                    self.overlay = Overlay::None;
                } else {
                    // Die sichtbare Seite muss noch fotografiert werden, solange sie zu sehen
                    // ist. Der Stapel öffnet trotzdem sofort (Tippen filtert schon), die Seite
                    // bleibt nur bis zum fertigen Screenshot darüber liegen.
                    self.end_editing(true);
                    let needs_capture = matches!(self.overlay, Overlay::None)
                        && self.reveal.is_none()
                        && self.current.is_some()
                        && !self.fresh_enough();
                    if needs_capture {
                        self.begin_capture(self.active, true);
                    }
                    self.show_stack();
                    self.hold_page = self.capturing.contains_key(&self.active);
                }
            }
            Action::NewPage => {
                self.overlay = Overlay::None;
                self.end_editing(true);
                self.leave_then(Then::Blank);
            }
            Action::SwitchEngine => self.switch_engine(),
            Action::Summarize => {
                if matches!(self.overlay, Overlay::Ai(_) | Overlay::AiConsent(_)) {
                    self.overlay = Overlay::None;
                } else {
                    self.start_ai(AiKind::Summarize);
                }
            }
            Action::Back => {
                if self.active_page().is_some_and(|p| !p.engine.back()) {
                    self.back_out(self.active);
                }
            }
            Action::Forward => self.with_engine(WebEngine::forward),
            Action::Reload => self.with_engine(WebEngine::reload),
        }
        if !matches!(self.overlay, Overlay::None) {
            self.focus_shell();
        }
    }

    fn toggle_notice(&mut self, text: &'static str) {
        self.overlay = match self.overlay {
            Overlay::Notice(t) if t == text => Overlay::None,
            _ => Overlay::Notice(text),
        };
    }

    fn begin_editing(&mut self) {
        self.menu_open = false;
        self.focus_shell();
        self.editing = true;
        self.select_all_pending = true;
        self.suggestions.clear();
        self.selected = None;
        // Wer die Omnibox öffnet, will meist woanders hin: Snapshot schon jetzt aufnehmen,
        // dann geht die Navigation danach ohne Wartezeit los.
        if matches!(self.overlay, Overlay::None) && self.reveal.is_none() && !self.fresh_enough() {
            self.begin_capture(self.active, true);
        }
    }

    fn end_editing(&mut self, restore: bool) {
        self.editing = false;
        self.suggestions.clear();
        self.selected = None;
        if restore {
            self.omnibox.clone_from(&self.current_url);
        }
    }

    fn submit_omnibox(&mut self) {
        // `?` am Anfang: Frage zur aktuellen Seite an die KI.
        if let Some(q) = self.omnibox.trim().strip_prefix('?') {
            let q = q.trim().to_owned();
            self.end_editing(false);
            self.omnibox.clone_from(&self.current_url);
            if !q.is_empty() {
                self.start_ai(AiKind::Question(q));
            }
            return;
        }
        let target = match self.selected.and_then(|i| self.suggestions.get(i)) {
            Some(s) => Some(s.url.clone()),
            None => omnibox::to_url(&self.omnibox, &self.settings.search_template),
        };
        log::debug!("omnibox submit: {target:?}");
        self.end_editing(false);
        match target {
            Some(url) => self.leave_then(Then::Open(url)),
            None => self.omnibox.clone_from(&self.current_url),
        }
    }

    fn refresh_suggestions(&mut self) {
        self.selected = None;
        if self.omnibox.trim_start().starts_with('?') {
            self.suggestions.clear(); // Frage an die KI, keine Adresse
            return;
        }
        self.suggestions = self
            .store
            .suggest(&self.omnibox, MAX_SUGGESTIONS)
            .unwrap_or_default();
        // Bester Vorschlag ist ein Live-Signal für die Vorhersage.
        self.pool_dirty = true;
    }

    // ---------- UI ----------

    // Keine Hinweise beim Überfahren (Nutzerwunsch): Erklärungen stehen in der Hilfe (Menü).
    fn bar_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.add_space(6.0);
            let back = icon_button(ui, Icon::Back, false);
            if back.clicked() {
                self.run_action(Action::Back);
            }
            let forward = icon_button(ui, Icon::Forward, false);
            if forward.clicked() {
                self.run_action(Action::Forward);
            }
            ui.add_space(2.0);
            if self.engine_badge(ui) {
                self.switch_engine();
            }

            // Pfeiltasten für die Vorschlagsliste abfangen, bevor das Textfeld sie sieht.
            if self.editing && !self.suggestions.is_empty() {
                let n = self.suggestions.len();
                let (down, up) = ui.input_mut(|i| {
                    (
                        i.consume_key(Modifiers::NONE, Key::ArrowDown),
                        i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    )
                });
                if down {
                    self.selected = Some(self.selected.map_or(0, |s| (s + 1) % n));
                    self.pool_dirty = true;
                }
                if up {
                    self.selected = Some(self.selected.map_or(n - 1, |s| (s + n - 1) % n));
                    self.pool_dirty = true;
                }
            }

            // Alles markieren, *bevor* das Textfeld die Eingaben dieses Frames verarbeitet –
            // sonst überschreibt die Markierung, was direkt nach Strg+L getippt wurde.
            if self.select_all_pending && ui.memory(|m| m.has_focus(self.omnibox_id)) {
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), self.omnibox_id) {
                    let len = self.omnibox.chars().count();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(len),
                    )));
                    state.store(ui.ctx(), self.omnibox_id);
                }
                self.select_all_pending = false;
            }
            let update_ready = self.updater.ready();
            // Platz rechts: „ Dashboard “, „ Blocker 999 “, „ privat “ (+ „ Update “) in
            // Monospace-Zeichen gemessen – zu knapp geschätzt, wird das letzte Schild abgeschnitten.
            let mono = egui::TextStyle::Monospace.resolve(ui.style());
            let char_w = ui.fonts_mut(|f| f.glyph_width(&mono, 'M'));
            let spacing = ui.spacing().item_spacing.x;
            let mut right_width = (11.0 + 13.0 + 8.0) * char_w + 4.0 * spacing + 8.0;
            if update_ready.is_some() {
                right_width += 8.0 * char_w + spacing;
            }
            // „+“, „4 Fenster“ und „☰“.
            right_width += 3.0 * (ICON_SIZE + spacing);
            let edit = egui::TextEdit::singleline(&mut self.omnibox)
                .id(self.omnibox_id)
                .hint_text("Suchen oder Adresse eingeben")
                .desired_width(ui.available_width() - right_width)
                .margin(egui::vec2(10.0, 6.0))
                .font(egui::TextStyle::Body);
            // Die Omnibox bleibt auch in Ruhe kräftig orange umrandet.
            let out = ui.scope(|ui| {
                theme::field_strong(ui);
                edit.show(ui)
            }).inner;
            let resp = out.response;
            // Bildschirmleser: Das Feld braucht einen Namen (der Platzhaltertext zählt nicht).
            ui.ctx().accesskit_node_builder(resp.id, |node| node.set_label("Adresse oder Suche"));

            if self.editing && !resp.has_focus() && self.select_all_pending {
                resp.request_focus();
            }

            if resp.gained_focus() && !self.editing {
                self.begin_editing();
            }
            if resp.changed() {
                self.refresh_suggestions();
            }
            if resp.lost_focus() {
                let (enter, escape) =
                    ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                if enter {
                    self.submit_omnibox();
                } else {
                    self.end_editing(true);
                    if escape {
                        self.with_engine(WebEngine::focus);
                    }
                }
            }

            let plus = icon_button(ui, Icon::Plus, false);
            if plus.clicked() {
                self.run_action(Action::NewPage);
            }
            // Orange gefüllt, solange die 4 Fenster offen sind: Klick führt zu einem zurück.
            let tiled = self.tile_group.is_some();
            let four = icon_button(ui, if tiled { Icon::TileBack } else { Icon::Tile }, tiled);
            if four.clicked() {
                self.toggle_four_windows();
            }
            if update_ready.is_some() {
                let label = theme::badge(" Update ", theme::GOOD);
                let r = as_button(ui.add(egui::Label::new(label).sense(egui::Sense::click())), "Update: neu starten");
                if r.clicked() {
                    self.restart_on_exit = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            let stack_open = matches!(self.overlay, Overlay::Stack(_));
            let stack = if stack_open {
                theme::badge(" Dashboard ", theme::ACCENT)
            } else {
                RichText::new(" Dashboard ").monospace().color(theme::text())
            };
            let r = as_button(ui.add(egui::Label::new(stack).sense(egui::Sense::click())), "Dashboard");
            if r.clicked() {
                self.run_action(Action::Stack);
            }
            if self.compiler_badge(ui) {
                self.toggle_full_load();
            }
            // Privat: Klick öffnet ein Fenster im anderen Modus (eigener Prozess, eigene Daten).
            let label = if self.private { theme::badge(" privat ", theme::ACCENT) } else { theme::badge_off(" privat ") };
            let name = if self.private { "Normales Fenster öffnen" } else { "Privates Fenster öffnen" };
            let r = as_button(ui.add(egui::Label::new(label).sense(egui::Sense::click())), name);
            if r.clicked() {
                self.open_other_window();
            }
            let menu = icon_button(ui, Icon::Menu, self.menu_open);
            if menu.clicked() {
                self.menu_open = !self.menu_open;
                if self.menu_open {
                    self.end_editing(true);
                    self.focus_shell();
                }
            }
            self.menu_anchor = menu.rect.right();
        });
    }

    /// Aufgeklapptes Menü „☰“ unter der Leiste, rechtsbündig. Die Seite rückt dafür nach unten
    /// (wie bei den Vorschlägen), weil sie als natives Fenster über egui liegt.
    fn menu_ui(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        let width = MENU_WIDTH.min(ui.available_width());
        let left = (self.menu_anchor - width - 2.0 * MENU_PADDING - ui.min_rect().left()).max(0.0);
        let frame = egui::Frame::NONE
            .fill(ui.visuals().window_fill)
            .stroke(ui.visuals().window_stroke)
            .corner_radius(6.0)
            .inner_margin(MENU_PADDING);
        ui.horizontal(|ui| {
            ui.add_space(left);
            frame.show(ui, |ui| ui.vertical(|ui| {
                ui.set_width(width);
                let item = |ui: &mut egui::Ui, text: &str, key: &str| {
                    let b = egui::Button::new(RichText::new(text).size(13.0))
                        .shortcut_text(key)
                        .frame_when_inactive(false)
                        .min_size(egui::vec2(width, MENU_ITEM_HEIGHT));
                    ui.add(b).clicked()
                };
                if item(ui, "Neue Seite", "Strg+T") {
                    pick = Some(MenuPick::NewPage);
                }
                let four = if self.tile_group.is_some() { "Zurück zu einem Fenster" } else { "4 Fenster nebeneinander" };
                if item(ui, four, "") {
                    pick = Some(MenuPick::FourWindows);
                }
                if item(ui, "Dashboard", "Strg+K") {
                    pick = Some(MenuPick::Action(Action::Stack));
                }
                if item(ui, "Einstellungen", "Strg+,") {
                    pick = Some(MenuPick::Action(Action::Settings));
                }
                let other = if self.private { "Neues normales Fenster" } else { "Neues privates Fenster" };
                if item(ui, other, "") {
                    pick = Some(MenuPick::OtherWindow);
                }
                if item(ui, "Hilfe", "") {
                    pick = Some(MenuPick::Help);
                }
                ui.add_sized(
                    [width, MENU_VERSION_HEIGHT],
                    egui::Label::new(
                        RichText::new(format!("Yul {}", env!("CARGO_PKG_VERSION"))).size(11.0).color(theme::text_weak()),
                    ),
                );
            }));
        });
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.menu_open = false;
        }
        let Some(pick) = pick else { return };
        self.menu_open = false;
        match pick {
            MenuPick::NewPage => self.run_action(Action::NewPage),
            MenuPick::Action(a) => {
                // Strg+, schaltet um – aus dem Menü soll es immer öffnen.
                if !(a == Action::Settings && matches!(self.overlay, Overlay::Settings(_))) {
                    self.run_action(a);
                }
            }
            MenuPick::OtherWindow => self.open_other_window(),
            MenuPick::FourWindows => self.toggle_four_windows(),
            MenuPick::Help => {
                self.end_editing(true);
                self.overlay = Overlay::Help;
                self.focus_shell();
            }
        }
    }

    /// „4 Fenster“: Dieses Fenster rückt ins linke obere Viertel des Bildschirms, drei neue
    /// Yul-Fenster (im selben Modus, je ein eigener Prozess) füllen die übrigen Viertel.
    fn open_four_windows(&mut self) {
        let Some(parent) = self.parent else {
            self.toggle_notice("Yul startet noch – gleich noch einmal versuchen.");
            return;
        };
        let Some(area) = crate::tile::work_area(&parent) else {
            self.toggle_notice("Der Bildschirm ließ sich nicht ermitteln (Details im Log).");
            return;
        };
        let quarters = crate::tile::quarters(area);
        let mode = if self.private { "--private" } else { "--normal" };
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                log::error!("4 Fenster: {e}");
                self.toggle_notice("Die neuen Fenster ließen sich nicht öffnen (Details im Log).");
                return;
            }
        };
        let group = match crate::tile::Group::create(&self.data_dir, crate::tile::current(&parent), &self.egui_ctx) {
            Ok(g) => g,
            Err(e) => {
                log::error!("4 Fenster: Gruppe anlegen: {e}");
                self.toggle_notice("Die neuen Fenster ließen sich nicht öffnen (Details im Log).");
                return;
            }
        };
        let mut failed = 0;
        for q in &quarters[1..] {
            match std::process::Command::new(&exe).arg(mode).arg(q.arg()).arg(group.arg()).spawn() {
                Ok(c) => log::info!("4 Fenster: {} geöffnet (Prozess {})", q.arg(), c.id()),
                Err(e) => {
                    log::error!("4 Fenster: {e}");
                    failed += 1;
                }
            }
        }
        crate::tile::place(&parent, quarters[0]);
        self.tile_group = Some(group);
        if failed > 0 {
            self.toggle_notice("Nicht alle Fenster ließen sich öffnen (Details im Log).");
        }
    }

    /// Knopf „4 Fenster“: aufteilen – oder, wenn dieses Fenster schon zu einer Aufteilung
    /// gehört, zurück zu einem Fenster (dieses bleibt, die anderen schließen sich).
    fn toggle_four_windows(&mut self) {
        let Some(group) = self.tile_group.take() else {
            self.open_four_windows();
            return;
        };
        log::info!("4 Fenster: zurück zu einem Fenster");
        if let (Some(parent), Some(saved)) = (self.parent, group.dissolve()) {
            crate::tile::restore(&parent, saved);
        }
    }

    /// Neues Yul-Fenster im anderen Modus (privat ↔ normal). Ein eigener Prozess: Private
    /// Fenster haben ihre eigene Datenbank im Arbeitsspeicher und einen eigenen Ordner für
    /// Website-Daten, der beim Schließen gelöscht wird (siehe [`crate::private`]).
    fn open_other_window(&mut self) {
        let arg = if self.private { "--normal" } else { "--private" };
        let spawned = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(arg).spawn());
        match spawned {
            Ok(c) => log::info!("Fenster {arg} geöffnet (Prozess {})", c.id()),
            Err(e) => {
                log::error!("Fenster {arg} öffnen: {e}");
                self.toggle_notice("Das neue Fenster ließ sich nicht öffnen (Details im Log).");
            }
        }
    }

    /// Schild „A“/„B“ der sichtbaren Seite. Klick = Engine wechseln (wie Strg+E).
    fn engine_badge(&mut self, ui: &mut egui::Ui) -> bool {
        let (letter, color) = match self.active_page() {
            None => ('B', theme::text_weak()),
            Some(p) => {
                // Engine-Anzeige ist eine Information (Blau); Rückfall auf die andere Engine Orange.
                let color = match &p.route {
                    Route::Fallback(_) => theme::ACCENT,
                    _ => theme::INFO,
                };
                (p.engine.kind.letter(), color)
            }
        };
        let label = theme::badge(format!(" {letter} "), color).strong();
        let r = as_button(ui.add(egui::Label::new(label).sense(egui::Sense::click())), &format!("Engine {letter}"));
        r.clicked()
    }

    /// Engine der sichtbaren Seite und warum (für die Hilfe).
    fn engine_info(&self) -> String {
        match self.active_page() {
            None => "Die Engine wird gestartet …".to_owned(),
            Some(p) => {
                let name = match p.engine.kind {
                    EngineKind::A if p.engine.is_servo() => "Engine A – Servo (Yuls eigene Engine, in Erprobung)",
                    EngineKind::A => "Engine A – Platzhalter für Servo (eigenes WebView2-Profil)",
                    EngineKind::B => "Engine B – System-WebView (für Seiten, die in Servo nicht laufen)",
                };
                format!("{name}\n{}", p.route.describe())
            }
        }
    }

    /// Schild „Blocker“ mit der Zahl blockierter Requests. Klick = „Diese Seite vollständig laden“.
    fn compiler_badge(&mut self, ui: &mut egui::Ui) -> bool {
        let c = self.compiler.borrow();
        let p = c.page();
        let (text, color) = if !c.enabled {
            ("aus".to_owned(), theme::text_weak())
        } else if p.full_load {
            // Schutz für diese Seite abgeschaltet: Vorsicht.
            ("voll".to_owned(), theme::DANGER)
        } else {
            (p.blocked().to_string(), theme::GOOD)
        };
        let label = theme::badge(format!(" Blocker {text} "), color);
        let clickable = c.enabled && p.site.is_some();
        drop(c);
        let r = ui.add(egui::Label::new(label).sense(egui::Sense::click()));
        let r = if clickable { as_button(r, &format!("Blocker {text}")) } else { r };
        clickable && r.clicked()
    }

    /// Was der Blocker auf der sichtbaren Seite getan hat (für die Hilfe).
    fn blocker_info(&self) -> String {
        let c = self.compiler.borrow();
        let p = c.page();
        if !c.enabled {
            "Der Blocker ist in den Einstellungen abgeschaltet.".to_owned()
        } else if p.full_load {
            format!(
                "{} wird vollständig geladen (kein Blocker, kein Budget). Klick aufs Schild schaltet den Blocker wieder ein.",
                p.site.as_deref().unwrap_or("Diese Seite")
            )
        } else {
            let mut tip = format!(
                "{} von {} Requests blockiert ({} durch Skript-Budget)\n≈ {} KB eingespart (geschätzt)\nDrittanbieter-JS geladen: {} KB von {} KB Budget",
                p.blocked(),
                p.requests,
                p.blocked_budget,
                p.saved_bytes_est / 1024,
                p.third_party_js_bytes / 1024,
                c.budget_bytes / 1024,
            );
            if p.cosmetic_rules > 0 {
                tip += &format!("\n{} Elemente-Regeln aktiv", p.cosmetic_rules);
            }
            if let Some(cmp) = &p.consent {
                tip += &format!("\nCookie-Banner abgelehnt ({cmp})");
            }
            if !c.has_engine() {
                tip += "\n(Filterlisten werden noch geladen)";
            }
            tip
        }
    }

    fn suggestions_ui(&mut self, ui: &mut egui::Ui) {
        let mut clicked = None;
        let layout = egui::Layout::top_down_justified(egui::Align::LEFT);
        ui.with_layout(layout, |ui| {
            for (i, s) in self.suggestions.iter().enumerate() {
                let selected = self.selected == Some(i);
                let label = if s.title.is_empty() {
                    RichText::new(&s.url)
                } else {
                    RichText::new(format!("{}  —  {}", s.title, s.url))
                };
                let button = egui::Button::selectable(selected, label.size(13.0))
                    .min_size(egui::vec2(0.0, SUGGESTION_HEIGHT));
                if ui.add(button).clicked() {
                    clicked = Some(i);
                }
            }
        });
        if let Some(i) = clicked {
            self.selected = Some(i);
            self.submit_omnibox();
        }
    }

    fn overlay_ui(&mut self, ui: &mut egui::Ui) {
        match self.overlay {
            Overlay::None => {}
            Overlay::Notice(text) => {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(text).size(16.0));
                    ui.add_space(12.0);
                    if ui.button("Zurück zur Seite (Esc)").clicked() {
                        self.overlay = Overlay::None;
                    }
                });
            }
            Overlay::Debug => self.debug_ui(ui),
            Overlay::Settings(_) => self.settings_ui(ui),
            Overlay::Stack(_) => self.stack_ui(ui),
            Overlay::Ai(_) => self.ai_ui(ui),
            Overlay::AiConsent(_) => self.ai_consent_ui(ui),
            Overlay::LocalAi(_) => self.local_setup_ui(ui),
            Overlay::Help => self.help_ui(ui),
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) && !self.editing {
            self.overlay = Overlay::None;
        }
    }

    /// Hilfe (Menü → „Hilfe“): was die Leiste zeigt, A/B, Tastenkürzel und was auf der
    /// sichtbaren Seite gerade passiert. Ersetzt die früheren Hinweise beim Überfahren.
    fn help_ui(&mut self, ui: &mut egui::Ui) {
        let mod_key = if cfg!(target_os = "macos") { "Cmd" } else { "Strg" };
        let engine = self.engine_info();
        let blocker = self.blocker_info();
        let mut close = false;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Hilfe");
            ui.add_space(12.0);

            // Zwei Spalten; der Text rechts bricht um (ein Grid ließe ihn aus dem Fenster laufen).
            let rows = |ui: &mut egui::Ui, rows: &[(&str, String)]| {
                const LEFT: f32 = 190.0;
                let right = (ui.available_width() - LEFT - 8.0).clamp(240.0, 640.0);
                for (what, text) in rows {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(LEFT, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_width(LEFT);
                                ui.label(RichText::new(*what).strong());
                            },
                        );
                        ui.vertical(|ui| {
                            ui.set_max_width(right);
                            ui.add(egui::Label::new(text.as_str()).wrap());
                        });
                    });
                    ui.add_space(6.0);
                }
            };

            ui.label(RichText::new("Die Leiste").size(16.0).color(theme::ACCENT));
            ui.add_space(6.0);
            rows(ui, &[
                ("Pfeile", "Zurück und vor (Alt+Pfeil links / Alt+Pfeil rechts).".into()),
                (
                    "A / B",
                    "Welche Engine die Seite anzeigt. A = Servo, Yuls eigene Engine (in Erprobung). \
                     B = die System-WebView (Windows: Edge WebView2, Mac: WebKit) – Standard, \
                     läuft auf praktisch jeder Seite. Blau = normal gewählt, orange = Yul ist \
                     auf die andere Engine ausgewichen, weil die Seite dort nicht lief. \
                     Klick aufs Schild oder "
                        .to_owned()
                        + mod_key
                        + "+E wechselt die Engine für diese Seite. Welche wann? Siehe „A oder B?“ weiter unten.",
                ),
                ("Adressleiste", format!("Suchen oder Adresse eingeben ({mod_key}+L oder F6). Ein „?“ am Anfang fragt die KI zur Seite.")),
                ("+", format!("Neue leere Seite ({mod_key}+T). Die jetzige bleibt im Dashboard.")),
                (
                    "4 Kästen",
                    "4 Fenster: Dieses Fenster und drei neue teilen sich den Bildschirm. Danach ist \
                     der Knopf orange – ein Klick (in einem der vier Fenster) lässt nur dieses \
                     Fenster stehen, in alter Größe."
                        .into(),
                ),
                (
                    "Dashboard",
                    format!("Alle Seiten dieser Sitzung ({mod_key}+K). „daneben“ oder Umschalt+Enter öffnet bis zu 4 Seiten nebeneinander in diesem Fenster."),
                ),
                (
                    "Blocker",
                    "Zahl der blockierten Anfragen (Werbung, Tracker, Cookie-Banner). Klick: diese Seite \
                     vollständig laden (rot „voll“), noch ein Klick schaltet den Blocker wieder ein."
                        .into(),
                ),
                (
                    "privat",
                    "Orange = privates Fenster: Verlauf, Dashboard, Cookies und Logins werden beim Schließen \
                     gelöscht. Grau = normales Fenster. Klick öffnet ein Fenster im anderen Modus."
                        .into(),
                ),
            ]);

            ui.add_space(16.0);
            ui.label(RichText::new("A oder B?").size(16.0).color(theme::ACCENT));
            ui.add_space(6.0);
            rows(ui, &[
                (
                    "Kurz gesagt",
                    "Für normales Surfen ist B die bessere Wahl – auch beim Tempo. A lohnt sich bisher \
                     nur zum Ausprobieren."
                        .into(),
                ),
                (
                    "Tempo",
                    "Im Alltag etwa gleich schnell: Der erste Inhalt erscheint in beiden nach rund 0,8 s. \
                     Ganz fertig geladen ist B meist etwas früher (DuckDuckGo-Suche: B 1,0–1,2 s, A 1,6–1,9 s). \
                     Servo startet erst, wenn A zum ersten Mal gebraucht wird – die erste Seite danach \
                     dauert etwas länger."
                        .into(),
                ),
                (
                    "B nehmen",
                    "Immer – das ist der Standard: Online-Banking, Logins, Einkaufen, Mediatheken, \
                     Videoplattformen, alles Wichtige. B läuft auf praktisch jeder Seite."
                        .into(),
                ),
                (
                    "A nehmen",
                    format!(
                        "Zum Ausprobieren auf einfachen Seiten zum Lesen (Wikipedia, Nachrichten, Blogs). \
                         {mod_key}+E merkt sich A für diese Domain; geht etwas kaputt, mit {mod_key}+E zurück. \
                         Stürzt A ab, wechselt Yul von selbst zu B (Schild orange)."
                    ),
                ),
                (
                    "Sicherheit B",
                    if cfg!(target_os = "macos") {
                        "Sicherer, deshalb Standard: Apples WebKit (wie Safari) mit dessen Sandbox. \
                         Sicherheitsupdates kommen automatisch mit macOS, unabhängig von Yul."
                    } else {
                        "Sicherer, deshalb Standard: Microsofts Edge-Engine mit Chromiums ausgereifter Sandbox. \
                         Sicherheitsupdates kommen automatisch über Windows, unabhängig von Yul."
                    }
                    .into(),
                ),
                (
                    "Sicherheit A",
                    "Abgeschirmt, aber weniger erprobt: Servo ist ein junges Projekt, viel weniger geprüft \
                     als Chromium, und Korrekturen kommen nur mit neuen Yul-Versionen. Yul sperrt Servo \
                     deshalb ein: Es sieht nur seinen eigenen Ordner (keine anderen Dateien, kein \
                     localhost), darf keine Programme starten, endet mit Yul, lehnt ungültige Zertifikate \
                     ab und öffnet Pop-ups nur nach echtem Klick. Logins und Zahlungen trotzdem lieber in B."
                        .into(),
                ),
            ]);
            if cfg!(target_os = "macos") {
                ui.label(RichText::new("Auf dem Mac gibt es bisher nur B.").weak());
            }

            ui.add_space(16.0);
            ui.label(RichText::new("Tastenkürzel").size(16.0).color(theme::ACCENT));
            ui.add_space(6.0);
            rows(ui, &[
                (&*format!("{mod_key}+L, F6"), "Adressleiste".into()),
                (&*format!("{mod_key}+T"), "Neue Seite".into()),
                (&*format!("{mod_key}+K"), "Dashboard".into()),
                (&*format!("{mod_key}+E"), "Engine wechseln (A oder B)".into()),
                (&*format!("{mod_key}+J"), "Seite zusammenfassen (KI, falls eingeschaltet)".into()),
                (&*format!("{mod_key}+,"), "Einstellungen".into()),
                ("Alt+Pfeil links / rechts", "Zurück / vor".into()),
                (&*format!("F5, {mod_key}+R"), "Neu laden".into()),
                ("Esc", "Menü, Dashboard, Einstellungen oder diese Hilfe schließen".into()),
            ]);

            ui.add_space(16.0);
            ui.label(RichText::new("Diese Seite").size(16.0).color(theme::ACCENT));
            ui.add_space(6.0);
            rows(ui, &[("Engine", engine), ("Blocker", blocker)]);

            ui.add_space(20.0);
            if ui.button("Zurück zur Seite (Esc)").clicked() {
                close = true;
            }
        });
        if close {
            self.overlay = Overlay::None;
        }
    }

    fn stack_ui(&mut self, ui: &mut egui::Ui) {
        let live: HashMap<i64, LiveReason> =
            self.pages.iter().filter_map(|p| Some((p.snap?, p.live?))).collect();
        let open = self.open_entries();
        let can_split = self.can_split();
        let Overlay::Stack(stack) = &mut self.overlay else { return };
        let Some(files) = &self.snap_files else {
            ui.label("Snapshot-Ordner nicht verfügbar.");
            return;
        };
        let shown = stack::Shown { live: &live, open: &open, can_split };
        match stack.ui(ui, &self.store, files, &shown) {
            StackAction::None => {}
            StackAction::Open(id) => {
                log::debug!("Dashboard: {id} von {} öffnen", stack.len());
                self.overlay = Overlay::None;
                self.restore_entry(id);
            }
            StackAction::OpenSide(id) => {
                log::debug!("Dashboard: {id} daneben öffnen");
                self.overlay = Overlay::None;
                self.open_in_split(id);
            }
            StackAction::OpenUrl(url) => {
                self.overlay = Overlay::None;
                self.leave_then(Then::Open(url));
            }
            StackAction::OpenUrlSide(url) => {
                self.overlay = Overlay::None;
                // Eintrag anlegen (oder den vorhandenen nehmen), dann wie eine Karte daneben.
                let id = match self.store.snapshot_by_url(&url) {
                    Ok(Some(id)) => Some(id),
                    _ => self.store.create_snapshot(&url, self.router.choose(&url).0.letter()).ok(),
                };
                if let Some(id) = id {
                    self.open_in_split(id);
                }
            }
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        let saver = self.power.current();
        let Overlay::Settings(draft) = &mut self.overlay else { return };
        let mut action = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_max_width(640.0);
            ui.heading("Einstellungen");
            ui.add_space(12.0);

            egui::Grid::new("settings").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                {
                    use yul_core::Appearance;
                    ui.label("Ansicht");
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut draft.appearance, Appearance::Light, "Hell");
                            ui.radio_value(&mut draft.appearance, Appearance::Dark, "Dunkel");
                            ui.radio_value(&mut draft.appearance, Appearance::System, "System");
                        });
                        let os = if cfg!(target_os = "macos") { "macOS" } else { "Windows" };
                        ui.label(
                            RichText::new(format!(
                                "„System“ folgt der Einstellung von {os} (auch beim Umschalten). Die Vorschau gilt sofort, gespeichert wird mit „Speichern“."
                            ))
                            .small()
                            .weak(),
                        );
                    });
                    ui.end_row();
                }

                ui.label("Privat");
                ui.vertical(|ui| {
                    ui.checkbox(&mut draft.private_mode, "Yul startet als privates Fenster")
                        .on_hover_text("Verlauf, Dashboard, Cookies, Logins und Website-Daten leben nur bis zum Schließen.");
                    let note = if self.private {
                        "Dieses Fenster ist privat: Verlauf, Dashboard, Cookies und Logins werden beim Schließen gelöscht."
                    } else {
                        "Dieses Fenster ist normal: Verlauf, Dashboard und Logins bleiben gespeichert."
                    };
                    ui.label(RichText::new(note).small().weak());
                    ui.label(
                        RichText::new("Gilt für den nächsten Start. Ein Fenster im anderen Modus öffnet das Schild „privat“ in der Leiste.")
                            .small()
                            .weak(),
                    );
                });
                ui.end_row();

                let label = ui.label("Suchmaschine").id;
                ui.add(
                    egui::TextEdit::singleline(&mut draft.search_template)
                        .desired_width(420.0)
                        .hint_text(yul_core::settings::DEFAULT_SEARCH),
                )
                .labelled_by(label)
                .on_hover_text("{} wird durch die Suchanfrage ersetzt");
                ui.end_row();

                let label = ui.label("Startseite").id;
                ui.add(
                    egui::TextEdit::singleline(&mut draft.homepage)
                        .desired_width(420.0)
                        .hint_text("leer = leere Seite"),
                )
                .labelled_by(label);
                ui.end_row();

                ui.label("");
                ui.add_enabled(
                    !draft.private_mode,
                    egui::Checkbox::new(&mut draft.restore_last_page, "Beim Start die zuletzt angezeigte Seite zurückholen"),
                )
                .on_disabled_hover_text("Als privates Fenster merkt sich Yul keine Seite über das Beenden hinaus.");
                ui.end_row();

                {
                    use yul_core::AiMode;
                    ui.label("KI");
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut draft.ai_mode, AiMode::Off, "Aus");
                        ui.radio_value(&mut draft.ai_mode, AiMode::Local, "Lokal");
                        ui.radio_value(&mut draft.ai_mode, AiMode::Web, "Web");
                    });
                    ui.end_row();

                    ui.label("");
                    ui.label(
                        RichText::new(match draft.ai_mode {
                            AiMode::Off => "Kein KI-Code läuft. Strg+J und ? in der Omnibox sind aus.",
                            AiMode::Local => "Seiteninhalte bleiben auf diesem Rechner (Ollama, LM Studio, llama.cpp-Server).",
                            AiMode::Web => "Seitentext, Titel und URL gehen beim Auslösen an den Web-Endpunkt.",
                        })
                        .small()
                        .weak(),
                    );
                    ui.end_row();

                    let label = ui.label("Lokal: Endpunkt").id;
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.ai_local_url)
                            .desired_width(420.0)
                            .hint_text(yul_core::ai::DEFAULT_LOCAL_URL),
                    )
                    .labelled_by(label)
                    .on_hover_text("OpenAI-kompatibel, nur localhost/127.0.0.1. Ollama: http://127.0.0.1:11434/v1, LM Studio: http://127.0.0.1:1234/v1");
                    ui.end_row();
                    if !yul_core::ai::is_local_endpoint(&draft.ai_local_url) {
                        ui.label("");
                        ui.colored_label(theme::DANGER, "Nur Adressen auf diesem Rechner (localhost, 127.0.0.1).");
                        ui.end_row();
                    }

                    let label = ui.label("Lokal: Modell").id;
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.ai_local_model)
                            .desired_width(420.0)
                            .hint_text("leer = erstes verfügbare Modell, z. B. qwen3:4b"),
                    )
                    .labelled_by(label);
                    ui.end_row();

                    ui.label("");
                    ui.horizontal(|ui| {
                        if draft.local_managed() {
                            ui.label(RichText::new(format!("Yul-Modell in {}", draft.ai_local_dir)).small().weak());
                        } else if ui
                            .button("Lokales Modell herunterladen …")
                            .on_hover_text("Kein Ollama/LM Studio? Yul lädt llama.cpp und ein 4B-Modell (ca. 2,7 GB) und startet es selbst.")
                            .clicked()
                        {
                            action = Some("local_setup");
                        }
                    });
                    ui.end_row();

                    let label = ui.label("Web: Endpunkt").id;
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.ai_web_url)
                            .desired_width(420.0)
                            .hint_text("https://api.anbieter.example/v1"),
                    )
                    .labelled_by(label)
                    .on_hover_text("OpenAI-kompatibel (Cloud-API oder eigener GPU-Server)");
                    ui.end_row();

                    let label = ui.label("Web: Modell").id;
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.ai_web_model)
                            .desired_width(420.0)
                            .hint_text("leer = erstes verfügbare Modell"),
                    )
                    .labelled_by(label);
                    ui.end_row();

                    let label = ui.label("Embedding-Modell").id;
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.ai_embed_model)
                            .desired_width(420.0)
                            .hint_text("leer = Chat-Modell, z. B. nomic-embed-text"),
                    )
                    .labelled_by(label)
                    .on_hover_text("Für die Dashboard-Suche in natürlicher Sprache. Ohne KI sucht das Dashboard im Volltext.");
                    ui.end_row();

                    let label = ui.label("Web: API-Key").id;
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.ai_key_input)
                                .password(true)
                                .desired_width(300.0)
                                .hint_text(if self.ai_key_saved { "gespeichert – leer lassen = behalten" } else { "nicht gesetzt" }),
                        )
                        .labelled_by(label);
                        if self.ai_key_saved && ui.button("Löschen").clicked() {
                            action = Some("delete_ai_key");
                        }
                    })
                    .response
                    .on_hover_text(if cfg!(target_os = "macos") {
                        "Liegt im Schlüsselbund (Dienst „Yul“), nicht in der Yul-Datenbank."
                    } else {
                        "Liegt in der Windows-Anmeldeinformationsverwaltung, nicht in der Yul-Datenbank."
                    });
                    ui.end_row();

                    let label = ui.label("Gesperrte Domains").id;
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.ai_blocked)
                            .desired_width(420.0)
                            .desired_rows(5)
                            .font(egui::TextStyle::Monospace),
                    )
                    .labelled_by(label)
                    .on_hover_text("Eine Domain pro Zeile (gilt auch für Subdomains), # = Kommentar. Dort ist die KI nie aktiv, auch nicht lokal.");
                    ui.end_row();
                }

                ui.label("Seiten-Compiler");
                ui.checkbox(&mut draft.compiler_enabled, "Werbung/Tracker filtern, Cookie-Banner ablehnen");
                ui.end_row();

                ui.label("Skript-Budget");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut draft.script_budget_kb).range(50..=10_000).speed(10).suffix(" KB"));
                    ui.label(RichText::new("Drittanbieter-JavaScript pro Seite").weak());
                });
                ui.end_row();

                let label = ui.label("Vorladen").id;
                ui.horizontal(|ui| {
                    ui.add(egui::Slider::new(&mut draft.prerender_pool, 0..=yul_core::predict::MAX_POOL))
                        .labelled_by(label);
                    ui.label(
                        RichText::new("Seiten, die wahrscheinlich als Nächstes kommen, unsichtbar vorladen (0 = aus)")
                            .weak(),
                    );
                });
                ui.end_row();
                if let Some(r) = saver.reason() {
                    ui.label("");
                    ui.label(RichText::new(format!("Gerade pausiert: {r}")).weak());
                    ui.end_row();
                }
            });

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if ui.button("Speichern").clicked() {
                    action = Some("save");
                }
                if ui.button("Abbrechen").clicked() {
                    action = Some("cancel");
                }
            });

            ui.add_space(24.0);
            ui.separator();
            ui.label(RichText::new("Filterlisten").strong());
            {
                let c = self.compiler.borrow();
                match &c.lists {
                    Some(info) => {
                        for l in &info.lists {
                            ui.label(format!("{}: {} Regeln", l.name, l.rules));
                        }
                        ui.label(RichText::new(format!("Stand: {}", fmt_age(info.built_at))).weak());
                    }
                    None => {
                        ui.label("Noch keine Filterlisten geladen.");
                    }
                }
            }
            if !self.filter_status.is_empty() {
                ui.label(RichText::new(&self.filter_status).weak());
            }
            if ui.button("Filterlisten jetzt aktualisieren").clicked() {
                action = Some("update_filters");
            }
            let sites = self.store.full_load_sites().unwrap_or_default();
            if !sites.is_empty() {
                ui.add_space(8.0);
                ui.label(format!("Vollständig geladen (ohne Compiler): {}", sites.join(", ")));
                if ui.button("Alle Ausnahmen entfernen").clicked() {
                    action = Some("clear_exceptions");
                }
            }

            ui.add_space(24.0);
            ui.separator();
            ui.label(RichText::new("Engines").strong());
            if self.router.a_available() {
                let learned = self.router.learned();
                if learned.is_empty() {
                    ui.label(RichText::new("Lernliste leer – Strg+E auf einer Seite merkt sich die Engine für die Domain.").weak());
                } else {
                    let text = learned
                        .iter()
                        .map(|(site, k)| format!("{site} → {}", k.letter()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.label(format!("Lernliste: {text}"));
                    if ui.button("Lernliste leeren").clicked() {
                        action = Some("clear_learned");
                    }
                }
            } else {
                ui.label(RichText::new("Engine A (Servo) ist in diesem Build nicht enthalten – alle Seiten laufen in Engine B.").weak());
            }
            ui.label(
                RichText::new(format!(
                    "Cookie-Master-Store: {} Cookies (verschlüsselt, Schlüssel {})",
                    self.store.cookie_count().unwrap_or(0),
                    if cfg!(windows) { "in der Windows-Anmeldeinformationsverwaltung" } else { "nur für diese Sitzung" }
                ))
                .small()
                .weak(),
            );

            ui.add_space(24.0);
            ui.separator();
            ui.label(RichText::new("Daten").strong());
            let n = self.store.history_len().unwrap_or(0);
            let snaps = self.store.snapshot_ids().map_or(0, |v| v.len());
            ui.horizontal(|ui| {
                if ui.button(format!("Verlauf löschen ({n} Einträge)")).clicked() {
                    action = Some("clear_history");
                }
                if ui.button(format!("Dashboard leeren ({snaps} Seiten)")).clicked() {
                    action = Some("clear_stack");
                }
                if ui.button("Cookies & Website-Daten löschen").clicked() {
                    action = Some("clear_web");
                }
            });
            if self.private {
                ui.label(
                    RichText::new("Privates Fenster: Hier zählen nur die Daten dieses Fensters, sie werden beim Schließen ohnehin gelöscht.")
                        .small()
                        .weak(),
                );
            } else {
                ui.label(RichText::new("Seiten im Dashboard wandern nach 7 Tagen ohne Besuch in den Verlauf.").small().weak());
            }
            ui.label(
                RichText::new(format!("Datenordner: {}", self.data_dir.display()))
                    .small()
                    .weak(),
            );
        });

        match action {
            Some("save") => {
                if let Overlay::Settings(draft) = std::mem::replace(&mut self.overlay, Overlay::None) {
                    let mut s = *draft;
                    if s.search_template.trim().is_empty() {
                        s.search_template = yul_core::settings::DEFAULT_SEARCH.to_owned();
                    }
                    s.last_url.clone_from(&self.settings.last_url);
                    // „app.example.de“ → „https://app.example.de/“, wie in der Omnibox.
                    if let Some(yul_core::omnibox::Resolved::Url(u)) = yul_core::omnibox::resolve(&s.homepage) {
                        s.homepage = u;
                    }
                    // Neue Endpunkt-Adresse = neuer Empfänger: Hinweis erneut zeigen.
                    if s.ai_web_url.trim() != self.settings.ai_web_url.trim() {
                        s.ai_web_confirmed = false;
                    }
                    let key = std::mem::take(&mut self.ai_key_input);
                    if !key.trim().is_empty() {
                        match crate::keychain::set_ai_key(key.trim()) {
                            Ok(()) => self.ai_key_saved = true,
                            Err(e) => log::error!("API-Key speichern: {e:#}"),
                        }
                    }
                    if let Err(e) = s.save(&self.profile) {
                        log::error!("Einstellungen speichern: {e:#}");
                    }
                    {
                        let mut c = self.compiler.borrow_mut();
                        c.enabled = s.compiler_enabled;
                        c.set_budget_kb(s.script_budget_kb);
                    }
                    self.settings = s;
                    self.after_ai_mode_change();
                    self.pool_dirty = true;
                }
            }
            Some("cancel") => {
                self.ai_key_input.clear();
                self.overlay = Overlay::None;
            }
            Some("local_setup") => {
                self.ai_key_input.clear();
                self.open_local_setup();
            }
            Some("delete_ai_key") => match crate::keychain::set_ai_key("") {
                Ok(()) => self.ai_key_saved = false,
                Err(e) => log::error!("API-Key löschen: {e:#}"),
            },
            Some("update_filters") => {
                let _ = self.filter_force.send(());
                self.filter_status = "Aktualisierung angefordert …".into();
            }
            Some("clear_exceptions") => {
                for site in self.store.full_load_sites().unwrap_or_default() {
                    let _ = self.store.set_full_load(&site, false);
                }
                self.compiler.borrow_mut().set_full_load_sites(Vec::new());
            }
            Some("clear_history") => {
                let _ = self.store.clear_history();
            }
            Some("clear_stack") => self.clear_stack(),
            Some("clear_learned") => {
                if let Err(e) = self.router.forget_all(&self.store) {
                    log::error!("Lernliste leeren: {e:#}");
                }
            }
            Some("clear_web") => self.clear_web_data(),
            _ => {}
        }
    }

    /// Cookies und Website-Daten beider Engines und des Cookie-Master-Stores löschen.
    fn clear_web_data(&mut self) {
        // Vorgeladene Seiten hätten sonst noch alte Sitzungen.
        self.drop_pool();
        if let Err(e) = self.store.clear_cookies() {
            log::error!("Cookie-Master-Store leeren: {e:#}");
        }
        for kind in [EngineKind::A, EngineKind::B] {
            match self.pages.iter().find(|p| p.engine.kind == kind) {
                Some(p) => {
                    if let Err(e) = p.engine.clear_browsing_data() {
                        log::error!("Browserdaten {}: {e:#}", kind.letter());
                    }
                }
                // Profile von Engine A sind gerade nicht geöffnet: Ordner einfach entfernen
                // (ein Servo-Prozess ohne Ansicht wird vorher beendet).
                None if kind == EngineKind::A && self.web_context_a.is_none() => {
                    self.servo = None;
                    for dir in [self.web_dir.join("webview-a"), self.web_dir.join("servo")] {
                        if dir.exists()
                            && let Err(e) = std::fs::remove_dir_all(&dir)
                        {
                            log::warn!("{} löschen: {e}", dir.display());
                        }
                    }
                }
                None => log::warn!("Engine {}: keine WebView offen, Daten bleiben bis zum nächsten Mal", kind.letter()),
            }
        }
    }

    /// Alle geparkten Seiten verwerfen (die sichtbare bleibt, Live-Seiten werden beendet).
    fn clear_stack(&mut self) {
        let live: Vec<ViewId> = self.pages.iter().filter(|p| p.live.is_some()).map(|p| p.engine.id).collect();
        for v in live {
            self.close_page(v);
        }
        let open = self.open_entries();
        for id in self.store.snapshot_ids().unwrap_or_default() {
            if !open.contains(&id) {
                let _ = self.store.delete_snapshot(id);
                if let Some(f) = &self.snap_files {
                    f.remove(id);
                }
            }
        }
    }

    fn debug_ui(&mut self, ui: &mut egui::Ui) {
        let ms = |d: Option<Duration>| d.map_or("–".to_owned(), |d| format!("{} ms", d.as_millis()));
        ui.heading("Debug (Strg+Shift+D)");
        ui.add_space(8.0);
        egui::Grid::new("debug").num_columns(3).striped(true).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.strong("Metrik");
            ui.strong("Wert");
            ui.strong("Ziel v0.1");
            ui.end_row();
            row(ui, "Kaltstart bis Omnibox bereit", &ms(self.omnibox_ready), "< 400 ms");
            row(ui, "Kaltstart bis Snapshot sichtbar", &ms(self.first_paint_snapshot), "–");
            row(ui, "Engine B bereit", &ms(self.engine_ready), "–");
            row(ui, "Letzte Navigation (Start bis fertig)", &ms(self.last_load), "–");
            row(ui, "Snapshot wiederherstellen (sichtbar)", &ms(self.last_restore), "< 50 ms");
            row(ui, "Snapshot aufnehmen (Bild + Zustand)", &ms(self.last_capture), "–");
            row(ui, "Navigationen / Wiederherstellungen", &format!("{} / {}", self.navigations, self.restores), "–");
            let live = self.pages.iter().filter(|p| p.live.is_some()).count();
            row(ui, "WebViews (davon live geparkt)", &format!("{} ({live})", self.pages.len()), &format!("live max. {MAX_LIVE}"));
            row(ui, "Dashboard-Einträge", &self.store.snapshot_ids().map_or(0, |v| v.len()).to_string(), "–");
            row(ui, "Verlaufseinträge", &self.store.history_len().unwrap_or(0).to_string(), "–");
            let engine = match self.active_page() {
                Some(p) => format!("{} – {}", p.engine.kind.letter(), p.route.describe()),
                None => "keine".to_owned(),
            };
            row(ui, "Aktive Engine", &engine, "–");
            row(ui, "Engine-Wechsel (Sitzung)", &self.switches.to_string(), "–");
            let sync = match &self.last_sync {
                Some(s) => format!(
                    "{}: {} gelesen, {} gesetzt, {} gelöscht, {} ms",
                    s.site,
                    s.read,
                    s.set,
                    s.removed,
                    s.took.as_millis()
                ),
                None => "–".to_owned(),
            };
            row(ui, "Letzter Cookie-Sync", &sync, "Login bleibt");
            row(ui, "Cookie-Master-Store", &format!("{} Cookies", self.store.cookie_count().unwrap_or(0)), "–");
            row(
                ui,
                "Router",
                &format!("{} Kompat-Einträge, {} gelernt", self.router.compat_len(), self.router.learned().len()),
                "–",
            );
            let ps = &self.pool_stats;
            let rate = ps.hit_rate().map_or("–".to_owned(), |r| format!("{r:.0} % ({}/{})", ps.hits, ps.navigations));
            row(ui, "Prerender-Hit-Rate", &rate, "> 30 %");
            let swap = ps.last_swap.map_or("–".to_owned(), |d| format!("{:.1} ms", d.as_secs_f64() * 1000.0));
            row(ui, "Navigation aus Prerender-Pool (zuletzt)", &swap, "< 16 ms");
            let pooled = self.pool.borrow().len();
            row(
                ui,
                "Vorgeladen",
                &format!("{pooled} von {} (gesamt {}, verfallen {})", self.pool_size(), ps.created, ps.expired),
                "–",
            );
            let saver = self.power.current().reason().map_or("aus".to_owned(), |r| format!("an ({r})"));
            row(ui, "Sparmodus (kein Vorladen)", &saver, "–");
            row(ui, "Dashboard-Suche (Embeddings)", &self.indexer.status, "–");
            let checked = self.updater.checked().map_or(String::new(), |t| {
                format!(", geprüft vor {} min", t.elapsed().as_secs() / 60)
            });
            row(
                ui,
                &format!("Update (Version {})", crate::updater::VERSION),
                &format!("{}{checked}", self.updater.status().text()),
                "–",
            );
            let c = self.compiler.borrow();
            let rate = c.session.third_party_block_rate().map_or("–".to_owned(), |r| format!("{r:.0} %"));
            row(ui, "Blockierte Drittanbieter-Requests (Sitzung)", &rate, "> 40 %");
        });

        let c = self.compiler.borrow();
        ui.add_space(16.0);
        ui.strong("Seiten-Compiler");
        ui.add_space(4.0);
        egui::Grid::new("debug-compiler").num_columns(3).striped(true).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.strong("");
            ui.strong("Diese Seite");
            ui.strong("Sitzung");
            ui.end_row();
            let (p, s) = (c.page(), &c.session);
            row(ui, "Requests", &p.requests.to_string(), &s.requests.to_string());
            row(ui, "davon Drittanbieter", &p.third_party.to_string(), &s.third_party.to_string());
            row(ui, "blockiert (Filter + Budget)", &format!("{} + {}", p.blocked_filter, p.blocked_budget), &s.blocked.to_string());
            row(ui, "eingespart (geschätzt)", &kb(p.saved_bytes_est), &kb(s.saved_bytes_est));
            row(ui, "Drittanbieter-JS geladen", &format!("{} / {}", kb(p.third_party_js_bytes), kb(c.budget_bytes)), "–");
            row(ui, "Elemente-Regeln (kosmetisch)", &p.cosmetic_rules.to_string(), "–");
            row(ui, "Cookie-Banner abgelehnt", p.consent.as_deref().unwrap_or("–"), &s.consent_rejected.to_string());
            row(ui, "Modus", if !c.enabled { "aus" } else if p.full_load { "vollständig laden" } else { "aktiv" }, "–");
        });
        ui.add_space(6.0);
        let lists = match &c.lists {
            Some(i) => format!(
                "Filter: {} Regeln, {} in {} ms, Stand {}",
                i.total_rules(),
                if i.from_cache { "aus Cache" } else { "kompiliert" },
                i.load_ms,
                fmt_age(i.built_at)
            ),
            None => "Filter: noch nicht geladen".to_owned(),
        };
        ui.label(RichText::new(lists).weak());
        if let Some(t) = self.filters_ready {
            ui.label(RichText::new(format!("Filter bereit nach {} ms ab Start", t.as_millis())).weak());
        }
        drop(c);
        if let Some(e) = &self.engine_error {
            ui.add_space(12.0);
            ui.colored_label(theme::DANGER, format!("Engine-Fehler: {e}"));
        }
        ui.add_space(16.0);
        ui.strong("Engine A");
        let servo = match (&self.servo_exe, &self.servo) {
            (None, _) => "yul-servo.exe nicht gefunden – ohne Platzhalter geht alles an Engine B".to_owned(),
            (Some(_), Some(h)) if h.alive() => "Servo läuft".to_owned(),
            (Some(_), _) => "Servo bereit (startet beim ersten Bedarf)".to_owned(),
        };
        ui.label(format!("{servo}; Abstürze in dieser Sitzung: {}", self.servo_crashes));
        let mut stand_in = self.stand_in;
        if ui
            .checkbox(&mut stand_in, "Platzhalter: isolierte WebView2 mit eigenem Profil statt Servo")
            .on_hover_text(
                "Engine A ist dann eine zweite WebView2 mit getrennten Cookies – zum Testen von Router,\n\
                 Strg+E und Cookie-Sync ohne Servo. Gilt für neu geöffnete Seiten.",
            )
            .changed()
        {
            self.stand_in = stand_in;
            self.router.set_a_available(stand_in || self.servo_exe.is_some());
            let _ = self.profile.set_setting(K_STAND_IN, if stand_in { "1" } else { "0" });
        }
        ui.add_space(12.0);
        ui.label(RichText::new(format!("Yul {}", env!("CARGO_PKG_VERSION"))).weak());
    }

    /// Zeigt den Screenshot des wiederhergestellten Eintrags, bis die Seite fertig ist.
    fn reveal_ui(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let Some(r) = &mut self.reveal else { return };
        let ppp = ui.ctx().pixels_per_point();
        let [w, h] = r.texture.resolution().map(|v| v as f32 / ppp);
        let img = egui::Rect::from_min_size(rect.min, egui::vec2(w, h));
        let painter = ui.painter_at(rect);
        painter.image(r.texture.id(), img, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        let badge = egui::Rect::from_min_size(rect.right_top() + egui::vec2(-96.0, 8.0), egui::vec2(88.0, 22.0));
        painter.rect_filled(badge, 4.0, theme::surface().gamma_multiply(0.85));
        painter.text(badge.center(), egui::Align2::CENTER_CENTER, "lädt …", egui::FontId::proportional(12.0), theme::text());
        if !r.shown {
            r.shown = true;
            if r.startup {
                self.first_paint_snapshot = Some(self.t0.elapsed());
            } else {
                self.last_restore = Some(r.started.elapsed());
                log::info!("Wiederhergestellt: Bild sichtbar nach {} µs", r.started.elapsed().as_micros());
            }
        }
    }

    /// Beim Start: Screenshot der zuletzt angezeigten Seite schon vor der WebView zeigen.
    /// Die Startgröße (1280×820 Punkte) passt auf kleinen oder hoch skalierten Bildschirmen
    /// (z. B. 1920×1080 bei 125 % = 1536×864 Punkte) nicht: Windows setzt das Fenster dann
    /// versetzt hin und es ragt unten aus dem Bild. Einmal beim Start prüfen und notfalls
    /// auf 90 % des Bildschirms verkleinern und zentrieren.
    fn fit_window_to_monitor(&mut self, ctx: &egui::Context) {
        if self.window_fitted {
            return;
        }
        let (monitor, outer, inner) =
            ctx.input(|i| (i.viewport().monitor_size, i.viewport().outer_rect, i.viewport().inner_rect));
        let (Some(monitor), Some(outer), Some(inner)) = (monitor, outer, inner) else {
            // Infos kommen erst nach ein paar Frames; nicht ewig warten.
            self.window_fitted = self.frames > 30;
            return;
        };
        self.window_fitted = true;
        if monitor.x <= 0.0 || monitor.y <= 0.0 {
            return;
        }
        // Nur der Hauptbildschirm beginnt sicher bei (0, 0) – auf anderen nichts verschieben.
        let on_primary = outer.min.x >= 0.0 && outer.min.y >= 0.0 && outer.min.x < monitor.x && outer.min.y < monitor.y;
        let fits = outer.width() <= monitor.x && outer.height() <= monitor.y;
        if !on_primary || (fits && outer.max.x <= monitor.x && outer.max.y <= monitor.y) {
            return;
        }
        let deco = outer.size() - inner.size();
        let target = (monitor * 0.9).min(outer.size());
        let new_inner = (target - deco).max(egui::vec2(480.0, 320.0));
        let new_outer = new_inner + deco;
        let pos = ((monitor - new_outer) * 0.5).max(egui::Vec2::ZERO);
        log::info!(
            "Fenster {:.0}×{:.0} passt nicht auf {:.0}×{:.0} – verkleinert auf {:.0}×{:.0}",
            outer.width(), outer.height(), monitor.x, monitor.y, new_outer.x, new_outer.y
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(new_inner));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.to_pos2()));
    }

    fn prepare_startup_reveal(&mut self) {
        let Some(snap) = &self.startup_snapshot else { return };
        let Some(files) = &self.snap_files else { return };
        if let Some(texture) = stack::load_texture(&self.egui_ctx, "yul-restore", &files.full_path(snap.id)) {
            self.reveal = Some(Reveal { texture, started: Instant::now(), shown: false, startup: true, ready_at: None });
        }
    }

    /// Positioniert die sichtbare WebView unter der Leiste. Bei offener Vorschlagsliste wird
    /// sie nur nach unten verschoben (nicht verkleinert), damit die Seite kein Re-Layout macht.
    fn place_webview(&mut self, ctx: &egui::Context, content: egui::Rect, push_down: f32) {
        let visible = (matches!(self.overlay, Overlay::None) || self.hold_page) && self.reveal.is_none();
        if self.active_page().is_none() {
            return;
        }
        let z = ctx.zoom_factor();
        let b = [
            content.min.x * z,
            (content.min.y + push_down) * z,
            content.width() * z,
            content.height() * z,
        ];
        self.page_bounds = Some([b[0], content.min.y * z, b[2], b[3]]);
        let set_bounds = visible && self.last_bounds != Some(b);
        let set_visible = visible != self.webview_visible;
        if set_bounds {
            self.last_bounds = Some(b);
        }
        self.webview_visible = visible;
        let Some(page) = self.active_page() else { return };
        if set_bounds {
            page.engine.set_bounds(b[0], b[1], b[2], b[3]);
        }
        if set_visible {
            page.engine.set_visible(visible);
            // Wieder sichtbar (nach Overlay oder Wiederherstellen): Tastatur zur Seite, sonst
            // landen Eingaben und Kürzel im Nirgendwo.
            if visible && !self.editing {
                page.engine.focus();
            }
        }
        if set_visible
            && visible
            && let Some(t) = self.pool_stats.swap_started.take()
        {
            let took = t.elapsed();
            self.pool_stats.last_swap = Some(took);
            log::info!("Vorgeladene Seite sichtbar nach {} µs", took.as_micros());
        }
    }

    /// Ansicht hell/dunkel/System: Einstellung (in den offenen Einstellungen schon der Entwurf,
    /// als Vorschau) und Systemfarbe prüfen, bei Änderung Oberfläche und Titelleiste umfärben.
    fn update_look(&mut self, ctx: &egui::Context) {
        let pref = match &self.overlay {
            Overlay::Settings(draft) => draft.appearance,
            _ => self.settings.appearance,
        };
        let light = wants_light(pref, ctx);
        if self.applied_look == (pref, light) {
            return;
        }
        log::info!("Ansicht: {} ({})", pref.as_str(), if light { "hell" } else { "dunkel" });
        if self.applied_look.0 != pref {
            set_window_theme(ctx, pref);
        }
        self.applied_look = (pref, light);
        theme::apply(ctx, light);
        if let Some(p) = self.parent {
            p.title_bar(light);
        }
        // Schon offene leere Seiten (dunkel bzw. hell erzeugt, siehe `engine.rs`) mit umfärben.
        let (bg, scheme) = if light { ("#fff", "light") } else { ("#000", "dark") };
        let js = format!("document.documentElement.style.background='{bg}';document.documentElement.style.colorScheme='{scheme}';");
        for p in self.pages.iter().filter(|p| p.url.is_empty()) {
            p.engine.eval(&js);
        }
        ctx.request_repaint();
    }

    /// Inkognito: alle Ansichten schließen, dann die Website-Daten dieser Sitzung löschen.
    /// Die Datenbank liegt nur im Arbeitsspeicher und verschwindet mit dem Prozess.
    fn end_private_session(&mut self) {
        self.pool.borrow_mut().clear();
        self.pages.clear();
        self.servo = None;
        self.web_context = None;
        self.web_context_a = None;
        // Mac: WebKit-Speicher der Sitzung (erst jetzt, ohne Ansichten, lässt er sich löschen).
        // Der normale Speicher bleibt unberührt.
        #[cfg(target_os = "macos")]
        crate::private::mac::remove_session();
        self.snap_files = None;
        if crate::private::remove(&self.web_dir, Duration::from_secs(3)) {
            log::info!("Inkognito: Website-Daten dieser Sitzung gelöscht");
        }
    }
}

impl eframe::App for Yul {
    fn on_exit(&mut self) {
        self.dwell.flush(&self.store);
        if self.private {
            self.end_private_session();
        }
        if self.restart_on_exit {
            crate::updater::restart();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let page_bg = theme::bg();
        self.frames += 1;
        if self.frames == 2 {
            self.prepare_startup_reveal();
        }
        self.update_look(&ctx);
        // Aus „4 Fenster“ gestartet: ins eigene Viertel rücken (statt ans Bildschirmmaß anpassen).
        if let Some(area) = self.tile_at.take() {
            match Parent::of(frame) {
                Ok(p) => crate::tile::place(&p, area),
                Err(e) => log::warn!("4 Fenster: kein Fenster-Handle ({e})"),
            }
            self.window_fitted = true;
        }
        // Ein anderes der 4 Fenster hat „zurück zu einem Fenster“ gewählt: dieses schließt sich.
        if self.tile_group.as_ref().is_some_and(crate::tile::Group::closing) {
            self.tile_group = None;
            log::info!("4 Fenster: anderes Fenster bleibt, dieses schließt sich");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.fit_window_to_monitor(&ctx);
        self.ensure_engine(frame);
        self.handle_filter_updates();
        #[cfg(target_os = "macos")]
        crate::compiler_mac::sync(&self.compiler.borrow());
        if let Some(h) = &self.servo {
            h.sync_compiler(&self.compiler.borrow(), &self.data_dir.join("filters"));
            h.sync_pool(&self.pool.borrow());
        }
        self.handle_engine_events();
        for a in keys::poll(&ctx) {
            self.run_action(a);
        }
        self.snapshot_housekeeping();
        self.poll_ai();
        self.run_indexer();
        self.update_pool();
        // Neue Vorladungen sofort melden – der nächste Frame kann Sekunden entfernt sein.
        if let Some(h) = &self.servo {
            h.sync_pool(&self.pool.borrow());
        }

        // Klick in die Seite: das Fenster verliert den Fokus an die WebView → Bearbeitung beenden.
        // Nur auf den Wechsel reagieren – direkt nach Strg+L ist der Fokus noch unterwegs.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if self.window_focused && !focused && self.editing {
            self.end_editing(true);
            ctx.memory_mut(|m| m.surrender_focus(self.omnibox_id));
        }
        // Klick in die Seite (oder in ein anderes Fenster) klappt das Menü zu.
        if self.window_focused && !focused {
            self.menu_open = false;
        }
        if focused != self.window_focused {
            self.shell_focus_since = focused.then(Instant::now);
            // Fenster aktiviert, ohne dass die Omnibox gemeint ist: Tastatur in die Seite, wie in
            // jedem Browser. Sonst bleibt der Fokus im Fenster hängen, wo ihn niemand auswertet.
            if focused
                && !self.editing
                && matches!(self.overlay, Overlay::None)
                && self.reveal.is_none()
                && !ctx.memory(|m| m.focused().is_some())
            {
                self.with_engine(WebEngine::focus);
            }
        }
        self.window_focused = focused;

        // Verweildauer: Seite sichtbar (kein Overlay, kein Überblenden) und jemand sitzt davor.
        let watching = self
            .current
            .filter(|_| matches!(self.overlay, Overlay::None) && self.reveal.is_none())
            .filter(|_| self.active_page().is_some_and(|p| is_web(&p.url)))
            .filter(|_| dwell::user_present(focused));
        self.dwell.tick(&self.store, watching);
        if watching.is_some() {
            ctx.request_repaint_after(yul_core::dwell::TICK);
        }

        let bar = egui::Panel::top("bar")
            .exact_size(BAR_HEIGHT)
            .show_separator_line(false)
            .show(ui, |ui| self.bar_ui(ui));
        // Orangene Linie trennt Leiste und Seite.
        let r = bar.response.rect;
        ui.painter().hline(r.x_range(), r.bottom() - 0.5, egui::Stroke::new(1.0, theme::ACCENT));

        let suggestions_h = if self.editing && !self.suggestions.is_empty() {
            self.suggestions.len() as f32 * (SUGGESTION_HEIGHT + 2.0) + 8.0
        } else {
            0.0
        };
        let item_gap = ui.spacing().item_spacing.y;
        let menu_h = if self.menu_open {
            MENU_ITEMS as f32 * (MENU_ITEM_HEIGHT + item_gap) + MENU_VERSION_HEIGHT + item_gap + 2.0 * MENU_PADDING + 12.0
        } else {
            0.0
        };
        let push_down = suggestions_h + menu_h;

        let content = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(page_bg))
            .show(ui, |ui| {
                let full = ui.max_rect();
                let overlay = !matches!(self.overlay, Overlay::None);
                // Geteilte Ansicht: Kopfzeilen zeichnen; weiter geht es mit dem aktiven Feld.
                let rect = if overlay || self.split.is_empty() {
                    self.pane_rects.clear();
                    full
                } else {
                    self.split_ui(ui, full, push_down)
                };
                if !overlay && self.reveal.is_some() {
                    self.reveal_ui(ui, rect);
                }
                if suggestions_h > 0.0 {
                    ui.add_space(4.0);
                    self.suggestions_ui(ui);
                }
                if menu_h > 0.0 {
                    ui.add_space(4.0);
                    self.menu_ui(ui);
                }
                if overlay {
                    egui::Frame::NONE.inner_margin(24.0).show(ui, |ui| self.overlay_ui(ui));
                } else if !self.engine_ready() && self.reveal.is_none() {
                    ui.centered_and_justified(|ui| match &self.engine_error {
                        Some(e) => {
                            ui.colored_label(theme::DANGER, format!(
                                "Die System-WebView konnte nicht gestartet werden.\n{e}\n\n\
                                 Unter Windows wird die Microsoft-WebView2-Runtime benötigt."
                            ));
                        }
                        None => {
                            ui.spinner();
                        }
                    });
                }
                rect
            })
            .inner;

        self.place_webview(&ctx, content, push_down);
        self.place_side_views(&ctx, push_down);

        if self.omnibox_ready.is_none() && self.frames >= 1 {
            self.omnibox_ready = Some(self.t0.elapsed());
            log::info!("Omnibox bereit nach {:?}", self.omnibox_ready.unwrap());
            if self.settings.start_url().is_none() && self.startup_snapshot.is_none() {
                self.begin_editing();
            }
        }
        if !self.engine_ready() && self.engine_error.is_none() {
            ctx.request_repaint(); // nächster Frame erzeugt die WebView
        }
        if self.loading || self.reveal.is_some() || !self.capturing.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if let Some(at) = self.auto_capture_at {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        // Vorladungen verfallen nach 30 s – auch ohne Eingaben.
        if !self.pool.borrow().is_empty() {
            ctx.request_repaint_after(Duration::from_secs(5));
        }
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn row(ui: &mut egui::Ui, name: &str, value: &str, goal: &str) {
    ui.label(name);
    ui.monospace(value);
    ui.label(RichText::new(goal).weak());
    ui.end_row();
}

fn kb(bytes: u64) -> String {
    format!("{} KB", bytes / 1024)
}

/// „vor 3 h“ o. Ä. für einen Unix-Zeitstempel.
pub fn fmt_age(unix_secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let age = now.saturating_sub(unix_secs);
    match age {
        0..60 => "gerade eben".to_owned(),
        60..3600 => format!("vor {} min", age / 60),
        3600..86_400 => format!("vor {} h", age / 3600),
        _ => format!("vor {} Tagen", age / 86_400),
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Back,
    Forward,
    Plus,
    /// Vier Kästen im Quadrat: „4 Fenster“.
    Tile,
    /// Ein großer Kasten: zurück zu einem Fenster.
    TileBack,
    Menu,
}

/// Für Bildschirmleser (UI Automation über AccessKit): dieses Element ist ein Knopf mit
/// diesem Namen. Die Schilder der Leiste sind klickbare Labels und hießen sonst „Text“.
fn as_button(resp: egui::Response, name: &str) -> egui::Response {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    resp
}

/// Knopf mit selbst gezeichnetem Symbol – unabhängig davon, welche Zeichen die Schrift kennt.
fn icon_button(ui: &mut egui::Ui, icon: Icon, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ICON_SIZE, ICON_SIZE), egui::Sense::click());
    let resp = as_button(
        resp,
        match icon {
            Icon::Back => "Zurück",
            Icon::Forward => "Vor",
            Icon::Plus => "Neue Seite",
            Icon::Tile => "4 Fenster nebeneinander",
            Icon::TileBack => "Zurück zu einem Fenster",
            Icon::Menu => "Menü",
        },
    );
    // Orangener Rahmen; überfahren dunkel-orange gefüllt, aktiv (Menü offen) voll orange.
    let (fill, color) = if active {
        (theme::ACCENT, Color32::BLACK)
    } else if resp.hovered() {
        (theme::accent_fill(), theme::on_accent_fill())
    } else {
        (Color32::TRANSPARENT, theme::text())
    };
    let shape = rect.shrink(0.5);
    ui.painter().rect_filled(shape, 4.0, fill);
    ui.painter().rect_stroke(shape, 4.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
    let stroke = egui::Stroke::new(1.6, color);
    let c = rect.center();
    let s = 6.0;
    let p = ui.painter();
    match icon {
        Icon::Back | Icon::Forward => {
            let d = if matches!(icon, Icon::Back) { -1.0 } else { 1.0 };
            p.line_segment([c - egui::vec2(d * s, 0.0), c + egui::vec2(d * s, 0.0)], stroke);
            let tip = c + egui::vec2(d * s, 0.0);
            p.line_segment([tip, tip + egui::vec2(-d * 4.5, -4.5)], stroke);
            p.line_segment([tip, tip + egui::vec2(-d * 4.5, 4.5)], stroke);
        }
        Icon::Plus => {
            p.line_segment([c - egui::vec2(s, 0.0), c + egui::vec2(s, 0.0)], stroke);
            p.line_segment([c - egui::vec2(0.0, s), c + egui::vec2(0.0, s)], stroke);
        }
        Icon::Tile => {
            // 2×2 Kästen, je 5 pt, 2 pt Abstand.
            let (box_size, gap) = (5.0, 2.0);
            for dx in [-1.0, 1.0] {
                for dy in [-1.0, 1.0] {
                    let center = c + egui::vec2(dx, dy) * (box_size + gap) * 0.5;
                    let r = egui::Rect::from_center_size(center, egui::vec2(box_size, box_size));
                    p.rect_stroke(r, 1.0, egui::Stroke::new(1.3, color), egui::StrokeKind::Middle);
                }
            }
        }
        Icon::TileBack => {
            let r = egui::Rect::from_center_size(c, egui::vec2(12.0, 12.0));
            p.rect_stroke(r, 1.5, egui::Stroke::new(1.6, color), egui::StrokeKind::Middle);
        }
        Icon::Menu => {
            for dy in [-4.5, 0.0, 4.5] {
                p.line_segment([c + egui::vec2(-s, dy), c + egui::vec2(s, dy)], stroke);
            }
        }
    }
    resp
}

/// Soll die helle Palette gelten? „System“ folgt dem Betriebssystem (unbekannt = dunkel).
fn wants_light(pref: yul_core::Appearance, ctx: &egui::Context) -> bool {
    match pref {
        yul_core::Appearance::Light => true,
        yul_core::Appearance::Dark => false,
        yul_core::Appearance::System => ctx.system_theme() == Some(egui::Theme::Light),
    }
}

/// Mac: Fensterrahmen (Titelleiste) hell/dunkel wie die Einstellung. Unter Windows färbt
/// [`Parent::title_bar`] die Titelleiste selbst; dort bliebe sonst `system_theme` am
/// erzwungenen Wert hängen.
fn set_window_theme(ctx: &egui::Context, pref: yul_core::Appearance) {
    if cfg!(target_os = "macos") {
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(match pref {
            yul_core::Appearance::System => egui::SystemTheme::SystemDefault,
            yul_core::Appearance::Light => egui::SystemTheme::Light,
            yul_core::Appearance::Dark => egui::SystemTheme::Dark,
        }));
    }
}

/// Fenstermodus aus der Befehlszeile: `--private` / `--normal` (sonst die Einstellung).
fn window_mode_arg() -> Option<bool> {
    std::env::args().skip(1).find_map(|a| match a.as_str() {
        "--private" => Some(true),
        "--normal" => Some(false),
        _ => None,
    })
}

/// Profilordner (`%LOCALAPPDATA%\Yul\data`); ein altes Lenny-Profil wird übernommen
/// (siehe [`yul_core::profile::migrate`]).
fn profile_dir() -> Option<PathBuf> {
    let new = directories::ProjectDirs::from("", "", "Yul")?.data_local_dir().to_path_buf();
    match directories::ProjectDirs::from("", "", "Lenny") {
        Some(old) => Some(yul_core::profile::migrate(old.data_local_dir(), &new)),
        None => Some(new),
    }
}

fn data_dir() -> PathBuf {
    // YUL_DATA_DIR: eigenes Profil, z. B. für Tests neben dem normalen.
    let dir = std::env::var_os("YUL_DATA_DIR")
        .map(PathBuf::from)
        .or_else(profile_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("Yul"));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::error!("Datenordner {} anlegen: {e}", dir.display());
    }
    dir
}
