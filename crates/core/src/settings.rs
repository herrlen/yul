//! Einstellungen von Yul. Liegen als Key/Value in der SQLite-Datei.

use anyhow::Result;

use crate::store::Store;

/// Standard-Suchmaschine. `{}` wird durch die kodierte Anfrage ersetzt.
pub const DEFAULT_SEARCH: &str = "https://duckduckgo.com/?q={}";

/// Stellung des KI-Schalters (Punkt 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiMode {
    #[default]
    Off,
    Local,
    Web,
}

impl AiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AiMode::Off => "off",
            AiMode::Local => "local",
            AiMode::Web => "web",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "local" => AiMode::Local,
            "web" => AiMode::Web,
            _ => AiMode::Off,
        }
    }
}

/// Farbschema der Oberfläche.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Appearance {
    /// Wie das Betriebssystem eingestellt ist.
    System,
    Light,
    /// Yuls Standard: schwarz mit Orange.
    #[default]
    Dark,
}

impl Appearance {
    pub fn as_str(self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "system" => Appearance::System,
            "light" => Appearance::Light,
            _ => Appearance::Dark,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Hell, dunkel oder wie das System.
    pub appearance: Appearance,
    /// Inkognito: Verlauf, Stapel, Cookies und Website-Daten leben nur bis zum Beenden.
    /// Standard ist an; gilt ab dem nächsten Start.
    pub private_mode: bool,
    /// Such-URL mit `{}`-Platzhalter.
    pub search_template: String,
    /// Startseite; leer = leere Seite (schnellster Start).
    pub homepage: String,
    /// Beim Start die zuletzt angezeigte Seite zurückholen (mit Snapshot, sonst `last_url`).
    pub restore_last_page: bool,
    /// Zuletzt geöffnete Seite.
    pub last_url: String,
    pub ai_mode: AiMode,
    /// Seiten-Compiler (Filter, Consent, Skript-Budget) an.
    pub compiler_enabled: bool,
    /// Max. Drittanbieter-JavaScript pro Seite in KB.
    pub script_budget_kb: u32,
    /// Vorlade-Pool: so viele Seiten höchstens unsichtbar vorgeladen (0–4, 0 = aus).
    pub prerender_pool: u8,
    /// OpenAI-kompatibler Endpunkt für „Lokal“ (nur localhost erlaubt).
    pub ai_local_url: String,
    /// Modell für „Lokal“; leer = erstes Modell, das der Endpunkt anbietet.
    pub ai_local_model: String,
    /// Endpunkt für „Web“ (Cloud-API oder eigener Server). Der API-Key liegt in der Keychain.
    pub ai_web_url: String,
    pub ai_web_model: String,
    /// Modell für Embeddings (Stapel-Suche); leer = das Chat-Modell.
    pub ai_embed_model: String,
    /// Ordner des von Yul heruntergeladenen Modells (leer = keins). Ist der Lokal-Endpunkt
    /// der von Yul (siehe [`crate::localai`]), startet Yul die Server selbst.
    pub ai_local_dir: String,
    /// Domains, auf denen die KI nie aktiv ist (eine pro Zeile).
    pub ai_blocked: String,
    /// Hinweis zum Web-Modus (welche Daten gesendet werden) wurde bestätigt.
    pub ai_web_confirmed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::Dark,
            private_mode: true,
            search_template: DEFAULT_SEARCH.to_owned(),
            homepage: String::new(),
            restore_last_page: true,
            last_url: String::new(),
            ai_mode: AiMode::Off,
            compiler_enabled: true,
            script_budget_kb: crate::compiler::DEFAULT_SCRIPT_BUDGET_KB,
            prerender_pool: crate::predict::DEFAULT_POOL,
            ai_local_url: crate::ai::DEFAULT_LOCAL_URL.to_owned(),
            ai_local_model: String::new(),
            ai_web_url: String::new(),
            ai_web_model: String::new(),
            ai_embed_model: String::new(),
            ai_local_dir: String::new(),
            ai_blocked: crate::ai::DEFAULT_BLOCKED.to_owned(),
            ai_web_confirmed: false,
        }
    }
}

