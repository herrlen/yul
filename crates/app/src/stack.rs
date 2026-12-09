//! Das Dashboard (Strg+K, im Code „Stapel“): Rasteransicht aller Seiten – der sichtbaren
//! (als „offen“ markiert) und der geparkten. Tippen sucht – in Titel,
//! Adresse und Seitentext, mit Zeitangaben („von Dienstag“) und, wenn die KI an ist,
//! zusätzlich über Embeddings (siehe [`yul_core::search`]). Filter nach Art der Seite
//! (Suche, Shopping, Social Media …, siehe [`yul_core::category`]), sortierbar nach
//! „zuletzt“, Besuchen und Verweildauer.
//!
//! Nach „+“ erscheint der Stapel als Inhalt der leeren Seite ([`Stack::new_page`]): Dann
//! bleibt die Tastatur in der Adressleiste, bis man ins Suchfeld des Stapels klickt.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use egui::{Color32, ColorImage, Key, Modifiers, RichText, TextureHandle, TextureOptions};
use yul_core::category::{Category, fmt_duration};
use yul_core::search::{self, TimeRange};
use yul_core::snapshot::{LiveReason, SnapshotFiles, THUMB_WIDTH};
use yul_core::{HistoryEntry, Snapshot, Store};

use crate::theme;

/// KI-Teil der Suche: gespeicherte Vektoren und eine Funktion, die die Anfrage einbettet
/// (läuft in einem eigenen Thread).
pub struct Semantic {
    pub vectors: Vec<(i64, Vec<f32>)>,
    pub embed: Arc<dyn Fn(String) -> anyhow::Result<Vec<f32>> + Send + Sync>,
}

/// Erst nach dieser Tipp-Pause wird die Anfrage eingebettet.
const EMBED_DELAY: Duration = Duration::from_millis(350);

const CARD_W: f32 = 250.0;
const IMG_H: f32 = 150.0;
const TEXT_H: f32 = 62.0;
const GAP: f32 = 14.0;
const MAX_ITEMS: usize = 300;
/// So viele zuletzt besuchte Seiten (ohne eigene Karte) zeigt das Dashboard.
const MAX_RECENT: usize = 40;

/// Dekodiert ein WebP-Bild (verlustbehaftet oder verlustfrei) für egui.
pub fn decode_webp(bytes: &[u8]) -> Option<ColorImage> {
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = dec.dimensions();
    let mut buf = vec![0; dec.output_buffer_size()?];
    dec.read_image(&mut buf).ok()?;
    let size = [w as usize, h as usize];
    Some(if dec.has_alpha() {
        ColorImage::from_rgba_unmultiplied(size, &buf)
    } else {
        ColorImage::from_rgb(size, &buf)
    })
}

/// Verkleinert ein Bild auf höchstens [`THUMB_WIDTH`] Pixel Breite (Mittelwert je Block).
fn shrink(img: ColorImage) -> ColorImage {
    let [w, h] = img.resolution();
    let factor = (w as f64 / THUMB_WIDTH).ceil() as usize;
    if factor <= 1 || h == 0 {
        return img;
    }
    let (nw, nh) = (w / factor, (h / factor).max(1));
    let mut px = Vec::with_capacity(nw * nh);
    for y in 0..nh {
        for x in 0..nw {
            let mut sum = [0u32; 4];
            let mut n = 0;
            for sy in y * factor..((y + 1) * factor).min(h) {
                for sx in x * factor..(x + 1) * factor {
                    let c = img.pixels()[sy * w + sx].to_array();
                    for (s, v) in sum.iter_mut().zip(c) {
                        *s += u32::from(v);
                    }
                    n += 1;
                }
            }
            let [r, g, b, a] = sum.map(|s| (s / n.max(1)) as u8);
            px.push(egui::Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }
    ColorImage::new([nw, nh], px)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn load_texture(ctx: &egui::Context, name: &str, path: &std::path::Path) -> Option<TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    let img = decode_webp(&bytes)?;
    Some(ctx.load_texture(name, img, TextureOptions::LINEAR))
}

pub enum StackAction {
    None,
    Open(i64),
    /// In der geteilten Ansicht neben der jetzigen Seite öffnen.
    OpenSide(i64),
    /// Seite aus „Zuletzt besucht“ (noch ohne eigenen Eintrag) öffnen …
    OpenUrl(String),
    /// … bzw. daneben öffnen.
    OpenUrlSide(String),
}

/// Was das Dashboard über die angezeigten Seiten wissen muss.
pub struct Shown<'a> {
    /// Live geparkte Seiten (laufen unsichtbar weiter).
    pub live: &'a HashMap<i64, LiveReason>,
    /// Gerade sichtbare Einträge (die Seite bzw. alle Felder der geteilten Ansicht).
    pub open: &'a HashSet<i64>,
    /// Ist in der geteilten Ansicht noch ein Feld frei?
    pub can_split: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    /// Zuletzt angesehen (bei einer Suche: beste Treffer zuerst).
    Recent,
    Visits,
    Time,
}

impl Sort {
    const ALL: [Sort; 3] = [Sort::Recent, Sort::Visits, Sort::Time];

    fn label(self) -> &'static str {
        match self {
            Sort::Recent => "Zuletzt",
            Sort::Visits => "Häufigste",
            Sort::Time => "Längste",
        }
    }
}

