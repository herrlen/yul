//! Seiten-Compiler (Punkt 3): entfernt Ballast, bevor er Zeit kostet.
//!
//! - Stufe 1: Netzwerk-Filter (EasyList & Co. über `adblock`) plus kosmetische Regeln
//! - Stufe 2: Consent-Banner ablehnen (`CONSENT_JS`, läuft in der Seite)
//! - Stufe 3: Budget für Drittanbieter-JavaScript pro Seite
//!
//! Dieser Teil ist engine-unabhängig. Die Shell meldet Navigationen, Requests und Antworten;
//! der Compiler entscheidet und führt die Statistik fürs Debug-Panel.
//!
//! Eigenes Crate, damit auch der Servo-Prozess (`servo-host`, eigener Workspace) denselben
//! Filter nutzen kann – dort ohne Feature `update` (kein Download, nur der Engine-Cache).

pub mod lists;
pub mod party;
#[cfg(feature = "webkit")]
pub mod webkit;

use std::collections::{HashMap, HashSet};

use adblock::Engine;
use adblock::request::Request;
use serde::{Deserialize, Serialize};

/// Die kompilierte Filter-Engine (für Nutzer ohne eigene `adblock`-Abhängigkeit).
pub use adblock::Engine as FilterEngine;
#[cfg(feature = "update")]
pub use lists::FilterUpdate;
pub use lists::{ListStore, ListsInfo};

/// Läuft beim Dokumentstart in jedem Frame: erkennt bekannte CMPs und lehnt ab.
pub const CONSENT_JS: &str = include_str!("consent.js");
/// Läuft beim Dokumentstart im Hauptframe: fordert kosmetische Regeln an.
pub const COSMETIC_JS: &str = include_str!("cosmetic.js");

pub const DEFAULT_SCRIPT_BUDGET_KB: u32 = 500;

/// Kennung einer WebView. Jede WebView hat ihren eigenen Seitenkontext (Erst-/Drittanbieter,
/// Budget, Statistik) – auch live geparkte Seiten im Hintergrund.
pub type ViewId = u32;

/// Art einer Ressource (abgebildet aus dem jeweiligen Engine-Kontext).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    Document,
    Subdocument,
    Stylesheet,
    Image,
    Media,
    Font,
    Script,
    Xhr,
    Ping,
    Websocket,
    Other,
}

impl ResourceType {
    fn as_adblock(self) -> &'static str {
        match self {
            ResourceType::Document => "document",
            ResourceType::Subdocument => "sub_frame",
            ResourceType::Stylesheet => "stylesheet",
            ResourceType::Image => "image",
            ResourceType::Media => "media",
            ResourceType::Font => "font",
            ResourceType::Script => "script",
            ResourceType::Xhr => "xhr",
            ResourceType::Ping => "ping",
            ResourceType::Websocket => "websocket",
            ResourceType::Other => "other",
        }
    }

    /// Grobe Schätzung der Größe einer blockierten Ressource (wir laden sie ja nicht).
    fn estimated_bytes(self) -> u64 {
        match self {
            ResourceType::Script => 30_000,
            ResourceType::Subdocument => 40_000,
            ResourceType::Image | ResourceType::Media => 8_000,
            ResourceType::Stylesheet | ResourceType::Font => 15_000,
            ResourceType::Xhr | ResourceType::Ping | ResourceType::Websocket => 1_000,
            ResourceType::Document | ResourceType::Other => 5_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Von einer Filterregel blockiert.
    BlockFilter,
    /// Drittanbieter-Skript über dem Budget.
    BlockBudget,
}

impl Verdict {
    pub fn is_block(self) -> bool {
        self != Verdict::Allow
    }
}

/// Zahlen für die aktuelle Seite.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageStats {
    pub url: String,
    pub site: Option<String>,
    pub requests: u32,
    pub third_party: u32,
    pub blocked_filter: u32,
    pub blocked_budget: u32,
    /// Davon Drittanbieter (für die Messgröße „blockierte Drittanbieter-Requests“).
    pub blocked_third_party: u32,
    /// Geladenes Drittanbieter-JS laut Content-Length.
    pub third_party_js_bytes: u64,
    /// Geschätzte Einsparung (blockierte Ressourcen werden nie geladen, Größe ist geschätzt).
    pub saved_bytes_est: u64,
    pub cosmetic_rules: u32,
    pub consent: Option<String>,
    pub full_load: bool,
}

