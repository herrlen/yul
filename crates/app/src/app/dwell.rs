//! Anwesenheit für die Verweildauer im Stapel (siehe [`yul_core::dwell`]).

/// Ohne Maus- oder Tastatureingabe so lange gilt der Nutzer als weg (Windows).
#[cfg(windows)]
const IDLE: std::time::Duration = std::time::Duration::from_secs(120);

/// Sitzt jemand vor Yul? Windows: ein Yul-Fenster (oder eines, das ihm gehört, wie das von
/// Servo) liegt vorn und die letzte Eingabe ist keine [`IDLE`] her. Sonst: Fensterfokus.
#[cfg(windows)]
pub fn user_present(_window_focused: bool) -> bool {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: reine Abfragen ohne Zeiger, die über den Aufruf hinaus leben.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetAncestor(fg, GA_ROOTOWNER), Some(&mut pid));
        if pid != std::process::id() {
            return false;
        }
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        !GetLastInputInfo(&mut info).as_bool()
            || u64::from(GetTickCount().wrapping_sub(info.dwTime)) < IDLE.as_millis() as u64
    }
}

#[cfg(not(windows))]
pub fn user_present(window_focused: bool) -> bool {
    window_focused
}