pub struct Stack {
    query: String,
    /// Alle Treffer (ohne Filter) …
    all: Vec<Snapshot>,
    /// … und davon angezeigt: gefiltert und sortiert.
    items: Vec<Snapshot>,
    filter: Option<Category>,
    sort: Sort,
    /// Als Inhalt einer neuen, leeren Seite (nach „+“).
    new_page: bool,
    selected: usize,
    /// Die sichtbare Seite: steht mit im Dashboard, ist aber nicht vorausgewählt (Strg+K,
    /// Enter führt wie bisher zur vorigen Seite).
    current: Option<i64>,
    /// Zuletzt besuchte Seiten aus dem Verlauf, die keine eigene Karte haben.
    recent: Vec<HistoryEntry>,
    /// Vorschaubilder; `None` = wird geladen oder fehlt. Werden beim Schließen freigegeben.
    thumbs: HashMap<i64, Option<TextureHandle>>,
    rx: Option<Receiver<(i64, Option<ColorImage>)>>,
    focus_id: egui::Id,

    semantic: Option<Semantic>,
    /// Lokale Zeitzone (Minuten östlich von UTC) für „gestern“, Wochentage usw.
    offset_min: i32,
    /// Volltext-Treffer der aktuellen Anfrage (ID, bm25).
    fts_hits: Vec<(i64, f64)>,
    range: Option<TimeRange>,
    embed_due: Option<Instant>,
    query_rx: Option<Receiver<(String, anyhow::Result<Vec<f32>>)>>,
    /// Rangfolge enthält KI-Treffer.
    ai_used: bool,
}

impl Stack {
    /// `current` ist der gerade angezeigte Eintrag.
    pub fn new(store: &Store, current: Option<i64>, semantic: Option<Semantic>, offset_min: i32) -> Self {
        let mut s = Self {
            query: String::new(),
            all: Vec::new(),
            items: Vec::new(),
            filter: None,
            sort: Sort::Recent,
            new_page: false,
            selected: 0,
            current,
            recent: Vec::new(),
            thumbs: HashMap::new(),
            rx: None,
            focus_id: egui::Id::unique("yul-stack-filter"),
            semantic,
            offset_min,
            fts_hits: Vec::new(),
            range: None,
            embed_due: None,
            query_rx: None,
            ai_used: false,
        };
        s.refresh(store);
        s
    }

    /// Stapel als Inhalt der neuen, leeren Seite: Tastatur bleibt in der Adressleiste.
    pub fn new_page(store: &Store, semantic: Option<Semantic>, offset_min: i32) -> Self {
        let mut s = Self::new(store, None, semantic, offset_min);
        s.new_page = true;
        s
    }