impl PageStats {
    pub fn blocked(&self) -> u32 {
        self.blocked_filter + self.blocked_budget
    }
}

/// Summen über die ganze Sitzung.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionStats {
    pub pages: u32,
    pub requests: u64,
    pub third_party: u64,
    pub blocked: u64,
    pub blocked_third_party: u64,
    pub saved_bytes_est: u64,
    pub consent_rejected: u32,
}

impl SessionStats {
    /// Zuwachs seit `prev` (für die Meldung aus dem Servo-Prozess).
    pub fn since(&self, prev: &SessionStats) -> SessionStats {
        SessionStats {
            pages: self.pages.saturating_sub(prev.pages),
            requests: self.requests.saturating_sub(prev.requests),
            third_party: self.third_party.saturating_sub(prev.third_party),
            blocked: self.blocked.saturating_sub(prev.blocked),
            blocked_third_party: self.blocked_third_party.saturating_sub(prev.blocked_third_party),
            saved_bytes_est: self.saved_bytes_est.saturating_sub(prev.saved_bytes_est),
            consent_rejected: self.consent_rejected.saturating_sub(prev.consent_rejected),
        }
    }

    pub fn add(&mut self, d: &SessionStats) {
        self.pages += d.pages;
        self.requests += d.requests;
        self.third_party += d.third_party;
        self.blocked += d.blocked;
        self.blocked_third_party += d.blocked_third_party;
        self.saved_bytes_est += d.saved_bytes_est;
        self.consent_rejected += d.consent_rejected;
    }

    /// Anteil blockierter Drittanbieter-Requests in Prozent.
    pub fn third_party_block_rate(&self) -> Option<f64> {
        (self.third_party > 0).then(|| self.blocked_third_party as f64 * 100.0 / self.third_party as f64)
    }
}

pub struct Compiler {
    engine: Option<Engine>,
    pub lists: Option<ListsInfo>,
    pub enabled: bool,
    pub budget_bytes: u64,
    full_load_sites: HashSet<String>,

    pages: HashMap<ViewId, PageCtx>,
    /// Die sichtbare WebView – ihre Zahlen zeigt die Leiste.
    current: ViewId,
    pub session: SessionStats,
}

/// Zustand einer Seite in einer WebView.
#[derive(Default)]
struct PageCtx {
    stats: PageStats,
    pending_scripts: HashSet<String>,
    cosmetic_exceptions: HashSet<String>,
    generichide: bool,
}

static EMPTY_PAGE: std::sync::LazyLock<PageStats> = std::sync::LazyLock::new(PageStats::default);

impl Default for Compiler {
    fn default() -> Self {
        Self::new(true, DEFAULT_SCRIPT_BUDGET_KB)
    }
}

impl Compiler {
    pub fn new(enabled: bool, budget_kb: u32) -> Self {
        Self {
            engine: None,
            lists: None,
            enabled,
            budget_bytes: u64::from(budget_kb) * 1024,
            full_load_sites: HashSet::new(),
            pages: HashMap::new(),
            current: 0,
            session: SessionStats::default(),
        }
    }

    pub fn set_engine(&mut self, engine: Engine, info: ListsInfo) {
        self.engine = Some(engine);
        self.lists = Some(info);
    }

    pub fn has_engine(&self) -> bool {
        self.engine.is_some()
    }

    pub fn set_budget_kb(&mut self, kb: u32) {
        self.budget_bytes = u64::from(kb) * 1024;
    }

    // ---------- WebViews ----------

    /// Zahlen der sichtbaren Seite.
    pub fn page(&self) -> &PageStats {
        self.pages.get(&self.current).map_or(&EMPTY_PAGE, |p| &p.stats)
    }

