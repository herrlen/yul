//! Der Stapel (Strg+K): Rasteransicht aller geparkten Seiten, Tippen filtert.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use egui::{Color32, ColorImage, Key, Modifiers, RichText, TextureHandle, TextureOptions};
use lenny_core::snapshot::{LiveReason, SnapshotFiles};
use lenny_core::{Snapshot, Store};

const CARD_W: f32 = 250.0;
const IMG_H: f32 = 150.0;
const TEXT_H: f32 = 46.0;
const GAP: f32 = 14.0;
const MAX_ITEMS: usize = 300;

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

pub fn load_texture(ctx: &egui::Context, name: &str, path: &std::path::Path) -> Option<TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    let img = decode_webp(&bytes)?;
    Some(ctx.load_texture(name, img, TextureOptions::LINEAR))
}

pub enum StackAction {
    None,
    Open(i64),
}

pub struct Stack {
    query: String,
    items: Vec<Snapshot>,
    selected: usize,
    exclude: Option<i64>,
    /// Vorschaubilder; `None` = wird geladen oder fehlt. Werden beim Schließen freigegeben.
    thumbs: HashMap<i64, Option<TextureHandle>>,
    rx: Option<Receiver<(i64, Option<ColorImage>)>>,
    focus_id: egui::Id,
}

impl Stack {
    /// `exclude` ist der gerade angezeigte Eintrag – er ist nicht geparkt.
    pub fn new(store: &Store, exclude: Option<i64>) -> Self {
        let mut s = Self {
            query: String::new(),
            items: Vec::new(),
            selected: 0,
            exclude,
            thumbs: HashMap::new(),
            rx: None,
            focus_id: egui::Id::unique("lenny-stack-filter"),
        };
        s.refresh(store);
        s
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    fn refresh(&mut self, store: &Store) {
        self.items = store.list_snapshots(&self.query, MAX_ITEMS).unwrap_or_default();
        self.items.retain(|s| Some(s.id) != self.exclude);
        self.selected = 0;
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
        let spawned = std::thread::Builder::new().name("lenny-thumbs".into()).spawn(move || {
            for (id, thumb, full) in jobs {
                // Ohne Vorschaubild tut es zur Not der große Screenshot.
                let img = std::fs::read(&thumb)
                    .or_else(|_| std::fs::read(&full))
                    .ok()
                    .and_then(|b| decode_webp(&b));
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
        live: &HashMap<i64, LiveReason>,
    ) -> StackAction {
        let ctx = ui.ctx().clone();
        self.load_thumbs(&ctx, files);
        self.receive_thumbs(&ctx);

        ui.horizontal(|ui| {
            ui.heading("Stapel");
            ui.label(RichText::new(format!("{} geparkte Seiten · Strg+K · Esc", self.items.len())).weak());
        });
        ui.add_space(8.0);
        let edit = egui::TextEdit::singleline(&mut self.query)
            .id(self.focus_id)
            .hint_text("Tippen filtert nach Titel oder Adresse")
            .desired_width(420.0)
            .margin(egui::vec2(10.0, 6.0));
        let resp = ui.add(edit);
        if !resp.has_focus() {
            resp.request_focus();
        }
        if resp.changed() {
            self.refresh(store);
            self.load_thumbs(&ctx, files);
        }
        ui.add_space(12.0);

        if self.items.is_empty() {
            ui.label(if self.query.is_empty() {
                "Noch nichts geparkt. Wer eine Seite verlässt, findet sie hier wieder."
            } else {
                "Keine Treffer."
            });
            return StackAction::None;
        }

        let cols = (((ui.available_width() + GAP) / (CARD_W + GAP)).floor() as usize).max(1);
        let n = self.items.len();
        let (l, r, u, d, enter) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.key_pressed(Key::Enter),
            )
        });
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

        let mut action = StackAction::None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (row, chunk) in self.items.chunks(cols).enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = GAP;
                    for (col, snap) in chunk.iter().enumerate() {
                        let i = row * cols + col;
                        let thumb = self.thumbs.get(&snap.id).and_then(Option::as_ref);
                        let resp = card(ui, snap, thumb, i == self.selected, live.get(&snap.id).copied());
                        if moved && i == self.selected {
                            resp.scroll_to_me(None);
                        }
                        if resp.clicked() {
                            action = StackAction::Open(snap.id);
                        }
                    }
                });
                ui.add_space(GAP);
            }
        });
        action
    }
}

fn card(
    ui: &mut egui::Ui,
    snap: &Snapshot,
    thumb: Option<&TextureHandle>,
    selected: bool,
    live: Option<LiveReason>,
) -> egui::Response {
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

    let text_rect = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, IMG_H + 4.0), egui::vec2(CARD_W - 16.0, TEXT_H - 6.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let title = if snap.title.is_empty() { snap.host() } else { &snap.title };
        ui.add(egui::Label::new(RichText::new(title).strong()).truncate().selectable(false));
        ui.horizontal(|ui| {
            if let Some(l) = live {
                ui.label(RichText::new(format!(" live: {} ", l.label())).small().color(Color32::BLACK).background_color(Color32::from_rgb(230, 170, 60)));
            }
            let meta = format!("{} · {}", snap.host(), crate::app::fmt_age((snap.parked_ms / 1000) as u64));
            ui.add(egui::Label::new(RichText::new(meta).small().weak()).truncate().selectable(false));
        });
    });

    if selected {
        painter.rect_stroke(rect, 6.0, egui::Stroke::new(2.0, Color32::from_rgb(90, 160, 255)), egui::StrokeKind::Inside);
    }
    resp
}
