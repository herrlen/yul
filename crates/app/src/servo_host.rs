//! Engine A: Servo in einem eigenen Prozess (`yul-servo.exe`, Quellcode in `servo-host/`).
//!
//! Yul startet den Prozess beim ersten Bedarf und spricht mit ihm über stdin/stdout
//! (eine JSON-Nachricht pro Zeile). Jede Ansicht ist dort ein Kindfenster des Yul-Fensters.
//! Ein Lese-Thread übersetzt die Antworten in [`EngineEvent`]s. Endet der Prozess (Absturz),
//! meldet er [`EngineEvent::Crashed`] für Ansicht 0 – der Router schaltet dann auf Engine B.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context as _, Result};
use base64::Engine as _;
use serde_json::{Value, json};

use yul_core::compiler::{Compiler, PageStats, SessionStats};
use yul_core::cookies::{Cookie, SameSite};
use yul_core::snapshot::{CAPTURE_JS, PageState, THUMB_WIDTH};

use crate::engine::{Capture, EngineEvent, Events, ViewId};

/// Ansicht 0 = der ganze Servo-Prozess (z. B. bei einem Absturz).
pub const HOST_VIEW: ViewId = 0;

/// Sucht `yul-servo.exe`: `YUL_SERVO` oder `servo\yul-servo.exe` neben Yul.
pub fn find_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("YUL_SERVO").map(PathBuf::from)
        && p.is_file()
    {
        return Some(p);
    }
    let p = std::env::current_exe().ok()?.parent()?.join("servo").join(if cfg!(windows) { "yul-servo.exe" } else { "yul-servo" });
    p.is_file().then_some(p)
}

/// Ein laufender Snapshot: wartet auf Seitenzustand und (optional) Screenshot.
struct Job {
    view: ViewId,
    cap: Capture,
    started: Instant,
    waiting: u8,
}

type Jobs = Arc<Mutex<HashMap<u64, Job>>>;

/// Der Servo-Prozess – normal gestartet oder (Windows) im AppContainer.
enum Proc {
    Std(Child),
    #[cfg(windows)]
    Contained(crate::appcontainer::Contained),
}

impl Proc {
    fn exited(&mut self) -> bool {
        match self {
            Proc::Std(c) => matches!(c.try_wait(), Ok(Some(_))),
            #[cfg(windows)]
            Proc::Contained(c) => c.exited(),
        }
    }

    fn kill(&mut self) {
        match self {
            Proc::Std(c) => {
                let _ = c.kill();
            }
            #[cfg(windows)]
            Proc::Contained(c) => c.kill(),
        }
    }
}

type Started = (Proc, Box<dyn Write + Send>, Box<dyn Read + Send>);
/// Befehlskanal zu Servo – auch der Lese-Thread schreibt (Antworten auf `pick_files`).
pub(crate) type Stdin = Arc<Mutex<Box<dyn Write + Send>>>;

pub struct ServoHost {
    child: RefCell<Proc>,
    stdin: Stdin,
    alive: Arc<AtomicBool>,
    jobs: Jobs,
    next_req: Cell<u64>,
    /// Zuletzt gesendete Compiler-Einstellungen (nur Änderungen gehen raus).
    compiler_sent: RefCell<String>,
    pool_sent: RefCell<String>,
    /// Job-Objekt: Servo endet mit Yul und darf keine weiteren Prozesse starten.
    #[cfg(windows)]
    _sandbox: Option<crate::job::Job>,
}