    pub fn is_new_page(&self) -> bool {
        self.new_page
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Filter und Sortierung auf `all` anwenden.
    fn apply_view(&mut self) {
        self.items = self.all.iter().filter(|s| self.filter.is_none_or(|c| s.category == c)).cloned().collect();
        match self.sort {
            // Ohne Suche kommt `all` schon nach „zuletzt“, mit Suche nach Relevanz.
            Sort::Recent => {}
            Sort::Visits => self.items.sort_by(|a, b| b.visits.cmp(&a.visits).then(b.active_ms.cmp(&a.active_ms))),
            Sort::Time => self.items.sort_by(|a, b| b.active_ms.cmp(&a.active_ms).then(b.visits.cmp(&a.visits))),
        }
        self.selected = self.items.iter().position(|s| Some(s.id) != self.current).unwrap_or(0);
    }

    /// Anzahl je Art (ohne Filter), in fester Reihenfolge, nur vorhandene.
    fn counts(&self) -> Vec<(Category, usize)> {
        Category::ALL
            .into_iter()
            .map(|c| (c, self.all.iter().filter(|s| s.category == c).count()))
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    fn refresh(&mut self, store: &Store) {
        let q = self.query.trim().to_owned();
        self.ai_used = false;
        self.embed_due = None;
        self.query_rx = None;
        if q.is_empty() {
            self.fts_hits.clear();
            self.range = None;
            self.items = store.list_snapshots("", MAX_ITEMS).unwrap_or_default();
        } else {
            let parsed = search::parse(&q, now_ms(), self.offset_min);
            let fts = search::fts_query(&parsed.terms);
            self.range = parsed.range;
            self.fts_hits = if fts.is_some() || parsed.range.is_some() {
                store.search_snapshots(fts.as_deref(), parsed.range, MAX_ITEMS).unwrap_or_else(|e| {
                    log::warn!("Stapel-Suche: {e:#}");
                    Vec::new()
                })
            } else {
                Vec::new()
            };
            self.items = if self.fts_hits.is_empty() && parsed.range.is_none() {
                // Teile von Adressen o. Ä.: wie bisher per Teilstring.
                store.list_snapshots(&q, MAX_ITEMS).unwrap_or_default()
            } else {
                let ids: Vec<i64> = self.fts_hits.iter().map(|h| h.0).collect();
                store.snapshots_by_ids(&ids).unwrap_or_default()
            };
            if self.semantic.is_some() && !parsed.terms.is_empty() {
                self.embed_due = Some(Instant::now() + EMBED_DELAY);
            }
        }
        self.all = std::mem::take(&mut self.items);
        // Zuletzt besucht: auch Seiten, die nur per Link-Klick in einem Eintrag aufgerufen
        // wurden – ohne die, die schon als Karte da sind.
        let recent = if q.is_empty() { store.recent_history(MAX_RECENT) } else { store.suggest(&q, MAX_RECENT) };
        let cards: HashSet<&str> = self.all.iter().map(|s| s.url.as_str()).collect();
        self.recent = recent.unwrap_or_default().into_iter().filter(|h| !cards.contains(h.url.as_str())).collect();
        self.apply_view();
    }

    /// KI-Teil: nach der Tipp-Pause die Anfrage einbetten, Ergebnis einmischen.
    fn semantic_step(&mut self, ctx: &egui::Context, store: &Store, files: &SnapshotFiles) {
        let Some(sem) = &self.semantic else { return };
        if let Some(due) = self.embed_due {
            let now = Instant::now();
            if now < due {
                ctx.request_repaint_after(due - now);
                return;
            }
            self.embed_due = None;
            let (tx, rx) = mpsc::channel();
            let (embed, q, ctx2) = (Arc::clone(&sem.embed), self.query.trim().to_owned(), ctx.clone());
            let spawned = std::thread::Builder::new().name("yul-stack-search".into()).spawn(move || {
                let r = embed(q.clone());
                let _ = tx.send((q, r));
                ctx2.request_repaint();
            });
            if spawned.is_ok() {
                self.query_rx = Some(rx);
            }
            return;
        }
        let Some(rx) = &self.query_rx else { return };
        let Ok((q, result)) = rx.try_recv() else { return };
        self.query_rx = None;
        if q != self.query.trim() {
            return; // inzwischen weitergetippt
        }
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Stapel-Suche (KI): {e:#}");
                return;
            }
        };
        let allowed: Option<HashSet<i64>> = self.range.map(|r| {
            store.search_snapshots(None, Some(r), usize::MAX >> 1).unwrap_or_default().into_iter().map(|h| h.0).collect()
        });
        let sem_hits: Vec<(i64, f32)> = sem
            .vectors
            .iter()
            .filter(|(id, _)| allowed.as_ref().is_none_or(|a| a.contains(id)))
            .map(|(id, vec)| (*id, search::cosine(&v, vec)))
            .collect();
        let best = sem_hits.iter().map(|h| h.1).fold(f32::MIN, f32::max);
        let ids = search::hybrid(&self.fts_hits, &sem_hits);
        log::info!(
            "Stapel-Suche „{q}“: {} Volltext, {} Vektoren, beste Ähnlichkeit {best:.2} → {} Treffer",
            self.fts_hits.len(),
            sem_hits.len(),
            ids.len()
        );
        let mut items = store.snapshots_by_ids(&ids).unwrap_or_default();
        items.truncate(MAX_ITEMS);
        if !items.is_empty() {
            self.all = items;
            self.apply_view();
            self.ai_used = true;
            self.load_thumbs(ctx, files);
        }
    }

    /// Fehlende Vorschaubilder im Hintergrund dekodieren.
    fn load_thumbs(&mut self, ctx: &egui::Context, files: &SnapshotFiles) {
        let jobs: Vec<(i64, PathBuf, PathBuf)> = self
            .items
            .iter()
            .filter(|s| !self.thumbs.contains_key(&s.id))
            .map(|s| (s.id, files.thumb_path(s.id), files.full_path(s.id)))
            .collect();
        if jobs.is_empty() {
            return;
        }
        for (id, ..) in &jobs {
            self.thumbs.insert(*id, None);
        }
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        let spawned = std::thread::Builder::new().name("yul-thumbs".into()).spawn(move || {
            for (id, thumb, full) in jobs {
                // Ohne Vorschaubild (Engine B nimmt keins mehr auf) wird der große
                // Screenshot verkleinert.
                let img = match std::fs::read(&thumb) {
                    Ok(b) => decode_webp(&b),
                    Err(_) => std::fs::read(&full).ok().and_then(|b| decode_webp(&b)).map(shrink),
                };
                if tx.send((id, img)).is_err() {
                    return;
                }
                ctx2.request_repaint();
            }
        });
        if spawned.is_ok() {
            self.rx = Some(rx);
        }
    }

    fn receive_thumbs(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.rx else { return };
        while let Ok((id, img)) = rx.try_recv() {
            let tex = img.map(|i| ctx.load_texture(format!("stack-{id}"), i, TextureOptions::LINEAR));
            self.thumbs.insert(id, tex);
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        store: &Store,
        files: &SnapshotFiles,
        shown: &Shown<'_>,
    ) -> StackAction {
        let ctx = ui.ctx().clone();
        self.load_thumbs(&ctx, files);
        self.receive_thumbs(&ctx);
        self.semantic_step(&ctx, store, files);

        if self.new_page {
            ui.heading("Neue Seite");
            ui.add_space(4.0);
            let hint = if self.all.is_empty() {
                "Adresse oder Suchbegriff oben eingeben."
            } else {
                "Die vorige Seite liegt jetzt im Dashboard. Adresse oben eingeben – oder hier weitermachen."
            };
            ui.label(RichText::new(hint).weak());
            ui.add_space(16.0);
            if self.all.is_empty() {
                return StackAction::None;
            }
        }
        ui.horizontal(|ui| {
            ui.heading("Dashboard");
            let n = self.items.len();
            let what = match (self.query.trim().is_empty(), n) {
                (false, _) => "Treffer",
                (true, 1) => "Seite",
                (true, _) => "Seiten",
            };
            let keys = if self.new_page { "Strg+K" } else { "Strg+K · Esc" };
            let split = if shown.can_split { " · Umschalt+Enter oder „daneben“: nebeneinander öffnen" } else { "" };
            ui.label(RichText::new(format!("{n} {what} · {keys}{split}")).weak());
            if self.embed_due.is_some() || self.query_rx.is_some() {
                ui.spinner();
            } else if self.ai_used {
                ui.label(RichText::new("mit KI-Suche").small().color(theme::GOOD));
            }
        });
        ui.add_space(8.0);
        let edit = egui::TextEdit::singleline(&mut self.query)
            .id(self.focus_id)
            .hint_text("Suchen: Titel, Adresse, Inhalt – z. B. „Preise von Dienstag“")
            .desired_width(420.0)
            .margin(egui::vec2(10.0, 6.0));
        let resp = ui.add(edit);
        // Bildschirmleser: Name des Felds (der Platzhaltertext zählt nicht).
        ui.ctx().accesskit_node_builder(resp.id, |node| node.set_label("Dashboard durchsuchen"));
        // Als neue Seite gehört die Tastatur der Adressleiste – das Suchfeld nur nach Klick.
        if !resp.has_focus() && !self.new_page {
            resp.request_focus();
        }
        // Enter nimmt dem Feld den Fokus – das zählt noch als Eingabe ins Suchfeld.
        let keyboard = !self.new_page || resp.has_focus() || resp.lost_focus();
        if resp.changed() {
            self.refresh(store);
            self.load_thumbs(&ctx, files);
        }
        ui.add_space(10.0);
        self.filter_bar(ui);
        ui.add_space(12.0);

        // „Zuletzt besucht“ hat keine Art – nur ohne Art-Filter zeigen.
        let recent = if self.filter.is_none() { self.recent.as_slice() } else { &[] };
        if self.items.is_empty() {
            ui.label(if !self.all.is_empty() {
                "Nichts in dieser Art."
            } else if self.query.is_empty() {
                "Noch keine Seiten. Jede Seite, die du öffnest, erscheint hier."
            } else {
                "Keine Treffer."
            });
            if recent.is_empty() {
                return StackAction::None;
            }
        }

        let cols = (((ui.available_width() + GAP) / (CARD_W + GAP)).floor() as usize).max(1);
        let n = self.items.len();
        let (l, r, u, d, enter, side) = if !keyboard || n == 0 {
            (false, false, false, false, false, false)
        } else {
            ui.input_mut(|i| {
                let enter = i.key_pressed(Key::Enter);
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                    i.consume_key(Modifiers::NONE, Key::ArrowRight),
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    enter && !i.modifiers.shift,
                    enter && i.modifiers.shift,
                )
            })
        };
        let sel = self.selected;
        self.selected = match (l, r, u, d) {
            (true, ..) => sel.saturating_sub(1),
            (_, true, ..) => (sel + 1).min(n - 1),
            (_, _, true, _) => sel.saturating_sub(cols),
            (.., true) => (sel + cols).min(n - 1),
            _ => sel,
        };
        let moved = self.selected != sel;
        if enter {
            return StackAction::Open(self.items[self.selected].id);
        }
        if side {
            let id = self.items[self.selected].id;
            return if shown.can_split && !shown.open.contains(&id) { StackAction::OpenSide(id) } else { StackAction::Open(id) };
        }

        let mut action = StackAction::None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (row, chunk) in self.items.chunks(cols).enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for (col, snap) in chunk.iter().enumerate() {
                        let i = row * cols + col;
                        let thumb = self.thumbs.get(&snap.id).and_then(Option::as_ref);
                        let open = shown.open.contains(&snap.id);
                        let state = CardState {
                            selected: i == self.selected,
                            live: shown.live.get(&snap.id).copied(),
                            open,
                            side: shown.can_split && !open,
                        };
                        let (resp, side) = card(ui, snap, thumb, &state);
                        if moved && i == self.selected {
                            resp.scroll_to_me(None);
                        }
                        if side {
                            action = StackAction::OpenSide(snap.id);
                        } else if resp.clicked() {
                            action = StackAction::Open(snap.id);
                        }
                    }
                });
                ui.add_space(GAP);
            }
            if !recent.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Zuletzt besucht").strong());
                ui.label(RichText::new("Auch Seiten, die du über Links in einer Seite aufgerufen hast.").small().weak());
                ui.add_space(6.0);
                for h in recent {
                    if let Some(a) = recent_row(ui, h, shown.can_split) {
                        action = a;
                    }
                }
            }
        });
        action
    }

    /// Filterknöpfe je Art (mit Anzahl) und Sortierung.
    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let counts = self.counts();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.selectable_label(self.filter.is_none(), format!("Alle {}", self.all.len())).clicked() {
                self.filter = None;
                changed = true;
            }
            for (c, n) in counts {
                let on = self.filter == Some(c);
                let text = RichText::new(format!("{} {n}", c.label()));
                let text = if on { text.strong() } else { text.color(category_color(c)) };
                let resp = ui.add(egui::Button::selectable(on, text));
                if resp.clicked() {
                    self.filter = if on { None } else { Some(c) };
                    changed = true;
                }
            }
            ui.add_space(16.0);
            ui.label(RichText::new("Sortieren:").weak());
            for s in Sort::ALL {
                if ui.selectable_label(self.sort == s, s.label()).clicked() && self.sort != s {
                    self.sort = s;
                    changed = true;
                }
            }
        });
        if changed {
            self.apply_view();
        }
    }
}

