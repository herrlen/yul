//! Lokales Modell, das Yul selbst herunterlädt und startet (Punkt 5, Lokal-Modus:
//! „Findet Yul keinen Endpunkt, bietet er an, ein kleines Modell herunterzuladen und selbst
//! zu starten“).
//!
//! - Laufzeit: llama.cpp-Server (`llama-server.exe`, nur CPU, kein Installer, keine Adminrechte).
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
        name: "llama.cpp-Server (b12950, CPU)",
        file: "download/llama-b12950-bin-win-cpu-x64.zip",
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b12950/llama-b12950-bin-win-cpu-x64.zip",
        sha256: "649587de1cfec7932f0e0789957cfbc7bf1afc5e2a5d8df16645cb3dc863331f",
        size: 25_596_265,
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
const UNZIP_EXTRA: u64 = 80_000_000;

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
                server_exe(dir).is_file()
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

/// Startparameter des Chat-Servers.
pub fn chat_args(dir: &Path) -> Vec<String> {
    vec![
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
    ]
}

/// Startparameter des Embedding-Servers.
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
        assert_eq!(space_needed(&d), PARTS[1].size + PARTS[2].size);
        assert!(!is_installed(&d), "Modelle fehlen");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn args_and_urls() {
        let d = Path::new("D:/yul/ki");
        let a = chat_args(d);
        assert!(a.windows(2).any(|w| w[0] == "--port" && w[1] == CHAT_PORT.to_string()));
        assert!(a.windows(2).any(|w| w[0] == "--host" && w[1] == "127.0.0.1"));
        assert!(embed_args(d).contains(&"--embeddings".to_owned()));
        assert!(crate::ai::is_local_endpoint(&chat_url()));
        assert!(is_managed_url("http://127.0.0.1:39281/v1/"));
        assert!(!is_managed_url("http://127.0.0.1:11434/v1"));
    }
}
