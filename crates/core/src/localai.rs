//! Lokales Modell, das Yul selbst herunterlädt und startet (Punkt 5, Lokal-Modus:
//! „Findet Yul keinen Endpunkt, bietet er an, ein kleines Modell herunterzuladen und selbst
//! zu starten“).
//!
//! - Laufzeit: llama.cpp-Server (`llama-server.exe`, kein Installer, keine Adminrechte) in der
//!   Vulkan-Variante: rechnet auf der Grafikkarte, wenn es eine gibt, sonst auf der CPU (die
//!   CPU-Backends liegen bei). Mit eigener Grafikkarte bekommt nur diese das Modell
//!   ([`pick_device`]) – auf eine Onboard-GPU mitverteilt wäre es um ein Vielfaches langsamer
//!   (gemessen 6. 12. 2026, RTX 4050 + Iris Xe: 5,9 s statt 20,5 s; nur CPU: 86 s).
//! - Chat: Qwen3-4B-Instruct (Q4_K_M, ca. 2,5 GB). Embeddings: nomic-embed-text v1.5 (Q8, 146 MB);
//!   llama.cpp braucht dafür einen zweiten Server (`--embeddings`).
//! - Alle Downloads sind auf eine Version gepinnt und werden gegen SHA-256 geprüft, bevor
//!   etwas ausgeführt wird. Beide Server lauschen nur auf 127.0.0.1.

use std::path::{Path, PathBuf};

/// Ein herunterzuladender Teil.
#[derive(Debug, Clone, Copy)]
pub struct Part {
    pub name: &'static str,
    /// Ziel relativ zum KI-Ordner.
    pub file: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    /// ZIP, wird nach `llama/` entpackt.
    pub unzip: bool,
}

pub const LLAMA_BUILD: &str = "b12950";

pub const PARTS: [Part; 3] = [
    Part {
        name: "llama.cpp-Server (b12950, Vulkan/CPU)",
        file: "download/llama-b12950-bin-win-vulkan-x64.zip",
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b12950/llama-b12950-bin-win-vulkan-x64.zip",
        sha256: "c6d577853042d07b42bc1541c6e314a8fcc7d0c1c5debaf8d8d91e6037de3574",
        size: 38_249_475,
        unzip: true,
    },
    Part {
        name: "Chat-Modell Qwen3-4B-Instruct (Q4_K_M)",
        file: "models/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        url: "https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/a06e946bb6b655725eafa393f4a9745d460374c9/Qwen3-4B-Instruct-2507-Q4_K_M.gguf",
        sha256: "3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597",
        size: 2_497_281_120,
        unzip: false,
    },
    Part {
        name: "Embedding-Modell nomic-embed-text v1.5 (Q8)",
        file: "models/nomic-embed-text-v1.5.Q8_0.gguf",
        url: "https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF/resolve/0188c9bf409793f810680a5a431e7b899c46104c/nomic-embed-text-v1.5.Q8_0.gguf",
        sha256: "3e24342164b3d94991ba9692fdc0dd08e3fd7362e0aacc396a9a5c54a544c3b7",
        size: 146_146_432,
        unzip: false,
    },
];

/// Entpackt etwa so viel mehr als das ZIP.
const UNZIP_EXTRA: u64 = 120_000_000;

pub const CHAT_PORT: u16 = 39281;
pub const EMBED_PORT: u16 = 39282;
/// Kontext des Chat-Modells (Seitentext ist auf 12 000 Zeichen begrenzt, ca. 4k Token).
pub const CHAT_CTX: u32 = 8192;

pub fn chat_url() -> String {
    format!("http://127.0.0.1:{CHAT_PORT}/v1")
}

pub fn embed_url() -> String {
    format!("http://127.0.0.1:{EMBED_PORT}/v1")
}

pub fn server_exe(dir: &Path) -> PathBuf {
    dir.join("llama").join("llama-server.exe")
}

fn model(dir: &Path, i: usize) -> PathBuf {
    dir.join(PARTS[i].file)
}

/// Ist die aktuelle (Vulkan-)Laufzeit entpackt? Ältere Einrichtungen haben nur die
/// CPU-Variante; sie laufen weiter, eine neue Einrichtung im selben Ordner ersetzt sie.
pub fn runtime_ready(dir: &Path) -> bool {
    server_exe(dir).is_file() && dir.join("llama").join("ggml-vulkan.dll").is_file()
}

/// Gewählte Grafikkarte (Ergebnis von [`pick_device`], bei der Einrichtung ermittelt):
/// fehlt die Datei, entscheidet llama.cpp selbst.
pub fn device_file(dir: &Path) -> PathBuf {
    dir.join("device.txt")
}

