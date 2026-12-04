//! Auto-Update für Yul (SPEC: „Servo muss Yul selbst aktuell halten“).
//!
//! - Ein Release besteht aus `manifest.json`, `manifest.json.sig` (Ed25519 über die exakten
//!   Bytes) und den Dateien. Jede Datei steht mit Pfad, Größe, SHA-256 und URL im Manifest.
//!   Unveränderte Dateien zeigen auf ältere Releases – geladen wird nur, was sich geändert hat.
//! - [`stage`] lädt geänderte Dateien nach `update/<version>/` neben der exe und prüft jede.
//! - [`apply`] tauscht sie beim nächsten Start aus, bevor Fenster oder Servo laufen: alte
//!   Dateien werden umbenannt (geht auch bei laufender exe), neue hineingeschoben. Schlägt
//!   etwas fehl, wird alles zurückgerollt.
//! - [`cleanup`] löscht die umbenannten alten Dateien beim Start danach.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Manifest des neuesten Releases (GitHub leitet `latest` auf das jüngste Release um).
pub const MANIFEST_URL: &str = "https://github.com/herrlen/yul-releases/releases/latest/download/manifest.json";
/// Manifest der Mac-Version (Pfade relativ zu `Yul.app/Contents`).
pub const MANIFEST_URL_MAC: &str =
    "https://github.com/herrlen/yul-releases/releases/latest/download/manifest-macos.json";
/// Öffentlicher Schlüssel für Release-Signaturen (Base64). Der private liegt nur beim
/// Herausgeber (siehe `release.ps1`).
pub const PUBLIC_KEY: &str = "DRJFYBJxDn14O55XVKkhLnrKg+sOEKaylgfLj3DyRLc=";
/// Ordner neben der exe für heruntergeladene, noch nicht eingespielte Dateien.
pub const STAGING_DIR: &str = "update";
const READY_FILE: &str = "ready.json";
const OLD_SUFFIX: &str = ".yul-old";
const MAX_MANIFEST: u64 = 1 << 20;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    /// Relativ zum Programmordner, mit `/` getrennt.
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub files: Vec<FileEntry>,
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(parse_version(&self.version).is_some(), "ungültige Version {:?}", self.version);
        for f in &self.files {
            ensure!(safe_path(&f.path), "unzulässiger Pfad {:?}", f.path);
            ensure!(
                f.sha256.len() == 64 && f.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "ungültige Prüfsumme für {}",
                f.path
            );
            ensure!(
                f.url.starts_with("https://") || f.url.starts_with("http://127.0.0.1:"),
                "unzulässige URL für {}",
                f.path
            );
        }
        Ok(())
    }
}

/// Nur einfache relative Pfade: keine Laufwerke, kein `..`, keine Backslashes.
fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.contains('\\')
        && !p.contains(':')
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

// --- Versionen -------------------------------------------------------------------------

pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let mut it = s.trim().trim_start_matches('v').split('.');
    let v = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some(v)
}

pub fn is_newer(remote: &str, local: &str) -> bool {
    matches!((parse_version(remote), parse_version(local)), (Some(r), Some(l)) if r > l)
}

// --- Signaturen ------------------------------------------------------------------------

pub fn generate_key() -> Result<SigningKey> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow!("Zufallszahlen: {e}"))?;
    Ok(SigningKey::from_bytes(&b))
}

pub fn key_to_b64(k: &SigningKey) -> String {
    B64.encode(k.to_bytes())
}

pub fn key_from_b64(s: &str) -> Result<SigningKey> {
    let b: [u8; 32] = B64
        .decode(s.trim())?
        .try_into()
        .map_err(|_| anyhow!("privater Schlüssel hat die falsche Länge"))?;
    Ok(SigningKey::from_bytes(&b))
}

pub fn public_b64(k: &SigningKey) -> String {
    B64.encode(k.verifying_key().to_bytes())
}

pub fn sign(bytes: &[u8], key: &SigningKey) -> String {
    B64.encode(key.sign(bytes).to_bytes())
}