impl ServoHost {
    /// Startet den Prozess. `parent` ist das Fenster-Handle (HWND) des Yul-Fensters,
    /// `data_dir` Yuls Datenordner: darin liest Servo den Filter-Cache (`filters`) und legt
    /// übersetzte Shader ab (`servo-shaders`, auch im Inkognito-Modus – keine Surf-Daten).
    pub fn spawn(
        exe: &Path,
        parent: isize,
        profile: &Path,
        data_dir: &Path,
        events: Events,
        repaint: egui::Context,
        scripts: &[&str],
    ) -> Result<Rc<Self>> {
        let filters = &data_dir.join("filters");
        let shaders = &data_dir.join("servo-shaders");
        let mut args: Vec<OsString> = vec!["--profile".into(), profile.into(), "--shader-cache".into(), shaders.into()];
        // Mac: kein Elternfenster – die Ansichten hängt Yul selbst ein (`servo_mac`).
        if parent != 0 {
            args.extend(["--parent".into(), parent.to_string().into()]);
        }
        // Nur zur Fehlersuche: Servo mit vollen Benutzerrechten.
        let no_sandbox = std::env::var_os("YUL_SERVO_NO_SANDBOX").is_some();
        if no_sandbox {
            args.push("--no-sandbox".into());
        }
        #[cfg(windows)]
        let sandbox = match crate::job::Job::sandbox() {
            Ok(j) => Some(j),
            Err(e) => {
                log::warn!("Servo-Job-Objekt: {e:#}");
                None
            }
        };
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut started = None;
        // Standard: AppContainer. Klappt der Start nicht (oder ist er per
        // `YUL_SERVO_NO_APPCONTAINER` abgeschaltet), senkt Servo sich selbst auf niedrige Rechte.
        #[cfg(windows)]
        if !no_sandbox
            && std::env::var_os("YUL_SERVO_NO_APPCONTAINER").is_none()
            && let Some(job) = &sandbox
        {
            match spawn_contained(exe, &args, profile, filters, shaders, job) {
                Ok(s) => started = Some(s),
                Err(e) => log::warn!("Servo im AppContainer: {e:#} – starte ohne"),
            }
        }
        #[cfg(not(windows))]
        let _ = (filters, shaders);
        // Mit niedrigen Rechten kann Servo nichts öffnen, was noch die AppContainer-Freigabe
        // erbt (siehe `appcontainer::revoke`): Profil und Programmordner (libEGL.dll) → Absturz,
        // Filter-Cache → Seiten ungefiltert.
        #[cfg(windows)]
        if started.is_none() && !no_sandbox {
            let program = exe.parent().unwrap_or(Path::new("."));
            for dir in [program, filters, profile, shaders].into_iter().filter(|d| d.exists()) {
                if let Err(e) = crate::appcontainer::revoke(dir) {
                    log::warn!("AppContainer-Freigabe von {} entfernen: {e:#}", dir.display());
                }
            }
        }
        let (proc, stdin, stdout) = match started {
            Some(s) => s,
            None => spawn_std(
                exe,
                &args,
                profile,
                #[cfg(windows)]
                sandbox.as_ref(),
            )?,
        };
        let alive = Arc::new(AtomicBool::new(true));
        let jobs: Jobs = Arc::default();
        let stdin: Stdin = Arc::new(Mutex::new(stdin));
        // Im AppContainer übernimmt Yul, was Servo dort nicht darf.
        let broker = match &proc {
            #[cfg(windows)]
            Proc::Contained(c) => Some(Broker {
                parent,
                pid: c.pid(),
                uploads: profile.join(UPLOADS),
                stdin: stdin.clone(),
                picking: Arc::default(),
            }),
            _ => None,
        };

        let (a, j, s) = (alive.clone(), jobs.clone(), stdin.clone());
        std::thread::Builder::new()
            .name("yul-servo-out".into())
            .spawn(move || read_events(BufReader::new(stdout), &events, &repaint, &j, &a, broker, &s))
            .context("Lese-Thread")?;

        let host = Rc::new(Self {
            child: RefCell::new(proc),
            stdin,
            alive,
            jobs,
            next_req: Cell::new(1),
            compiler_sent: RefCell::default(),
            pool_sent: RefCell::default(),
            #[cfg(windows)]
            _sandbox: sandbox,
        });
        host.send(&json!({"t": "scripts", "list": scripts}));
        log::info!("Servo-Prozess gestartet: {}", exe.display());
        Ok(host)
    }

    /// Gleicht den Seiten-Compiler im Servo-Prozess mit Yuls Einstellungen ab: an/aus,
    /// Skript-Budget, „vollständig laden“-Domains und die Filter-Engine (der Prozess liest
    /// Yuls Engine-Cache aus `filters`, sobald eine neue gebaut ist). Billig genug für
    /// jeden Frame – gesendet wird nur bei Änderungen.
    pub fn sync_compiler(&self, c: &Compiler, filters: &Path) {
        let msg = json!({
            "t": "compiler",
            "enabled": c.enabled,
            "budget_kb": c.budget_bytes / 1024,
            "full_load": c.full_load_sites(),
            "filters": filters,
            "built_at": c.lists.as_ref().map_or(0, |l| l.built_at),
        })
        .to_string();
        if *self.compiler_sent.borrow() != msg {
            self.send_raw(&msg);
            *self.compiler_sent.borrow_mut() = msg;
        }
    }

