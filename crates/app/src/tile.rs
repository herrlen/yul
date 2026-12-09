//! „4 Fenster“: Das jetzige Fenster und drei neue teilen sich den Bildschirm in vier gleiche
//! Viertel (ohne Taskleiste bzw. Dock und Menüleiste).
//!
//! Koordinaten sind die des Systems: unter Windows physische Pixel mit Ursprung oben links,
//! auf dem Mac Punkte mit Ursprung unten links (Cocoa). Ein neues Fenster bekommt sein Viertel
//! als `--tile=x,y,w,h` und rückt im ersten Frame dorthin.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::engine::Parent;

/// Lage eines Fensters vor dem Aufteilen – dorthin geht es bei „zurück zu einem Fenster“.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Saved {
    pub area: Area,
    pub maximized: bool,
}

impl Saved {
    fn encode(&self) -> String {
        let a = self.area;
        format!("{},{},{},{},{}", a.x.round(), a.y.round(), a.w.round(), a.h.round(), u8::from(self.maximized))
    }

    fn decode(s: &str) -> Option<Self> {
        let (rect, max) = s.trim().rsplit_once(',')?;
        Some(Self { area: parse(rect)?, maximized: max == "1" })
    }
}

/// Die vier Fenster einer Aufteilung (je ein Prozess) bilden eine Gruppe: ein Ordner
/// `tiles/<id>` im Profil mit der alten Lage des Ausgangsfensters (`restore`). Wer
/// „zurück zu einem Fenster“ wählt, schreibt seine Prozess-ID nach `keep`; die anderen
/// sehen das (Prüfung alle 300 ms in einem eigenen Thread, egui zeichnet im Ruhezustand
/// nicht) und schließen sich.
pub struct Group {
    dir: PathBuf,
    id: String,
    closing: Arc<AtomicBool>,
}

impl Group {
    /// Neue Gruppe für das Ausgangsfenster.
    pub fn create(data_dir: &Path, saved: Option<Saved>, ctx: &egui::Context) -> std::io::Result<Self> {
        let root = data_dir.join("tiles");
        remove_stale(&root);
        let id = std::process::id().to_string();
        let dir = root.join(&id);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        if let Some(s) = saved {
            std::fs::write(dir.join("restore"), s.encode())?;
        }
        Ok(Self::watch(dir, id, ctx))
    }

    /// Neues Fenster tritt der Gruppe `id` bei (`--tile-group=<id>`).
    pub fn join(data_dir: &Path, id: &str, ctx: &egui::Context) -> Option<Self> {
        let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_digit());
        let dir = data_dir.join("tiles").join(id);
        (valid && dir.is_dir()).then(|| Self::watch(dir, id.to_owned(), ctx))
    }

    fn watch(dir: PathBuf, id: String, ctx: &egui::Context) -> Self {
        let closing = Arc::new(AtomicBool::new(false));
        let (flag, keep, ctx) = (closing.clone(), dir.join("keep"), ctx.clone());
        let me = std::process::id().to_string();
        let spawned = std::thread::Builder::new().name("yul-tile".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(300));
                if let Ok(who) = std::fs::read_to_string(&keep) {
                    if who.trim() != me {
                        flag.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                    return;
                }
                // Gruppe aufgelöst (Ordner weg) oder dieses Fenster hat sie verlassen.
                if !keep.parent().is_some_and(Path::is_dir) {
                    return;
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("4 Fenster: Überwachung nicht gestartet ({e})");
        }
        Self { dir, id, closing }
    }

    /// Argument für die neuen Fenster.
    pub fn arg(&self) -> String {
        format!("--tile-group={}", self.id)
    }

    /// Ein anderes Fenster der Gruppe hat „zurück zu einem Fenster“ gewählt.
    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Dieses Fenster bleibt, die anderen schließen sich. Liefert die alte Lage des
    /// Ausgangsfensters. Der Ordner verschwindet kurz danach (die anderen müssen `keep`
    /// noch lesen können).
    pub fn dissolve(self) -> Option<Saved> {
        let saved = std::fs::read_to_string(self.dir.join("restore")).ok().and_then(|s| Saved::decode(&s));
        if let Err(e) = std::fs::write(self.dir.join("keep"), std::process::id().to_string()) {
            log::warn!("4 Fenster: Gruppe auflösen: {e}");
        }
        let dir = self.dir;
        let _ = std::thread::Builder::new().name("yul-tile-cleanup".into()).spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            let _ = std::fs::remove_dir_all(dir);
        });
        saved
    }
}

/// `--tile-group=<id>` aus der Befehlszeile.
pub fn group_arg() -> Option<String> {
    std::env::args().skip(1).find_map(|a| a.strip_prefix("--tile-group=").map(str::to_owned))
}

/// Gruppen-Ordner, die älter als ein Tag sind (abgestürzte Fenster), wegräumen.
fn remove_stale(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 3600));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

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

/// Jetzige Lage des Fensters (sichtbarer Rahmen) und ob es maximiert ist.
#[cfg(windows)]
pub fn current(parent: &Parent) -> Option<Saved> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::IsZoomed;

    let hwnd = HWND(parent.hwnd()? as *mut _);
    let mut r = RECT::default();
    // SAFETY: gültiges Fenster-Handle, lokaler Puffer passender Größe.
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size_of::<RECT>() as u32).ok()?;
        let area = Area { x: r.left.into(), y: r.top.into(), w: (r.right - r.left).into(), h: (r.bottom - r.top).into() };
        Some(Saved { area, maximized: IsZoomed(hwnd).as_bool() })
    }
}

/// Zurück an die gemerkte Lage (ggf. wieder maximiert).
#[cfg(windows)]
pub fn restore(parent: &Parent, s: Saved) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_MAXIMIZE, ShowWindow};

    place(parent, s.area);
    if s.maximized
        && let Some(h) = parent.hwnd()
    {
        // SAFETY: Das Hauptfenster lebt so lange wie die App.
        let _ = unsafe { ShowWindow(HWND(h as *mut _), SW_MAXIMIZE) };
    }
}

#[cfg(target_os = "macos")]
#[allow(unused_unsafe)]
pub fn current(parent: &Parent) -> Option<Saved> {
    let window = ns_window(parent)?;
    // SAFETY: Aufruf auf dem Hauptthread.
    let (f, zoomed) = unsafe { (window.frame(), window.isZoomed()) };
    Some(Saved { area: Area { x: f.origin.x, y: f.origin.y, w: f.size.width, h: f.size.height }, maximized: zoomed })
}

#[cfg(target_os = "macos")]
#[allow(unused_unsafe)]
pub fn restore(parent: &Parent, s: Saved) {
    place(parent, s.area);
    if s.maximized
        && let Some(window) = ns_window(parent)
    {
        // SAFETY: Aufruf auf dem Hauptthread.
        unsafe { window.zoom(None) };
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn current(_parent: &Parent) -> Option<Saved> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn restore(_parent: &Parent, _s: Saved) {}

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
    fn saved_round_trip() {
        let s = Saved { area: Area { x: 10.0, y: -20.0, w: 800.0, h: 600.0 }, maximized: true };
        assert_eq!(Saved::decode(&s.encode()), Some(s));
    }

    #[test]
    fn quarters_fill_area() {
        let q = quarters(Area { x: 0.0, y: 0.0, w: 1921.0, h: 1031.0 });
        assert_eq!(q[0].w + q[1].w, 1921.0);
        assert_eq!(q[0].h + q[2].h, 1031.0);
        assert_eq!(q[1].x, q[0].w);
    }
}
