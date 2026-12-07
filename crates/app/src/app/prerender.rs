//! Vorlade-Pool (Punkt 2): Seiten, die wahrscheinlich als Nächstes kommen, laufen schon
//! unsichtbar in einer eigenen Ansicht. Ein Sprung dorthin (Link-Klick oder Omnibox) blendet
//! nur noch die fertige Ansicht ein.
//!
//! - Kandidaten: [`yul_core::predict`] aus Verlaufsmodell + Live-Signalen.
//! - Link-Klick: der Navigations-Handler der Engine bricht den Sprung ab und meldet
//!   [`EngineEvent::UsePrerender`](crate::engine::EngineEvent::UsePrerender).
//! - Die bisherige Seite wird dabei wie bei der Omnibox geparkt (eigener Stapel-Eintrag):
//!   die vorgeladene Ansicht hat keinen Vor-/Zurück-Verlauf der alten.
//! - Nicht genutzte Vorladungen verfallen nach [`TTL`].

use std::time::{Duration, Instant};

use yul_core::predict::{self, Signal};
use yul_core::router::{EngineKind, Route};

use super::{AUTO_CAPTURE_FIRST, Yul, is_web, now_ms};
use crate::engine::ViewId;

/// Nicht genutzte Vorladungen werden danach verworfen.
pub const TTL: Duration = Duration::from_secs(30);
/// Verharren über einem Link zählt so lange als Signal.
const HOVER_FOR: Duration = Duration::from_secs(30);

/// Eine vorgeladene Seite (Feld von [`super::Page`]).
pub struct Prerender {
    /// Angefragte URL (normalisiert) – Schlüssel im Pool.
    pub url: String,
    pub since: Instant,
}

/// Live-Signale der sichtbaren Seite.
#[derive(Default)]
pub struct Signals {
    pub hover: Option<(String, Instant)>,
    pub links: Vec<String>,
}

/// Zahlen fürs Debug-Panel.
#[derive(Default)]
pub struct PoolStats {
    /// Navigationen zu einer anderen Seite (Link oder Omnibox).
    pub navigations: u64,
    /// Davon aus dem Pool bedient.
    pub hits: u64,
    pub created: u64,
    pub expired: u64,
    /// Zeit fürs Einblenden beim letzten Treffer.
    pub last_swap: Option<Duration>,
    /// Läuft gerade ein Einblenden (bis die Ansicht sichtbar geschaltet ist)?
    pub swap_started: Option<Instant>,
}

impl PoolStats {
    pub fn hit_rate(&self) -> Option<f64> {
        (self.navigations > 0).then(|| self.hits as f64 * 100.0 / self.navigations as f64)
    }
}

impl Yul {
    /// Wie viele Seiten gerade vorgeladen werden dürfen (0 im Sparmodus).
    pub(super) fn pool_size(&self) -> usize {
        if self.power.current().reason().is_some() {
            return 0;
        }
        usize::from(self.settings.prerender_pool.min(predict::MAX_POOL))
    }

    /// Navigation von `from` nach `to` (für Modell und Hit-Rate).
    pub(super) fn note_navigation(&mut self, from: &str, to: &str) {
        if !is_web(to) || predict::normalize(from) == predict::normalize(to) {
            return;
        }
        self.pool_stats.navigations += 1;
        let ps = &self.pool_stats;
        let s = &self.compiler.borrow().session;
        log::info!(
            "Navigation {}: {} aus dem Vorlade-Pool; Drittanbieter-Requests der Sitzung: {} von {} blockiert",
            ps.navigations,
            ps.hits,
            s.blocked_third_party,
            s.third_party
        );
        if is_web(from)
            && let Err(e) = self.store.record_transition(from, to, predict::hour_bucket(local_hour()))
        {
            log::warn!("Vorhersage lernen: {e:#}");
        }
        self.signals = Signals::default();
        self.pool_dirty = true;
    }

    pub(super) fn on_hover(&mut self, view: ViewId, url: String) {
        if view == self.active {
            self.signals.hover = Some((url, Instant::now()));
            self.pool_dirty = true;
        }
    }

    pub(super) fn on_links(&mut self, view: ViewId, links: Vec<String>) {
        if view == self.active {
            self.signals.links = links;
            self.pool_dirty = true;
        }
    }