    /// Meldet dem Servo-Prozess die vorgeladenen Seiten (Sprünge dorthin fängt er ab und
    /// meldet `use_prerender`). Billig genug für jeden Frame – gesendet wird nur bei Änderungen.
    pub fn sync_pool(&self, pool: &std::collections::HashMap<String, ViewId>) {
        let mut entries: Vec<_> = pool.iter().collect();
        entries.sort();
        let map: serde_json::Map<String, Value> = entries.into_iter().map(|(u, v)| (u.clone(), json!(v))).collect();
        let msg = json!({"t": "pool", "map": map}).to_string();
        if *self.pool_sent.borrow() != msg {
            self.send_raw(&msg);
            *self.pool_sent.borrow_mut() = msg;
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// Befehlskanal (Mac: die Ansichten schicken Eingaben direkt).
    #[cfg(target_os = "macos")]
    pub(crate) fn stdin(&self) -> Stdin {
        self.stdin.clone()
    }

    fn send(&self, v: &Value) {
        self.send_raw(&v.to_string());
    }

    fn send_raw(&self, line: &str) {
        if !write_line(&self.stdin, line) {
            self.alive.store(false, Ordering::Relaxed);
        }
    }

    fn req(&self) -> u64 {
        let r = self.next_req.get();
        self.next_req.set(r + 1);
        r
    }
}

impl Drop for ServoHost {
    fn drop(&mut self) {
        self.send(&json!({"t": "quit"}));
        let mut child = self.child.borrow_mut();
        // Kurz Zeit zum sauberen Beenden (Cookies auf die Platte), dann hart.
        for _ in 0..20 {
            if child.exited() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child.kill();
    }
}

pub(crate) fn write_line(stdin: &Stdin, line: &str) -> bool {
    let Ok(mut stdin) = stdin.lock() else { return false };
    writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_ok()
}

/// Normaler Start; der Prozess kommt sofort ins Job-Objekt, bevor Servo eine Seite lädt.
/// TEMP und Fehlerausgabe (Panics) liegen wie im AppContainer in `profil\tmp` – mit niedrigen
/// Rechten darf Servo ins normale TEMP nicht schreiben.
fn spawn_std(exe: &Path, args: &[OsString], profile: &Path, #[cfg(windows)] job: Option<&crate::job::Job>) -> Result<Started> {
    let tmp = profile.join("tmp");
    let stderr = std::fs::create_dir_all(&tmp)
        .and_then(|()| std::fs::File::create(tmp.join("servo-stderr.log")))
        .map_or_else(|_| Stdio::null(), Stdio::from);
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(exe.parent().unwrap_or(Path::new(".")))
        .env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env("RUST_BACKTRACE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().with_context(|| format!("{} starten", exe.display()))?;
    #[cfg(windows)]
    if let Some(job) = job
        && let Err(e) = job.assign(&child)
    {
        log::warn!("Servo-Job-Objekt: {e:#}");
    }
    let stdin = child.stdin.take().context("stdin")?;
    let stdout = child.stdout.take().context("stdout")?;
    Ok((Proc::Std(child), Box::new(stdin), Box::new(stdout)))
}

/// Start im AppContainer: Servo sieht nur seinen Programmordner, den Filter-Cache und das
/// eigene Profil.
#[cfg(windows)]
fn spawn_contained(
    exe: &Path,
    args: &[OsString],
    profile: &Path,
    filters: &Path,
    shaders: &Path,
    job: &crate::job::Job,
) -> Result<Started> {
    use crate::appcontainer::{Access, spawn};
    let tmp = profile.join("tmp");
    // Kopien hochgeladener Dateien vom letzten Mal weg.
    let _ = std::fs::remove_dir_all(profile.join(UPLOADS));
    std::fs::create_dir_all(&tmp).context("Servo-Profil anlegen")?;
    std::fs::create_dir_all(filters).context("Filter-Ordner anlegen")?;
    std::fs::create_dir_all(shaders).context("Shader-Ordner anlegen")?;
    let dir = exe.parent().unwrap_or(Path::new("."));
    let args: Vec<&std::ffi::OsStr> = args.iter().map(OsString::as_os_str).collect();
    let grants = [
        (dir, Access::ReadExecute),
        (filters, Access::ReadExecute),
        (profile, Access::Full),
        (shaders, Access::Full),
    ];
    let env = [("TEMP", tmp.as_os_str()), ("TMP", tmp.as_os_str()), ("RUST_BACKTRACE", "1".as_ref())];
    // Fehlerausgaben (Panics) für die Fehlersuche; wird bei jedem Start neu angelegt.
    let stderr = tmp.join("servo-stderr.log");
    let c = spawn(exe, &args, &grants, &env, Some(&stderr), job)?;
    let stdin = c.stdin.try_clone().context("stdin")?;
    let stdout = c.stdout.try_clone().context("stdout")?;
    Ok((Proc::Contained(c), Box::new(stdin), Box::new(stdout)))
}

/// Eine Yul-Ansicht in Servo.
pub struct ServoView {
    id: ViewId,
    host: Rc<ServoHost>,
    repaint: egui::Context,
    /// Mac: Yuls NSView, die Servos Ebene zeigt und Eingaben weiterreicht.
    #[cfg(target_os = "macos")]
    mac: Option<crate::servo_mac::MacView>,
}

impl ServoView {
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn new(
        id: ViewId,
        host: Rc<ServoHost>,
        parent: &crate::engine::Parent,
        url: Option<&str>,
        visible: bool,
        events: Events,
        repaint: egui::Context,
    ) -> Self {
        #[cfg(target_os = "macos")]
        {
            let mac = crate::servo_mac::MacView::new(parent, id, host.stdin(), events, repaint.clone());
            if mac.is_none() {
                log::error!("Servo-Ansicht {id}: keine NSView – bleibt unsichtbar");
            }
            let scale = mac.as_ref().map_or(2.0, |m| m.scale());
            if let Some(m) = &mac {
                m.set_visible(visible);
            }
            host.send(&json!({"t": "create", "id": id, "url": url, "visible": visible, "scale": scale}));
            Self { id, host, repaint, mac }
        }
        #[cfg(not(target_os = "macos"))]
        {
            host.send(&json!({"t": "create", "id": id, "url": url, "visible": visible}));
            Self { id, host, repaint }
        }
    }

    fn cmd(&self, t: &str, mut extra: Value) {
        extra["t"] = json!(t);
        extra["id"] = json!(self.id);
        self.host.send(&extra);
    }

    pub fn navigate(&self, url: &str) {
        self.cmd("navigate", json!({"url": url}));
    }

    pub fn eval(&self, js: &str) {
        self.cmd("eval", json!({"js": js}));
    }

    pub fn back(&self) {
        self.cmd("back", json!({}));
    }

    pub fn forward(&self) {
        self.cmd("forward", json!({}));
    }

    pub fn reload(&self) {
        self.cmd("reload", json!({}));
    }

    pub fn set_visible(&self, v: bool) {
        #[cfg(target_os = "macos")]
        if let Some(m) = &self.mac {
            m.set_visible(v);
        }
        self.cmd("visible", json!({"v": v}));
    }

    pub fn focus(&self) {
        #[cfg(target_os = "macos")]
        if let Some(m) = &self.mac {
            m.focus();
        }
        self.cmd("focus", json!({}));
    }

    pub fn clear_browsing_data(&self) {
        self.host.send(&json!({"t": "clear_data"}));
    }

    /// Lage in logischen Pixeln – Servo bekommt physische.
    pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
        let s = self.repaint.pixels_per_point();
        #[cfg(target_os = "macos")]
        if let Some(m) = &self.mac {
            m.set_bounds(x, y, w, h);
        }
        self.cmd("bounds", json!({
            "x": (x * s).round(), "y": (y * s).round(),
            "w": (w.max(1.0) * s).round(), "h": (h.max(1.0) * s).round(),
            "scale": s,
        }));
    }

    /// Cookies, die für `target` gelten (Ursprung und genaue URL). Antwort: [`EngineEvent::Cookies`].
    pub fn read_cookies(&self, target: &str) {
        let mut urls = vec![target.to_owned()];
        if let Ok(u) = url::Url::parse(target) {
            urls.insert(0, u.origin().ascii_serialization() + "/");
        }
        self.cmd("cookies", json!({"req": self.host.req(), "urls": urls}));
    }

    pub fn write_cookies(&self, cookies: &[Cookie], removed: &[Cookie]) -> usize {
        let list = |c: &[Cookie]| c.iter().map(cookie_json).collect::<Vec<_>>();
        self.cmd("set_cookies", json!({"req": self.host.req(), "cookies": list(cookies), "removed": list(removed)}));
        cookies.len()
    }

    /// Seitenzustand (+ Bilder); Ergebnis kommt als [`EngineEvent::Captured`].
    pub fn capture(&self, with_images: bool) {
        let k = self.host.req();
        let job = Job { view: self.id, cap: Capture::default(), started: Instant::now(), waiting: 1 + u8::from(with_images) };
        if let Ok(mut jobs) = self.host.jobs.lock() {
            jobs.insert(k, job);
        }
        self.cmd("eval", json!({"req": k * 2, "js": format!("[location.href, {CAPTURE_JS}]")}));
        if with_images {
            self.cmd("screenshot", json!({"req": k * 2 + 1, "thumb_w": THUMB_WIDTH as u32}));
        }
    }
}

impl Drop for ServoView {
    fn drop(&mut self) {
        self.cmd("close", json!({}));
    }
}

/// Kopien hochgeladener Dateien, relativ zum Servo-Profil.
#[cfg(windows)]
const UPLOADS: &str = "tmp/uploads";
/// Mehr kopiert Yul für einen Upload nicht (z. B. versehentlich ein riesiger Ordner).
const UPLOAD_LIMIT: u64 = 2 << 30;

/// Was Yul für einen Servo im AppContainer erledigt: seine Fenster in Yuls Fenster `parent`
/// hängen und Dateien zum Hochladen auswählen (Servo darf die Originale nicht lesen; Yul
/// kopiert sie nach `uploads`).
#[cfg_attr(not(windows), allow(dead_code))]
struct Broker {
    parent: isize,
    pid: u32,
    uploads: PathBuf,
    stdin: Stdin,
    /// Höchstens ein Dateidialog gleichzeitig (ein übernommener Servo könnte sonst fluten).
    picking: Arc<AtomicBool>,
}

impl Broker {
    /// Nur Fenster, die wirklich dem Servo-Prozess gehören – sonst könnte ein übernommener
    /// Servo fremde Fenster in Yul ziehen lassen.
    /// Danach bekommt Servo `reparented`: erst jetzt gelten Positionen relativ zu Yuls Fenster
    /// (vorher bezogen sie sich aufs Hilfsfenster und die Ansicht lag beim ersten Start falsch).
    #[cfg(windows)]
    fn reparent(&self, id: u64, hwnd: isize) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SetParent};
        let child = HWND(hwnd as *mut _);
        let mut pid = 0;
        // SAFETY: GetWindowThreadProcessId verträgt ungültige Handles (liefert 0).
        unsafe { GetWindowThreadProcessId(child, Some(&mut pid)) };
        if pid == 0 || pid != self.pid {
            log::warn!("Servo wollte ein fremdes Fenster umhängen – ignoriert");
            return;
        }
        // SAFETY: Fenster gehört dem Servo-Prozess, `parent` ist Yuls Hauptfenster.
        if let Err(e) = unsafe { SetParent(child, Some(HWND(self.parent as *mut _))) } {
            log::error!("Servo-Fenster umhängen: {e}");
            return;
        }
        write_line(&self.stdin, &json!({"t": "reparented", "id": id}).to_string());
    }

    #[cfg(not(windows))]
    fn reparent(&self, _id: u64, _hwnd: isize) {}

    /// Dateidialog in Yul; Servo bekommt Kopien (Antwort `files`, leer = abgebrochen).
    fn pick_files(&self, v: &Value) {
        let token = v["token"].as_u64().unwrap_or_default();
        let filters: Vec<String> =
            v["filters"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let (multi, dir) = (v["multi"].as_bool() == Some(true), v["dir"].as_bool() == Some(true));
        let cancel = || write_line(&self.stdin, &json!({"t": "files", "token": token, "paths": []}).to_string());
        if self.picking.swap(true, Ordering::AcqRel) {
            cancel();
            return;
        }
        let (parent, uploads, stdin, picking) =
            (self.parent, self.uploads.clone(), self.stdin.clone(), self.picking.clone());
        let spawned = std::thread::Builder::new().name("yul-upload".into()).spawn(move || {
            let picked = pick_dialog(parent, &filters, multi, dir);
            let paths = if picked.is_empty() {
                Vec::new()
            } else {
                copy_for_upload(&uploads, &picked).unwrap_or_else(|e| {
                    log::error!("Dateien für Servo kopieren: {e:#}");
                    Vec::new()
                })
            };
            picking.store(false, Ordering::Release);
            write_line(&stdin, &json!({"t": "files", "token": token, "paths": paths}).to_string());
        });
        if spawned.is_err() {
            self.picking.store(false, Ordering::Release);
            cancel();
        }
    }
}

#[cfg(windows)]
fn pick_dialog(parent: isize, filters: &[String], multi: bool, dir: bool) -> Vec<PathBuf> {
    use wry::raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle,
        WindowHandle,
    };
    struct Owner(isize);
    impl HasWindowHandle for Owner {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let hwnd = std::num::NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
            // SAFETY: Yuls Hauptfenster lebt so lange wie die App.
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd))) })
        }
    }
    impl HasDisplayHandle for Owner {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }
    let mut d = rfd::FileDialog::new().set_parent(&Owner(parent));
    if !filters.is_empty() {
        d = d.add_filter("Erlaubte Dateien", filters);
    }
    if dir {
        d.pick_folder().into_iter().collect()
    } else if multi {
        d.pick_files().unwrap_or_default()
    } else {
        d.pick_file().into_iter().collect()
    }
}

