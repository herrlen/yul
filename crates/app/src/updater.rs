//! Auto-Update (Logik in `yul-update`): Yul prüft im Hintergrund, lädt geänderte Dateien
//! und spielt sie beim nächsten Start ein – oder sofort über „Update“ in der Leiste.
//!
//! Mac: eigenes Manifest (`manifest-macos.json`) mit den Dateien von `Yul.app/Contents`;
//! geladen wird in den Cache-Ordner, eingespielt beim Start in das Paket. Das geht nur,
//! wenn Yul.app in einem beschreibbaren Ordner liegt (z. B. „Programme“).
//!
//! Umgebungsvariablen (zum Testen): `YUL_NO_UPDATE` schaltet ab, `YUL_UPDATE_URL` und
//! `YUL_UPDATE_KEY` setzen Manifest-Adresse und öffentlichen Schlüssel,
//! `YUL_UPDATE_DELAY` die Wartezeit nach dem Start (Sekunden).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yul_update as up;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Erst prüfen, wenn der Start vorbei ist.
const FIRST_CHECK: Duration = Duration::from_secs(30);
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone, Debug)]
pub enum Status {
    Off(&'static str),
    Waiting,
    Checking,
    Current { latest: String },
    Downloading { version: String, done: u64, total: u64 },
    Ready { version: String },
    Failed(String),
}

impl Status {
    pub fn text(&self) -> String {
        match self {
            Status::Off(why) => format!("aus ({why})"),
            Status::Waiting => "wartet auf erste Prüfung".to_owned(),
            Status::Checking => "prüft …".to_owned(),
            Status::Current { latest } => format!("aktuell (neuestes Release {latest})"),
            Status::Downloading { version, done, total } => {
                format!("lädt {version}: {} von {} MB", done / 1_000_000, total / 1_000_000)
            }
            Status::Ready { version } => format!("{version} bereit – wird beim nächsten Start eingespielt"),
            Status::Failed(e) => format!("Fehler: {e}"),
        }
    }
}

struct State {
    status: Status,
    checked: Option<Instant>,
}

pub struct Updater {
    state: Arc<Mutex<State>>,
}

/// Wo Yul liegt und wohin Updates vorab geladen werden.
#[derive(Clone)]
struct Place {
    /// Wurzel der Pfade im Manifest: Windows der Ordner mit `yul.exe`, Mac `Yul.app/Contents`.
    dir: PathBuf,
    /// Bereitstellungsordner für geladene, noch nicht eingespielte Dateien.
    staging: PathBuf,
    manifest_url: &'static str,
}

/// `Err` = Auto-Update hier nicht möglich (Grund für die Anzeige).
fn place() -> Result<Place, &'static str> {
    let exe = std::env::current_exe().map_err(|_| "Programmordner unbekannt")?;
    let exe_dir = exe.parent().ok_or("Programmordner unbekannt")?.to_path_buf();
    #[cfg(windows)]
    {
        Ok(Place { staging: up::staging(&exe_dir), dir: exe_dir, manifest_url: up::MANIFEST_URL })
    }
    #[cfg(target_os = "macos")]
    {
        // …/Yul.app/Contents/MacOS/yul – nur ein richtig installiertes Paket aktualisieren.
        let contents = exe_dir.parent().ok_or("nicht als Yul.app gestartet")?.to_path_buf();
        let is_app = contents.file_name().is_some_and(|n| n == "Contents")
            && contents.parent().and_then(|a| a.extension()).is_some_and(|e| e == "app");
        if !is_app {
            return Err("nicht als Yul.app gestartet");
        }
        // Direkt aus dem DMG oder aus „Downloads“ gestartet: macOS führt Yul dann aus einer
        // schreibgeschützten Kopie aus (App Translocation).
        if contents.to_string_lossy().contains("/AppTranslocation/") || !writable(&contents) {
            return Err("Yul.app erst in „Programme“ ziehen");
        }
        // Außerhalb des Pakets, damit seine Signatur bis zum Einspielen stimmt.
        let staging = directories::ProjectDirs::from("", "", "Yul")
            .ok_or("Cache-Ordner unbekannt")?
            .cache_dir()
            .join(up::STAGING_DIR);
        Ok(Place { dir: contents, staging, manifest_url: up::MANIFEST_URL_MAC })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = exe_dir;
        Err("nur unter Windows und macOS")
    }
}

