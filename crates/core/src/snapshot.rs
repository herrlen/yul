//! Snapshots (Punkt 4): Keine Tabs. Wer eine Seite verlässt, parkt sie.
//!
//! Ein Snapshot besteht aus einer Zeile in SQLite (URL, Titel, Favicon, Scroll-Position,
//! Formularfelder, Engine) und zwei WebP-Bildern auf der Platte (Viewport + Vorschaubild).
//! Seiten mit Audio, offenen WebSockets oder ungespeicherten Eingaben bleiben live
//! (max. [`MAX_LIVE`]), alle anderen werden beim Verlassen entladen.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::category::Category;
use crate::store::Store;

/// Läuft beim Dokumentstart im Hauptframe: stellt `__yulState`/`__yulRestore` bereit.
pub const SNAPSHOT_JS: &str = include_str!("snapshot.js");

/// Ausdruck, der den Seitenzustand als JSON-String liefert.
pub const CAPTURE_JS: &str = "(window.__yulState ? window.__yulState() : \
     JSON.stringify({x: scrollX, y: scrollY, w: innerWidth, h: innerHeight, title: document.title}))";

/// Höchstens so viele Seiten bleiben gleichzeitig live im Hintergrund.
pub const MAX_LIVE: usize = 3;

/// Geparkte Seiten altern nach 7 Tagen in den Verlauf.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Breite des Vorschaubilds im Stapel (CSS-Pixel).
pub const THUMB_WIDTH: f64 = 360.0;

/// Ein Eintrag im Stapel.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// Formularfelder als JSON (vom Seitenskript erzeugt).
    pub forms: String,
    /// `'A'` (Servo) oder `'B'` (System-WebView).
    pub engine: char,
    pub created_ms: i64,
    /// Zuletzt verlassen bzw. aktualisiert.
    pub parked_ms: i64,
    pub category: Category,
    /// Wie oft die Seite geöffnet bzw. aus dem Stapel zurückgeholt wurde.
    pub visits: u32,
    /// Wie lange sie insgesamt sichtbar war, während Yul im Vordergrund lag (ms).
    pub active_ms: i64,
}

impl Snapshot {
    /// Skript, das Scroll-Position und Formularfelder in die neu geladene Seite schreibt.
    pub fn restore_script(&self) -> String {
        let forms: serde_json::Value = serde_json::from_str(&self.forms).unwrap_or(serde_json::Value::Null);
        let state = serde_json::json!({ "x": self.scroll_x, "y": self.scroll_y, "forms": forms });
        format!("window.__yulRestore && window.__yulRestore({state});")
    }

    pub fn host(&self) -> &str {
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        host.strip_prefix("www.").unwrap_or(host)
    }
}

/// Zustand, den das Seitenskript beim Parken meldet.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct PageState {
    pub x: f64,
    pub y: f64,
    /// Viewport in CSS-Pixeln.
    pub w: f64,
    pub h: f64,
    pub title: String,
    pub icon: String,
    pub forms: serde_json::Value,
    /// Offene WebSockets.
    pub ws: u32,
    /// Seite hat einen `beforeunload`-Handler.
    pub bu: bool,
    /// Nutzer hat in der Seite etwas eingegeben.
    pub edited: bool,
    /// Ein `<video>`/`<audio>` spielt mit Ton.
    pub media: bool,
    /// Im Hauptdokument spielen nur stumme Medien (z. B. Autoplay-Video im Seitenkopf).
    /// Servo meldet „spielt“ ohne Ton-Information – so lässt sich das aussortieren.
    #[serde(rename = "mq")]
    pub muted_only: bool,
    /// Sichtbarer Seitentext (gekürzt) – für die KI-Funktionen.
    #[serde(rename = "tx")]
    pub text: String,
    /// Hinweise auf die Art der Seite (`og:article ld:product video`), siehe [`crate::category`].
    #[serde(rename = "ki")]
    pub kind: String,
}

impl PageState {
    /// Parst das Ergebnis von [`CAPTURE_JS`]. Die Engine liefert den String JSON-kodiert,
    /// also doppelt verpackt.
    pub fn parse(raw: &str) -> Option<Self> {
        let inner: String = serde_json::from_str(raw).ok()?;
        let mut s: Self = serde_json::from_str(&inner).ok()?;
        if !s.forms.is_array() {
            s.forms = serde_json::Value::Array(Vec::new());
        }
        s.x = finite(s.x);
        s.y = finite(s.y);
        Some(s)
    }

    pub fn forms_json(&self) -> String {
        self.forms.to_string()
    }

    /// Muss die Seite live bleiben? `playing_audio` kommt von der Engine (erfasst auch iframes).
    pub fn live_reason(&self, playing_audio: bool) -> Option<LiveReason> {
        if playing_audio || self.media {
            Some(LiveReason::Media)
        } else if self.ws > 0 {
            Some(LiveReason::WebSocket)
        } else if self.bu && self.edited {
            // Viele Seiten hängen `beforeunload` nur für Statistik an. Ernst wird es erst,
            // wenn der Nutzer auch etwas eingegeben hat, das verloren gehen könnte.
            Some(LiveReason::Unsaved)
        } else {
            None
        }
    }
}

fn finite(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Warum eine Seite live geblieben ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveReason {
    Media,
    WebSocket,
    Unsaved,
}

impl LiveReason {
    pub fn label(self) -> &'static str {
        match self {
            LiveReason::Media => "Audio/Video",
            LiveReason::WebSocket => "Verbindung offen",
            LiveReason::Unsaved => "Eingaben",
        }
    }
}