    /// Kandidaten neu bewerten und fehlende vorladen. Läuft nur, wenn sich Signale oder die
    /// Seite geändert haben.
    pub(super) fn update_pool(&mut self) {
        if !self.pool_dirty || !self.engine_ready() || self.pending_go.is_some() || self.then.is_some() {
            return;
        }
        // Erst die eingeblendete Seite sichtbar machen; neue Vorladungen (eine WebView anlegen
        // kostet Zeit) im nächsten Frame.
        if self.pool_stats.swap_started.is_some() {
            self.egui_ctx.request_repaint();
            return;
        }
        self.pool_dirty = false;
        let max = self.pool_size();
        if max == 0 {
            self.drop_pool();
            return;
        }
        let Some(p) = self.active_page() else { return };
        let (current, kind) = (p.url.clone(), p.engine.kind);

        let mut signals: Vec<(String, Signal)> = Vec::new();
        if let Some((u, t)) = &self.signals.hover
            && t.elapsed() < HOVER_FOR
        {
            signals.push((u.clone(), Signal::Hover));
        }
        signals.extend(self.signals.links.iter().map(|u| (u.clone(), Signal::Visible)));
        let typed = (self.editing && !self.omnibox.trim().is_empty())
            .then(|| self.suggestions.get(self.selected.unwrap_or(0)).map(|s| s.url.clone()))
            .flatten();
        if let Some(u) = &typed {
            signals.push((u.clone(), Signal::Omnibox));
        }
        if !is_web(&current) && signals.is_empty() {
            return;
        }

        let bucket = predict::hour_bucket(local_hour());
        let candidates = predict::candidates(&self.store, &current, bucket, &signals);
        let mut wanted: Vec<(String, EngineKind, Route)> = Vec::new();
        for c in candidates {
            if wanted.len() >= max {
                break;
            }
            // Ein Link-Klick bleibt in der Engine der Seite; die Omnibox fragt den Router.
            let (k, route) = if typed.as_deref().map(predict::normalize).as_deref() == Some(c.url.as_str()) {
                self.router.choose(&c.url)
            } else {
                (kind, Route::Default)
            };
            if !self.can_prerender(k) {
                continue;
            }
            wanted.push((c.url, k, route));
        }

        for (url, k, route) in wanted.clone() {
            if self.pool.borrow().contains_key(&url) {
                continue;
            }
            if self.pool.borrow().len() >= max && !self.evict_one(&wanted) {
                break;
            }
            self.start_prerender(&url, k, route);
        }
    }

    /// Engine A nur, wenn es sie gibt (Servo oder der WebView2-Platzhalter).
    fn can_prerender(&self, kind: EngineKind) -> bool {
        kind == EngineKind::B || self.stand_in || self.servo_exe.is_some()
    }