    /// Zahlen der Seite in `view`.
    pub fn page_of(&self, view: ViewId) -> Option<&PageStats> {
        self.pages.get(&view).map(|p| &p.stats)
    }

    pub fn set_current_view(&mut self, view: ViewId) {
        self.current = view;
    }

    /// WebView wurde geschlossen.
    pub fn drop_view(&mut self, view: ViewId) {
        self.pages.remove(&view);
    }

    fn ctx(&mut self, view: ViewId) -> &mut PageCtx {
        self.pages.entry(view).or_default()
    }

    // ---------- „Diese Seite vollständig laden“ ----------

    pub fn set_full_load_sites(&mut self, sites: impl IntoIterator<Item = String>) {
        self.full_load_sites = sites.into_iter().collect();
        for p in self.pages.values_mut() {
            p.stats.full_load = p.stats.site.as_ref().is_some_and(|s| self.full_load_sites.contains(s));
        }
    }

    pub fn is_full_load_site(&self, site: &str) -> bool {
        self.full_load_sites.contains(site)
    }

    pub fn full_load_sites(&self) -> Vec<String> {
        let mut v: Vec<String> = self.full_load_sites.iter().cloned().collect();
        v.sort();
        v
    }

    // ---------- Zahlen aus einem anderen Prozess (Servo) ----------

    /// Übernimmt die Zahlen einer Seite, die ein anderer Prozess gefiltert hat.
    /// Kosmetik und Consent laufen weiter hier (über IPC der Seite) und bleiben erhalten,
    /// solange es dieselbe Seite ist.
    pub fn set_page_stats(&mut self, view: ViewId, mut stats: PageStats) {
        let page = self.ctx(view);
        if page.stats.url == stats.url {
            stats.cosmetic_rules = page.stats.cosmetic_rules;
            stats.consent = page.stats.consent.take();
        } else {
            page.cosmetic_exceptions.clear();
            page.generichide = false;
        }
        page.stats = stats;
    }

    pub fn add_session(&mut self, d: &SessionStats) {
        self.session.add(d);
    }

    /// Schaltet die aktuelle Seite um. Gibt `(site, neuer Zustand)` zurück, damit die Shell
    /// es speichern kann.
    pub fn toggle_full_load_current(&mut self) -> Option<(String, bool)> {
        let site = self.page().site.clone()?;
        let on = if self.full_load_sites.remove(&site) {
            false
        } else {
            self.full_load_sites.insert(site.clone());
            true
        };
        let sites = std::mem::take(&mut self.full_load_sites);
        self.set_full_load_sites(sites);
        Some((site, on))
    }

    /// Greift der Compiler auf der Seite in `view`?
    pub fn active(&self, view: ViewId) -> bool {
        self.enabled && !self.page_of(view).is_some_and(|p| p.full_load)
    }

    // ---------- Ereignisse aus der Engine ----------

    /// Neue Hauptframe-Navigation (auch Weiterleitungen).
    pub fn begin_page(&mut self, view: ViewId, url: &str) {
        let site = party::site_of_url(url);
        let full_load = site.as_ref().is_some_and(|s| self.full_load_sites.contains(s));
        let stats = PageStats { url: url.to_owned(), site, full_load, ..PageStats::default() };
        self.pages.insert(view, PageCtx { stats, ..PageCtx::default() });
        if party::host_of(url).is_some() {
            self.session.pages += 1;
        }
    }