/// Farbe des Schilds je Art (gut lesbar auf dunklem Grund).
fn category_color(c: Category) -> Color32 {
    match c {
        Category::Search => Color32::from_rgb(0x8a, 0xb4, 0xf8),
        Category::Shopping => Color32::from_rgb(0xf6, 0xae, 0x2d),
        Category::Social => Color32::from_rgb(0xf2, 0x8b, 0xb8),
        Category::Video => Color32::from_rgb(0xf2, 0x6d, 0x6d),
        Category::News => Color32::from_rgb(0xe8, 0xe8, 0xe8),
        Category::Blog => Color32::from_rgb(0xb3, 0x9d, 0xdb),
        Category::Knowledge => Color32::from_rgb(0x81, 0xc9, 0x95),
        Category::Tools => Color32::from_rgb(0x6f, 0xd3, 0xd8),
        Category::Other => Color32::from_rgb(0xa0, 0xa0, 0xa0),
    }
}

/// Eine Zeile unter „Zuletzt besucht“: Titel, Adresse, Zeit; Klick öffnet, „daneben“ teilt.
fn recent_row(ui: &mut egui::Ui, h: &HistoryEntry, can_split: bool) -> Option<StackAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        let title = if h.title.is_empty() { h.url.as_str() } else { h.title.as_str() };
        let host = h.url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or(&h.url);
        let age = crate::app::fmt_age((h.last_visit_ms / 1000).max(0) as u64);
        let width = (ui.available_width() - if can_split { 90.0 } else { 0.0 }).clamp(200.0, 900.0);
        // Mit „Kürzel“-Text rechts steht der Titel links (wie im Menü).
        let b = egui::Button::new(RichText::new(title).size(13.0))
            .shortcut_text(RichText::new(format!("{host} · {age}")).size(12.0))
            .frame_when_inactive(false)
            .truncate()
            .min_size(egui::vec2(width, 26.0));
        let r = ui.add_sized([width, 26.0], b).on_hover_text(&h.url);
        if r.clicked() {
            action = Some(StackAction::OpenUrl(h.url.clone()));
        }
        if can_split && ui.button(RichText::new("daneben").size(12.0)).clicked() {
            action = Some(StackAction::OpenUrlSide(h.url.clone()));
        }
    });
    action
}

