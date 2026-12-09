//! Inkognito-Modus: Website-Daten (WebView2-Profile, Servo, Snapshots) liegen in einem
//! Ordner `privat-<pid>` im Datenordner, der beim Beenden gelöscht wird. Die Datenbank für
//! Verlauf, Stapel und Cookies liegt dann nur im Arbeitsspeicher (siehe `app.rs`).
//!
//! Stürzt Yul ab, bleibt der Ordner liegen; der nächste Start räumt ihn weg, sobald der
//! Prozess, dem er gehört, nicht mehr läuft (mehrere Yul-Fenster gleichzeitig sind möglich).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PREFIX: &str = "privat-";

/// Ordner für die Website-Daten dieser Sitzung.
pub fn session_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(format!("{PREFIX}{}", std::process::id()))
}

/// Löscht Inkognito-Ordner von Sitzungen, deren Prozess nicht mehr läuft.
pub fn remove_stale(data_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.strip_prefix(PREFIX)).and_then(|p| p.parse::<u32>().ok()) else {
            continue;
        };
        if pid == std::process::id() || pid_alive(pid) {
            continue;
        }
        match std::fs::remove_dir_all(e.path()) {
            Ok(()) => log::info!("Inkognito-Reste von Sitzung {pid} gelöscht"),
            Err(err) => log::warn!("Inkognito-Reste {} löschen: {err}", e.path().display()),
        }
    }
}

/// Löscht den Ordner. WebView2 gibt seine Dateien erst kurz nach dem Schließen der letzten
/// Ansicht frei, deshalb wird bis zu `wait` lang wiederholt.
pub fn remove(dir: &Path, wait: Duration) -> bool {
    let start = Instant::now();
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(e) if start.elapsed() >= wait => {
                log::warn!("Inkognito-Ordner {} löschen: {e} – wird beim nächsten Start gelöscht", dir.display());
                return false;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Mac: WKWebView kennt keinen Datenordner. Inkognito braucht deshalb einen eigenen
/// WebKit-Datenspeicher, sonst landen Cookies und Logins im normalen Profil.
#[cfg(target_os = "macos")]
pub mod mac {
    use std::sync::OnceLock;
    use wry::{WebView, WebViewExtDarwin};

    /// Kennung eigener Speicher: `YULP` + PID (LE) + 8 Bytes Zeit (gegen PID-Wiederverwendung).
    const MAGIC: &[u8; 4] = b"YULP";

    #[derive(Clone, Copy, Debug)]
    pub enum Store {
        /// Normaler Speicher (kein Inkognito).
        Default,
        /// Ab macOS 14: eigener Speicher dieser Sitzung, den alle Ansichten teilen.
        Session([u8; 16]),
        /// Bis macOS 13: flüchtiger Speicher je Ansicht – nichts bleibt, Logins gelten aber
        /// nur in der Ansicht, in der man sich angemeldet hat.
        Ephemeral,
    }

    static STORE: OnceLock<Store> = OnceLock::new();

    /// Einmal beim Start: Speicher für diese Sitzung festlegen. Reste alter Sitzungen löscht
    /// erst [`after_first_view`].
    pub fn init(private: bool) {
        let custom = macos_major() >= 14;
        let store = match (private, custom) {
            (false, _) => Store::Default,
            (true, true) => Store::Session(session_id()),
            (true, false) => Store::Ephemeral,
        };
        let _ = STORE.set(store);
        log::info!("Mac-Website-Daten: {store:?}");
    }

    /// Nach der ersten Webansicht: Reste alter Inkognito-Sitzungen löschen. Nicht früher –
    /// `fetchAllDataStoreIdentifiers` stürzte unter macOS 14.3 (WebKit 19617) beim Start ab,
    /// solange noch keine Webansicht existierte: WebKit war nicht initialisiert und schickte
    /// die Antwort an einen Haupt-Loop, den es noch nicht gab (Nullzeiger in
    /// `WTF::RunLoop::dispatch`).
    pub fn after_first_view() {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if macos_major() >= 14 && !DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            remove_stale();
        }
    }

    pub fn store() -> Store {
        STORE.get().copied().unwrap_or(Store::Default)
    }

    fn session_id() -> [u8; 16] {
        let mut id = [0u8; 16];
        id[..4].copy_from_slice(MAGIC);
        id[4..8].copy_from_slice(&std::process::id().to_le_bytes());
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        id[8..].copy_from_slice(&nanos.to_le_bytes());
        id
    }

    /// Speicher dieser Sitzung löschen. Alle Ansichten müssen vorher geschlossen sein.
    /// Läuft asynchron – endet Yul vorher, räumt der nächste Start auf.
    pub fn remove_session() {
        if let Store::Session(id) = store() {
            WebView::remove_data_store(&id, |r| match r {
                Ok(()) => log::info!("Inkognito: WebKit-Speicher dieser Sitzung gelöscht"),
                Err(e) => log::warn!("Inkognito: WebKit-Speicher löschen: {e} – beim nächsten Start"),
            });
        }
    }

    /// Yul-Speicher von Sitzungen löschen, deren Prozess nicht mehr läuft.
    fn remove_stale() {
        let own = std::process::id();
        let res = WebView::fetch_data_store_identifiers(move |ids| {
            for id in ids {
                if &id[..4] != MAGIC {
                    continue;
                }
                let pid = u32::from_le_bytes([id[4], id[5], id[6], id[7]]);
                if pid == own || super::pid_alive(pid) {
                    continue;
                }
                WebView::remove_data_store(&id, move |r| match r {
                    Ok(()) => log::info!("Inkognito-Reste (WebKit) von Sitzung {pid} gelöscht"),
                    Err(e) => log::warn!("Inkognito-Reste (WebKit) von Sitzung {pid}: {e}"),
                });
            }
        });
        if let Err(e) = res {
            log::warn!("WebKit-Speicher auflisten: {e}");
        }
    }

    fn macos_major() -> isize {
        objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: Handle wird nur abgefragt und danach geschlossen.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(h);
        alive
    }
}

#[cfg(not(windows))]
pub fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_dead_sessions() {
        let root = std::env::temp_dir().join(format!("yul-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mine = session_dir(&root);
        // So eine große PID vergibt kein System.
        let dead = root.join(format!("{PREFIX}4000000000"));
        let other = root.join("webview");
        for d in [&mine, &dead, &other] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
        }
        remove_stale(&root);
        assert!(mine.exists(), "eigener Ordner bleibt");
        assert!(!dead.exists(), "Rest einer beendeten Sitzung wird gelöscht");
        assert!(other.exists(), "normale Profilordner bleiben unberührt");
        assert!(remove(&mine, Duration::ZERO));
        assert!(!mine.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
