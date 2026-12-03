//! Einstellungen von Lenny. Liegen als Key/Value in der SQLite-Datei.

use anyhow::Result;

use crate::store::Store;

/// Standard-Suchmaschine. `{}` wird durch die kodierte Anfrage ersetzt.
pub const DEFAULT_SEARCH: &str = "https://duckduckgo.com/?q={}";

/// Stellung des KI-Schalters (Punkt 5). Ab Phase 6 wirksam; bis dahin immer `Off`.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_template: DEFAULT_SEARCH.to_owned(),
            homepage: String::new(),
            restore_last_page: true,
            last_url: String::new(),
            ai_mode: AiMode::Off,
            compiler_enabled: true,
            script_budget_kb: crate::compiler::DEFAULT_SCRIPT_BUDGET_KB,
            prerender_pool: crate::predict::DEFAULT_POOL,
        }
    }
}

const K_SEARCH: &str = "search_template";
const K_HOME: &str = "homepage";
const K_RESTORE: &str = "restore_last_page";
const K_LAST_URL: &str = "last_url";
const K_AI: &str = "ai_mode";
const K_COMPILER: &str = "compiler_enabled";
const K_BUDGET: &str = "script_budget_kb";
const K_POOL: &str = "prerender_pool";

impl Settings {
    pub fn load(store: &Store) -> Result<Self> {
        let d = Self::default();
        let get = |k: &str| store.get_setting(k);
        Ok(Self {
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
        })
    }

    pub fn save(&self, store: &Store) -> Result<()> {
        store.set_setting(K_SEARCH, &self.search_template)?;
        store.set_setting(K_HOME, &self.homepage)?;
        store.set_setting(K_RESTORE, if self.restore_last_page { "1" } else { "0" })?;
        store.set_setting(K_LAST_URL, &self.last_url)?;
        store.set_setting(K_AI, self.ai_mode.as_str())?;
        store.set_setting(K_COMPILER, if self.compiler_enabled { "1" } else { "0" })?;
        store.set_setting(K_BUDGET, &self.script_budget_kb.to_string())?;
        store.set_setting(K_POOL, &self.prerender_pool.to_string())?;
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

        s.homepage = "https://example.com/".into();
        s.ai_mode = AiMode::Local;
        s.compiler_enabled = false;
        s.script_budget_kb = 250;
        s.prerender_pool = 0;
        s.save(&store)?;
        let loaded = Settings::load(&store)?;
        assert_eq!(loaded, s);
        assert_eq!(loaded.start_url(), Some("https://example.com/"));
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
