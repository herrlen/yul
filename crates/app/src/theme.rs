//! Yuls Farben an einer Stelle (Design-Sprint, ROADMAP.md): schwarzer Browser, Orange als Akzent
//! für Rahmen, Knöpfe und Aktives. Blau, Grün und Rot nur als Signalfarben mit fester Bedeutung.
//! Dieselben Werte stehen in den Fehlerseiten (`servo-host/resources/*.html`) und in der leeren
//! Seite (`engine.rs`).

use egui::{Color32, CornerRadius, RichText, Stroke};

/// Hintergrund von Leiste, Seite und Overlays.
pub const BG: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
/// Flächen: Menü, Eingabefelder, Karten.
pub const SURFACE: Color32 = Color32::from_rgb(0x11, 0x11, 0x11);
/// Etwas hellere Fläche: Knöpfe, Schieberegler.
pub const SURFACE_2: Color32 = Color32::from_rgb(0x1b, 0x1b, 0x1b);
/// Trennlinien.
pub const LINE: Color32 = Color32::from_rgb(0x2a, 0x2a, 0x2a);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe6, 0xe6);
pub const TEXT_WEAK: Color32 = Color32::from_rgb(0x8a, 0x8a, 0x8a);

/// Akzent: Rahmen, Knöpfe, Fokus, Aktives – auch Inkognito und Engine-Rückfall.
pub const ACCENT: Color32 = Color32::from_rgb(0xff, 0x8a, 0x00);
/// Gedämpftes Orange: Rahmen von Eingabefeldern und Knöpfen in Ruhe (dezent, Kontrast zu Schwarz ~2:1).
pub const ACCENT_MUTED: Color32 = Color32::from_rgb(0x66, 0x3a, 0x00);
/// Dunkles Orange als Füllung beim Überfahren und für Auswahl (weißer und oranger Text lesbar).
pub const ACCENT_DARK: Color32 = Color32::from_rgb(0x4d, 0x26, 0x00);

/// Neutral / Information.
pub const INFO: Color32 = Color32::from_rgb(0x4d, 0xa3, 0xff);
/// Wichtig / gut.
pub const GOOD: Color32 = Color32::from_rgb(0x3c, 0xcf, 0x7a);
/// Vorsicht: Fehler, Warnungen, gefährliche Aktionen.
pub const DANGER: Color32 = Color32::from_rgb(0xff, 0x4d, 0x4d);

/// Schild in der Leiste/im Stapel: schwarze Schrift auf farbigem Grund (Kontrast ≥ 6:1 für alle
/// Signalfarben und Orange).
pub fn badge(text: impl Into<String>, color: Color32) -> RichText {
    RichText::new(text).monospace().color(Color32::BLACK).background_color(color)
}

/// Schild ohne Bedeutung (aus, nicht aktiv): gedämpfte Schrift ohne Grund.
pub fn badge_off(text: impl Into<String>) -> RichText {
    RichText::new(text).monospace().color(TEXT_WEAK)
}

/// Für Widgets in `ui`, die auch in Ruhe kräftig orange umrandet sein sollen (Omnibox).
pub fn field_strong(ui: &mut egui::Ui) {
    ui.visuals_mut().widgets.inactive.bg_stroke.color = ACCENT;
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 4.0);
        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));

        let v = &mut s.visuals;
        v.dark_mode = true;
        v.override_text_color = None;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, ACCENT);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(6);
        v.extreme_bg_color = BG;
        v.faint_bg_color = SURFACE;
        v.text_edit_bg_color = Some(SURFACE);
        v.code.bg_color = SURFACE_2;
        v.hyperlink_color = INFO;
        v.warn_fg_color = DANGER;
        v.error_fg_color = DANGER;
        v.weak_text_color = Some(TEXT_WEAK);
        v.selection.bg_fill = ACCENT_DARK;
        v.selection.stroke = Stroke::new(1.5, ACCENT);
        v.text_cursor.stroke = Stroke::new(2.0, ACCENT);

        let r = CornerRadius::same(4);
        let w = &mut v.widgets;
        // Text, Trennlinien, Rahmen von Gruppen.
        w.noninteractive.bg_fill = SURFACE;
        w.noninteractive.weak_bg_fill = SURFACE;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = r;
        // Knöpfe, Eingabefelder, Häkchen in Ruhe: gedämpft orange umrandet – kräftig wird es erst
        // beim Überfahren und im Fokus. Die Omnibox und die Leistenknöpfe setzen ihren Rahmen
        // selbst kräftig orange (siehe `field_strong`, `icon_button`).
        w.inactive.bg_fill = SURFACE_2;
        w.inactive.weak_bg_fill = SURFACE_2;
        w.inactive.bg_stroke = Stroke::new(1.0, ACCENT_MUTED);
        w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        w.inactive.corner_radius = r;
        // Überfahren: dunkel-orange gefüllt, weiße Schrift.
        w.hovered.bg_fill = ACCENT_DARK;
        w.hovered.weak_bg_fill = ACCENT_DARK;
        w.hovered.bg_stroke = Stroke::new(1.5, ACCENT);
        w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
        w.hovered.corner_radius = r;
        // Gedrückt / fokussiert: wie Überfahren, kräftigerer Rahmen. Schrift bleibt weiß – egui
        // nimmt diese Farbe auch für `strong()`-Text.
        w.active.bg_fill = ACCENT_DARK;
        w.active.weak_bg_fill = ACCENT_DARK;
        w.active.bg_stroke = Stroke::new(2.0, ACCENT);
        w.active.fg_stroke = Stroke::new(2.0, Color32::WHITE);
        w.active.corner_radius = r;
        // Aufgeklappte Auswahllisten.
        w.open = w.hovered;
    });
}
