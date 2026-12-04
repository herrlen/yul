//! `yul-release` – Werkzeug für Yul-Releases (wird nicht ausgeliefert).
//!
//! ```text
//! yul-release keygen   <schlüsseldatei>           neuen Signaturschlüssel anlegen
//! yul-release pubkey   <schlüsseldatei>           öffentlichen Schlüssel ausgeben
//! yul-release manifest --dir D --version V --base-url U --key K --out O [--prev P] [--notes N]
//!                      [--layout mac] [--name manifest-macos.json]
//!     schreibt O/<name> (Standard manifest.json), O/<name>.sig und O/uploads.txt;
//!     (je Zeile: lokale Datei <TAB> Asset-Name)
//!     --layout mac: D ist Yul.app/Contents (Pfade relativ dazu)
//! yul-release verify   <manifest.json> [<öffentlicher Schlüssel>]
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use yul_update as up;

fn main() {
    if let Err(e) = run() {
        eprintln!("Fehler: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(Path::new(args.get(1).context("Schlüsseldatei fehlt")?)),
        Some("pubkey") => {
            let k = read_key(Path::new(args.get(1).context("Schlüsseldatei fehlt")?))?;
            println!("{}", up::public_b64(&k));
            Ok(())
        }
        Some("manifest") => manifest(&flags(&args[1..])?),
        Some("verify") => {
            let path = Path::new(args.get(1).context("manifest.json fehlt")?);
            let bytes = fs::read(path)?;
            let sig = fs::read_to_string(sig_path(path))?;
            let pk = args.get(2).map_or(up::PUBLIC_KEY, String::as_str);
            let m = up::verify(&bytes, &sig, pk)?;
            println!("Signatur gültig: Version {}, {} Dateien", m.version, m.files.len());
            Ok(())
        }
        _ => bail!("Aufruf: yul-release keygen|pubkey|manifest|verify … (siehe Quelltext)"),
    }
}

fn keygen(path: &Path) -> Result<()> {
    if path.exists() {
        bail!("{} gibt es schon – nicht überschrieben", path.display());
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let k = up::generate_key()?;
    fs::write(path, up::key_to_b64(&k))?;
    println!("{}", up::public_b64(&k));
    Ok(())
}

fn read_key(path: &Path) -> Result<ed25519_dalek::SigningKey> {
    up::key_from_b64(&fs::read_to_string(path).with_context(|| format!("{} lesen", path.display()))?)
}

fn sig_path(manifest: &Path) -> PathBuf {
    let mut s = manifest.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

fn flags(args: &[String]) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(name) = a.strip_prefix("--") else { bail!("unerwartet: {a}") };
        let v = it.next().with_context(|| format!("Wert für --{name} fehlt"))?;
        out.insert(name.to_owned(), v.clone());
    }
    Ok(out)
}

fn manifest(f: &HashMap<String, String>) -> Result<()> {
    let need = |k: &str| f.get(k).map(String::as_str).with_context(|| format!("--{k} fehlt"));
    let dir = Path::new(need("dir")?);
    let out = Path::new(need("out")?);
    let key = read_key(Path::new(need("key")?))?;
    let prev = match f.get("prev") {
        Some(p) => {
            // Das vorige Manifest muss vom selben Schlüssel stammen.
            let bytes = fs::read(p)?;
            let sig = fs::read_to_string(sig_path(Path::new(p)))?;
            Some(up::verify(&bytes, &sig, &up::public_b64(&key)).context("voriges Manifest")?)
        }
        None => None,
    };
    let notes = f.get("notes").map_or("", String::as_str);
    let layout = match f.get("layout").map(String::as_str) {
        None | Some("windows") => up::Layout::Windows,
        Some("mac") => up::Layout::MacApp,
        Some(other) => bail!("--layout {other}: erlaubt sind windows und mac"),
    };
    let (m, uploads) =
        up::build_manifest_for(dir, layout, need("version")?, need("base-url")?, notes, prev.as_ref())?;
    let bytes = serde_json::to_vec_pretty(&m)?;
    fs::create_dir_all(out)?;
    let name = f.get("name").map_or("manifest.json", String::as_str);
    if name.contains(['/', '\\']) || !name.ends_with(".json") {
        bail!("--name {name}: nur ein Dateiname auf .json");
    }
    let mpath = out.join(name);
    fs::write(&mpath, &bytes)?;
    fs::write(sig_path(&mpath), up::sign(&bytes, &key))?;
    let list: String = uploads.iter().map(|u| format!("{}\t{}\n", u.local.display(), u.asset)).collect();
    fs::write(out.join("uploads.txt"), list)?;
    let size: u64 = uploads.iter().filter_map(|u| fs::metadata(&u.local).ok()).map(|m| m.len()).sum();
    println!(
        "Version {}: {} Dateien, davon {} neu hochzuladen ({} MB)",
        m.version,
        m.files.len(),
        uploads.len(),
        size / 1_000_000
    );
    Ok(())
}
