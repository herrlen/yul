//! Filterlisten: Download, Kompilieren zur adblock-Engine, Cache auf der Platte.
//!
//! Die Listen werden zur Laufzeit geladen (nicht mitgeliefert) und 1× täglich aktualisiert.
//! Die kompilierte Engine wird serialisiert, damit der nächste Start ohne Parsen auskommt.
//! Download und Update-Thread nur mit Feature `update` (der Servo-Prozess liest nur den Cache).
#![cfg_attr(not(feature = "update"), allow(unused_imports, dead_code))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use adblock::lists::{FilterSet, ParseOptions};
use adblock::Engine;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub struct ListSource {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
}

pub const SOURCES: &[ListSource] = &[
    ListSource {
        id: "easylist",
        name: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
    },
    ListSource {
        id: "easyprivacy",
        name: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
    },
    ListSource {
        id: "cookies",
        name: "EasyList Cookie List",
        url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt",
    },
    ListSource {
        id: "easylistgermany",
        name: "EasyList Germany",
        url: "https://easylist.to/easylistgermany/easylistgermany.txt",
    },
];

/// Eigene Yul-Liste, fest eingebaut.
pub const YUL_LIST: &str = include_str!("yul.txt");

/// Ändert sich das Engine-Format (adblock-Version), wird der Cache neu gebaut.
const ENGINE_FORMAT: &str = "adblock-0.13";
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListInfo {
    pub name: String,
    pub rules: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListsInfo {
    /// Unix-Sekunden.
    pub built_at: u64,
    pub lists: Vec<ListInfo>,
    /// Prüfsumme der eingebauten Yul-Liste beim Kompilieren. Weicht sie ab (neue Yul-Version),
    /// wird der Cache beim Start neu gebaut statt erst beim nächsten Listen-Update.
    #[serde(default)]
    pub yul_list: u64,
    /// Dauer des Ladens (Cache) bzw. Kompilierens in ms – nicht persistiert.
    #[serde(skip)]
    pub load_ms: u64,
    #[serde(skip)]
    pub from_cache: bool,
}

impl ListsInfo {
    pub fn total_rules(&self) -> usize {
        self.lists.iter().map(|l| l.rules).sum()
    }
}

pub struct ListStore {
    dir: PathBuf,
}

impl ListStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
        Ok(Self { dir })
    }

    pub(crate) fn list_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.txt"))
    }
    fn engine_path(&self) -> PathBuf {
        self.dir.join(format!("engine-{ENGINE_FORMAT}.dat"))
    }
    fn meta_path(&self) -> PathBuf {
        self.dir.join(format!("engine-{ENGINE_FORMAT}.json"))
    }

    /// Fehlt eine Liste oder ist eine älter als `max_age`?
    pub fn needs_update(&self, max_age: Duration) -> bool {
        SOURCES.iter().any(|s| {
            fs::metadata(self.list_path(s.id))
                .and_then(|m| m.modified())
                .map(|t| t.elapsed().unwrap_or_default() > max_age)
                .unwrap_or(true)
        })
    }

    pub fn has_any_list(&self) -> bool {
        SOURCES.iter().any(|s| self.list_path(s.id).exists())
    }

    /// Lädt alle Listen. Fehlgeschlagene Downloads lassen die alte Datei unangetastet.
    /// Gibt die Zahl erfolgreicher Downloads zurück.
    #[cfg(feature = "update")]
    pub fn download_all(&self) -> (usize, Vec<String>) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent("Yul/0.1 (filter list update)")
            .build()
            .into();
        let mut ok = 0;
        let mut errors = Vec::new();
        for s in SOURCES {
            match self.download_one(&agent, s) {
                Ok(()) => ok += 1,
                Err(e) => {
                    log::warn!("Filterliste {}: {e:#}", s.name);
                    errors.push(format!("{}: {e:#}", s.name));
                }
            }
        }
        (ok, errors)
    }

    #[cfg(feature = "update")]
    fn download_one(&self, agent: &ureq::Agent, s: &ListSource) -> Result<()> {
        let text = agent
            .get(s.url)
            .call()?
            .body_mut()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_string()?;
        if !looks_like_filter_list(&text) {
            bail!("Antwort ist keine Filterliste");
        }
        let tmp = self.dir.join(format!("{}.txt.tmp", s.id));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.list_path(s.id))?;
        Ok(())
    }

    /// Kompiliert alle vorhandenen Listen (+ Yul-Liste) und legt den Cache an.
    pub fn build(&self) -> Result<(Engine, ListsInfo)> {
        let t = Instant::now();
        let mut set = FilterSet::new(false);
        let mut lists = Vec::new();
        for s in SOURCES {
            let Ok(text) = fs::read_to_string(self.list_path(s.id)) else { continue };
            lists.push(ListInfo { name: s.name.to_owned(), rules: count_rules(&text) });
            set.add_filter_list(text, ParseOptions::default());
        }
        lists.push(ListInfo { name: "Yul".to_owned(), rules: count_rules(YUL_LIST) });
        set.add_filter_list(YUL_LIST.to_owned(), ParseOptions::default());

        let engine = Engine::new_with_filter_set(set);
        let info = ListsInfo {
            built_at: unix_now(),
            lists,
            yul_list: yul_list_sum(),
            load_ms: t.elapsed().as_millis() as u64,
            from_cache: false,
        };
        if let Err(e) = self.write_cache(&engine, &info) {
            log::warn!("Engine-Cache schreiben: {e:#}");
        }
        Ok((engine, info))
    }

    fn write_cache(&self, engine: &Engine, info: &ListsInfo) -> Result<()> {
        let tmp = self.engine_path().with_extension("tmp");
        fs::write(&tmp, engine.serialize())?;
        fs::rename(&tmp, self.engine_path())?;
        fs::write(self.meta_path(), serde_json::to_vec(info)?)?;
        Ok(())
    }

    /// Lädt die zuletzt kompilierte Engine (schnell, kein Parsen).
    pub fn load_cached(&self) -> Option<(Engine, ListsInfo)> {
        let t = Instant::now();
        let bytes = fs::read(self.engine_path()).ok()?;
        let mut info: ListsInfo = serde_json::from_slice(&fs::read(self.meta_path()).ok()?).ok()?;
        let mut engine = Engine::default();
        if let Err(e) = engine.deserialize(&bytes) {
            log::warn!("Engine-Cache unbrauchbar ({e:?}), wird neu gebaut");
            return None;
        }
        info.load_ms = t.elapsed().as_millis() as u64;
        info.from_cache = true;
        Some((engine, info))
    }

    pub fn has_cache(&self) -> bool {
        self.engine_path().exists()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Nachrichten des Update-Threads an die Shell.
#[cfg(feature = "update")]
pub enum FilterUpdate {
    Ready(Box<Engine>, ListsInfo),
    Status(String),
}

/// Startet den Hintergrund-Thread: Cache laden, bei Bedarf herunterladen und neu kompilieren,
/// danach stündlich prüfen, ob die Listen älter als 24 h sind. Eine Nachricht auf `force`
/// erzwingt ein Update; wird `force` geschlossen, endet der Thread.
#[cfg(feature = "update")]
pub fn spawn_updater(
    store: ListStore,
    tx: Sender<FilterUpdate>,
    force: Receiver<()>,
    notify: impl Fn() + Send + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("yul-filters".into())
        .spawn(move || {
            let send = |u: FilterUpdate| {
                let ok = tx.send(u).is_ok();
                notify();
                ok
            };
            let rebuild = |send: &dyn Fn(FilterUpdate) -> bool| match store.build() {
                Ok((e, i)) => send(FilterUpdate::Ready(Box::new(e), i)),
                Err(e) => send(FilterUpdate::Status(format!("Kompilieren fehlgeschlagen: {e:#}"))),
            };

            if let Some((e, i)) = store.load_cached() {
                // Erst den alten Cache nutzen (schneller Start), dann mit neuer Yul-Liste neu bauen.
                let stale = i.yul_list != yul_list_sum();
                if !send(FilterUpdate::Ready(Box::new(e), i)) || (stale && store.has_any_list() && !rebuild(&send)) {
                    return;
                }
            } else if store.has_any_list() && !rebuild(&send) {
                return;
            }

            let mut forced = false;
            loop {
                if forced || store.needs_update(MAX_AGE) {
                    send(FilterUpdate::Status("Filterlisten werden geladen …".into()));
                    let (ok, errors) = store.download_all();
                    if ok > 0 && !rebuild(&send) {
                        return;
                    }
                    if !errors.is_empty() {
                        send(FilterUpdate::Status(format!(
                            "{ok}/{} Listen aktualisiert. Fehler: {}",
                            SOURCES.len(),
                            errors.join("; ")
                        )));
                    } else {
                        send(FilterUpdate::Status(String::new()));
                    }
                }
                forced = match force.recv_timeout(Duration::from_secs(60 * 60)) {
                    Ok(()) => true,
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
            }
        })
        .expect("Filter-Thread starten")
}

fn looks_like_filter_list(text: &str) -> bool {
    let head: String = text.chars().take(2000).collect();
    head.starts_with('[') || head.lines().any(|l| l.starts_with("! Title:"))
}

/// Zählt Regelzeilen (ohne Kommentare und Kopfzeile).
fn count_rules(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('!') && !l.starts_with('['))
        .count()
}

/// FNV-1a über die Yul-Liste – stabil über Rust-Versionen hinweg (anders als `DefaultHasher`).
fn yul_list_sum() -> u64 {
    YUL_LIST.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> ListStore {
        let dir = std::env::temp_dir().join(format!("yul-lists-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ListStore::new(dir).unwrap()
    }

    #[test]
    fn build_and_reload_from_cache() -> Result<()> {
        let store = temp_store("cache");
        assert!(store.needs_update(MAX_AGE));
        assert!(store.load_cached().is_none());
        fs::write(store.list_path("easylist"), "[Adblock Plus 2.0]\n! Title: T\n||ads.example^\n##.banner\n")?;

        let (engine, info) = store.build()?;
        assert_eq!(info.lists[0], ListInfo { name: "EasyList".into(), rules: 2 });
        assert!(info.total_rules() > 2, "Yul-Liste fehlt");
        let req = adblock::request::Request::new("https://ads.example/x.js", "https://news.test/", "script", "get").unwrap();
        assert!(engine.check_network_request(&req).should_block());

        let (cached, cinfo) = store.load_cached().expect("Cache");
        assert!(cinfo.from_cache);
        assert_eq!(cinfo.lists, info.lists);
        assert_eq!(cinfo.yul_list, yul_list_sum());
        assert_ne!(yul_list_sum(), 0);
        assert!(cached.check_network_request(&req).should_block());
        fs::remove_dir_all(store.dir())?;
        Ok(())
    }

    #[test]
    fn rejects_html_error_pages() {
        assert!(!looks_like_filter_list("<!doctype html><title>404</title>"));
        assert!(looks_like_filter_list("[Adblock Plus 2.0]\n||x^"));
        assert!(looks_like_filter_list("! Title: EasyList\n||x^"));
    }

    #[test]
    fn engine_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Engine>();
    }
}