/// Darf Yul in diesen Ordner schreiben? (Probedatei anlegen und gleich wieder löschen.)
#[cfg(target_os = "macos")]
fn writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(".yul-write-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

impl Updater {
    pub fn start(repaint: egui::Context) -> Self {
        let place = place();
        let first = match (std::env::var_os("YUL_NO_UPDATE"), &place) {
            (Some(_), _) => Status::Off("YUL_NO_UPDATE"),
            (_, Err(why)) => Status::Off(why),
            (None, Ok(p)) => match up::pending_in(&p.staging) {
                Some(r) => Status::Ready { version: r.version },
                None => Status::Waiting,
            },
        };
        let run = matches!(first, Status::Waiting);
        let state = Arc::new(Mutex::new(State { status: first, checked: None }));
        if run && let Ok(p) = place {
            let shared = Arc::clone(&state);
            let spawned = std::thread::Builder::new()
                .name("yul-update".into())
                .spawn(move || worker(&p, &shared, &repaint));
            if let Err(e) = spawned {
                log::warn!("Update-Prüfung: {e}");
            }
        }
        Self { state }
    }

    pub fn status(&self) -> Status {
        self.state.lock().map_or(Status::Failed("Zustand gesperrt".into()), |s| s.status.clone())
    }

    pub fn checked(&self) -> Option<Instant> {
        self.state.lock().ok().and_then(|s| s.checked)
    }

    pub fn ready(&self) -> Option<String> {
        match self.status() {
            Status::Ready { version } => Some(version),
            _ => None,
        }
    }
}

fn worker(place: &Place, state: &Mutex<State>, repaint: &egui::Context) {
    let set = |s: Status| {
        if let Ok(mut st) = state.lock() {
            st.status = s;
        }
        repaint.request_repaint();
    };
    let delay = std::env::var("YUL_UPDATE_DELAY")
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(FIRST_CHECK, Duration::from_secs);
    std::thread::sleep(delay);
    let url = std::env::var("YUL_UPDATE_URL").unwrap_or_else(|_| place.manifest_url.to_owned());
    let key = std::env::var("YUL_UPDATE_KEY").unwrap_or_else(|_| up::PUBLIC_KEY.to_owned());
    let agent = up::agent();
    loop {
        set(Status::Checking);
        let result = check_once(place, &url, &key, &agent, &set);
        if let Ok(mut st) = state.lock() {
            st.checked = Some(Instant::now());
        }
        match result {
            Ok(s @ Status::Ready { .. }) => {
                log::info!("Update: {}", s.text());
                set(s);
                return; // eingespielt wird beim nächsten Start
            }
            Ok(s) => {
                log::info!("Update: {}", s.text());
                set(s);
            }
            Err(e) => {
                log::warn!("Update: {e:#}");
                set(Status::Failed(format!("{e:#}")));
            }
        }
        std::thread::sleep(INTERVAL);
    }
}

fn check_once(
    place: &Place,
    url: &str,
    key: &str,
    agent: &ureq::Agent,
    set: &dyn Fn(Status),
) -> anyhow::Result<Status> {
    let m = up::fetch_manifest(agent, url, key)?;
    if !up::is_newer(&m.version, VERSION) {
        return Ok(Status::Current { latest: m.version });
    }
    let mut last_pct = u64::MAX;
    let n = up::stage_in(&m, &place.dir, &place.staging, agent, &mut |done, total| {
        let pct = done * 100 / total.max(1);
        if pct != last_pct {
            last_pct = pct;
            set(Status::Downloading { version: m.version.clone(), done, total });
        }
    })?;
    if n == 0 {
        // Alle Dateien sind schon so wie im Release – nichts einzuspielen.
        return Ok(Status::Current { latest: m.version });
    }
    log::info!("Update {}: {n} Dateien geladen", m.version);
    Ok(Status::Ready { version: m.version })
}

/// Beim Start, vor allem anderen: bereitliegendes Update einspielen. `true` = eingespielt
/// und die neue Version gestartet; dieser Prozess soll sich sofort beenden.
pub fn apply_pending() -> bool {
    wait_for_parent();
    if std::env::var_os("YUL_NO_UPDATE").is_some() {
        return false;
    }
    let (Ok(p), Ok(exe)) = (place(), std::env::current_exe()) else { return false };
    up::cleanup(&p.dir);
    match up::apply_in(&p.dir, &p.staging) {
        Ok(Some(v)) => {
            log::info!("Update {v} eingespielt – starte neu");
            // Unix: die alten Dateien gleich löschen (die laufende exe bleibt bis zum Ende
            // nutzbar), damit das Paket beim Neustart genau dem Release entspricht.
            if cfg!(unix) {
                up::cleanup(&p.dir);
            }
            spawn(&exe, false)
        }
        Ok(None) => false,
        Err(e) => {
            log::error!("{e:#}");
            false
        }
    }
}

/// Yul neu starten (nach „Update“-Klick, beim Beenden aufgerufen). Der neue Prozess wartet,
/// bis dieser weg ist, und spielt dann das Update ein.
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        spawn(&exe, true);
    }
}

fn spawn(exe: &std::path::Path, wait: bool) -> bool {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    if wait {
        cmd.env("YUL_WAIT_PID", std::process::id().to_string());
    }
    match cmd.spawn() {
        Ok(_) => true,
        Err(e) => {
            log::error!("Neustart: {e}");
            false
        }
    }
}

/// Nach einem Neustart: warten, bis die alte Instanz beendet ist (Profil, WebView2-Daten).
fn wait_for_parent() {
    let Some(pid) = std::env::var("YUL_WAIT_PID").ok().and_then(|s| s.parse::<u32>().ok()) else { return };
    // SAFETY: Umgebungsvariable nur für diesen Prozess entfernen, bevor Threads laufen.
    unsafe { std::env::remove_var("YUL_WAIT_PID") };
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: Handle wird nur zum Warten benutzt und danach geschlossen.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(h, 15_000);
                let _ = CloseHandle(h);
            }
        }
    }
    // Mac: kein Warte-Handle – nachsehen, bis der Prozess weg ist (höchstens 15 s).
    #[cfg(not(windows))]
    {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while crate::private::pid_alive(pid) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
