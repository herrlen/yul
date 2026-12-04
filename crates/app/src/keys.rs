//! Tastenkürzel. Kommen entweder aus egui (Leiste hat Fokus) oder per IPC aus der Seite.

use egui::{Key, KeyboardShortcut, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Strg/Cmd+L, F6 – Omnibox fokussieren.
    FocusOmnibox,
    /// Strg/Cmd+K – Stapel: geparkte Seiten.
    Stack,
    /// Strg/Cmd+E – Engine wechseln (Phase 4).
    SwitchEngine,
    /// Strg/Cmd+J – Zusammenfassen (Phase 6).
    Summarize,
    /// Strg/Cmd+, – Einstellungen.
    Settings,
    /// Strg/Cmd+Shift+D – Debug-Panel.
    Debug,
    /// Strg/Cmd+T, „+“ – neue leere Seite, die bisherige wandert in den Stapel.
    NewPage,
    Back,
    Forward,
    Reload,
}

impl Action {
    pub fn from_ipc(s: &str) -> Option<Self> {
        Some(match s {
            "omnibox" => Action::FocusOmnibox,
            "stack" => Action::Stack,
            "engine" => Action::SwitchEngine,
            "summarize" => Action::Summarize,
            "settings" => Action::Settings,
            "debug" => Action::Debug,
            "newpage" => Action::NewPage,
            _ => return None,
        })
    }
}

const SHORTCUTS: &[(Modifiers, Key, Action)] = &[
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::D, Action::Debug),
    (Modifiers::COMMAND, Key::L, Action::FocusOmnibox),
    (Modifiers::NONE, Key::F6, Action::FocusOmnibox),
    (Modifiers::COMMAND, Key::K, Action::Stack),
    (Modifiers::COMMAND, Key::E, Action::SwitchEngine),
    (Modifiers::COMMAND, Key::J, Action::Summarize),
    (Modifiers::COMMAND, Key::Comma, Action::Settings),
    (Modifiers::COMMAND, Key::T, Action::NewPage),
    (Modifiers::ALT, Key::ArrowLeft, Action::Back),
    (Modifiers::ALT, Key::ArrowRight, Action::Forward),
    (Modifiers::NONE, Key::F5, Action::Reload),
    (Modifiers::COMMAND, Key::R, Action::Reload),
];

/// Liest Kürzel aus der egui-Eingabe (nur wirksam, solange das Yul-Fenster selbst den Fokus hat).
pub fn poll(ctx: &egui::Context) -> Vec<Action> {
    ctx.input_mut(|i| {
        SHORTCUTS
            .iter()
            .filter(|(m, k, _)| i.consume_shortcut(&KeyboardShortcut::new(*m, *k)))
            .map(|(_, _, a)| *a)
            .collect()
    })
}