/// Prüft die Signatur über die exakten Bytes und liest erst dann das Manifest.
pub fn verify(bytes: &[u8], sig_b64: &str, public_key_b64: &str) -> Result<Manifest> {
    let pk: [u8; 32] = B64
        .decode(public_key_b64.trim())
        .context("öffentlicher Schlüssel")?
        .try_into()
        .map_err(|_| anyhow!("öffentlicher Schlüssel hat die falsche Länge"))?;
    let vk = VerifyingKey::from_bytes(&pk)?;
    let sig: [u8; 64] = B64
        .decode(sig_b64.trim())
        .context("Signatur")?
        .try_into()
        .map_err(|_| anyhow!("Signatur hat die falsche Länge"))?;
    vk.verify_strict(bytes, &Signature::from_bytes(&sig)).map_err(|_| anyhow!("Signatur ungültig"))?;
    let m: Manifest = serde_json::from_slice(bytes).context("Manifest lesen")?;
    m.validate()?;
    Ok(m)
}

// --- Dateien ---------------------------------------------------------------------------

pub fn sha256_file(p: &Path) -> Result<String> {
    let mut f = fs::File::open(p).with_context(|| format!("{} öffnen", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Dateien des Manifests, die im Programmordner fehlen oder anders sind.
pub fn changed_files<'a>(m: &'a Manifest, dir: &Path) -> Vec<&'a FileEntry> {
    m.files
        .iter()
        .filter(|f| {
            let p = dir.join(&f.path);
            let same = fs::metadata(&p).is_ok_and(|md| md.len() == f.size)
                && sha256_file(&p).is_ok_and(|h| h == f.sha256);
            !same
        })
        .collect()
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

// --- Netz ------------------------------------------------------------------------------

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .user_agent(concat!("Yul/", env!("CARGO_PKG_VERSION"), " (update)"))
        .build()
        .into()
}

/// Manifest und Signatur laden und prüfen.
pub fn fetch_manifest(agent: &ureq::Agent, url: &str, public_key_b64: &str) -> Result<Manifest> {
    let bytes = agent
        .get(url)
        .call()
        .context("Manifest laden")?
        .body_mut()
        .with_config()
        .limit(MAX_MANIFEST)
        .read_to_vec()?;
    let sig = agent
        .get(&format!("{url}.sig"))
        .call()
        .context("Signatur laden")?
        .body_mut()
        .with_config()
        .limit(1024)
        .read_to_string()?;
    verify(&bytes, &sig, public_key_b64)
}

/// Eine Datei laden, Größe und Prüfsumme kontrollieren. Ist `dest` schon richtig da
/// (abgebrochener früherer Versuch), wird nichts geladen.
pub fn download(agent: &ureq::Agent, f: &FileEntry, dest: &Path, progress: &mut dyn FnMut(u64)) -> Result<()> {
    download_cancellable(agent, f, dest, progress, &std::sync::atomic::AtomicBool::new(false))
}

/// Wie [`download`]; wird `cancel` gesetzt, bricht der Download ab (die Teildatei wird gelöscht).
pub fn download_cancellable(
    agent: &ureq::Agent,
    f: &FileEntry,
    dest: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(dest).is_ok_and(|m| m.len() == f.size) && sha256_file(dest).is_ok_and(|h| h == f.sha256) {
        progress(f.size);
        return Ok(());
    }
    let tmp = with_suffix(dest, ".part");
    let mut resp = agent.get(&f.url).call().with_context(|| format!("{} laden", f.path))?;
    let mut r = resp.body_mut().with_config().limit(f.size).reader();
    let mut out = fs::File::create(&tmp)?;
    let mut h = Sha256::new();
    let mut n = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            drop(out);
            let _ = fs::remove_file(&tmp);
            bail!("abgebrochen");
        }
        let k = r.read(&mut buf).with_context(|| format!("{} laden", f.path))?;
        if k == 0 {
            break;
        }
        out.write_all(&buf[..k])?;
        h.update(&buf[..k]);
        n += k as u64;
        progress(k as u64);
    }
    out.sync_all()?;
    drop(out);
    if n != f.size || hex(&h.finalize()) != f.sha256 {
        let _ = fs::remove_file(&tmp);
        bail!("{}: Größe oder Prüfsumme stimmt nicht", f.path);
    }
    fs::rename(&tmp, dest)?;
    Ok(())
}

// --- Bereitstellen und Einspielen ------------------------------------------------------

/// Fertig geladenes Update, wartet auf den nächsten Start.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Ready {
    pub version: String,
    pub files: Vec<String>,
}

pub fn staging(dir: &Path) -> PathBuf {
    dir.join(STAGING_DIR)
}

/// Geänderte Dateien laden und als bereit markieren. Gibt die Zahl der Dateien zurück
/// (0 = nichts zu tun). `progress(geladen, gesamt)` in Bytes.
pub fn stage(m: &Manifest, dir: &Path, agent: &ureq::Agent, progress: &mut dyn FnMut(u64, u64)) -> Result<usize> {
    stage_in(m, dir, &staging(dir), agent, progress)
}