#[cfg(not(windows))]
fn pick_dialog(_parent: isize, _filters: &[String], _multi: bool, _dir: bool) -> Vec<PathBuf> {
    Vec::new()
}

/// Kopiert die gewählten Dateien/Ordner in einen neuen Unterordner von `uploads` und gibt die
/// Pfade der Kopien zurück (Dateinamen bleiben, die Seite sieht dieselben Namen).
/// Verknüpfungen (Symlinks) werden nicht verfolgt.
fn copy_for_upload(uploads: &Path, picked: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dest = uploads.join(stamp.to_string());
    std::fs::create_dir_all(&dest).with_context(|| format!("{} anlegen", dest.display()))?;
    let mut budget = UPLOAD_LIMIT;
    let mut out = Vec::new();
    for p in picked {
        let name = p.file_name().context("Pfad ohne Namen")?;
        let target = dest.join(name);
        copy_tree(p, &target, &mut budget)?;
        out.push(target);
    }
    Ok(out)
}

fn copy_tree(from: &Path, to: &Path, budget: &mut u64) -> Result<()> {
    let meta = std::fs::symlink_metadata(from).with_context(|| from.display().to_string())?;
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()), budget)?;
        }
    } else if meta.is_file() {
        *budget = budget.checked_sub(meta.len()).context("Auswahl größer als 2 GB")?;
        std::fs::copy(from, to).with_context(|| format!("{} kopieren", from.display()))?;
    }
    Ok(())
}

