//! „4 Fenster“: Das jetzige Fenster und drei neue teilen sich den Bildschirm in vier gleiche
//! Viertel (ohne Taskleiste bzw. Dock und Menüleiste).
//!
//! Koordinaten sind die des Systems: unter Windows physische Pixel mit Ursprung oben links,
//! auf dem Mac Punkte mit Ursprung unten links (Cocoa). Ein neues Fenster bekommt sein Viertel
//! als `--tile=x,y,w,h` und rückt im ersten Frame dorthin.

use crate::engine::Parent;

/// Rechteck in Systemkoordinaten (siehe Moduldoku).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    /// Befehlszeilen-Argument für ein neues Fenster.
    pub fn arg(&self) -> String {
        format!("--tile={},{},{},{}", self.x.round(), self.y.round(), self.w.round(), self.h.round())
    }
}

/// `--tile=x,y,w,h` aus der Befehlszeile.
pub fn arg() -> Option<Area> {
    std::env::args().skip(1).find_map(|a| parse(a.strip_prefix("--tile=")?))
}

fn parse(s: &str) -> Option<Area> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    match v[..] {
        [x, y, w, h] if w >= 1.0 && h >= 1.0 => Some(Area { x, y, w, h }),
        _ => None,
    }
}

/// Die vier Viertel: oben links, oben rechts, unten links, unten rechts.
pub fn quarters(a: Area) -> [Area; 4] {
    let w1 = (a.w / 2.0).floor();
    let h1 = (a.h / 2.0).floor();
    let (w2, h2) = (a.w - w1, a.h - h1);
    // Mac: y zählt nach oben – die obere Reihe liegt bei größerem y.
    let (top, bottom) = if cfg!(target_os = "macos") { (a.y + h2, a.y) } else { (a.y, a.y + h1) };
    [
        Area { x: a.x, y: top, w: w1, h: h1 },
        Area { x: a.x + w1, y: top, w: w2, h: h1 },
        Area { x: a.x, y: bottom, w: w1, h: h2 },
        Area { x: a.x + w1, y: bottom, w: w2, h: h2 },
    ]
}

/// Nutzbarer Bereich des Bildschirms, auf dem das Fenster liegt.
#[cfg(windows)]
pub fn work_area(parent: &Parent) -> Option<Area> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};

    let hwnd = HWND(parent.hwnd()? as *mut _);
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: gültiges Fenster-Handle, `info` ist ein lokaler Puffer mit gesetzter Größe.
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
    if !ok.as_bool() {
        return None;
    }
    let r = info.rcWork;
    Some(Area { x: r.left.into(), y: r.top.into(), w: (r.right - r.left).into(), h: (r.bottom - r.top).into() })
}

/// Fenster so setzen, dass sein sichtbarer Rahmen genau `a` füllt. Windows 10/11 hat links,
/// rechts und unten unsichtbare Ränder zum Ziehen – die werden herausgerechnet, sonst blieben
/// zwischen den Fenstern Lücken.
#[cfg(windows)]
pub fn place(parent: &Parent, a: Area) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsZoomed, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow,
    };

    let Some(h) = parent.hwnd() else { return };
    let hwnd = HWND(h as *mut _);
    // SAFETY: Das Hauptfenster lebt so lange wie die App; alle Puffer sind lokal.
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let mut outer = RECT::default();
        let mut visible = RECT::default();
        let (ml, mt, mr, mb) = if GetWindowRect(hwnd, &mut outer).is_ok()
            && DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut visible).cast(),
                size_of::<RECT>() as u32,
            )
            .is_ok()
        {
            (visible.left - outer.left, visible.top - outer.top, outer.right - visible.right, outer.bottom - visible.bottom)
        } else {
            (0, 0, 0, 0)
        };
        let (x, y, w, h) = (a.x as i32, a.y as i32, a.w as i32, a.h as i32);
        if let Err(e) = SetWindowPos(
            hwnd,
            None,
            x - ml,
            y - mt,
            w + ml + mr,
            h + mt + mb,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) {
            log::warn!("Fenster aufteilen: {e}");
        }
    }
}

#[cfg(target_os = "macos")]
fn ns_window(parent: &Parent) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    use wry::raw_window_handle::RawWindowHandle;
    let RawWindowHandle::AppKit(h) = parent.raw() else { return None };
    // SAFETY: Yuls Inhalts-View lebt so lange wie die App; Aufruf auf dem Hauptthread.
    let view: &objc2_app_kit::NSView = unsafe { h.ns_view.cast().as_ref() };
    view.window()
}

/// Nutzbarer Bereich des Bildschirms ohne Menüleiste und Dock (Cocoa-Koordinaten).
#[cfg(target_os = "macos")]
#[allow(unused_unsafe)]
pub fn work_area(parent: &Parent) -> Option<Area> {
    let window = ns_window(parent)?;
    // SAFETY: Aufruf auf dem Hauptthread.
    let f = unsafe { window.screen()?.visibleFrame() };
    Some(Area { x: f.origin.x, y: f.origin.y, w: f.size.width, h: f.size.height })
}

#[cfg(target_os = "macos")]
#[allow(unused_unsafe)]
pub fn place(parent: &Parent, a: Area) {
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    let Some(window) = ns_window(parent) else { return };
    let rect = NSRect::new(NSPoint::new(a.x, a.y), NSSize::new(a.w, a.h));
    // SAFETY: Aufruf auf dem Hauptthread.
    unsafe { window.setFrame_display(rect, true) };
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn work_area(_parent: &Parent) -> Option<Area> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn place(_parent: &Parent, _a: Area) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arg_round_trip() {
        let a = Area { x: -1920.0, y: 0.0, w: 960.0, h: 515.0 };
        assert_eq!(parse(a.arg().strip_prefix("--tile=").unwrap()), Some(a));
        assert_eq!(parse("1,2,3"), None);
        assert_eq!(parse("1,2,0,4"), None);
    }

    #[test]
    fn quarters_fill_area() {
        let q = quarters(Area { x: 0.0, y: 0.0, w: 1921.0, h: 1031.0 });
        assert_eq!(q[0].w + q[1].w, 1921.0);
        assert_eq!(q[0].h + q[2].h, 1031.0);
        assert_eq!(q[1].x, q[0].w);
    }
}