/// Wie [`stage`], aber mit eigenem Bereitstellungsordner `root` (Mac: außerhalb von
/// Yul.app, damit die Signatur des Pakets bis zum Einspielen stimmt).
pub fn stage_in(
    m: &Manifest,
    dir: &Path,
    root: &Path,
    agent: &ureq::Agent,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<usize> {
    let todo = changed_files(m, dir);
    // Ältere, nie eingespielte Stände wegräumen; dieselbe Version bleibt (Wiederaufnahme).
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            if e.file_name().to_str() != Some(m.version.as_str()) {
                let p = e.path();
                let _ = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
            }
        }
    }
    if todo.is_empty() {
        return Ok(0);
    }
    let base = root.join(&m.version);
    let total: u64 = todo.iter().map(|f| f.size).sum();
    let mut done = 0u64;
    for f in &todo {
        download(agent, f, &base.join(&f.path), &mut |n| {
            done += n;
            progress(done, total);
        })?;
    }
    let ready = Ready { version: m.version.clone(), files: todo.iter().map(|f| f.path.clone()).collect() };
    let tmp = root.join("ready.json.part");
    fs::write(&tmp, serde_json::to_vec_pretty(&ready)?)?;
    fs::rename(&tmp, root.join(READY_FILE))?;
    Ok(todo.len())
}

/// Liegt ein vollständig geladenes Update bereit?
pub fn pending(dir: &Path) -> Option<Ready> {
    pending_in(&staging(dir))
}

/// Wie [`pending`] mit eigenem Bereitstellungsordner.
pub fn pending_in(root: &Path) -> Option<Ready> {
    let text = fs::read(root.join(READY_FILE)).ok()?;
    let r: Ready = serde_json::from_slice(&text).ok()?;
    let base = root.join(&r.version);
    (parse_version(&r.version).is_some()
        && r.files.iter().all(|p| safe_path(p) && base.join(p).is_file()))
    .then_some(r)
}

/// Bereitliegendes Update einspielen. `Ok(Some(version))` = eingespielt, Neustart nötig.
pub fn apply(dir: &Path) -> Result<Option<String>> {
    apply_in(dir, &staging(dir))
}

/// Wie [`apply`] mit eigenem Bereitstellungsordner `root`.
pub fn apply_in(dir: &Path, root: &Path) -> Result<Option<String>> {
    let Some(ready) = pending_in(root) else {
        return Ok(None);
    };
    let base = root.join(&ready.version);
    // (Ziel, Sicherung der alten Datei)
    let mut moved: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = (|| -> Result<()> {
        for p in &ready.files {
            let src = base.join(p);
            let dst = dir.join(p);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            let backup = if dst.exists() {
                let b = old_name(&dst)?;
                fs::rename(&dst, &b).with_context(|| format!("{} beiseitelegen", dst.display()))?;
                Some(b)
            } else {
                None
            };
            // Unix: Rechte der alten Datei übernehmen (vor allem „ausführbar“ für MacOS/yul).
            #[cfg(unix)]
            if let Some(b) = &backup
                && let Ok(md) = fs::metadata(b)
            {
                fs::set_permissions(&src, md.permissions())?;
            }
            moved.push((dst.clone(), backup));
            move_file(&src, &dst).with_context(|| format!("{} einsetzen", dst.display()))?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        for (dst, backup) in moved.iter().rev() {
            match backup {
                Some(b) => {
                    let _ = fs::rename(b, dst);
                }
                None => {
                    let _ = fs::remove_file(dst);
                }
            }
        }
        // Verworfen – beim nächsten Prüfen wird neu geladen (nur Geändertes).
        let _ = fs::remove_dir_all(root);
        return Err(e.context(format!("Update {} einspielen", ready.version)));
    }
    let _ = fs::remove_dir_all(root);
    Ok(Some(ready.version))
}

/// Verschieben; liegt der Bereitstellungsordner auf einem anderen Laufwerk, kopieren.
fn move_file(src: &Path, dst: &Path) -> Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let tmp = with_suffix(dst, ".part");
    fs::copy(src, &tmp)?;
    fs::rename(&tmp, dst)?;
    let _ = fs::remove_file(src);
    Ok(())
}

/// Freier Name für die Sicherung einer alten Datei.
fn old_name(dst: &Path) -> Result<PathBuf> {
    for i in 0..100 {
        let p = if i == 0 { with_suffix(dst, OLD_SUFFIX) } else { with_suffix(dst, &format!(".{i}{OLD_SUFFIX}")) };
        // Eine Sicherung vom letzten Mal kann noch gesperrt sein (Prozess beendet sich gerade).
        if !p.exists() || fs::remove_file(&p).is_ok() {
            return Ok(p);
        }
    }
    bail!("kein freier Name für die Sicherung von {}", dst.display())
}

/// Alte, beim letzten Update beiseitegelegte Dateien löschen (gesperrte bleiben liegen).
pub fn cleanup(dir: &Path) {
    fn walk(d: &Path, top: bool) {
        let Ok(rd) = fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if !(top && e.file_name() == STAGING_DIR) {
                    walk(&p, false);
                }
            } else if [OLD_SUFFIX, ".lenny-old"].iter().any(|s| e.file_name().to_string_lossy().ends_with(s)) {
                // `.lenny-old`: aus der Zeit, als Yul noch Lenny hieß.
                let _ = fs::remove_file(&p);
            }
        }
    }
    walk(dir, true);
}