    /// Entscheidet über einen Request der Seite in `view`.
    pub fn check_request(&mut self, view: ViewId, url: &str, kind: ResourceType) -> Verdict {
        let Some(host) = party::host_of(url) else {
            return Verdict::Allow; // data:, blob:, about: …
        };
        let active = self.active(view);
        let budget_bytes = self.budget_bytes;
        let page = self.ctx(view);
        // Die Seite selbst wird nie blockiert.
        if kind == ResourceType::Document && url == page.stats.url {
            return Verdict::Allow;
        }
        let kind = if kind == ResourceType::Document { ResourceType::Subdocument } else { kind };
        let req_site = party::site_of_host(&host);
        let page_site = page.stats.site.clone();
        // Drittanbieter = fremder Betreiber. Eigene CDNs (`chefkoch-cdn.de`, `tstat.net` bei
        // t-online) zählen als Erstanbieter – fürs Budget („First-Party nie“) und für die
        // Messgröße „blockierte Drittanbieter-Requests“.
        let third = page_site.as_deref().is_some_and(|s| !party::same_operator(&host, &req_site, s));
        let over_budget = page.stats.third_party_js_bytes >= budget_bytes;
        let source = if page.stats.url.is_empty() { url.to_owned() } else { page.stats.url.clone() };

        let verdict = if !active {
            Verdict::Allow
        } else if self.filter_blocks(url, &source, kind) {
            Verdict::BlockFilter
        } else if kind == ResourceType::Script && third && over_budget {
            Verdict::BlockBudget
        } else {
            Verdict::Allow
        };

        log::debug!(target: "yul_requests", "{verdict:?}\t{}\t{kind:?}\t{host}\t{url}", if third { "3p" } else { "1p" });

        let est = kind.estimated_bytes();
        self.session.requests += 1;
        if third {
            self.session.third_party += 1;
        }
        if verdict.is_block() {
            self.session.saved_bytes_est += est;
            self.session.blocked += 1;
            if third {
                self.session.blocked_third_party += 1;
            }
        }

        let page = self.ctx(view);
        page.stats.requests += 1;
        if third {
            page.stats.third_party += 1;
        }
        match verdict {
            Verdict::Allow => {
                if kind == ResourceType::Script && third {
                    page.pending_scripts.insert(url.to_owned());
                }
            }
            Verdict::BlockFilter | Verdict::BlockBudget => {
                if verdict == Verdict::BlockFilter {
                    page.stats.blocked_filter += 1;
                } else {
                    page.stats.blocked_budget += 1;
                }
                page.stats.saved_bytes_est += est;
                if third {
                    page.stats.blocked_third_party += 1;
                }
            }
        }
        verdict
    }

    fn filter_blocks(&self, url: &str, source: &str, kind: ResourceType) -> bool {
        let Some(engine) = &self.engine else { return false };
        Request::new(url, source, kind.as_adblock(), "get")
            .map(|r| engine.check_network_request(&r).should_block())
            .unwrap_or(false)
    }

    /// Antwort angekommen. Für Drittanbieter-Skripte zählt die Größe ins Budget.
    pub fn on_response(&mut self, view: ViewId, url: &str, content_length: Option<u64>) {
        let page = self.ctx(view);
        if page.pending_scripts.remove(url) {
            page.stats.third_party_js_bytes += content_length.unwrap_or(0);
        }
    }

    pub fn record_consent(&mut self, view: ViewId, what: &str) {
        let page = self.ctx(view);
        let first = page.stats.consent.is_none();
        page.stats.consent = Some(what.to_owned());
        if first {
            self.session.consent_rejected += 1;
        }
    }

    // ---------- Kosmetik ----------

    /// CSS mit den seitenspezifischen Ausblende-Regeln für `url` (Hauptframe).
    pub fn cosmetic_css_for(&mut self, view: ViewId, url: &str) -> Option<String> {
        if !self.active(view) || party::site_of_url(url) != self.page_of(view)?.site {
            return None;
        }
        let res = self.engine.as_ref()?.url_cosmetic_resources(url);
        let page = self.ctx(view);
        page.cosmetic_exceptions = res.exceptions;
        page.generichide = res.generichide;
        self.css_from(view, res.hide_selectors)
    }

    /// CSS für generische Regeln, die zu den Klassen/IDs auf der Seite passen.
    pub fn cosmetic_generic_css(&mut self, view: ViewId, classes: &[String], ids: &[String]) -> Option<String> {
        let page = self.pages.get(&view)?;
        if !self.active(view) || page.generichide {
            return None;
        }
        let selectors = self.engine.as_ref()?.hidden_class_id_selectors(classes, ids, &page.cosmetic_exceptions);
        self.css_from(view, selectors)
    }