    fn start_prerender(&mut self, url: &str, kind: EngineKind, route: Route) {
        let v = match self.create_view(Some(url), false, kind, route) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Vorladen von {url}: {e:#}");
                return;
            }
        };
        if let Some(b) = self.page_bounds
            && let Some(p) = self.page(v)
        {
            // Unsichtbar, aber schon in der richtigen Größe – sonst baut die Seite beim
            // Einblenden ihr Layout neu auf.
            p.engine.set_bounds(b[0], b[1], b[2], b[3]);
        }
        if let Some(p) = self.page_mut(v) {
            p.prerender = Some(Prerender { url: url.to_owned(), since: Instant::now() });
        }
        self.pool.borrow_mut().insert(url.to_owned(), v);
        self.pool_stats.created += 1;
        log::info!("Vorladen [{v}] ({}): {url}", kind.letter());
    }

    /// Ältesten Eintrag verwerfen, der nicht gerade gewünscht ist. `false` = keiner frei.
    fn evict_one(&mut self, wanted: &[(String, EngineKind, Route)]) -> bool {
        let victim = self
            .pages
            .iter()
            .filter_map(|p| p.prerender.as_ref().map(|r| (p.engine.id, r)))
            .filter(|(_, r)| !wanted.iter().any(|(u, ..)| *u == r.url))
            .min_by_key(|(_, r)| r.since)
            .map(|(v, _)| v);
        match victim {
            Some(v) => {
                self.discard_prerender(v);
                true
            }
            None => false,
        }
    }

    fn discard_prerender(&mut self, view: ViewId) {
        let key = self.page(view).and_then(|p| p.prerender.as_ref().map(|r| r.url.clone()));
        if let Some(k) = key {
            self.pool.borrow_mut().remove(&k);
        }
        self.close_page(view);
    }

    /// Alle Vorladungen verwerfen (Pool auf 0, Sparmodus, Daten löschen).
    pub(super) fn drop_pool(&mut self) {
        let views: Vec<ViewId> = self.pages.iter().filter(|p| p.prerender.is_some()).map(|p| p.engine.id).collect();
        for v in views {
            self.discard_prerender(v);
        }
    }

    /// Verfallene Vorladungen entfernen.
    pub(super) fn expire_pool(&mut self) {
        let old: Vec<ViewId> = self
            .pages
            .iter()
            .filter(|p| p.prerender.as_ref().is_some_and(|r| r.since.elapsed() > TTL))
            .map(|p| p.engine.id)
            .collect();
        for v in old {
            log::debug!("Vorladung [{v}] ungenutzt verworfen");
            self.pool_stats.expired += 1;
            self.discard_prerender(v);
        }
    }

    /// Eine App-eigene Navigation der sichtbaren Ansicht nach `url` darf nicht vom
    /// Navigations-Handler abgefangen werden: passende Vorladung vorher verwerfen.
    pub(super) fn unpool(&mut self, url: &str) {
        let v = self.pool.borrow().get(&predict::normalize(url)).copied();
        if let Some(v) = v {
            self.discard_prerender(v);
        }
    }

    /// Ist `url` vorgeladen? Dann einblenden: die bisherige Seite wird geparkt, die
    /// vorgeladene Ansicht wird zur sichtbaren mit eigenem Stapel-Eintrag. `false` = nicht im Pool.
    pub(super) fn use_prerender(&mut self, url: &str) -> bool {
        let key = predict::normalize(url);
        let Some(v) = self.pool.borrow().get(&key).copied() else { return false };
        if self.page(v).is_none() {
            self.pool.borrow_mut().remove(&key);
            return false;
        }
        let t = Instant::now();
        self.pool.borrow_mut().remove(&key);
        let old = self.active;
        let from = self.current_url.clone();
        let back_to = self.page(old).and_then(|p| p.snap);

        self.reveal = None;
        self.pending_restore = None;
        let keep_old = self.park_active();
        self.activate(v);
        if !keep_old {
            // Eine WebView zu beenden kostet einige Millisekunden – erst im nächsten Frame,
            // damit die neue Seite sofort sichtbar wird.
            self.close_later.push(old);
        }
        if let Some(p) = self.page_mut(v) {
            p.prerender = None;
            p.back_to = back_to;
        }
        // Gemessen wird bis zum Sichtbarschalten (siehe `place_webview`); Datenbank und
        // Aufräumen folgen danach ([`Self::finish_adopt`]).
        self.pool_stats.swap_started = Some(t);
        self.pool_stats.hits += 1;
        self.navigations += 1;
        self.adopt = Some(Adopt { view: v, key, from, started: t });
        true
    }

    /// Nach dem Einblenden: Stapel-Eintrag, Verlauf, Modell – was sonst beim Laden passiert.
    pub(super) fn finish_adopt(&mut self) {
        if self.pool_stats.swap_started.is_some() {
            return; // noch nicht sichtbar
        }
        let Some(Adopt { view: v, key, from, started: t }) = self.adopt.take() else { return };
        let Some(p) = self.page_mut(v) else { return };
        let (purl, title, loading, kind) = (p.url.clone(), p.title.clone(), p.loading, p.engine.kind);
        if kind == EngineKind::A && p.route == Route::Default && !loading {
            p.health_at = Some(Instant::now() + yul_core::router::CHECK_AFTER);
        }
        let page_url = if is_web(&purl) { purl } else { key };
        let id = self
            .store
            .create_snapshot(&page_url, kind.letter())
            .map_err(|e| log::warn!("Snapshot anlegen: {e:#}"))
            .ok();
        self.set_entry(v, id, &title);
        if !loading {
            // Fertig geladen, solange sie unsichtbar war: was sonst beim Laden passiert.
            let _ = self.store.record_visit(&page_url);
            if let Some(id) = id {
                let _ = self.store.set_snapshot_page(id, &page_url, &title);
                let _ = self.store.set_snapshot_parked_ms(id, now_ms());
            }
            let _ = self.settings.save_last_url(&self.store, &page_url);
            self.auto_capture_at = Some(Instant::now() + AUTO_CAPTURE_FIRST);
        } else {
            self.nav_started = Some(t);
        }
        self.note_navigation(&from, &page_url);
        if !self.editing {
            self.omnibox.clone_from(&page_url);
        }
        log::info!("Vorgeladen eingeblendet [{v}]: {page_url}");
    }
}

/// Eingeblendete Vorladung, deren Buchführung noch aussteht.
pub struct Adopt {
    view: ViewId,
    key: String,
    from: String,
    started: Instant,
}

/// Lokale Stunde (für die Tageszeit im Modell).
fn local_hour() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime füllt nur die übergebene Struktur.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        u32::from(t.wHour)
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        ((secs / 3600) % 24) as u32
    }
}