// --- Release bauen (Werkzeug) ----------------------------------------------------------

/// Aufbau des Programmordners, für den ein Manifest gebaut wird.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Windows: Ordner mit `yul.exe` und `servo/`.
    Windows,
    /// Mac: `Yul.app/Contents` mit `MacOS/yul`, `Info.plist`, `_CodeSignature/` usw.
    MacApp,
}

impl Layout {
    /// Datei, ohne die das Manifest unvollständig wäre.
    fn main_file(self) -> &'static str {
        match self {
            Layout::Windows => "yul.exe",
            Layout::MacApp => "MacOS/yul",
        }
    }
}

/// Reste eines Updates (Sicherungen, halbe Downloads).
fn leftover(name: &str) -> bool {
    name.ends_with(OLD_SUFFIX) || name.ends_with(".part")
}

/// Gehört die Datei ins Release? Windows: oben im Ordner alles außer Debug-Build und
/// Hilfsordnern, darunter nur `servo/`. Mac: alles im Paket außer Update-Resten.
fn shipped(rel: &str, layout: Layout) -> bool {
    match (layout, rel.split_once('/')) {
        (Layout::MacApp, _) => !leftover(rel),
        (Layout::Windows, None) => rel != "yul-debug.exe" && !leftover(rel),
        (Layout::Windows, Some((top, rest))) => top == "servo" && !leftover(rest),
    }
}

