//! Engine-Router (Punkt 1): entscheidet pro Seite, ob Engine A (Servo) oder Engine B
//! (System-WebView) lädt.
//!
//! Standard ist seit v0.1.5 Engine B: Sie läuft in der Sandbox der System-WebView und
//! bekommt deren Sicherheitsupdates; Servo hat beides (noch) nicht. Servo lädt nur Seiten,
//! für die man es ausdrücklich gewählt hat.
//!
//! Reihenfolge:
//! 1. Lernliste: Domains, bei denen schon einmal gewechselt wurde (Strg+E)
//! 2. Kompat-Liste (`compat.json`) – nur wirksam, solange Engine A Standard ist
//! 3. Standard ([`DEFAULT_ENGINE`]); bei Engine A prüft nach dem Laden [`Health::verdict`],
//!    ob die Seite dort funktioniert, sonst geht es automatisch auf Engine B
//! 4. Manuell: Strg+E wechselt für die aktuelle Seite (und merkt sich das)

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;

use crate::compiler::party::{host_of, site_of_host};
use crate::store::Store;

/// Init-Skript für jede Seite: sammelt Werte für die Heuristik.
pub const HEALTH_JS: &str = include_str!("health.js");
/// Fragt die Werte ab; sie kommen per IPC als `health:{json}` zurück.
pub const HEALTH_REPORT_JS: &str =
    "window.__yulHealth && window.ipc.postMessage('health:' + window.__yulHealth())";
/// So lange nach dem Laden in Engine A wird geprüft.
pub const CHECK_AFTER: Duration = Duration::from_millis(1500);
/// Ab so vielen unbehandelten Skriptfehlern gilt die Seite in Engine A als kaputt.
pub const MAX_JS_ERRORS: u32 = 5;

const BUILTIN_COMPAT: &str = include_str!("compat.json");

/// Engine für alle Seiten ohne Eintrag in der Lernliste.
pub const DEFAULT_ENGINE: EngineKind = EngineKind::B;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EngineKind {
    /// Servo.
    A,
    /// System-WebView (WebView2 / WKWebView).
    B,
}

impl EngineKind {
    pub fn letter(self) -> char {
        match self {
            EngineKind::A => 'A',
            EngineKind::B => 'B',
        }
    }

    pub fn from_letter(c: char) -> Option<Self> {
        match c {
            'A' | 'a' => Some(EngineKind::A),
            'B' | 'b' => Some(EngineKind::B),
            _ => None,
        }
    }

    pub fn other(self) -> Self {
        match self {
            EngineKind::A => EngineKind::B,
            EngineKind::B => EngineKind::A,
        }
    }
}

/// Warum eine Seite in ihrer Engine läuft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Standard-Engine ([`DEFAULT_ENGINE`]).
    Default,
    /// Eintrag der Kompat-Liste.
    Compat(String),
    /// Lernliste (früher gewechselt).
    Learned,
    /// Heuristik nach dem Laden.
    Fallback(Fallback),
    /// Strg+E.
    Manual,
    /// Engine A gibt es in diesem Build nicht.
    NoEngineA,
}

impl Route {
    pub fn describe(&self) -> String {
        match self {
            Route::Default => "Standard-Engine".into(),
            Route::Compat(d) => format!("Kompat-Liste ({d})"),
            Route::Learned => "Lernliste: hier wurde schon einmal gewechselt".into(),
            Route::Fallback(f) => format!("Automatisch gewechselt: {}", f.describe()),
            Route::Manual => "Manuell gewechselt (Strg+E)".into(),
            Route::NoEngineA => "Engine A (Servo) ist in diesem Build nicht enthalten".into(),
        }
    }
}

/// Grund für den automatischen Wechsel von A nach B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallback {
    /// Seite bleibt leer bzw. ist kaum höher als 50 px.
    Blank,
    /// Absturz der Engine.
    Crash,
    /// Zu viele Skriptfehler.
    JsErrors(u32),
    /// Seite verlangt eine API, die Engine A nicht kann.
    Unsupported(String),
}

impl Fallback {
    pub fn describe(&self) -> String {
        match self {
            Fallback::Blank => "Seite blieb leer".into(),
            Fallback::Crash => "Engine A abgestürzt".into(),
            Fallback::JsErrors(n) => format!("{n} Skriptfehler"),
            Fallback::Unsupported(api) => format!("braucht {api}"),
        }
    }
}

/// Gesundheitswerte aus `health.js`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Health {
    /// Höhe des `<body>` in CSS-Pixeln.
    #[serde(default)]
    pub h: f64,
    /// Länge des sichtbaren Texts.
    #[serde(default)]
    pub text: u64,
    /// Bilder, Videos, Canvas, SVG, iframes.
    #[serde(default)]
    pub media: u64,
    /// Unbehandelte Skriptfehler.
    #[serde(default)]
    pub err: u32,
    /// Aufgerufene, nicht unterstützte APIs.
    #[serde(default)]
    pub api: Vec<String>,
}