/// Bilder der Snapshots: `<id>.webp` (Viewport) und `<id>-t.webp` (Vorschau).
pub struct SnapshotFiles {
    dir: PathBuf,
}

impl SnapshotFiles {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
        Ok(Self { dir })
    }

    pub fn full_path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("{id}.webp"))
    }

    pub fn thumb_path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("{id}-t.webp"))
    }

    pub fn write(&self, id: i64, full: &[u8], thumb: Option<&[u8]>) -> Result<()> {
        write_atomic(&self.full_path(id), full)?;
        match thumb {
            Some(t) => write_atomic(&self.thumb_path(id), t)?,
            None => {
                let _ = fs::remove_file(self.thumb_path(id));
            }
        }
        Ok(())
    }

    pub fn remove(&self, id: i64) {
        let _ = fs::remove_file(self.full_path(id));
        let _ = fs::remove_file(self.thumb_path(id));
    }

    /// Entfernt Bilder ohne zugehörige Zeile (z. B. nach einem Absturz).
    pub fn remove_orphans(&self, keep: &[i64]) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let id = name.trim_end_matches(".webp").trim_end_matches(".tmp").trim_end_matches("-t");
            if id.parse::<i64>().is_ok_and(|id| !keep.contains(&id)) {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Lässt Snapshots altern: älter als `max_age` → Zeile und Bilder weg (der Verlauf bleibt).
/// `keep` sind Snapshots, die gerade angezeigt werden oder live sind.
pub fn expire(store: &Store, files: &SnapshotFiles, max_age: Duration, keep: &[i64]) -> Result<usize> {
    let ids = store.expired_snapshots(max_age)?;
    let mut n = 0;
    for id in ids.into_iter().filter(|id| !keep.contains(id)) {
        store.delete_snapshot(id)?;
        files.remove(id);
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_page_state() {
        let inner = r#"{"x":0,"y":1200.5,"w":1280,"h":720,"title":"T","icon":"https://a.test/favicon.ico",
            "forms":[{"id":"q","v":"hamburg"}],"ws":0,"bu":true,"edited":false,"media":false}"#;
        let raw = serde_json::to_string(inner).unwrap();
        let s = PageState::parse(&raw).unwrap();
        assert_eq!(s.y, 1200.5);
        assert_eq!(s.forms_json(), r#"[{"id":"q","v":"hamburg"}]"#);
        assert_eq!(s.live_reason(false), None, "beforeunload ohne Eingabe bleibt geparkt");
        assert_eq!(s.live_reason(true), Some(LiveReason::Media));
        assert!(PageState::parse("null").is_none());
        let odd = PageState::parse(&serde_json::to_string(r#"{"y":-5,"forms":"x"}"#).unwrap()).unwrap();
        assert_eq!((odd.y, odd.forms_json().as_str()), (0.0, "[]"));
    }

    #[test]
    fn live_reasons() {
        let s = PageState { ws: 1, ..Default::default() };
        assert_eq!(s.live_reason(false), Some(LiveReason::WebSocket));
        let s = PageState { bu: true, edited: true, ..Default::default() };
        assert_eq!(s.live_reason(false), Some(LiveReason::Unsaved));
        let s = PageState { media: true, ..Default::default() };
        assert_eq!(s.live_reason(false), Some(LiveReason::Media));
    }

    #[test]
    fn restore_script_embeds_state_as_json() {
        let snap = Snapshot {
            id: 1,
            url: "https://www.a.test/x?y".into(),
            title: String::new(),
            favicon: String::new(),
            scroll_x: 0.0,
            scroll_y: 640.0,
            forms: r#"[{"id":"q","v":"</script>\"x"}]"#.into(),
            engine: 'B',
            created_ms: 0,
            parked_ms: 0,
            category: Category::Other,
            visits: 1,
            active_ms: 0,
        };
        let js = snap.restore_script();
        assert!(js.contains(r#""y":640.0"#), "{js}");
        assert!(js.contains(r#""v":"</script>\"x""#), "{js}");
        assert_eq!(snap.host(), "a.test");
        let broken = Snapshot { forms: "kaputt".into(), ..snap };
        assert!(broken.restore_script().contains(r#""forms":null"#));
    }

    #[test]
    fn files_and_expiry() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("yul-snap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = SnapshotFiles::new(&dir)?;
        let store = Store::open_in_memory()?;
        let a = store.create_snapshot("https://a.test/", 'B')?;
        let b = store.create_snapshot("https://b.test/", 'B')?;
        files.write(a, b"full", Some(b"thumb"))?;
        files.write(b, b"full", None)?;
        fs::write(dir.join("999.webp"), b"orphan")?;
        files.remove_orphans(&[a, b]);
        assert!(!dir.join("999.webp").exists());
        assert!(files.thumb_path(a).exists() && files.full_path(b).exists());

        store.set_snapshot_parked_ms(a, 0)?; // uralt
        assert_eq!(expire(&store, &files, MAX_AGE, &[])?, 1);
        assert!(store.snapshot(a)?.is_none());
        assert!(!files.full_path(a).exists());
        assert!(store.snapshot(b)?.is_some());
        // Angezeigte Snapshots altern nicht.
        store.set_snapshot_parked_ms(b, 0)?;
        assert_eq!(expire(&store, &files, MAX_AGE, &[b])?, 0);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