/// Aus der Ausgabe von `llama-server --list-devices` den Wert für `--device` wählen:
/// - eigene Grafikkarte(n) → die mit dem meisten Speicher, allein;
/// - nur Onboard-Grafik → `None` (llama.cpp nimmt sie; gemessen schneller als die CPU);
/// - gar keine oder nur Software-Renderer (llvmpipe …) → `"none"` (nur CPU).
pub fn pick_device(list: &str) -> Option<String> {
    let mut best: Option<(&str, u64)> = None;
    let mut integrated = false;
    for line in list.lines() {
        let Some((name, desc)) = line.trim().split_once(": ") else { continue };
        if name.contains(' ') || name.is_empty() || !name.ends_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        match gpu_kind(desc) {
            GpuKind::Discrete => {
                let mib = desc
                    .rsplit_once('(')
                    .and_then(|(_, m)| m.split_whitespace().next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                if best.is_none_or(|(_, b)| mib > b) {
                    best = Some((name, mib));
                }
            }
            GpuKind::Integrated => integrated = true,
            GpuKind::Software => {}
        }
    }
    match best {
        Some((name, _)) => Some(name.to_owned()),
        None if integrated => None,
        None => Some("none".to_owned()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GpuKind {
    Discrete,
    Integrated,
    Software,
}

fn gpu_kind(desc: &str) -> GpuKind {
    let d = desc.to_lowercase();
    if ["llvmpipe", "swiftshader", "basic render", "lavapipe"].iter().any(|s| d.contains(s)) {
        GpuKind::Software
    } else if d.contains("nvidia") {
        GpuKind::Discrete
    } else if d.contains("intel") {
        // Arc A/B-Serie sind Steckkarten, „Arc(TM) Graphics“ ohne Nummer ist onboard.
        let arc = d.split_once("arc").map(|(_, rest)| rest.trim_start_matches("(tm)").trim_start());
        match arc {
            Some(r) if r.starts_with(['a', 'b']) && r[1..].starts_with(|c: char| c.is_ascii_digit()) => {
                GpuKind::Discrete
            }
            _ => GpuKind::Integrated,
        }
    } else if d.contains("amd") || d.contains("radeon") {
        if d.contains(" rx ") || d.contains("radeon pro") || d.contains("instinct") {
            GpuKind::Discrete
        } else {
            GpuKind::Integrated
        }
    } else {
        // Unbekannter Hersteller: lieber llama.cpp entscheiden lassen.
        GpuKind::Integrated
    }
}

/// Gesamtgröße aller Downloads.
pub fn total_size() -> u64 {
    PARTS.iter().map(|p| p.size).sum()
}

/// Alles da (Größen stimmen; die Prüfsummen wurden beim Download kontrolliert)?
pub fn is_installed(dir: &Path) -> bool {
    server_exe(dir).is_file()
        && PARTS
            .iter()
            .filter(|p| !p.unzip)
            .all(|p| std::fs::metadata(dir.join(p.file)).is_ok_and(|m| m.len() == p.size))
}

/// Platz, der im Ordner noch gebraucht wird (fertige Teile zählen nicht).
pub fn space_needed(dir: &Path) -> u64 {
    PARTS
        .iter()
        .map(|p| {
            let done = if p.unzip {
                runtime_ready(dir)
            } else {
                std::fs::metadata(dir.join(p.file)).is_ok_and(|m| m.len() == p.size)
            };
            match (done, p.unzip) {
                (true, _) => 0,
                (false, true) => p.size + UNZIP_EXTRA,
                (false, false) => p.size,
            }
        })
        .sum()
}

/// Startparameter des Chat-Servers; `device` = Wert für `--device` (siehe [`pick_device`]).
pub fn chat_args(dir: &Path, device: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-m".into(),
        model(dir, 1).display().to_string(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        CHAT_PORT.to_string(),
        "-c".into(),
        CHAT_CTX.to_string(),
        "-np".into(),
        "1".into(),
        "--log-file".into(),
        dir.join("chat-server.log").display().to_string(),
    ];
    with_device(&mut args, device);
    args
}

fn with_device(args: &mut Vec<String>, device: Option<&str>) {
    if let Some(d) = device.map(str::trim).filter(|d| !d.is_empty()) {
        args.push("--device".into());
        args.push(d.to_owned());
    }
}

/// Startparameter des Embedding-Servers. Läuft immer auf der CPU: das Modell ist klein, die
/// Texte kurz, und auf der Grafikkarte nähme es dem Chat-Modell Speicher weg (llama.cpp
/// lagert dann Teile des Chat-Modells auf die CPU aus – gemessen 168 statt 2 800 Token/s).
pub fn embed_args(dir: &Path) -> Vec<String> {
    vec![
        "-m".into(),
        model(dir, 2).display().to_string(),
        "--embeddings".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        EMBED_PORT.to_string(),
        "-c".into(),
        "2048".into(),
        "-ub".into(),
        "2048".into(),
        "-np".into(),
        "1".into(),
        "--log-file".into(),
        dir.join("embed-server.log").display().to_string(),
        "--device".into(),
        "none".into(),
    ]
}

/// Ist `url` einer der Endpunkte des von Yul verwalteten Modells?
pub fn is_managed_url(url: &str) -> bool {
    let u = url.trim().trim_end_matches('/');
    u == chat_url() || u == embed_url()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_pinned() {
        for p in PARTS {
            assert!(p.url.starts_with("https://"), "{}", p.name);
            assert_eq!(p.sha256.len(), 64);
            assert!(p.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            // Hugging Face: feste Revision statt `main`.
            assert!(!p.url.contains("/resolve/main/"), "{}", p.name);
        }
        assert!((2_600_000_000..2_700_000_000).contains(&total_size()));
    }

    #[test]
    fn install_state_and_space() {
        let d = std::env::temp_dir().join(format!("yul-localai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(!is_installed(&d));
        assert_eq!(space_needed(&d), total_size() + UNZIP_EXTRA);
        std::fs::create_dir_all(d.join("llama")).unwrap();
        std::fs::write(server_exe(&d), b"exe").unwrap();
        // Alte CPU-Laufzeit: läuft weiter, wird bei neuer Einrichtung aber ersetzt.
        assert!(!runtime_ready(&d));
        assert_eq!(space_needed(&d), total_size() + UNZIP_EXTRA);
        std::fs::write(d.join("llama").join("ggml-vulkan.dll"), b"dll").unwrap();
        assert!(runtime_ready(&d));
        assert_eq!(space_needed(&d), PARTS[1].size + PARTS[2].size);
        assert!(!is_installed(&d), "Modelle fehlen");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn args_and_urls() {
        let d = Path::new("D:/yul/ki");
        let a = chat_args(d, None);
        assert!(a.windows(2).any(|w| w[0] == "--port" && w[1] == CHAT_PORT.to_string()));
        assert!(a.windows(2).any(|w| w[0] == "--host" && w[1] == "127.0.0.1"));
        assert!(!a.contains(&"--device".to_owned()));
        assert!(!chat_args(d, Some(" ")).contains(&"--device".to_owned()));
        assert!(chat_args(d, Some("Vulkan0")).windows(2).any(|w| w[0] == "--device" && w[1] == "Vulkan0"));
        let e = embed_args(d);
        assert!(e.contains(&"--embeddings".to_owned()));
        assert!(e.windows(2).any(|w| w[0] == "--device" && w[1] == "none"));
        assert!(crate::ai::is_local_endpoint(&chat_url()));
        assert!(is_managed_url("http://127.0.0.1:39281/v1/"));
        assert!(!is_managed_url("http://127.0.0.1:11434/v1"));
    }

    #[test]
    fn device_choice() {
        // Gemessener Fall: Laptop mit RTX 4050 und Iris Xe → nur die RTX.
        let laptop = "Available devices:\n  Vulkan0: NVIDIA GeForce RTX 4050 Laptop GPU (5920 MiB, 5152 MiB free)\n  \
                      Vulkan1: Intel(R) Iris(R) Xe Graphics (32581 MiB, 32581 MiB free)\n";
        assert_eq!(pick_device(laptop).as_deref(), Some("Vulkan0"));
        // Reihenfolge egal, größte eigene Karte gewinnt.
        let two = "  Vulkan0: AMD Radeon(TM) Graphics (16000 MiB, 15000 MiB free)\n  \
                   Vulkan1: AMD Radeon RX 6600 (8176 MiB, 8000 MiB free)\n  \
                   Vulkan2: Intel(R) Arc(TM) A770 Graphics (16288 MiB, 16000 MiB free)\n";
        assert_eq!(pick_device(two).as_deref(), Some("Vulkan2"));
        // Nur onboard: llama.cpp entscheidet.
        assert_eq!(pick_device("  Vulkan0: Intel(R) UHD Graphics 620 (8000 MiB, 8000 MiB free)"), None);
        assert_eq!(pick_device("  Vulkan0: Intel(R) Arc(TM) Graphics (18000 MiB, 18000 MiB free)"), None);
        // Nichts oder nur Software-Renderer: CPU.
        assert_eq!(pick_device("Available devices:\n").as_deref(), Some("none"));
        assert_eq!(pick_device("").as_deref(), Some("none"));
        assert_eq!(pick_device("  Vulkan0: llvmpipe (LLVM 17.0.6, 256 bits) (16000 MiB, 16000 MiB free)").as_deref(), Some("none"));
        // Log-Zeilen mit Doppelpunkt sind keine Geräte.
        assert_eq!(pick_device("load_backend: loaded Vulkan backend from ggml-vulkan.dll").as_deref(), Some("none"));
    }
}
