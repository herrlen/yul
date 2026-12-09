//! Yuls Farben an einer Stelle (Design-Sprint, ROADMAP.md): Orange als Akzent für Rahmen,
//! Knöpfe und Aktives; Blau, Grün und Rot nur als Signalfarben mit fester Bedeutung.
//! Zwei Paletten: dunkel (Standard, schwarz) und hell (weiß/hellgrau) – Einstellung „Ansicht“.
//! Die dunklen Werte stehen auch in den Fehlerseiten (`servo-host/resources/*.html`), beide in
//! der leeren Seite (`engine.rs`).

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, CornerRadius, RichText, Stroke};

/// Gerade die helle Palette aktiv? (Gesetzt von [`apply`].)
static LIGHT: AtomicBool = AtomicBool::new(false);

pub fn is_light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn pick(dark: Color32, light: Color32) -> Color32 {
    if is_light() { light } else { dark }
}

/// Hintergrund von Leiste, Seite und Overlays.
pub fn bg() -> Color32 {
    pick(rgb(0x00, 0x00, 0x00), rgb(0xff, 0xff, 0xff))
}
/// Flächen: Menü, Eingabefelder, Karten.
pub fn surface() -> Color32 {
    pick(rgb(0x11, 0x11, 0x11), rgb(0xf3, 0xf3, 0xf3))
}
/// Etwas abgesetzte Fläche: Knöpfe, Schieberegler.
pub fn surface_2() -> Color32 {
    pick(rgb(0x1b, 0x1b, 0x1b), rgb(0xe8, 0xe8, 0xe8))
}
/// Trennlinien.
pub fn line() -> Color32 {
    pick(rgb(0x2a, 0x2a, 0x2a), rgb(0xd4, 0xd4, 0xd4))
}
pub fn text() -> Color32 {
    pick(rgb(0xe6, 0xe6, 0xe6), rgb(0x1a, 0x1a, 0x1a))
}
pub fn text_weak() -> Color32 {
    pick(rgb(0x8a, 0x8a, 0x8a), rgb(0x6b, 0x6b, 0x6b))
}

/// Akzent: Rahmen, Knöpfe, Fokus, Aktives – auch Inkognito und Engine-Rückfall.
pub const ACCENT: Color32 = rgb(0xff, 0x8a, 0x00);
/// Gedämpftes Orange: Rahmen von Eingabefeldern und Knöpfen in Ruhe (dezent).
pub fn accent_muted() -> Color32 {
    pick(rgb(0x66, 0x3a, 0x00), rgb(0xff, 0xc4, 0x80))
}
/// Orange-Fläche beim Überfahren und für Auswahl: dunkel bzw. hell, Schrift siehe
/// [`on_accent_fill`].
pub fn accent_fill() -> Color32 {
    pick(rgb(0x4d, 0x26, 0x00), rgb(0xff, 0xe0, 0xb8))
}
/// Schrift auf [`accent_fill`].
pub fn on_accent_fill() -> Color32 {
    pick(Color32::WHITE, rgb(0x1a, 0x1a, 0x1a))
}

/// Neutral / Information.
pub const INFO: Color32 = rgb(0x4d, 0xa3, 0xff);
/// Wichtig / gut.
pub const GOOD: Color32 = rgb(0x3c, 0xcf, 0x7a);
/// Vorsicht: Fehler, Warnungen, gefährliche Aktionen.
pub const DANGER: Color32 = rgb(0xff, 0x4d, 0x4d);

/// Schild in der Leiste/im Stapel: schwarze Schrift auf farbigem Grund (Kontrast ≥ 6:1 für alle
/// Signalfarben und Orange).
pub fn badge(text: impl Into<String>, color: Color32) -> RichText {
    RichText::new(text).monospace().color(Color32::BLACK).background_color(color)
}

/// Schild ohne Bedeutung (aus, nicht aktiv): gedämpfte Schrift ohne Grund.
pub fn badge_off(text: impl Into<String>) -> RichText {
    RichText::new(text).monospace().color(text_weak())
}

/// Für Widgets in `ui`, die auch in Ruhe kräftig orange umrandet sein sollen (Omnibox).
pub fn field_strong(ui: &mut egui::Ui) {
    ui.visuals_mut().widgets.inactive.bg_stroke.color = ACCENT;
}

/// Palette setzen (`light` = hell). Kann jederzeit erneut aufgerufen werden.
pub fn apply(ctx: &egui::Context, light: bool) {
    LIGHT.store(light, Ordering::Relaxed);
    ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
    let (bg, surface, surface_2, line, text, weak) = (bg(), surface(), surface_2(), line(), text(), text_weak());
    let (muted, fill, on_fill) = (accent_muted(), accent_fill(), on_accent_fill());
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 4.0);
        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));

        let v = &mut s.visuals;
        v.dark_mode = !light;
        v.override_text_color = None;
        v.panel_fill = bg;
        v.window_fill = surface;
        v.window_stroke = Stroke::new(1.0, ACCENT);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(6);
        v.extreme_bg_color = bg;
        v.faint_bg_color = surface;
        v.text_edit_bg_color = Some(surface);
        v.code.bg_color = surface_2;
        v.hyperlink_color = INFO;
        v.warn_fg_color = DANGER;
        v.error_fg_color = DANGER;
        v.weak_text_color = Some(weak);
        v.selection.bg_fill = fill;
        v.selection.stroke = Stroke::new(1.5, ACCENT);
        v.text_cursor.stroke = Stroke::new(2.0, ACCENT);

        let r = CornerRadius::same(4);
        let w = &mut v.widgets;
        // Text, Trennlinien, Rahmen von Gruppen.
        w.noninteractive.bg_fill = surface;
        w.noninteractive.weak_bg_fill = surface;
        w.noninteractive.bg_stroke = Stroke::new(1.0, line);
        w.noninteractive.fg_stroke = Stroke::new(1.0, text);
        w.noninteractive.corner_radius = r;
        // Knöpfe, Eingabefelder, Häkchen in Ruhe: gedämpft orange umrandet – kräftig wird es erst
        // beim Überfahren und im Fokus. Die Omnibox und die Leistenknöpfe setzen ihren Rahmen
        // selbst kräftig orange (siehe `field_strong`, `icon_button`).
        w.inactive.bg_fill = surface_2;
        w.inactive.weak_bg_fill = surface_2;
        w.inactive.bg_stroke = Stroke::new(1.0, muted);
        w.inactive.fg_stroke = Stroke::new(1.0, text);
        w.inactive.corner_radius = r;
        // Überfahren: orange gefüllt (dunkel bzw. hell), passende Schrift.
        w.hovered.bg_fill = fill;
        w.hovered.weak_bg_fill = fill;
        w.hovered.bg_stroke = Stroke::new(1.5, ACCENT);
        w.hovered.fg_stroke = Stroke::new(1.5, on_fill);
        w.hovered.corner_radius = r;
        // Gedrückt / fokussiert: wie Überfahren, kräftigerer Rahmen. egui nimmt diese Farbe
        // auch für `strong()`-Text.
        w.active.bg_fill = fill;
        w.active.weak_bg_fill = fill;
        w.active.bg_stroke = Stroke::new(2.0, ACCENT);
        w.active.fg_stroke = Stroke::new(2.0, on_fill);
        w.active.corner_radius = r;
        // Aufgeklappte Auswahllisten.
        w.open = w.hovered;
    });
}
