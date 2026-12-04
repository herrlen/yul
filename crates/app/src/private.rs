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