fn read_events(
    out: impl BufRead,
    events: &Events,
    repaint: &egui::Context,
    jobs: &Jobs,
    alive: &AtomicBool,
    broker: Option<Broker>,
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] stdin: &Stdin,
) {
    let send = |id: ViewId, ev: EngineEvent| {
        let _ = events.send((id, ev));
        repaint.request_repaint();
    };
    // Spielen gerade Medien (laut Servos Media-Session, auch aus iframes)? Je Ansicht.
    let mut media: HashMap<ViewId, bool> = HashMap::new();
    for line in out.lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let id = v["id"].as_u64().and_then(|i| ViewId::try_from(i).ok()).unwrap_or(HOST_VIEW);
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        match v["t"].as_str().unwrap_or_default() {
            "load_started" => send(id, EngineEvent::LoadStarted(text("url"))),
            "load_finished" => send(id, EngineEvent::LoadFinished(text("url"))),
            "title" => send(id, EngineEvent::Title(text("title"))),
            "open_url" => send(id, EngineEvent::OpenUrl(text("url"))),
            "ipc" => send(id, EngineEvent::Ipc(text("msg"))),
            "crashed" => {
                if let Some(bt) = v["backtrace"].as_str().filter(|b| !b.is_empty()) {
                    log::error!("Servo-Absturz [{id}] {}:\n{bt}", text("reason"));
                }
                send(id, EngineEvent::Crashed(text("reason")));
            }
            "use_prerender" => send(id, EngineEvent::UsePrerender(text("url"))),
            "no_back" => send(id, EngineEvent::NoBack),
            "filters_loaded" => log::info!("Servo: Filter geladen ({} Regeln, {} ms)", v["rules"], v["ms"]),
            "filter_stats" => {
                let page = serde_json::from_value::<PageStats>(v["page"].clone());
                let session = serde_json::from_value::<SessionStats>(v["session"].clone());
                if let (Ok(p), Ok(s)) = (page, session) {
                    send(id, EngineEvent::FilterStats(Box::new((p, s))));
                }
            }
            "cookies" => {
                let list = v["cookies"].as_array().into_iter().flatten().filter_map(cookie_from_json).collect();
                send(id, EngineEvent::Cookies(list));
            }
            "media" => {
                media.insert(id, v["playing"].as_bool().unwrap_or(false));
            }
            "closed" => {
                media.remove(&id);
            }
            "eval" | "screenshot" => {
                if let Some((view, mut cap)) = capture_step(jobs, &v) {
                    cap.playing_audio = playing_audio(media.get(&view).copied().unwrap_or(false), &cap);
                    send(view, EngineEvent::Captured(Box::new(cap)));
                }
            }
            "error" => log::error!("Servo [{id}]: {}", text("msg")),
            "reparent" => {
                if let (Some(b), Some(hwnd)) = (&broker, v["hwnd"].as_i64()) {
                    b.reparent(u64::from(id), hwnd as isize);
                }
            }
            "pick_files" => match &broker {
                Some(b) => b.pick_files(&v),
                None => log::warn!("Servo wollte die Dateiauswahl von Yul – ignoriert"),
            },
            // Mac: Ebene der neuen Ansicht, Mauszeiger, Dialoge/Menüs – zeigt Yul an.
            #[cfg(target_os = "macos")]
            "created" => {
                if let Some(ctx) = v["ctx"].as_u64().and_then(|c| u32::try_from(c).ok()) {
                    crate::servo_mac::attach(id, ctx);
                }
            }
            #[cfg(target_os = "macos")]
            "cursor" => crate::servo_mac::cursor(id, text("cursor")),
            #[cfg(target_os = "macos")]
            "control" => crate::servo_mac::control(stdin.clone(), v.clone()),
            "popup_blocked" => log::info!("Pop-up ohne Klick blockiert (Servo) [{id}]"),
            // Tastenkürzel, vom Servo-Prozess im Fenster erkannt (nicht aus der Seite).
            "shortcut" => {
                if let Some(action) = crate::keys::Action::from_ipc(&text("action")) {
                    send(id, EngineEvent::Shortcut(action));
                }
            }
            "sandbox" if v["ok"].as_bool() == Some(true) && text("mode") == "appcontainer" => {
                log::info!("Servo: läuft im AppContainer");
            }
            "sandbox" if v["ok"].as_bool() == Some(true) => log::info!("Servo: läuft mit niedrigen Rechten"),
            "sandbox" => log::warn!("Servo: läuft mit vollen Benutzerrechten – {}", text("msg")),
            _ => {}
        }
    }
    alive.store(false, Ordering::Relaxed);
    log::warn!("Servo-Prozess beendet");
    send(HOST_VIEW, EngineEvent::Crashed("Servo-Prozess beendet".into()));
}

