//! Engine A: Servo in einem eigenen Prozess (`yul-servo.exe`, Quellcode in `servo-host/`).
//!
//! Yul startet den Prozess beim ersten Bedarf und spricht mit ihm über stdin/stdout
//! (eine JSON-Nachricht pro Zeile). Jede Ansicht ist dort ein Kindfenster des Yul-Fensters.
//! Ein Lese-Thread übersetzt die Antworten in [`EngineEvent`]s. Endet der Prozess (Absturz),
//! meldet er [`EngineEvent::Crashed`] für Ansicht 0 – der Router schaltet dann auf Engine B.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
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
    let p = std::env::current_exe().ok()?.parent()?.join("servo").join("yul-servo.exe");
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

pub struct ServoHost {
    child: RefCell<Child>,
    stdin: RefCell<ChildStdin>,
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
    /// Startet den Prozess. `parent` ist das Fenster-Handle (HWND) des Yul-Fensters.
    pub fn spawn(
        exe: &Path,
        parent: isize,
        profile: &Path,
        events: Events,
        repaint: egui::Context,
        scripts: &[&str],
    ) -> Result<Rc<Self>> {
        let mut cmd = Command::new(exe);
        cmd.arg("--parent")
            .arg(parent.to_string())
            .arg("--profile")
            .arg(profile)
            .current_dir(exe.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Nur zur Fehlersuche: Servo mit vollen Benutzerrechten.
        if std::env::var_os("YUL_SERVO_NO_SANDBOX").is_some() {
            cmd.arg("--no-sandbox");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().with_context(|| format!("{} starten", exe.display()))?;
        // Sofort nach dem Start, bevor Servo eine Seite lädt.
        #[cfg(windows)]
        let sandbox = match crate::job::Job::sandbox().and_then(|j| j.assign(&child).map(|()| j)) {
            Ok(j) => Some(j),
            Err(e) => {
                log::warn!("Servo-Job-Objekt: {e:#}");
                None
            }
        };
        let stdin = child.stdin.take().context("stdin")?;
        let stdout = child.stdout.take().context("stdout")?;
        let alive = Arc::new(AtomicBool::new(true));
        let jobs: Jobs = Arc::default();

        let (a, j) = (alive.clone(), jobs.clone());
        std::thread::Builder::new()
            .name("yul-servo-out".into())
            .spawn(move || read_events(BufReader::new(stdout), &events, &repaint, &j, &a))
            .context("Lese-Thread")?;

        let host = Rc::new(Self {
            child: RefCell::new(child),
            stdin: RefCell::new(stdin),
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

    fn send(&self, v: &Value) {
        self.send_raw(&v.to_string());
    }

    fn send_raw(&self, line: &str) {
        let mut stdin = self.stdin.borrow_mut();
        if writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_err() {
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
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
    }
}

/// Eine Yul-Ansicht in Servo.
pub struct ServoView {
    id: ViewId,
    host: Rc<ServoHost>,
    repaint: egui::Context,
}

impl ServoView {
    pub fn new(id: ViewId, host: Rc<ServoHost>, url: Option<&str>, visible: bool, repaint: egui::Context) -> Self {
        host.send(&json!({"t": "create", "id": id, "url": url, "visible": visible}));
        Self { id, host, repaint }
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
        self.cmd("visible", json!({"v": v}));
    }

    pub fn focus(&self) {
        self.cmd("focus", json!({}));
    }

    pub fn clear_browsing_data(&self) {
        self.host.send(&json!({"t": "clear_data"}));
    }

    /// Lage in logischen Pixeln – Servo bekommt physische.
    pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
        let s = self.repaint.pixels_per_point();
        self.cmd("bounds", json!({
            "x": (x * s).round(), "y": (y * s).round(),
            "w": (w.max(1.0) * s).round(), "h": (h.max(1.0) * s).round(),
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

fn read_events(out: impl BufRead, events: &Events, repaint: &egui::Context, jobs: &Jobs, alive: &AtomicBool) {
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
            "crashed" => send(id, EngineEvent::Crashed(text("reason"))),
            "use_prerender" => send(id, EngineEvent::UsePrerender(text("url"))),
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
            "popup_blocked" => log::info!("Pop-up ohne Klick blockiert (Servo) [{id}]"),
            // Tastenkürzel, vom Servo-Prozess im Fenster erkannt (nicht aus der Seite).
            "shortcut" => {
                if let Some(action) = crate::keys::Action::from_ipc(&text("action")) {
                    send(id, EngineEvent::Shortcut(action));
                }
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