const K_APPEARANCE: &str = "appearance";
const K_PRIVATE: &str = "private_mode";
const K_SEARCH: &str = "search_template";
const K_HOME: &str = "homepage";
const K_RESTORE: &str = "restore_last_page";
const K_LAST_URL: &str = "last_url";
const K_AI: &str = "ai_mode";
const K_COMPILER: &str = "compiler_enabled";
const K_BUDGET: &str = "script_budget_kb";
const K_POOL: &str = "prerender_pool";
const K_AI_LOCAL_URL: &str = "ai_local_url";
const K_AI_LOCAL_MODEL: &str = "ai_local_model";
const K_AI_WEB_URL: &str = "ai_web_url";
const K_AI_WEB_MODEL: &str = "ai_web_model";
const K_AI_EMBED_MODEL: &str = "ai_embed_model";
const K_AI_LOCAL_DIR: &str = "ai_local_dir";
const K_AI_BLOCKED: &str = "ai_blocked";
const K_AI_WEB_OK: &str = "ai_web_confirmed";

impl Settings {
    /// Startet Yul den Lokal-Endpunkt selbst (heruntergeladenes Modell, Endpunkt unverändert)?
    pub fn local_managed(&self) -> bool {
        !self.ai_local_dir.trim().is_empty() && self.ai_local_url.trim().trim_end_matches('/') == crate::localai::chat_url()
    }

    pub fn load(store: &Store) -> Result<Self> {
        let d = Self::default();
        let get = |k: &str| store.get_setting(k);
        Ok(Self {
            appearance: get(K_APPEARANCE)?.map_or(d.appearance, |v| Appearance::parse(&v)),
            private_mode: get(K_PRIVATE)?.map_or(d.private_mode, |v| v == "1"),
            search_template: get(K_SEARCH)?
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(d.search_template),
            homepage: get(K_HOME)?.unwrap_or(d.homepage),
            restore_last_page: get(K_RESTORE)?.map_or(d.restore_last_page, |v| v == "1"),
            last_url: get(K_LAST_URL)?.unwrap_or(d.last_url),
            ai_mode: get(K_AI)?.map_or(d.ai_mode, |v| AiMode::parse(&v)),
            compiler_enabled: get(K_COMPILER)?.map_or(d.compiler_enabled, |v| v == "1"),
            script_budget_kb: get(K_BUDGET)?
                .and_then(|v| v.parse().ok())
                .unwrap_or(d.script_budget_kb),
            prerender_pool: get(K_POOL)?
                .and_then(|v| v.parse::<u8>().ok())
                .map_or(d.prerender_pool, |n| n.min(crate::predict::MAX_POOL)),
            ai_local_url: get(K_AI_LOCAL_URL)?.filter(|s| !s.trim().is_empty()).unwrap_or(d.ai_local_url),
            ai_local_model: get(K_AI_LOCAL_MODEL)?.unwrap_or(d.ai_local_model),
            ai_web_url: get(K_AI_WEB_URL)?.unwrap_or(d.ai_web_url),
            ai_web_model: get(K_AI_WEB_MODEL)?.unwrap_or(d.ai_web_model),
            ai_embed_model: get(K_AI_EMBED_MODEL)?.unwrap_or(d.ai_embed_model),
            ai_local_dir: get(K_AI_LOCAL_DIR)?.unwrap_or(d.ai_local_dir),
            ai_blocked: get(K_AI_BLOCKED)?.unwrap_or(d.ai_blocked),
            ai_web_confirmed: get(K_AI_WEB_OK)?.is_some_and(|v| v == "1"),
        })
    }