/// Servo meldet nur „spielt“, nicht ob mit Ton. Sieht das Seitenskript im Hauptdokument
/// ausschließlich stumme Medien, stammt die Meldung sehr wahrscheinlich von denen.
fn playing_audio(session_playing: bool, cap: &Capture) -> bool {
    session_playing && !cap.state.as_ref().is_some_and(|s| s.muted_only)
}

/// Trägt eine Antwort in ihren Snapshot ein; gibt ihn zurück, wenn alles da ist.
fn capture_step(jobs: &Jobs, v: &Value) -> Option<(ViewId, Capture)> {
    let req = v["req"].as_u64()?;
    let mut jobs = jobs.lock().ok()?;
    let job = jobs.get_mut(&(req / 2))?;
    if req % 2 == 0 {
        if let Some(arr) = v["ok"].as_array() {
            job.cap.url = arr.first().and_then(Value::as_str).unwrap_or_default().to_owned();
            job.cap.state = arr.get(1).and_then(|s| PageState::parse(&s.to_string()));
        }
    } else {
        let b64 = |k: &str| v[k].as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
        job.cap.full = b64("full");
        job.cap.thumb = b64("thumb");
    }
    job.waiting = job.waiting.saturating_sub(1);
    if job.waiting > 0 {
        return None;
    }
    let mut job = jobs.remove(&(req / 2))?;
    job.cap.took = job.started.elapsed();
    Some((job.view, job.cap))
}

