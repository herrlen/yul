//! Geteilte Ansicht: bis zu vier Seiten nebeneinander (aus dem Dashboard mit „daneben“).
//!
//! Ein Feld ist eine ganz normale Ansicht (`Page`). Das aktive Feld ist `active` – für
//! Adressleiste, Zurück/Vor, Blocker, Snapshots gilt alles wie bisher. Die anderen Felder
//! laufen sichtbar weiter; ein Klick in ihre Seite oder ihre Kopfzeile macht sie aktiv.
//! Navigiert das aktive Feld in eine neue Ansicht, übernimmt diese das Feld (siehe
//! `activate`).

use std::collections::HashSet;

use super::*;

/// Höchstens so viele Seiten nebeneinander.
pub(super) const MAX_PANES: usize = 4;
const HEADER: f32 = 24.0;
const GAP: f32 = 4.0;

impl Yul {
    /// Gerade sichtbare Einträge: die Seite bzw. alle Felder.
    pub(super) fn open_entries(&self) -> HashSet<i64> {
        let mut open: HashSet<i64> = self.split.iter().filter_map(|v| self.page(*v)?.snap).collect();
        open.extend(self.current);
        open
    }

    /// Lässt sich noch ein Feld öffnen? Nur neben einer echten Seite (nicht neben der leeren).
    pub(super) fn can_split(&self) -> bool {
        let page = self.current.is_some() && self.active_page().is_some_and(|p| is_web(&p.url));
        page && self.split.len() < MAX_PANES
    }

    /// Feld, das den Eintrag `id` zeigt.
    pub(super) fn pane_of(&self, id: i64) -> Option<ViewId> {
        self.split.iter().copied().find(|v| self.page(*v).and_then(|p| p.snap) == Some(id))
    }

    /// Macht das Feld `view` zum aktiven.
    pub(super) fn focus_pane(&mut self, view: ViewId) {
        if view == self.active || !self.split.contains(&view) {
            return;
        }
        // Was für das bisherige Feld anstand, gilt nicht für das neue.
        self.then = None;
        self.fresh = None;
        self.reveal = None;
        self.pending_go = None;
        self.end_editing(false);
        let entry = self.page(view).and_then(|p| p.snap);
        let web = self.page(view).is_some_and(|p| is_web(&p.url));
        self.activate(view);
        self.current = entry;
        if let Some(id) = entry {
            let _ = self.store.set_setting(K_CURRENT, &id.to_string());
        }
        if !web {
            self.current_url.clear();
            self.title.clear();
        }
        self.omnibox.clone_from(&self.current_url);
        log::debug!("Geteilte Ansicht: Feld [{view}] aktiv");
    }

    /// Eintrag `id` aus dem Dashboard in einem neuen Feld öffnen; das wird das aktive.
    pub(super) fn open_in_split(&mut self, id: i64) {
        if let Some(v) = self.pane_of(id) {
            self.focus_pane(v);
            return;
        }
        if !self.can_split() {
            // Neben der leeren Seite (oder alle Felder voll): ganz normal öffnen.
            if self.split.len() >= MAX_PANES {
                self.toggle_notice("Es sind schon 4 Seiten nebeneinander offen – erst ein Feld schließen (× in der Kopfzeile).");
            } else {
                self.restore_entry(id);
            }
            return;
        }
        let Ok(Some(snap)) = self.store.snapshot(id) else { return };
        // Live geparkt? Dann diese Ansicht nehmen – sie lief die ganze Zeit weiter.
        let live = self.pages.iter().find(|p| p.snap == Some(id) && p.live.is_some()).map(|p| p.engine.id);
        let view = match live {
            Some(v) => {
                if let Some(p) = self.page_mut(v) {
                    p.live = None;
                }
                v
            }
            None => {
                let (kind, route) = self.router.choose(&snap.url);
                match self.create_view(Some(&snap.url), false, kind, route) {
                    Ok(v) => {
                        if let Some(p) = self.page_mut(v) {
                            p.snap = Some(id);
                            p.title.clone_from(&snap.title);
                        }
                        v
                    }
                    Err(e) => {
                        log::error!("Feld für {}: {e:#}", snap.url);
                        return;
                    }
                }
            }
        };
        let _ = self.store.add_snapshot_visit(id);
        let _ = self.store.set_snapshot_parked_ms(id, now_ms());
        if self.split.is_empty() {
            self.split.push(self.active);
        }
        self.split.push(view);
        log::info!("Geteilte Ansicht: {} Felder, neu [{view}] {}", self.split.len(), snap.url);
        self.focus_pane(view);
    }

    /// Feld schließen; der Eintrag bleibt im Dashboard. Bleibt nur eins übrig, ist die
    /// geteilte Ansicht vorbei.
    pub(super) fn close_pane(&mut self, view: ViewId) {
        let Some(k) = self.split.iter().position(|v| *v == view) else { return };
        if view == self.active {
            let next = self.split[if k > 0 { k - 1 } else { 1 }];
            self.focus_pane(next);
        }
        self.split.remove(k);
        self.side_state.remove(&view);
        if self.split.len() <= 1 {
            self.split.clear();
        }
        // Aktuellen Stand fürs Dashboard sichern geht nach dem Schließen nicht mehr – das Bild
        // vom letzten Mal, als das Feld aktiv war, bleibt.
        if let Some(p) = self.page(view) {
            p.engine.set_visible(false);
        }
        self.close_page(view);
        self.last_bounds = None;
        log::info!("Geteilte Ansicht: Feld [{view}] geschlossen, {} übrig", self.split.len());
    }