    /// Speichert alles außer `last_url` – die schreibt [`Self::save_last_url`] in den Speicher
    /// für Surf-Daten (im Inkognito-Modus nur im Arbeitsspeicher).
    pub fn save(&self, store: &Store) -> Result<()> {
        store.set_setting(K_APPEARANCE, self.appearance.as_str())?;
        store.set_setting(K_PRIVATE, if self.private_mode { "1" } else { "0" })?;
        store.set_setting(K_SEARCH, &self.search_template)?;
        store.set_setting(K_HOME, &self.homepage)?;
        store.set_setting(K_RESTORE, if self.restore_last_page { "1" } else { "0" })?;
        store.set_setting(K_AI, self.ai_mode.as_str())?;
        store.set_setting(K_COMPILER, if self.compiler_enabled { "1" } else { "0" })?;
        store.set_setting(K_BUDGET, &self.script_budget_kb.to_string())?;
        store.set_setting(K_POOL, &self.prerender_pool.to_string())?;
        store.set_setting(K_AI_LOCAL_URL, &self.ai_local_url)?;
        store.set_setting(K_AI_LOCAL_MODEL, &self.ai_local_model)?;
        store.set_setting(K_AI_WEB_URL, &self.ai_web_url)?;
        store.set_setting(K_AI_WEB_MODEL, &self.ai_web_model)?;
        store.set_setting(K_AI_EMBED_MODEL, &self.ai_embed_model)?;
        store.set_setting(K_AI_LOCAL_DIR, &self.ai_local_dir)?;
        store.set_setting(K_AI_BLOCKED, &self.ai_blocked)?;
        store.set_setting(K_AI_WEB_OK, if self.ai_web_confirmed { "1" } else { "0" })?;
        Ok(())
    }

    /// Speichert nur die zuletzt geöffnete Seite (wird bei jeder Navigation aufgerufen).
    pub fn save_last_url(&mut self, store: &Store, url: &str) -> Result<()> {
        if self.last_url != url {
            self.last_url = url.to_owned();
            store.set_setting(K_LAST_URL, url)?;
        }
        Ok(())
    }

    /// Welche URL beim Start geladen wird (`None` = leere Seite).
    pub fn start_url(&self) -> Option<&str> {
        if self.restore_last_page && !self.last_url.is_empty() {
            Some(&self.last_url)
        } else if !self.homepage.trim().is_empty() {
            Some(self.homepage.trim())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_then_roundtrip() -> Result<()> {
        let store = Store::open_in_memory()?;
        let mut s = Settings::load(&store)?;
        assert_eq!(s, Settings::default());
        assert_eq!(s.start_url(), None);
        assert!(s.private_mode, "Inkognito ist Standard");

        assert_eq!(s.appearance, Appearance::Dark, "dunkel ist Standard");
        s.appearance = Appearance::System;
        s.private_mode = false;
        s.homepage = "https://example.com/".into();
        s.ai_mode = AiMode::Local;
        s.compiler_enabled = false;
        s.script_budget_kb = 250;
        s.prerender_pool = 0;
        s.ai_web_url = "https://api.example.com/v1".into();
        s.ai_blocked = "bank.test".into();
        s.ai_web_confirmed = true;
        s.save(&store)?;
        let loaded = Settings::load(&store)?;
        assert_eq!(loaded, s);
        assert_eq!(loaded.start_url(), Some("https://example.com/"));
        Ok(())
    }

    #[test]
    fn save_leaves_last_url_to_browsing_store() -> Result<()> {
        // Einstellungen und Surf-Daten können in verschiedenen Datenbanken liegen (Inkognito).
        let (profile, browsing) = (Store::open_in_memory()?, Store::open_in_memory()?);
        let mut s = Settings::load(&profile)?;
        s.save_last_url(&browsing, "https://last.test/")?;
        s.save(&profile)?;
        assert_eq!(Settings::load(&profile)?.last_url, "");
        assert_eq!(Settings::load(&browsing)?.last_url, "https://last.test/");
        Ok(())
    }

    #[test]
    fn last_url_wins_when_restoring() {
        let s = Settings {
            homepage: "https://home.test/".into(),
            last_url: "https://last.test/".into(),
            ..Settings::default()
        };
        assert_eq!(s.start_url(), Some("https://last.test/"));
        let s = Settings { restore_last_page: false, ..s };
        assert_eq!(s.start_url(), Some("https://home.test/"));
    }
}