fn cookie_json(c: &Cookie) -> Value {
    let same_site = match c.same_site {
        SameSite::Lax => "lax",
        SameSite::Strict => "strict",
        SameSite::None => "none",
    };
    json!({
        "name": c.name, "value": c.value, "domain": c.domain, "path": c.path, "expires": c.expires,
        "secure": c.secure, "http_only": c.http_only, "same_site": same_site,
    })
}

fn cookie_from_json(v: &Value) -> Option<Cookie> {
    Some(Cookie {
        name: v["name"].as_str()?.to_owned(),
        value: v["value"].as_str().unwrap_or_default().to_owned(),
        domain: v["domain"].as_str()?.to_owned(),
        path: v["path"].as_str().unwrap_or("/").to_owned(),
        expires: v["expires"].as_f64(),
        secure: v["secure"].as_bool().unwrap_or(false),
        http_only: v["http_only"].as_bool().unwrap_or(false),
        same_site: match v["same_site"].as_str() {
            Some("lax") => SameSite::Lax,
            Some("strict") => SameSite::Strict,
            _ => SameSite::None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_copies_keep_names_and_respect_limit() {
        let base = std::env::temp_dir().join(format!("yul-upload-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        std::fs::create_dir_all(src.join("ordner/unter")).unwrap();
        std::fs::write(src.join("bild.png"), b"123").unwrap();
        std::fs::write(src.join("ordner/unter/a.txt"), b"abc").unwrap();
        let uploads = base.join("uploads");

        let out = copy_for_upload(&uploads, &[src.join("bild.png"), src.join("ordner")]).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|p| p.starts_with(&uploads)));
        assert_eq!(out[0].file_name().unwrap(), "bild.png");
        assert_eq!(std::fs::read(&out[0]).unwrap(), b"123");
        assert_eq!(std::fs::read(out[1].join("unter/a.txt")).unwrap(), b"abc");

        let mut budget = 2;
        assert!(copy_tree(&src.join("bild.png"), &base.join("x"), &mut budget).is_err(), "über dem Limit");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cookie_roundtrip() {
        let c = Cookie {
            name: "a".into(),
            value: "1".into(),
            domain: ".example.org".into(),
            path: "/".into(),
            expires: Some(2e9),
            secure: true,
            http_only: true,
            same_site: SameSite::Strict,
        };
        assert_eq!(cookie_from_json(&cookie_json(&c)), Some(c));
    }

    #[test]
    fn muted_main_frame_media_is_not_audio() {
        let state = |raw: &str| PageState::parse(&serde_json::to_string(raw).unwrap());
        let mut cap = Capture { state: state(r#"{"mq":true}"#), ..Capture::default() };
        assert!(!playing_audio(true, &cap), "nur stummes Video im Hauptdokument");
        cap.state = state(r#"{"mq":false}"#);
        assert!(playing_audio(true, &cap), "z. B. Ton aus einem iframe");
        assert!(!playing_audio(false, &cap));
    }

    #[test]
    fn capture_waits_for_both_parts() {
        let jobs: Jobs = Arc::default();
        let job = Job { view: 3, cap: Capture::default(), started: Instant::now(), waiting: 2 };
        jobs.lock().unwrap().insert(5, job);
        let state = r#"{"x":0,"y":10,"w":800,"h":600,"title":"t","forms":[]}"#;
        let eval = json!({"t": "eval", "req": 10, "ok": ["https://a.example/", state]});
        assert!(capture_step(&jobs, &eval).is_none());
        let shot = json!({"t": "screenshot", "req": 11, "full": "AAEC", "thumb": null});
        let (view, cap) = capture_step(&jobs, &shot).unwrap();
        assert_eq!(view, 3);
        assert_eq!(cap.url, "https://a.example/");
        assert_eq!(cap.full.as_deref(), Some(&[0u8, 1, 2][..]));
        assert!(jobs.lock().unwrap().is_empty());
    }
}