    fn css_from(&mut self, view: ViewId, selectors: impl IntoIterator<Item = String>) -> Option<String> {
        let mut css = String::new();
        let mut n = 0;
        for sel in selectors {
            // Jede Regel einzeln: ein ungültiger Selektor macht sonst die ganze Liste unwirksam.
            if sel.contains(['{', '}']) {
                continue;
            }
            css.push_str(&sel);
            css.push_str("{display:none!important}\n");
            n += 1;
        }
        self.ctx(view).stats.cosmetic_rules += n;
        (n > 0).then_some(css)
    }
}

/// Parst die IPC-Nachricht `cosmetic-classes:{"c":[…],"i":[…]}`.
pub fn parse_class_message(json: &str) -> Option<(Vec<String>, Vec<String>)> {
    #[derive(serde::Deserialize)]
    struct Msg {
        #[serde(default)]
        c: Vec<String>,
        #[serde(default)]
        i: Vec<String>,
    }
    let m: Msg = serde_json::from_str(json).ok()?;
    // Schutz vor riesigen Nachrichten einer böswilligen Seite.
    let cap = |mut v: Vec<String>| {
        v.truncate(5000);
        v.retain(|s| s.len() <= 200);
        v
    };
    Some((cap(m.c), cap(m.i)))
}

/// Baut das JavaScript, das CSS in die Seite einsetzt.
pub fn inject_css_script(css: &str) -> String {
    let lit = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!("window.__yulHide && window.__yulHide({lit});")
}

#[cfg(test)]
mod tests {
    use super::*;
    use adblock::lists::{FilterSet, ParseOptions};

    fn compiler(rules: &str) -> Compiler {
        let mut set = FilterSet::new(false);
        set.add_filter_list(rules.to_owned(), ParseOptions::default());
        let mut c = Compiler::new(true, 1); // 1 KB Budget
        c.set_engine(Engine::new_with_filter_set(set), ListsInfo { built_at: 0, lists: vec![], yul_list: 0, load_ms: 0, from_cache: false });
        c
    }

    const RULES: &str = "||tracker.test^\n||ads.example^$third-party\n##.ad-banner\nnews.test##.newsletter-popup\n";

    #[test]
    fn blocks_filtered_requests_and_counts() {
        let mut c = compiler(RULES);
        c.begin_page(0, "https://www.news.test/artikel");
        assert_eq!(c.check_request(0, "https://www.news.test/artikel", ResourceType::Document), Verdict::Allow);
        assert_eq!(c.check_request(0, "https://tracker.test/p.gif", ResourceType::Image), Verdict::BlockFilter);
        assert_eq!(c.check_request(0, "https://ads.example/a.js", ResourceType::Script), Verdict::BlockFilter);
        assert_eq!(c.check_request(0, "https://cdn.news.test/app.js", ResourceType::Script), Verdict::Allow);
        assert_eq!(c.check_request(0, "data:image/png;base64,xx", ResourceType::Image), Verdict::Allow);
        assert_eq!(c.page().requests, 3);
        assert_eq!(c.page().third_party, 2);
        assert_eq!(c.page().blocked_filter, 2);
        assert_eq!(c.page().blocked_third_party, 2);
        assert_eq!(c.session.third_party_block_rate(), Some(100.0));
        assert!(c.page().saved_bytes_est > 0);
    }

    #[test]
    fn third_party_script_budget() {
        let mut c = compiler(RULES);
        c.begin_page(0, "https://news.test/");
        // Erstanbieter-Skripte zählen nie.
        assert_eq!(c.check_request(0, "https://news.test/big.js", ResourceType::Script), Verdict::Allow);
        c.on_response(0, "https://news.test/big.js", Some(10_000_000));
        assert_eq!(c.page().third_party_js_bytes, 0);
        // Drittanbieter bis zum Budget erlaubt …
        assert_eq!(c.check_request(0, "https://cdn.other.test/a.js", ResourceType::Script), Verdict::Allow);
        c.on_response(0, "https://cdn.other.test/a.js", Some(2048));
        // … danach blockiert, Bilder bleiben erlaubt.
        assert_eq!(c.check_request(0, "https://cdn.other.test/b.js", ResourceType::Script), Verdict::BlockBudget);
        assert_eq!(c.check_request(0, "https://cdn.other.test/b.png", ResourceType::Image), Verdict::Allow);
        assert_eq!(c.page().blocked_budget, 1);
        // Neue Seite, neues Budget.
        c.begin_page(0, "https://news.test/2");
        assert_eq!(c.check_request(0, "https://cdn.other.test/b.js", ResourceType::Script), Verdict::Allow);
    }