impl Health {
    pub fn parse(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    /// `Some(..)` = die Seite funktioniert in Engine A nicht.
    pub fn verdict(&self) -> Option<Fallback> {
        if let Some(api) = self.api.first() {
            return Some(Fallback::Unsupported(api.clone()));
        }
        if self.err >= MAX_JS_ERRORS {
            return Some(Fallback::JsErrors(self.err));
        }
        let empty = self.media == 0 && (self.text == 0 || (self.h < 50.0 && self.text < 20));
        empty.then_some(Fallback::Blank)
    }
}

#[derive(Deserialize)]
struct CompatFile {
    #[serde(default)]
    engine_b: Vec<String>,
}

fn parse_compat(json: &str) -> Result<Vec<String>> {
    let f: CompatFile = serde_json::from_str(json)?;
    Ok(f.engine_b
        .into_iter()
        .map(|d| d.trim().trim_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect())
}

pub struct Router {
    a_available: bool,
    compat: Vec<String>,
    /// Lernliste: registrierbare Domain → Engine.
    learned: HashMap<String, EngineKind>,
    default: EngineKind,
}

impl Router {
    /// `extra_compat`: Inhalt einer zusätzlichen `compat.json` (Update), wird angehängt.
    pub fn new(a_available: bool, store: &Store, extra_compat: Option<&str>) -> Self {
        let mut compat = parse_compat(BUILTIN_COMPAT).expect("mitgelieferte compat.json");
        if let Some(extra) = extra_compat {
            match parse_compat(extra) {
                Ok(more) => compat.extend(more),
                Err(e) => log::warn!("compat.json im Datenordner fehlerhaft: {e}"),
            }
        }
        compat.sort();
        compat.dedup();
        let learned = store
            .engine_sites()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(site, c)| Some((site, EngineKind::from_letter(c)?)))
            .collect();
        Self { a_available, compat, learned, default: DEFAULT_ENGINE }
    }

    /// Die Engine ohne besondere Regel für die Domain (Kompat-Liste eingerechnet).
    fn base(&self, host: Option<&str>) -> (EngineKind, Route) {
        if self.default == EngineKind::A
            && let Some(d) = host.and_then(|h| self.compat_match(h))
        {
            return (EngineKind::B, Route::Compat(d.to_owned()));
        }
        (self.default, Route::Default)
    }

    pub fn a_available(&self) -> bool {
        self.a_available
    }

    pub fn set_a_available(&mut self, on: bool) {
        self.a_available = on;
    }

    pub fn compat_len(&self) -> usize {
        self.compat.len()
    }

    fn compat_match(&self, host: &str) -> Option<&str> {
        self.compat
            .iter()
            .find(|d| host == d.as_str() || host.strip_suffix(d.as_str()).is_some_and(|p| p.ends_with('.')))
            .map(String::as_str)
    }

    /// Engine für `url` und der Grund dafür.
    pub fn choose(&self, url: &str) -> (EngineKind, Route) {
        if !self.a_available {
            return (EngineKind::B, Route::NoEngineA);
        }
        let Some(host) = host_of(url) else { return self.base(None) };
        if let Some(kind) = self.learned.get(&site_of_host(&host)) {
            return (*kind, Route::Learned);
        }
        self.base(Some(host.as_str()))
    }

    /// Merkt sich `kind` für die Domain von `url`. Entspricht das ohnehin der Regel
    /// (Kompat-Liste bzw. Standard), wird der Eintrag stattdessen entfernt.
    pub fn learn(&mut self, store: &Store, url: &str, kind: EngineKind) -> Result<()> {
        let Some(host) = host_of(url) else { return Ok(()) };
        let site = site_of_host(&host);
        if kind == self.base(Some(host.as_str())).0 {
            self.learned.remove(&site);
            store.set_engine_site(&site, None)
        } else {
            self.learned.insert(site.clone(), kind);
            store.set_engine_site(&site, Some(kind.letter()))
        }
    }

    /// Lernliste, alphabetisch.
    pub fn learned(&self) -> Vec<(String, EngineKind)> {
        let mut v: Vec<_> = self.learned.iter().map(|(s, k)| (s.clone(), *k)).collect();
        v.sort();
        v
    }

    pub fn forget_all(&mut self, store: &Store) -> Result<()> {
        self.learned.clear();
        store.clear_engine_sites()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn router() -> (Router, Store) {
        let store = Store::open_in_memory().unwrap();
        (Router::new(true, &store, None), store)
    }

    #[test]
    fn builtin_compat_parses() {
        let (r, _) = router();
        assert!(r.compat_len() > 10);
    }

    #[test]
    fn engine_b_is_default_servo_only_on_request() {
        let (mut r, store) = router();
        assert_eq!(r.choose("https://example.org/"), (EngineKind::B, Route::Default));
        assert_eq!(r.choose("file:///C:/x.html"), (EngineKind::B, Route::Default));
        // Strg+E auf Servo: nur diese Domain lädt dort, auch nach Neustart.
        r.learn(&store, "https://www.example.org/a", EngineKind::A).unwrap();
        assert_eq!(r.choose("https://shop.example.org/"), (EngineKind::A, Route::Learned));
        assert_eq!(r.choose("https://example.net/").0, EngineKind::B);
        assert_eq!(Router::new(true, &store, None).choose("https://example.org/").0, EngineKind::A);
        // Zurück auf B = Eintrag weg.
        r.learn(&store, "https://example.org/", EngineKind::B).unwrap();
        assert!(r.learned().is_empty());
    }

    /// Mit Servo als Standard (bis v0.1.4) greift die Kompat-Liste.
    #[test]
    fn order_compat_learned_default() {
        let (mut r, store) = router();
        r.default = EngineKind::A;
        assert_eq!(r.choose("https://example.org/").0, EngineKind::A);
        assert_eq!(
            r.choose("https://docs.google.com/document/d/1").1,
            Route::Compat("docs.google.com".into())
        );
        // Subdomains zählen mit, fremde Domains mit gleichem Ende nicht.
        assert_eq!(r.choose("https://www.netflix.com/browse").0, EngineKind::B);
        assert_eq!(r.choose("https://notnetflix.com/").0, EngineKind::A);
        // Suchmaschinen laden in Engine B (dort gemessen ~0,5 s schneller fertig).
        assert_eq!(r.choose("https://duckduckgo.com/?q=hilfe").0, EngineKind::B);

        r.learn(&store, "https://www.example.org/a", EngineKind::B).unwrap();
        assert_eq!(r.choose("https://shop.example.org/").1, Route::Learned);
        // Gelerntes überstimmt die Kompat-Liste.
        r.learn(&store, "https://www.netflix.com/", EngineKind::A).unwrap();
        assert_eq!(r.choose("https://www.netflix.com/").0, EngineKind::A);

        // Bleibt nach Neustart erhalten.
        let mut r2 = Router::new(true, &store, None);
        r2.default = EngineKind::A;
        assert_eq!(r2.choose("https://example.org/").0, EngineKind::B);
        assert_eq!(r2.learned().len(), 2);

        // Zurück auf die Regel = Eintrag weg.
        r.learn(&store, "https://example.org/", EngineKind::A).unwrap();
        assert_eq!(r.choose("https://example.org/").1, Route::Default);
        r.forget_all(&store).unwrap();
        assert!(Router::new(true, &store, None).learned().is_empty());
    }

    #[test]
    fn without_engine_a_everything_goes_to_b() {
        let store = Store::open_in_memory().unwrap();
        let r = Router::new(false, &store, None);
        assert_eq!(r.choose("https://example.org/"), (EngineKind::B, Route::NoEngineA));
    }

    #[test]
    fn extra_compat_file() {
        let store = Store::open_in_memory().unwrap();
        let mut r = Router::new(true, &store, Some(r#"{"engine_b": ["Example.ORG."]}"#));
        r.default = EngineKind::A;
        assert_eq!(r.choose("https://a.example.org/").0, EngineKind::B);
        let mut broken = Router::new(true, &store, Some("kaputt"));
        broken.default = EngineKind::A;
        assert_eq!(broken.choose("https://a.example.org/").0, EngineKind::A);
    }

    #[test]
    fn health_verdicts() {
        let ok = Health::parse(r#"{"h":1800,"text":5000,"media":12,"err":1,"api":[]}"#).unwrap();
        assert_eq!(ok.verdict(), None);
        let blank = Health { h: 0.0, text: 0, media: 0, err: 0, api: vec![] };
        assert_eq!(blank.verdict(), Some(Fallback::Blank));
        // Wenig Text, aber ein Canvas (z. B. eine Karten-App): nicht leer.
        let canvas = Health { h: 0.0, text: 0, media: 1, ..Health::default() };
        assert_eq!(canvas.verdict(), None);
        let errors = Health { h: 900.0, text: 300, err: 7, ..Health::default() };
        assert_eq!(errors.verdict(), Some(Fallback::JsErrors(7)));
        let drm = Health { h: 900.0, text: 300, api: vec!["DRM (EME)".into()], ..Health::default() };
        assert_eq!(drm.verdict(), Some(Fallback::Unsupported("DRM (EME)".into())));
        assert!(Health::parse("nicht json").is_none());
    }
}
