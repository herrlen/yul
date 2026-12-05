//! Tastenkürzel. Kommen aus egui (Leiste hat Fokus) oder – wenn eine Seite den Fokus hat –
//! von der Engine selbst: unter Windows aus WebView2 (`AcceleratorKeyPressed`) bzw. aus dem
//! Servo-Prozess (Fenster-Tastaturereignis), also nie aus dem Seiten-JavaScript. Eine Seite
//! kann so keine Yul-Befehle vortäuschen (z. B. „Engine wechseln“, um sich nach Servo zu
//! schieben). Auf dem Mac fängt noch ein Seitenskript die Tasten ab; Yul prüft dort, ob die
//! Tasten wirklich gedrückt sind (`physically_pressed`).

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

/// Kürzel zu einer Windows-Taste (virtueller Tastencode) beim Herunterdrücken – dieselben
/// wie im Seitenskript: Strg+Shift+D, Strg+L/K/E/J/,/T und F6.
#[cfg(windows)]
pub fn from_vk(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<Action> {
    const VK_F6: u32 = 0x75;
    const VK_OEM_COMMA: u32 = 0xBC;
    if alt {
        return None;
    }
    if !ctrl {
        return (vk == VK_F6 && !shift).then_some(Action::FocusOmnibox);
    }
    if shift {
        return (vk == u32::from(b'D')).then_some(Action::Debug);
    }
    Some(match vk {
        v if v == u32::from(b'L') => Action::FocusOmnibox,
        v if v == u32::from(b'K') => Action::Stack,
        v if v == u32::from(b'E') => Action::SwitchEngine,
        v if v == u32::from(b'J') => Action::Summarize,
        VK_OEM_COMMA => Action::Settings,
        v if v == u32::from(b'T') => Action::NewPage,
        _ => return None,
    })
}

/// Mac: Ist das Kürzel für `action` gerade wirklich auf der Tastatur gedrückt? Schützt die
/// IPC-Meldung des Seitenskripts davor, von der Seite selbst geschickt zu werden.
#[cfg(target_os = "macos")]
pub fn physically_pressed(action: Action) -> bool {
    // Virtuelle Tastencodes (Carbon, `kVK_*`).
    const CMD: [u16; 2] = [0x37, 0x36];
    const CTRL: [u16; 2] = [0x3B, 0x3E];
    const SHIFT: [u16; 2] = [0x38, 0x3C];
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }
    // kCGEventSourceStateCombinedSessionState
    let down = |k: u16| unsafe { CGEventSourceKeyState(0, k) };
    let any = |ks: &[u16]| ks.iter().any(|&k| down(k));
    let modifier = any(&CMD) || any(&CTRL);
    let key = match action {
        Action::FocusOmnibox => return (modifier && down(0x25)) || down(0x61), // L, F6
        Action::Stack => 0x28,                                                 // K
        Action::SwitchEngine => 0x0E,                                          // E
        Action::Summarize => 0x26,                                             // J
        Action::Settings => 0x2B,                                              // ,
        Action::NewPage => 0x11,                                               // T
        Action::Debug => return modifier && any(&SHIFT) && down(0x02),         // D
        _ => return false,
    };
    modifier && down(key)
}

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