    #[test]
    fn own_cdn_never_hits_the_budget() {
        let mut c = compiler(RULES);
        c.begin_page(0, "https://www.chefkoch.de/");
        for i in 0..5 {
            let u = format!("https://img.chefkoch-cdn.de/app{i}.js");
            assert_eq!(c.check_request(0, &u, ResourceType::Script), Verdict::Allow);
            c.on_response(0, &u, Some(1_000_000));
        }
        assert_eq!(c.page().third_party_js_bytes, 0);
        // Auch für die Statistik kein Drittanbieter.
        assert_eq!(c.page().third_party, 0);
        // Bekanntes CDN ohne Namensähnlichkeit (t-online → tstat.net).
        c.begin_page(0, "https://www.t-online.de/");
        assert_eq!(c.check_request(0, "https://s.tstat.net/a.jpg", ResourceType::Image), Verdict::Allow);
        assert_eq!(c.page().third_party, 0);
    }

    #[test]
    fn yul_list_closes_known_gaps() {
        let mut c = compiler(crate::lists::YUL_LIST);
        c.begin_page(0, "https://www.computerbild.de/");
        let blocked = [
            ("https://www.asadcdn.com/adlib/pages/computerbild.js", ResourceType::Script),
            ("https://www.asadcdn.com/adlib/libmodules/desktop/renderAd.507a0707.js", ResourceType::Script),
            ("https://mom.amusedrock.info/session/wfg/yg8/nx3/www.computerbild.de/ijk/q", ResourceType::Script),
            ("https://0.mom.amusedrock.info/session/wfg/yg8/nx3/www.computerbild.de/tyo/q", ResourceType::Xhr),
        ];
        for (u, k) in blocked {
            assert_eq!(c.check_request(0, u, k), Verdict::BlockFilter, "{u}");
        }
        // Derselbe Dienst unter einer noch unbekannten Domain: am Pfad erkannt.
        let u = "https://0.stg.ruin.neu-unbekannt.com/session/uk5/z11/ns9/kv7/www.welt.de/ijk/qwhvi331tyxywywt3c";
        assert_eq!(c.check_request(0, u, ResourceType::Script), Verdict::BlockFilter);
        assert_eq!(c.check_request(0, "https://api.other.test/session/abc/def/ghi/login", ResourceType::Xhr), Verdict::Allow);
        // Rest von asadcdn (z. B. Währungsdaten) bleibt.
        assert_eq!(c.check_request(0, "https://www.asadcdn.com/pec/currency.js", ResourceType::Script), Verdict::Allow);
    }

    #[test]
    fn full_load_disables_everything_for_site() {
        let mut c = compiler(RULES);
        c.begin_page(0, "https://www.news.test/");
        assert_eq!(c.toggle_full_load_current(), Some(("news.test".into(), true)));
        assert_eq!(c.check_request(0, "https://tracker.test/p.gif", ResourceType::Image), Verdict::Allow);
        assert!(c.cosmetic_css_for(0, "https://www.news.test/").is_none());
        // Gilt auch für andere Seiten derselben Domain.
        c.begin_page(0, "https://m.news.test/x");
        assert!(c.page().full_load);
        assert_eq!(c.toggle_full_load_current(), Some(("news.test".into(), false)));
        assert_eq!(c.check_request(0, "https://tracker.test/p.gif", ResourceType::Image), Verdict::BlockFilter);
    }