struct CardState {
    selected: bool,
    live: Option<LiveReason>,
    /// Gerade sichtbar (Seite oder Feld der geteilten Ansicht).
    open: bool,
    /// Knopf „daneben“ zeigen.
    side: bool,
}

/// Eine Karte. Zweiter Wert: Knopf „daneben“ angeklickt.
fn card(ui: &mut egui::Ui, snap: &Snapshot, thumb: Option<&TextureHandle>, state: &CardState) -> (egui::Response, bool) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(CARD_W, IMG_H + TEXT_H), egui::Sense::click());
    let resp = resp.on_hover_text(&snap.url);
    let visuals = ui.visuals().clone();
    let painter = ui.painter_at(rect);
    let bg = if resp.hovered() { visuals.widgets.hovered.bg_fill } else { visuals.faint_bg_color };
    painter.rect_filled(rect, 6.0, bg);

    let img_rect = egui::Rect::from_min_size(rect.min, egui::vec2(CARD_W, IMG_H));
    match thumb {
        Some(tex) => {
            // Oben bündig füllen, unten abschneiden.
            let [w, h] = tex.resolution().map(|v| v as f32);
            let visible_h = ((IMG_H / CARD_W) * w / h).min(1.0);
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, visible_h));
            let dst = if visible_h < 1.0 {
                img_rect
            } else {
                egui::Rect::from_min_size(img_rect.min, egui::vec2(CARD_W, CARD_W * h / w))
            };
            painter.image(tex.id(), dst, uv, Color32::WHITE);
        }
        None => {
            painter.rect_filled(img_rect, 6.0, visuals.extreme_bg_color);
            painter.text(img_rect.center(), egui::Align2::CENTER_CENTER, snap.host(), egui::FontId::proportional(14.0), visuals.weak_text_color());
        }
    }

    // Art der Seite als Schild oben links.
    if snap.category != Category::Other {
        let font = egui::FontId::proportional(11.0);
        let galley = painter.layout_no_wrap(snap.category.label().to_owned(), font, Color32::BLACK);
        let badge = egui::Rect::from_min_size(img_rect.min + egui::vec2(6.0, 6.0), galley.size() + egui::vec2(10.0, 4.0));
        painter.rect_filled(badge, 4.0, category_color(snap.category));
        painter.galley(badge.min + egui::vec2(5.0, 2.0), galley, Color32::BLACK);
    }

    let text_rect = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, IMG_H + 4.0), egui::vec2(CARD_W - 16.0, TEXT_H - 6.0));
    // Untereinander – die Kartenreihe selbst ist waagerecht. Eigener Kind-Bereich: belegt keinen
    // Platz in der Reihe (die Karte hat ihn schon).
    {
        let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        ui.spacing_mut().item_spacing.y = 2.0;
        let title = if snap.title.is_empty() { snap.host() } else { &snap.title };
        ui.add(egui::Label::new(RichText::new(title).strong()).truncate().selectable(false));
        ui.horizontal(|ui| {
            if state.open {
                ui.label(RichText::new(" offen ").small().color(Color32::BLACK).background_color(theme::ACCENT));
            } else if let Some(l) = state.live {
                ui.label(RichText::new(format!(" live: {} ", l.label())).small().color(Color32::BLACK).background_color(theme::INFO));
            }
            let meta = format!("{} · {}", snap.host(), crate::app::fmt_age((snap.parked_ms / 1000) as u64));
            ui.add(egui::Label::new(RichText::new(meta).small().weak()).truncate().selectable(false));
        });
        let visits = if snap.visits == 1 { "1 Besuch".to_owned() } else { format!("{} Besuche", snap.visits) };
        let usage = format!("{visits} · {}", fmt_duration(snap.active_ms));
        ui.add(egui::Label::new(RichText::new(usage).small().weak()).truncate().selectable(false));
    }

    if state.selected {
        painter.rect_stroke(rect, 6.0, egui::Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Inside);
    }

    // „daneben“ oben rechts auf dem Bild: in der geteilten Ansicht öffnen. Liegt über der
    // Karte (später hinzugefügt) und bekommt deshalb den Klick.
    let mut side = false;
    if state.side {
        let size = egui::vec2(70.0, 22.0);
        let r = egui::Rect::from_min_size(egui::pos2(img_rect.right() - size.x - 6.0, img_rect.top() + 6.0), size);
        let button = egui::Button::new(RichText::new("daneben").size(12.0).color(theme::text())).fill(theme::surface());
        // Eigener Kind-Bereich wie beim Text: belegt keinen Platz in der Kartenreihe.
        let child = &mut ui.new_child(
            egui::UiBuilder::new().max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
        );
        let b = child.add(button).on_hover_text("Neben der jetzigen Seite öffnen (bis zu 4 Seiten)");
        side = b.clicked();
    }
    (resp, side)
}
