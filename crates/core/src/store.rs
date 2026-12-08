//! Persistenz: Verlauf und Einstellungen in einer SQLite-Datei.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::snapshot::Snapshot;

/// Aktuelle Schema-Version (PRAGMA user_version).
const SCHEMA_VERSION: i32 = 8;
/// So viel Seitentext kommt in den Suchindex (Zeichen).
const MAX_INDEX_CHARS: usize = 20_000;

pub struct Store {
    conn: Connection,
}

/// Zeile im Cookie-Master-Store; `value` ist Nonce + Chiffretext (siehe `cookies`).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieRow {
    pub name: String,
    pub domain: String,
    pub path: String,
    pub value: Vec<u8>,
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: i64,
}

/// Ein Eintrag im Verlauf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub last_visit_ms: i64,
}

impl Store {
    /// Öffnet (oder erstellt) die Datenbank unter `path`.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("SQLite-Datei {} öffnen", path.display()))?;
        Self::init(conn)
    }

    /// In-Memory-Datenbank (Tests, Fallback wenn das Datenverzeichnis fehlt).
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let version: i32 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version < 1 {
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS history (
                     url          TEXT PRIMARY KEY,
                     title        TEXT NOT NULL DEFAULT '',
                     visit_count  INTEGER NOT NULL DEFAULT 0,
                     last_visit   INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS history_last_visit ON history(last_visit DESC);
                 CREATE TABLE IF NOT EXISTS settings (
                     key   TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 );",
            )?;
        }
        if version < 2 {
            // Domains, auf denen der Seiten-Compiler aus ist („Diese Seite vollständig laden“).
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS full_load_sites (site TEXT PRIMARY KEY);",
            )?;
        }
        if version < 3 {
            // Stapel: geparkte Seiten (Punkt 4). Bilder liegen als Dateien daneben.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS snapshots (
                     id        INTEGER PRIMARY KEY AUTOINCREMENT,
                     url       TEXT NOT NULL,
                     title     TEXT NOT NULL DEFAULT '',
                     favicon   TEXT NOT NULL DEFAULT '',
                     scroll_x  REAL NOT NULL DEFAULT 0,
                     scroll_y  REAL NOT NULL DEFAULT 0,
                     forms     TEXT NOT NULL DEFAULT '[]',
                     engine    TEXT NOT NULL DEFAULT 'B',
                     created   INTEGER NOT NULL,
                     parked    INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS snapshots_parked ON snapshots(parked DESC);",
            )?;
        }
        if version < 4 {
            // Engine-Router: Lernliste. Cookie-Master-Store: Sitzungen über beide Engines.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS engine_sites (
                     site     TEXT PRIMARY KEY,
                     engine   TEXT NOT NULL,
                     updated  INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS cookies (
                     site       TEXT NOT NULL,
                     name       TEXT NOT NULL,
                     domain     TEXT NOT NULL,
                     path       TEXT NOT NULL,
                     value      BLOB NOT NULL,
                     expires    REAL,
                     secure     INTEGER NOT NULL DEFAULT 0,
                     http_only  INTEGER NOT NULL DEFAULT 0,
                     same_site  INTEGER NOT NULL DEFAULT 0,
                     updated    INTEGER NOT NULL,
                     PRIMARY KEY (name, domain, path)
                 );
                 CREATE INDEX IF NOT EXISTS cookies_site ON cookies(site);",
            )?;
        }
        if version < 5 {
            // Vorhersage (Punkt 2): von welcher Domain zu welcher Seite, je Tageszeit.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS transitions (
                     from_site  TEXT NOT NULL,
                     bucket     INTEGER NOT NULL,
                     to_url     TEXT NOT NULL,
                     count      INTEGER NOT NULL,
                     last       INTEGER NOT NULL,
                     PRIMARY KEY (from_site, bucket, to_url)
                 );",
            )?;
        }
        if version < 6 {
            // Stapel-Suche (Punkt 5): Volltext über Titel, Adresse, Seitentext (rowid = Snapshot-ID)
            // und Embeddings je Modell. Bestehende Einträge erst mal ohne Text.
            self.conn.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS snapshot_fts USING fts5(
                     title, url, text, tokenize = 'unicode61 remove_diacritics 2'
                 );
                 INSERT INTO snapshot_fts (rowid, title, url, text)
                     SELECT id, title, url, '' FROM snapshots
                     WHERE id NOT IN (SELECT rowid FROM snapshot_fts);
                 CREATE TABLE IF NOT EXISTS snapshot_vec (
                     id     INTEGER PRIMARY KEY,
                     model  TEXT NOT NULL,
                     vec    BLOB NOT NULL
                 );",
            )?;
        }
        if version < 7 {
            // Vorhersage pro Seite: die Domain allein verteilt sich auf großen Seiten auf zu
            // viele Ziele. Ohne Tageszeit, sonst wären es pro Seite zu wenige Daten.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS page_transitions (
                     from_url  TEXT NOT NULL,
                     to_url    TEXT NOT NULL,
                     count     INTEGER NOT NULL,
                     last      INTEGER NOT NULL,
                     PRIMARY KEY (from_url, to_url)
                 );",
            )?;
        }
        if version < 8 {
            // Stapel: Art der Seite, Besuche, Verweildauer. Kategorie leer = beim Lesen aus der
            // Adresse bestimmen (alte Einträge).
            self.conn.execute_batch(
                "ALTER TABLE snapshots ADD COLUMN category TEXT NOT NULL DEFAULT '';
                 ALTER TABLE snapshots ADD COLUMN visits INTEGER NOT NULL DEFAULT 1;
                 ALTER TABLE snapshots ADD COLUMN active_ms INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(())
    }

    // ---------- Verlauf ----------

    /// Zählt einen Besuch von `url`.
    pub fn record_visit(&self, url: &str) -> Result<()> {
        if !is_recordable(url) {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO history (url, visit_count, last_visit) VALUES (?1, 1, ?2)
             ON CONFLICT(url) DO UPDATE SET visit_count = visit_count + 1, last_visit = ?2",
            params![url, now_ms()],
        )?;
        Ok(())
    }

    /// Setzt den Titel einer bereits besuchten URL.
    pub fn set_title(&self, url: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE history SET title = ?2 WHERE url = ?1",
            params![url, title],
        )?;
        Ok(())
    }

    /// Vorschläge für die Omnibox: Treffer in URL oder Titel, Präfix-Treffer auf den Host zuerst,
    /// danach nach Häufigkeit und Aktualität.
    pub fn suggest(&self, query: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let esc = escape_like(&query.to_lowercase());
        let contains = format!("%{esc}%");
        let prefix = format!("{esc}%");
        let mut stmt = self.conn.prepare_cached(
            "SELECT url, title, visit_count, last_visit FROM history
             WHERE lower(url) LIKE ?1 ESCAPE '\\' OR lower(title) LIKE ?1 ESCAPE '\\'
             ORDER BY
               (lower(url) LIKE 'https://' || ?2 ESCAPE '\\'
                OR lower(url) LIKE 'http://' || ?2 ESCAPE '\\'
                OR lower(url) LIKE 'https://www.' || ?2 ESCAPE '\\'
                OR lower(url) LIKE 'http://www.' || ?2 ESCAPE '\\') DESC,
               visit_count DESC,
               last_visit DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![contains, prefix, limit as i64], |r| {
            Ok(HistoryEntry {
                url: r.get(0)?,
                title: r.get(1)?,
                visit_count: r.get(2)?,
                last_visit_ms: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Zuletzt besuchte Seiten, neueste zuerst (Dashboard: auch Seiten, die per Link-Klick
    /// im selben Eintrag aufgerufen wurden).
    pub fn recent_history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT url, title, visit_count, last_visit FROM history ORDER BY last_visit DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)?, visit_count: r.get(2)?, last_visit_ms: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Löscht den gesamten Verlauf (samt gelernter Übergänge für die Vorhersage).
    pub fn clear_history(&self) -> Result<()> {
        self.conn.execute_batch("DELETE FROM history; DELETE FROM transitions; DELETE FROM page_transitions;")?;
        Ok(())
    }

    // ---------- Vorhersage ----------

    /// Merkt sich: von `from` (Seite) ging es zu `to` – je Domain zur Tageszeit `bucket`
    /// und je Seite (ohne Tageszeit).
    pub fn record_transition(&self, from: &str, to: &str, bucket: u8) -> Result<()> {
        if !is_recordable(from) || !is_recordable(to) {
            return Ok(());
        }
        let Some(site) = crate::compiler::party::site_of_url(from) else { return Ok(()) };
        let to = crate::predict::normalize(to);
        if crate::predict::normalize(from) == to {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO transitions (from_site, bucket, to_url, count, last) VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(from_site, bucket, to_url) DO UPDATE SET count = count + 1, last = ?4",
            params![site, bucket, to, now_ms()],
        )?;
        self.conn.execute(
            "INSERT INTO page_transitions (from_url, to_url, count, last) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(from_url, to_url) DO UPDATE SET count = count + 1, last = ?3",
            params![crate::predict::normalize(from), to, now_ms()],
        )?;
        Ok(())
    }

    /// Die häufigsten Ziele von der Seite `from` (ohne Fragment), geschätzt wie
    /// [`Self::transition_probs`].
    pub fn page_transition_probs(&self, from: &str, limit: usize) -> Result<Vec<(String, f64)>> {
        let from = crate::predict::normalize(from);
        let total: i64 = self.conn.query_row(
            "SELECT coalesce(sum(count), 0) FROM page_transitions WHERE from_url = ?1",
            params![from],
            |r| r.get(0),
        )?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT to_url, count FROM page_transitions WHERE from_url = ?1
             ORDER BY count DESC, last DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![from, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let denom = (total + 1) as f64;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(u, c)| (u, c as f64 / denom))
            .collect())
    }

    /// Die häufigsten Ziele von `site` zur Tageszeit `bucket` mit geschätzter
    /// Wahrscheinlichkeit `count / (alle + 1)` – ein einzelner Besuch ist noch keine Gewissheit.
    pub fn transition_probs(&self, site: &str, bucket: u8, limit: usize) -> Result<Vec<(String, f64)>> {
        let total: i64 = self.conn.query_row(
            "SELECT coalesce(sum(count), 0) FROM transitions WHERE from_site = ?1 AND bucket = ?2",
            params![site, bucket],
            |r| r.get(0),
        )?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT to_url, count FROM transitions WHERE from_site = ?1 AND bucket = ?2
             ORDER BY count DESC, last DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![site, bucket, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let denom = (total + 1) as f64;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(u, c)| (u, c as f64 / denom))
            .collect())
    }

    pub fn history_len(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT count(*) FROM history", [], |r| r.get(0))?)
    }

    // ---------- Seiten-Compiler: Ausnahmen ----------

    pub fn full_load_sites(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT site FROM full_load_sites ORDER BY site")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_full_load(&self, site: &str, on: bool) -> Result<()> {
        if on {
            self.conn.execute("INSERT OR IGNORE INTO full_load_sites (site) VALUES (?1)", [site])?;
        } else {
            self.conn.execute("DELETE FROM full_load_sites WHERE site = ?1", [site])?;
        }
        Ok(())
    }

    // ---------- Snapshots (Stapel) ----------

    /// Legt einen neuen Stapel-Eintrag an und gibt seine ID zurück.
    pub fn create_snapshot(&self, url: &str, engine: char) -> Result<i64> {
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO snapshots (url, engine, created, parked, category) VALUES (?1, ?2, ?3, ?3, ?4)",
            params![url, engine.to_string(), now, crate::category::classify(url, "").key()],
        )?;
        let id = self.conn.last_insert_rowid();
        self.index_snapshot(id, "", url, Some(""))?;
        Ok(id)
    }

    /// Speichert den kompletten Zustand und setzt den Parkzeitpunkt auf jetzt.
    pub fn save_snapshot(&self, s: &Snapshot) -> Result<()> {
        self.conn.execute(
            "UPDATE snapshots SET url = ?2, title = ?3, favicon = ?4, scroll_x = ?5, scroll_y = ?6,
                 forms = ?7, engine = ?8, parked = ?9, category = ?10 WHERE id = ?1",
            params![
                s.id,
                s.url,
                s.title,
                s.favicon,
                s.scroll_x,
                s.scroll_y,
                s.forms,
                s.engine.to_string(),
                now_ms(),
                s.category.key()
            ],
        )?;
        self.index_snapshot(s.id, &s.title, &s.url, None)
    }

    /// Die Seite eines Eintrags hat sich geändert (Link geklickt, Titel geladen).
    pub fn set_snapshot_page(&self, id: i64, url: &str, title: &str) -> Result<()> {
        let old_url: Option<String> =
            self.conn.query_row("SELECT url FROM snapshots WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        self.conn.execute(
            "UPDATE snapshots SET url = ?2, title = ?3, parked = ?4 WHERE id = ?1",
            params![id, url, title, now_ms()],
        )?;
        // Andere Seite im selben Eintrag: alter Text und Embedding gelten nicht mehr, die Art
        // der Seite erst mal nach der Adresse (Hinweise aus der Seite kommen beim Parken).
        let moved = old_url.as_deref() != Some(url);
        if moved {
            self.conn.execute(
                "UPDATE snapshots SET category = ?2 WHERE id = ?1",
                params![id, crate::category::classify(url, "").key()],
            )?;
        }
        let text = if moved { Some("") } else { None };
        self.index_snapshot(id, title, url, text)
    }

    /// Suchindex eines Eintrags setzen. `text = None` lässt den Seitentext stehen.
    /// Ändert sich der Text, wird das Embedding verworfen (wird neu berechnet).
    pub fn index_snapshot(&self, id: i64, title: &str, url: &str, text: Option<&str>) -> Result<()> {
        let old: Option<String> =
            self.conn.query_row("SELECT text FROM snapshot_fts WHERE rowid = ?1", [id], |r| r.get(0)).optional()?;
        let text = text.map(|t| crate::ai::clip(t, MAX_INDEX_CHARS));
        let new_text = text.as_deref().or(old.as_deref()).unwrap_or("");
        if old.as_deref() != Some(new_text) {
            self.conn.execute("DELETE FROM snapshot_vec WHERE id = ?1", [id])?;
        }
        self.conn.execute("DELETE FROM snapshot_fts WHERE rowid = ?1", [id])?;
        self.conn.execute(
            "INSERT INTO snapshot_fts (rowid, title, url, text) VALUES (?1, ?2, ?3, ?4)",
            params![id, title, url, new_text],
        )?;
        Ok(())
    }

    /// Volltextsuche im Stapel: (ID, bm25 – kleiner ist besser). `range` filtert nach dem
    /// letzten Ansehen.
    pub fn search_snapshots(
        &self,
        fts: Option<&str>,
        range: Option<crate::search::TimeRange>,
        limit: usize,
    ) -> Result<Vec<(i64, f64)>> {
        let (start, end) = range.map_or((i64::MIN, i64::MAX), |r| (r.start_ms, r.end_ms));
        let rows = match fts {
            Some(q) => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT s.id, bm25(snapshot_fts, 5.0, 2.0, 1.0) AS rank
                     FROM snapshot_fts JOIN snapshots s ON s.id = snapshot_fts.rowid
                     WHERE snapshot_fts MATCH ?1 AND s.parked >= ?2 AND s.parked < ?3
                     ORDER BY rank LIMIT ?4",
                )?;
                let rows = stmt.query_map(params![q, start, end, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT id, 0.0 FROM snapshots WHERE parked >= ?1 AND parked < ?2 ORDER BY parked DESC LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![start, end, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    /// Einträge in genau dieser Reihenfolge (fehlende fallen weg).
    pub fn snapshots_by_ids(&self, ids: &[i64]) -> Result<Vec<Snapshot>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(s) = self.snapshot(*id)? {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// Einträge mit Seitentext, aber ohne Embedding für `model` (Titel, Adresse, Text).
    pub fn unembedded(&self, model: &str, limit: usize) -> Result<Vec<(i64, String, String, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.rowid, f.title, f.url, f.text FROM snapshot_fts f
             WHERE f.text != '' AND NOT EXISTS (SELECT 1 FROM snapshot_vec v WHERE v.id = f.rowid AND v.model = ?1)
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![model, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_embedding(&self, id: i64, model: &str, vec: &[f32]) -> Result<()> {
        // Nur, wenn es den Eintrag (noch) gibt.
        self.conn.execute(
            "INSERT INTO snapshot_vec (id, model, vec) SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM snapshots WHERE id = ?1)
             ON CONFLICT(id) DO UPDATE SET model = excluded.model, vec = excluded.vec",
            params![id, model, crate::search::to_blob(vec)],
        )?;
        Ok(())
    }

    pub fn embeddings(&self, model: &str) -> Result<Vec<(i64, Vec<f32>)>> {
        let mut stmt = self.conn.prepare_cached("SELECT id, vec FROM snapshot_vec WHERE model = ?1")?;
        let rows = stmt.query_map([model], |r| Ok((r.get(0)?, crate::search::from_blob(&r.get::<_, Vec<u8>>(1)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Wie viele Einträge haben Text bzw. ein Embedding für `model` (Debug-Panel).
    pub fn index_counts(&self, model: &str) -> Result<(i64, i64)> {
        let text: i64 = self.conn.query_row("SELECT count(*) FROM snapshot_fts WHERE text != ''", [], |r| r.get(0))?;
        let vec: i64 = self.conn.query_row("SELECT count(*) FROM snapshot_vec WHERE model = ?1", [model], |r| r.get(0))?;
        Ok((text, vec))
    }

    /// Eintrag wurde (wieder) angesehen – aus dem Stapel geholt oder neu geöffnet.
    pub fn add_snapshot_visit(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE snapshots SET visits = visits + 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Verweildauer eines Eintrags erhöhen.
    pub fn add_snapshot_time(&self, id: i64, ms: i64) -> Result<()> {
        self.conn.execute("UPDATE snapshots SET active_ms = active_ms + ?2 WHERE id = ?1", params![id, ms.max(0)])?;
        Ok(())
    }

    pub fn set_snapshot_parked_ms(&self, id: i64, ms: i64) -> Result<()> {
        self.conn.execute("UPDATE snapshots SET parked = ?2 WHERE id = ?1", params![id, ms])?;
        Ok(())
    }

    pub fn snapshot(&self, id: i64) -> Result<Option<Snapshot>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {SNAP_COLS} FROM snapshots WHERE id = ?1"), [id], snapshot_row)
            .optional()?)
    }

    /// Eintrag mit genau dieser URL (für „schon geparkt → wiederherstellen“).
    pub fn snapshot_by_url(&self, url: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT id FROM snapshots WHERE url = ?1 ORDER BY parked DESC LIMIT 1", [url], |r| r.get(0))
            .optional()?)
    }

    /// Stapel, zuletzt geparkte zuerst. `query` filtert nach Titel oder URL.
    pub fn list_snapshots(&self, query: &str, limit: usize) -> Result<Vec<Snapshot>> {
        let pat = format!("%{}%", escape_like(&query.trim().to_lowercase()));
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {SNAP_COLS} FROM snapshots
             WHERE lower(url) LIKE ?1 ESCAPE '\\' OR lower(title) LIKE ?1 ESCAPE '\\'
             ORDER BY parked DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![pat, limit as i64], snapshot_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn snapshot_ids(&self) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare("SELECT id FROM snapshots")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_snapshot(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM snapshots WHERE id = ?1", [id])?;
        self.conn.execute("DELETE FROM snapshot_fts WHERE rowid = ?1", [id])?;
        self.conn.execute("DELETE FROM snapshot_vec WHERE id = ?1", [id])?;
        Ok(())
    }

    /// IDs der Einträge, die länger als `max_age` nicht mehr angesehen wurden.
    pub fn expired_snapshots(&self, max_age: Duration) -> Result<Vec<i64>> {
        let cutoff = now_ms() - max_age.as_millis() as i64;
        let mut stmt = self.conn.prepare("SELECT id FROM snapshots WHERE parked < ?1")?;
        let rows = stmt.query_map([cutoff], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---------- Einstellungen (Key/Value) ----------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---------- Engine-Router: Lernliste ----------

    pub fn engine_sites(&self) -> Result<Vec<(String, char)>> {
        let mut stmt = self.conn.prepare("SELECT site, engine FROM engine_sites ORDER BY site")?;
        let rows = stmt.query_map([], |r| {
            let engine: String = r.get(1)?;
            Ok((r.get(0)?, engine.chars().next().unwrap_or('B')))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `None` entfernt den Eintrag.
    pub fn set_engine_site(&self, site: &str, engine: Option<char>) -> Result<()> {
        match engine {
            Some(e) => self.conn.execute(
                "INSERT INTO engine_sites (site, engine, updated) VALUES (?1, ?2, ?3)
                 ON CONFLICT(site) DO UPDATE SET engine = excluded.engine, updated = excluded.updated",
                params![site, e.to_string(), now_ms()],
            )?,
            None => self.conn.execute("DELETE FROM engine_sites WHERE site = ?1", [site])?,
        };
        Ok(())
    }

    pub fn clear_engine_sites(&self) -> Result<()> {
        self.conn.execute("DELETE FROM engine_sites", [])?;
        Ok(())
    }

    // ---------- Cookie-Master-Store (verschlüsselte Werte, siehe `cookies`) ----------

    pub fn cookie_rows(&self, site: &str) -> Result<Vec<CookieRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT name, domain, path, value, expires, secure, http_only, same_site
             FROM cookies WHERE site = ?1 ORDER BY domain, path, name",
        )?;
        let rows = stmt.query_map([site], |r| {
            Ok(CookieRow {
                name: r.get(0)?,
                domain: r.get(1)?,
                path: r.get(2)?,
                value: r.get(3)?,
                expires: r.get(4)?,
                secure: r.get(5)?,
                http_only: r.get(6)?,
                same_site: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Ersetzt alle Cookies von `site` in einem Rutsch.
    pub fn replace_cookie_rows(&self, site: &str, rows: &[CookieRow]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM cookies WHERE site = ?1", [site])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO cookies
                     (site, name, domain, path, value, expires, secure, http_only, same_site, updated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            let now = now_ms();
            for r in rows {
                stmt.execute(params![
                    site, r.name, r.domain, r.path, r.value, r.expires, r.secure, r.http_only, r.same_site, now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Sitzungs-Cookies enden mit der Sitzung (beim Start aufrufen); abgelaufene fliegen mit raus.
    pub fn delete_session_cookies(&self) -> Result<()> {
        let now = now_ms() as f64 / 1000.0;
        self.conn.execute("DELETE FROM cookies WHERE expires IS NULL OR expires <= ?1", [now])?;
        Ok(())
    }

    pub fn clear_cookies(&self) -> Result<()> {
        self.conn.execute("DELETE FROM cookies", [])?;
        Ok(())
    }

    pub fn cookie_count(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT count(*) FROM cookies", [], |r| r.get(0))?)
    }
}

const SNAP_COLS: &str =
    "id, url, title, favicon, scroll_x, scroll_y, forms, engine, created, parked, category, visits, active_ms";

fn snapshot_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Snapshot> {
    let engine: String = r.get(7)?;
    let url: String = r.get(1)?;
    let category = crate::category::Category::from_key(&r.get::<_, String>(10)?)
        .unwrap_or_else(|| crate::category::classify(&url, ""));
    Ok(Snapshot {
        id: r.get(0)?,
        url,
        title: r.get(2)?,
        favicon: r.get(3)?,
        scroll_x: r.get(4)?,
        scroll_y: r.get(5)?,
        forms: r.get(6)?,
        engine: engine.chars().next().unwrap_or('B'),
        created_ms: r.get(8)?,
        parked_ms: r.get(9)?,
        category,
        visits: r.get(11)?,
        active_ms: r.get(12)?,
    })
}

/// Nur echte Web-Adressen landen im Verlauf (keine about:/data:-Seiten).
fn is_recordable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_are_counted_and_titled() -> Result<()> {
        let s = Store::open_in_memory()?;
        s.record_visit("https://example.com/")?;
        s.record_visit("https://example.com/")?;
        s.set_title("https://example.com/", "Beispiel")?;
        s.record_visit("about:blank")?;
        let hits = s.suggest("exam", 5)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].visit_count, 2);
        assert_eq!(hits[0].title, "Beispiel");
        assert_eq!(s.history_len()?, 1);
        Ok(())
    }

    #[test]
    fn recent_history_newest_first() -> Result<()> {
        let s = Store::open_in_memory()?;
        for url in ["https://a.test/", "https://b.test/", "https://c.test/"] {
            s.record_visit(url)?;
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        s.record_visit("https://a.test/")?;
        let urls: Vec<String> = s.recent_history(2)?.into_iter().map(|h| h.url).collect();
        assert_eq!(urls, ["https://a.test/", "https://c.test/"]);
        Ok(())
    }

    #[test]
    fn host_prefix_ranks_first() -> Result<()> {
        let s = Store::open_in_memory()?;
        for _ in 0..5 {
            s.record_visit("https://news.example.org/rust")?;
        }
        s.record_visit("https://www.rust-lang.org/")?;
        let hits = s.suggest("rust", 5)?;
        assert_eq!(hits[0].url, "https://www.rust-lang.org/");
        assert_eq!(hits.len(), 2);
        Ok(())
    }

    #[test]
    fn title_search_and_like_escaping() -> Result<()> {
        let s = Store::open_in_memory()?;
        s.record_visit("https://a.test/")?;
        s.set_title("https://a.test/", "Coworking Hamburg Preise")?;
        assert_eq!(s.suggest("hamburg", 5)?.len(), 1);
        assert!(s.suggest("%", 5)?.is_empty());
        assert!(s.suggest("_", 5)?.is_empty());
        Ok(())
    }

    #[test]
    fn full_load_sites() -> Result<()> {
        let s = Store::open_in_memory()?;
        s.set_full_load("b.test", true)?;
        s.set_full_load("a.test", true)?;
        s.set_full_load("a.test", true)?;
        assert_eq!(s.full_load_sites()?, vec!["a.test", "b.test"]);
        s.set_full_load("a.test", false)?;
        assert_eq!(s.full_load_sites()?, vec!["b.test"]);
        Ok(())
    }

    #[test]
    fn settings_roundtrip() -> Result<()> {
        let s = Store::open_in_memory()?;
        assert_eq!(s.get_setting("x")?, None);
        s.set_setting("x", "1")?;
        s.set_setting("x", "2")?;
        assert_eq!(s.get_setting("x")?.as_deref(), Some("2"));
        Ok(())
    }

    #[test]
    fn transitions_by_site_and_bucket() -> Result<()> {
        let s = Store::open_in_memory()?;
        // Unterseiten derselben Domain zählen gemeinsam; Fragment und Selbst-Sprung nicht.
        s.record_transition("https://www.news.test/a", "https://news.test/b#oben", 1)?;
        s.record_transition("https://m.news.test/c", "https://news.test/b", 1)?;
        s.record_transition("https://news.test/b", "https://news.test/b#x", 1)?;
        s.record_transition("about:blank", "https://news.test/b", 1)?;
        s.record_transition("https://news.test/a", "https://other.test/", 2)?;
        let p = s.transition_probs("news.test", 1, 10)?;
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].0, "https://news.test/b");
        assert!((p[0].1 - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(s.transition_probs("news.test", 2, 10)?.len(), 1);
        // Pro Seite: nur Übergänge genau dieser Seite, Fragment egal.
        let p = s.page_transition_probs("https://www.news.test/a#x", 10)?;
        assert_eq!(p, [("https://news.test/b".to_owned(), 0.5)]);
        assert!(s.page_transition_probs("https://news.test/zzz", 10)?.is_empty());
        s.clear_history()?;
        assert!(s.transition_probs("news.test", 1, 10)?.is_empty());
        assert!(s.page_transition_probs("https://news.test/a", 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn reopen_keeps_data() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("yul-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("t.db");
        {
            let s = Store::open(&path)?;
            s.record_visit("https://example.com/")?;
        }
        let s = Store::open(&path)?;
        assert_eq!(s.history_len()?, 1);
        drop(s);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn snapshot_rows() -> Result<()> {
        let s = Store::open_in_memory()?;
        let a = s.create_snapshot("https://a.test/", 'B')?;
        let b = s.create_snapshot("https://coworking.test/preise", 'B')?;
        s.set_snapshot_page(b, "https://coworking.test/preise", "Coworking Hamburg – Preise")?;
        let mut snap = s.snapshot(a)?.unwrap();
        snap.scroll_y = 300.0;
        snap.forms = "[]".into();
        snap.title = "A".into();
        s.save_snapshot(&snap)?;
        assert_eq!(s.snapshot(a)?.unwrap().scroll_y, 300.0);
        // a wurde zuletzt geparkt → steht oben.
        s.set_snapshot_parked_ms(b, 1)?;
        let all = s.list_snapshots("", 10)?;
        assert_eq!(all.iter().map(|x| x.id).collect::<Vec<_>>(), vec![a, b]);
        assert_eq!(s.list_snapshots("hamburg", 10)?.len(), 1);
        assert_eq!(s.list_snapshots("%", 10)?.len(), 0);
        assert_eq!(s.snapshot_by_url("https://a.test/")?, Some(a));
        assert_eq!(s.expired_snapshots(Duration::from_secs(60))?, vec![b]);
        s.delete_snapshot(a)?;
        assert_eq!(s.snapshot_ids()?, vec![b]);
        Ok(())
    }

    #[test]
    fn snapshot_category_visits_time() -> Result<()> {
        use crate::category::Category;
        let s = Store::open_in_memory()?;
        let id = s.create_snapshot("https://www.youtube.com/watch?v=1", 'B')?;
        let snap = s.snapshot(id)?.unwrap();
        assert_eq!((snap.category, snap.visits, snap.active_ms), (Category::Video, 1, 0));
        s.add_snapshot_visit(id)?;
        s.add_snapshot_time(id, 90_000)?;
        s.add_snapshot_time(id, -5)?;
        // Link geklickt: neue Adresse, neue Art; Besuche und Zeit bleiben beim Eintrag.
        s.set_snapshot_page(id, "https://www.amazon.de/dp/1", "Produkt")?;
        let mut snap = s.snapshot(id)?.unwrap();
        assert_eq!((snap.category, snap.visits, snap.active_ms), (Category::Shopping, 2, 90_000));
        // Beim Parken mit Seitenhinweisen bestimmt.
        snap.category = Category::Blog;
        s.save_snapshot(&snap)?;
        assert_eq!(s.snapshot(id)?.unwrap().category, Category::Blog);
        // Alte Einträge ohne gespeicherte Art: aus der Adresse.
        s.conn.execute("UPDATE snapshots SET category = '' WHERE id = ?1", [id])?;
        assert_eq!(s.snapshot(id)?.unwrap().category, Category::Shopping);
        Ok(())
    }

    #[test]
    fn snapshot_search_and_embeddings() -> Result<()> {
        use crate::search::{TimeRange, fts_query, parse};
        let s = Store::open_in_memory()?;
        let a = s.create_snapshot("https://cowork.test/", 'B')?;
        s.set_snapshot_page(a, "https://cowork.test/", "Spaces in Hamburg")?;
        s.index_snapshot(a, "Spaces in Hamburg", "https://cowork.test/", Some("Der Tagespass kostet 25 Euro. Preise für Fixplätze …"))?;
        let b = s.create_snapshot("https://rezept.test/", 'B')?;
        s.index_snapshot(b, "Käsespätzle", "https://rezept.test/", Some("Zutaten: Mehl, Eier, Käse"))?;

        let q = parse("die Seite mit den Hamburger Coworking-Preisen", 0, 60);
        let hits = s.search_snapshots(fts_query(&q.terms).as_deref(), None, 10)?;
        assert_eq!(hits.first().map(|h| h.0), Some(a), "Stamm „preis“ und „hamburg“ treffen");
        // Umlaute/Diakritika egal.
        let hits = s.search_snapshots(fts_query(&["kasespatzle".into()]).as_deref(), None, 10)?;
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), vec![b]);
        // Zeitfilter.
        s.set_snapshot_parked_ms(b, 1_000)?;
        let old = TimeRange { start_ms: 0, end_ms: 2_000 };
        assert_eq!(s.search_snapshots(None, Some(old), 10)?.iter().map(|h| h.0).collect::<Vec<_>>(), vec![b]);

        // Embeddings: fehlend → gesetzt → bei neuem Text verworfen.
        assert_eq!(s.unembedded("m", 10)?.len(), 2);
        s.set_embedding(a, "m", &[1.0, 0.0])?;
        assert_eq!(s.unembedded("m", 10)?.len(), 1);
        assert_eq!(s.embeddings("m")?, vec![(a, vec![1.0, 0.0])]);
        assert_eq!(s.index_counts("m")?, (2, 1));
        s.index_snapshot(a, "Spaces in Hamburg", "https://cowork.test/", None)?;
        assert_eq!(s.embeddings("m")?.len(), 1, "Text gleich → Embedding bleibt");
        s.set_snapshot_page(a, "https://cowork.test/neu", "Neu")?;
        assert!(s.embeddings("m")?.is_empty(), "andere Seite → Embedding weg");
        s.delete_snapshot(b)?;
        assert!(s.search_snapshots(fts_query(&["zutaten".into()]).as_deref(), None, 10)?.is_empty());
        s.set_embedding(b, "m", &[1.0])?;
        assert!(s.embeddings("m")?.is_empty(), "gelöschter Eintrag bekommt kein Embedding");
        Ok(())
    }
}