    #[test]
    fn cosmetic_rules() {
        let mut c = compiler(RULES);
        c.begin_page(0, "https://news.test/");
        let css = c.cosmetic_css_for(0, "https://news.test/").expect("spezifische Regel");
        assert!(css.contains(".newsletter-popup{display:none!important}"));
        let generic = c.cosmetic_generic_css(0, &["ad-banner".into(), "content".into()], &[]).expect("generisch");
        assert!(generic.contains(".ad-banner"));
        assert!(!generic.contains("content"));
        assert!(c.cosmetic_css_for(0, "https://other.test/").is_none(), "fremde Seite");
        assert_eq!(c.page().cosmetic_rules, 2);
    }

    #[test]
    fn disabled_compiler_only_counts() {
        let mut c = compiler(RULES);
        c.enabled = false;
        c.begin_page(0, "https://news.test/");
        assert_eq!(c.check_request(0, "https://tracker.test/p.gif", ResourceType::Image), Verdict::Allow);
        assert_eq!(c.page().third_party, 1);
    }

    #[test]
    fn class_message_parsing_and_injection() {
        let (c, i) = parse_class_message(r#"{"c":["a","b"],"i":["x"]}"#).unwrap();
        assert_eq!((c.len(), i.len()), (2, 1));
        assert!(parse_class_message("kaputt").is_none());
        let js = inject_css_script("a\"</style>{x}");
        assert!(js.starts_with("window.__yulHide"));
        assert!(js.contains(r#"a\"</style>{x}"#));
    }

    #[test]
    fn consent_is_counted_once_per_page() {
        let mut c = Compiler::default();
        c.begin_page(0, "https://news.test/");
        c.record_consent(0, "onetrust:button");
        c.record_consent(0, "onetrust:api");
        assert_eq!(c.session.consent_rejected, 1);
        assert_eq!(c.page().consent.as_deref(), Some("onetrust:api"));
    }

    #[test]
    fn views_have_separate_page_contexts() {
        let mut c = compiler(RULES);
        c.begin_page(1, "https://news.test/");
        c.begin_page(2, "https://video.test/");
        c.set_current_view(2);
        // Der Request aus View 1 wird gegen news.test bewertet und dort gezählt.
        assert_eq!(c.check_request(1, "https://cdn.other.test/a.js", ResourceType::Script), Verdict::Allow);
        c.on_response(1, "https://cdn.other.test/a.js", Some(4096));
        assert_eq!(c.check_request(1, "https://cdn.other.test/b.js", ResourceType::Script), Verdict::BlockBudget);
        assert_eq!(c.check_request(2, "https://cdn.other.test/b.js", ResourceType::Script), Verdict::Allow);
        assert_eq!(c.page().url, "https://video.test/");
        assert_eq!(c.page().requests, 1);
        assert_eq!(c.page_of(1).unwrap().blocked_budget, 1);
        c.drop_view(1);
        assert!(c.page_of(1).is_none());
    }

    /// So kommen die Zahlen aus dem Servo-Prozess an: als JSON, Sitzung als Zuwachs.
    #[test]
    fn stats_from_another_process() {
        let mut remote = compiler(RULES);
        remote.begin_page(7, "https://news.test/");
        remote.check_request(7, "https://tracker.test/x.js", ResourceType::Script);
        let mut reported = SessionStats::default();

        let mut local = Compiler::default();
        local.record_consent(7, "tcf");
        let json = serde_json::to_string(remote.page_of(7).unwrap()).unwrap();
        local.set_page_stats(7, serde_json::from_str(&json).unwrap());
        // Erste Meldung einer neuen Seite: Consent der alten (leeren) Seite gilt nicht weiter.
        assert_eq!(local.page_of(7).unwrap().blocked_filter, 1);
        local.add_session(&remote.session.since(&reported));
        reported = remote.session.clone();

        local.record_consent(7, "tcf");
        remote.check_request(7, "https://tracker.test/y.js", ResourceType::Script);
        local.set_page_stats(7, remote.page_of(7).unwrap().clone());
        local.add_session(&remote.session.since(&reported));
        let p = local.page_of(7).unwrap();
        assert_eq!(p.blocked_filter, 2);
        assert_eq!(p.consent.as_deref(), Some("tcf"), "Consent derselben Seite bleibt");
        assert_eq!(local.session.blocked, 2);
        assert_eq!(local.session.pages, 1);
    }
}