    /// Kopfzeilen der Felder zeichnen und bedienen. Liefert den Bereich der aktiven Seite
    /// (ohne `push_down`, wie `place_webview` ihn erwartet).
    pub(super) fn split_ui(&mut self, ui: &mut egui::Ui, full: egui::Rect, push_down: f32) -> egui::Rect {
        let rects = layout(full, self.split.len());
        self.pane_rects.clear();
        let mut active_rect = full;
        let (mut focus, mut close) = (None, None);
        for (view, r) in self.split.clone().into_iter().zip(rects) {
            let header = egui::Rect::from_min_size(r.min + egui::vec2(0.0, push_down), egui::vec2(r.width(), HEADER));
            let body = egui::Rect::from_min_max(r.min + egui::vec2(0.0, HEADER), r.max);
            let active = view == self.active;
            let (fill, text) = if active { (theme::ACCENT, Color32::BLACK) } else { (theme::surface_2(), theme::text()) };
            let title = self.page(view).map_or_else(String::new, |p| {
                if !p.title.is_empty() {
                    p.title.clone()
                } else if is_web(&p.url) {
                    p.url.clone()
                } else {
                    "Neue Seite".to_owned()
                }
            });
            let painter = ui.painter_at(header);
            painter.rect_filled(header, 0.0, fill);
            let close_rect = egui::Rect::from_min_size(egui::pos2(header.right() - HEADER, header.top()), egui::vec2(HEADER, HEADER));
            let galley = painter.layout_no_wrap(title, egui::FontId::proportional(12.0), text);
            let text_clip = egui::Rect::from_min_max(header.min, egui::pos2(close_rect.left() - 4.0, header.bottom()));
            ui.painter_at(text_clip).galley(egui::pos2(header.left() + 8.0, header.center().y - galley.size().y / 2.0), galley, text);

            let resp = ui.interact(header, ui.make_persistent_id(("yul-pane", view)), egui::Sense::click());
            let resp = as_button(resp, if active { "Aktives Feld" } else { "Feld aktivieren" });
            if resp.clicked() {
                focus = Some(view);
            }
            let x = ui.interact(close_rect, ui.make_persistent_id(("yul-pane-close", view)), egui::Sense::click());
            let x = as_button(x, "Feld schließen");
            let x_color = if x.hovered() { theme::DANGER } else { text };
            painter.text(close_rect.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(16.0), x_color);
            if x.clicked() {
                close = Some(view);
            }
            if active {
                active_rect = body;
            }
            self.pane_rects.push((view, body));
        }
        if let Some(v) = close {
            self.close_pane(v);
        } else if let Some(v) = focus {
            self.focus_pane(v);
            self.with_engine(WebEngine::focus);
        }
        active_rect
    }

    /// Lage und Sichtbarkeit der nicht aktiven Felder (die aktive setzt `place_webview`).
    pub(super) fn place_side_views(&mut self, ctx: &egui::Context, push_down: f32) {
        let show = matches!(self.overlay, Overlay::None);
        let z = ctx.zoom_factor();
        for (view, r) in self.pane_rects.clone() {
            if view == self.active || !self.split.contains(&view) {
                continue;
            }
            let b = [r.min.x * z, (r.min.y + push_down) * z, r.width() * z, r.height() * z];
            let last = self.side_state.get(&view).copied();
            let Some(p) = self.page(view) else { continue };
            if show && last.map(|s| s.0) != Some(b) {
                p.engine.set_bounds(b[0], b[1], b[2], b[3]);
            }
            if last.map(|s| s.1) != Some(show) {
                p.engine.set_visible(show);
            }
            let b = if show { b } else { last.map_or(b, |s| s.0) };
            self.side_state.insert(view, (b, show));
        }
        // Ohne Feld-Bereiche (Dashboard, Einstellungen …): alle anderen Felder verbergen.
        if self.pane_rects.is_empty() {
            let hide: Vec<ViewId> = self
                .split
                .iter()
                .copied()
                .filter(|v| *v != self.active && self.side_state.get(v).is_none_or(|s| s.1))
                .collect();
            for v in hide {
                if let Some(p) = self.page(v) {
                    p.engine.set_visible(false);
                }
                let b = self.side_state.get(&v).map_or([0.0; 4], |s| s.0);
                self.side_state.insert(v, (b, false));
            }
        }
    }
}

/// Felder im Inhaltsbereich: 2 nebeneinander, 3 = links eins, rechts zwei übereinander,
/// 4 = 2 × 2.
fn layout(full: egui::Rect, n: usize) -> Vec<egui::Rect> {
    let (x0, y0, w, h) = (full.left(), full.top(), full.width(), full.height());
    let half_w = (w - GAP) / 2.0;
    let half_h = (h - GAP) / 2.0;
    let r = |x: f32, y: f32, w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
    let right = x0 + half_w + GAP;
    let lower = y0 + half_h + GAP;
    match n {
        0 | 1 => vec![full],
        2 => vec![r(x0, y0, half_w, h), r(right, y0, half_w, h)],
        3 => vec![r(x0, y0, half_w, h), r(right, y0, half_w, half_h), r(right, lower, half_w, half_h)],
        _ => vec![
            r(x0, y0, half_w, half_h),
            r(right, y0, half_w, half_h),
            r(x0, lower, half_w, half_h),
            r(right, lower, half_w, half_h),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_fills_area_without_overlap() {
        let full = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(1600.0, 900.0));
        for n in 1..=MAX_PANES {
            let rects = layout(full, n);
            assert_eq!(rects.len(), n);
            for (i, a) in rects.iter().enumerate() {
                assert!(full.expand(0.01).contains_rect(*a), "Feld {i} von {n} ragt hinaus");
                for b in &rects[i + 1..] {
                    assert!(!a.shrink(0.01).intersects(b.shrink(0.01)), "Felder überlappen bei {n}");
                }
            }
        }
    }
}