fn list_files(dir: &Path, layout: Layout) -> Result<Vec<String>> {
    fn walk(root: &Path, d: &Path, layout: Layout, out: &mut Vec<String>) -> Result<()> {
        for e in fs::read_dir(d)? {
            let p = e?.path();
            let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                let descend = match layout {
                    Layout::Windows => rel == "servo",
                    Layout::MacApp => rel != STAGING_DIR,
                };
                if descend {
                    walk(root, &p, layout, out)?;
                }
            } else if shipped(&rel, layout) {
                out.push(rel);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, layout, &mut out)?;
    out.sort();
    Ok(out)
}

/// Datei, die für ein Release hochgeladen werden muss.
#[derive(Debug, Clone)]
pub struct Upload {
    pub local: PathBuf,
    /// Name des Release-Assets.
    pub asset: String,
}

/// Manifest für den Programmordner `dir` bauen. Dateien, die schon im vorigen Manifest
/// mit derselben Prüfsumme stehen, behalten deren URL und müssen nicht hochgeladen werden.
pub fn build_manifest(
    dir: &Path,
    version: &str,
    base_url: &str,
    notes: &str,
    prev: Option<&Manifest>,
) -> Result<(Manifest, Vec<Upload>)> {
    build_manifest_for(dir, Layout::Windows, version, base_url, notes, prev)
}

/// Wie [`build_manifest`] für einen bestimmten Aufbau (Windows-Ordner oder Mac-Paket).
pub fn build_manifest_for(
    dir: &Path,
    layout: Layout,
    version: &str,
    base_url: &str,
    notes: &str,
    prev: Option<&Manifest>,
) -> Result<(Manifest, Vec<Upload>)> {
    ensure!(parse_version(version).is_some(), "ungültige Version {version:?}");
    let mut files = Vec::new();
    let mut uploads = Vec::new();
    for rel in list_files(dir, layout)? {
        let local = dir.join(&rel);
        let size = fs::metadata(&local)?.len();
        let sha256 = sha256_file(&local)?;
        let reuse = prev
            .and_then(|m| m.files.iter().find(|f| f.sha256 == sha256 && f.size == size))
            .map(|f| f.url.clone());
        let url = match reuse {
            Some(u) => u,
            None => {
                let name = rel.rsplit('/').next().unwrap_or(&rel);
                let asset = format!("{}-{name}", &sha256[..12]);
                let url = format!("{}/{asset}", base_url.trim_end_matches('/'));
                // Gleicher Inhalt an zwei Stellen: nur einmal hochladen.
                if !uploads.iter().any(|u: &Upload| u.asset == asset) {
                    uploads.push(Upload { local, asset });
                }
                url
            }
        };
        files.push(FileEntry { path: rel, size, sha256, url });
    }
    let main = layout.main_file();
    ensure!(files.iter().any(|f| f.path == main), "{main} fehlt in {}", dir.display());
    let m = Manifest { version: version.to_owned(), notes: notes.to_owned(), files };
    m.validate()?;
    Ok((m, uploads))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yul-update-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest_json() -> Vec<u8> {
        let m = Manifest {
            version: "1.2.3".into(),
            notes: String::new(),
            files: vec![FileEntry {
                path: "servo/a.dll".into(),
                size: 3,
                sha256: "0".repeat(64),
                url: "https://example.org/a".into(),
            }],
        };
        serde_json::to_vec(&m).unwrap()
    }

    #[test]
    fn signature_roundtrip_and_tampering() {
        let k = generate_key().unwrap();
        let pk = public_b64(&k);
        let bytes = manifest_json();
        let sig = sign(&bytes, &k);
        assert_eq!(verify(&bytes, &sig, &pk).unwrap().version, "1.2.3");

        let mut bad = bytes.clone();
        let i = bad.iter().position(|&b| b == b'3').unwrap();
        bad[i] = b'4';
        assert!(verify(&bad, &sig, &pk).is_err(), "veränderte Bytes");
        let other = public_b64(&generate_key().unwrap());
        assert!(verify(&bytes, &sig, &other).is_err(), "falscher Schlüssel");
        assert_eq!(key_to_b64(&key_from_b64(&key_to_b64(&k)).unwrap()), key_to_b64(&k));
    }

    #[test]
    fn rejects_unsafe_manifests() {
        for p in ["../x.exe", "/abs", "C:/x", "a\\b", "a//b", "./a", ""] {
            assert!(!safe_path(p), "{p}");
        }
        assert!(safe_path("servo/x.dll"));
        let mut m: Manifest = serde_json::from_slice(&manifest_json()).unwrap();
        m.files[0].url = "http://example.org/a".into();
        assert!(m.validate().is_err(), "http nur für 127.0.0.1");
    }

    #[test]
    fn versions() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1", "0.0.1"));
        assert!(!is_newer("x", "0.0.1"));
    }

    #[test]
    fn manifest_reuses_unchanged_files() {
        let d = tmp("build");
        fs::create_dir_all(d.join("servo")).unwrap();
        fs::create_dir_all(d.join("old")).unwrap();
        fs::write(d.join("yul.exe"), b"exe-1").unwrap();
        fs::write(d.join("yul-debug.exe"), b"dbg").unwrap();
        fs::write(d.join("old/123-yul.exe"), b"alt").unwrap();
        fs::write(d.join("servo/a.dll"), b"dll").unwrap();
        let (m1, up1) = build_manifest(&d, "0.1.0", "https://h/v0.1.0", "", None).unwrap();
        let paths: Vec<_> = m1.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["servo/a.dll", "yul.exe"], "sortiert, ohne Debug-Build und old/");
        assert_eq!(up1.len(), 2);

        fs::write(d.join("yul.exe"), b"exe-2").unwrap();
        let (m2, up2) = build_manifest(&d, "0.1.1", "https://h/v0.1.1", "", Some(&m1)).unwrap();
        assert_eq!(up2.len(), 1, "nur yul.exe neu");
        let url = |p: &str| m2.files.iter().find(|f| f.path == p).unwrap().url.clone();
        assert!(url("yul.exe").starts_with("https://h/v0.1.1/"));
        assert!(url("servo/a.dll").starts_with("https://h/v0.1.0/"), "unverändert → altes Release");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_swaps_files_and_cleans_up() {
        let d = tmp("apply");
        fs::create_dir_all(d.join("servo")).unwrap();
        fs::write(d.join("yul.exe"), b"alt").unwrap();
        fs::write(d.join("servo/a.dll"), b"bleibt").unwrap();

        // Bereitgestellt wie von `stage`: neue yul.exe und eine neue Datei.
        let base = staging(&d).join("0.2.0");
        fs::create_dir_all(base.join("servo")).unwrap();
        fs::write(base.join("yul.exe"), b"neu").unwrap();
        fs::write(base.join("servo/b.dll"), b"b").unwrap();
        let ready = Ready { version: "0.2.0".into(), files: vec!["yul.exe".into(), "servo/b.dll".into()] };
        fs::write(staging(&d).join(READY_FILE), serde_json::to_vec(&ready).unwrap()).unwrap();

        assert!(pending(&d).is_some());
        assert_eq!(apply(&d).unwrap().as_deref(), Some("0.2.0"));
        assert_eq!(fs::read(d.join("yul.exe")).unwrap(), b"neu");
        assert_eq!(fs::read(d.join("servo/b.dll")).unwrap(), b"b");
        assert_eq!(fs::read(d.join("servo/a.dll")).unwrap(), b"bleibt");
        assert!(d.join("yul.exe.yul-old").exists());
        assert!(!staging(&d).exists());
        assert_eq!(apply(&d).unwrap(), None, "nichts mehr bereit");

        cleanup(&d);
        assert!(!d.join("yul.exe.yul-old").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn mac_manifest_lists_whole_bundle() {
        let d = tmp("macapp");
        for sub in ["MacOS", "_CodeSignature", "Resources", "update/0.9.0"] {
            fs::create_dir_all(d.join(sub)).unwrap();
        }
        fs::write(d.join("MacOS/yul"), b"bin").unwrap();
        fs::write(d.join("MacOS/yul.yul-old"), b"alt").unwrap();
        fs::write(d.join("Info.plist"), b"plist").unwrap();
        fs::write(d.join("_CodeSignature/CodeResources"), b"sig").unwrap();
        fs::write(d.join("update/0.9.0/x"), b"x").unwrap();
        let (m, up) = build_manifest_for(&d, Layout::MacApp, "0.2.0", "https://h/v0.2.0", "", None).unwrap();
        let paths: Vec<_> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["Info.plist", "MacOS/yul", "_CodeSignature/CodeResources"]);
        assert_eq!(up.len(), 3);
        assert!(build_manifest(&d, "0.2.0", "https://h/x", "", None).is_err(), "kein yul.exe");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_from_separate_staging_keeps_permissions() {
        let d = tmp("apply-in");
        let root = tmp("apply-in-staging");
        fs::create_dir_all(d.join("MacOS")).unwrap();
        fs::write(d.join("MacOS/yul"), b"alt").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(d.join("MacOS/yul"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(root.join("0.2.0/MacOS")).unwrap();
        fs::write(root.join("0.2.0/MacOS/yul"), b"neu").unwrap();
        let ready = Ready { version: "0.2.0".into(), files: vec!["MacOS/yul".into()] };
        fs::write(root.join(READY_FILE), serde_json::to_vec(&ready).unwrap()).unwrap();

        assert!(pending(&d).is_none(), "nicht im Programmordner");
        assert!(pending_in(&root).is_some());
        assert_eq!(apply_in(&d, &root).unwrap().as_deref(), Some("0.2.0"));
        assert_eq!(fs::read(d.join("MacOS/yul")).unwrap(), b"neu");
        assert!(!root.exists(), "Bereitstellung aufgeräumt");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.join("MacOS/yul")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "bleibt ausführbar");
        }
        cleanup(&d);
        assert!(!d.join("MacOS/yul.yul-old").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn incomplete_staging_is_not_pending() {
        let d = tmp("incomplete");
        fs::create_dir_all(staging(&d)).unwrap();
        let ready = Ready { version: "0.2.0".into(), files: vec!["yul.exe".into()] };
        fs::write(staging(&d).join(READY_FILE), serde_json::to_vec(&ready).unwrap()).unwrap();
        assert!(pending(&d).is_none());
        assert_eq!(apply(&d).unwrap(), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn changed_files_compares_content() {
        let d = tmp("changed");
        fs::write(d.join("yul.exe"), b"abc").unwrap();
        let (m, _) = build_manifest(&d, "0.1.0", "https://h/x", "", None).unwrap();
        assert!(changed_files(&m, &d).is_empty());
        fs::write(d.join("yul.exe"), b"abd").unwrap();
        assert_eq!(changed_files(&m, &d).len(), 1);
        let _ = fs::remove_dir_all(&d);
    }
}
