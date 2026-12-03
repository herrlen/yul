//! Stapel-Suche (Punkt 5, Funktion 3): natürliche Sprache über alle Snapshots.
//!
//! - Immer: Volltext (SQLite FTS5) über Titel, Adresse und Seitentext. Füllwörter fallen weg,
//!   Wörter werden grob auf ihren Stamm gekürzt („Preisen“ → `preis*`), Treffer mit mehr
//!   Wörtern stehen oben (bm25, Titel zählt fünffach).
//! - Zeitangaben („heute“, „gestern“, „vorgestern“, Wochentage, „letzte Woche“) filtern nach
//!   dem Zeitpunkt, an dem die Seite zuletzt angesehen wurde.
//! - Mit KI (Lokal/Web) zusätzlich Embeddings: [`hybrid`] mischt beide Ranglisten.

/// Wörter ohne Suchwert (deutsch und ein paar englische).
const STOPWORDS: &[&str] = &[
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "eines", "und", "oder",
    "mit", "von", "vom", "zu", "zum", "zur", "im", "in", "am", "an", "auf", "aus", "bei", "für", "fuer", "über",
    "ueber", "um", "nach", "seite", "seiten", "webseite", "wo", "was", "wie", "welche", "welcher", "welches", "ich",
    "mir", "mich", "hatte", "habe", "hab", "war", "ist", "sind", "es", "da", "dort", "etwas", "irgendwas", "so",
    "the", "a", "an", "of", "with", "page", "and", "or", "to", "letzte", "letzten", "letzter", "woche", "heute",
    "gestern", "vorgestern", "morgens", "abends", "mittags",
];

const WEEKDAYS: &[&str] = &["montag", "dienstag", "mittwoch", "donnerstag", "freitag", "samstag", "sonntag"];

const DAY_MS: i64 = 86_400_000;

/// Zeitraum in Unix-Millisekunden (Start inklusive, Ende exklusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// Zerlegte Suchanfrage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    /// Suchwörter (klein, ohne Füllwörter und Zeitangaben).
    pub terms: Vec<String>,
    pub range: Option<TimeRange>,
}

/// Anfrage zerlegen. `now_ms` = jetzt (UTC), `offset_min` = lokale Zeitzone (MEZ = 60).
pub fn parse(query: &str, now_ms: i64, offset_min: i32) -> Query {
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let offset = i64::from(offset_min) * 60_000;
    // Beginn des heutigen Tages (lokal), als UTC-Millisekunden.
    let today = (now_ms + offset).div_euclid(DAY_MS) * DAY_MS - offset;
    let day = |back: i64| TimeRange { start_ms: today - back * DAY_MS, end_ms: today - (back - 1) * DAY_MS };
    // 1970-01-01 war ein Donnerstag (Index 3, Montag = 0).
    let weekday_today = ((today + offset).div_euclid(DAY_MS) + 3).rem_euclid(7);

    let mut range = None;
    for (i, w) in words.iter().enumerate() {
        let r = match w.as_str() {
            "heute" => Some(day(0)),
            "gestern" => Some(day(1)),
            "vorgestern" => Some(day(2)),
            "woche" if i > 0 && words[i - 1].starts_with("letzte") => {
                Some(TimeRange { start_ms: today - 7 * DAY_MS, end_ms: today + DAY_MS })
            }
            w => WEEKDAYS.iter().position(|d| *d == w || format!("{d}s") == w).map(|d| {
                // Letzter solcher Tag, heute eingeschlossen.
                let back = (weekday_today - d as i64).rem_euclid(7);
                day(back)
            }),
        };
        if r.is_some() {
            range = r;
        }
    }
    let terms = words
        .into_iter()
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .filter(|w| !WEEKDAYS.iter().any(|d| *d == w || format!("{d}s") == *w))
        .filter(|w| w.chars().count() >= 2)
        .collect();
    Query { terms, range }
}

/// Grober Wortstamm: deutsche Endungen ab, mindestens 4 Zeichen bleiben.
pub fn stem(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    if chars.len() <= 4 {
        return word.to_owned();
    }
    for suffix in ["ungen", "innen", "ern", "en", "er", "es", "e", "n", "s"] {
        let s: Vec<char> = suffix.chars().collect();
        if chars.len() - s.len() >= 4 && chars.ends_with(&s) {
            return chars[..chars.len() - s.len()].iter().collect();
        }
    }
    word.to_owned()
}

/// FTS5-Ausdruck: jedes Wort als Präfix-Suche, mit ODER verknüpft (`None` = keine Wörter).
pub fn fts_query(terms: &[String]) -> Option<String> {
    let parts: Vec<String> = terms
        .iter()
        .map(|t| stem(t))
        .map(|t| t.chars().filter(|c| c.is_alphanumeric()).collect::<String>())
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

// --- Embeddings ------------------------------------------------------------------------

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na.sqrt() * nb.sqrt()) }
}

pub fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

pub fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// Unter dieser Ähnlichkeit zählt ein Embedding-Treffer nie.
pub const MIN_SIMILARITY: f32 = 0.2;
/// Embedding-Treffer zählen nur, wenn sie höchstens so weit hinter dem besten liegen.
/// Echte Modelle geben auch Unpassendem oft 0,3–0,4 – eine feste Schwelle taugt nicht.
pub const SIMILARITY_WINDOW: f32 = 0.12;

/// Volltext (`fts`: ID, bm25 – kleiner ist besser) und Embeddings (`sem`: ID, Kosinus)
/// zu einer Rangliste mischen. Beide Werte werden auf 0..1 gebracht.
pub fn hybrid(fts: &[(i64, f64)], sem: &[(i64, f32)]) -> Vec<i64> {
    use std::collections::HashMap;
    let mut score: HashMap<i64, f64> = HashMap::new();
    let best = fts.iter().map(|(_, r)| -r).fold(0.0f64, f64::max);
    for (id, r) in fts {
        let s = if best > 0.0 { (-r / best).clamp(0.0, 1.0) } else { 1.0 };
        *score.entry(*id).or_default() += 0.45 * s;
    }
    let best_sem = sem.iter().map(|(_, c)| *c).fold(f32::MIN, f32::max);
    for (id, c) in sem {
        if *c >= MIN_SIMILARITY && *c >= best_sem - SIMILARITY_WINDOW {
            let s = f64::from(1.0 - (best_sem - c) / SIMILARITY_WINDOW);
            *score.entry(*id).or_default() += 0.55 * s.clamp(0.05, 1.0);
        }
    }
    let mut ids: Vec<(i64, f64)> = score.into_iter().collect();
    ids.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ids.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mittwoch, 2026-12-02 12:00 UTC.
    const NOW: i64 = 1_796_212_800_000;

    #[test]
    fn natural_language_query() {
        let q = parse("die Seite mit den Hamburger Coworking-Preisen von Dienstag", NOW, 60);
        assert_eq!(q.terms, ["hamburger", "coworking", "preisen"]);
        let r = q.range.expect("Dienstag erkannt");
        // Dienstag, 2026-12-01, 00:00 MEZ = 2026-11-30 23:00 UTC.
        assert_eq!(r.start_ms, 1_796_079_600_000);
        assert_eq!(r.end_ms - r.start_ms, DAY_MS);
    }

    #[test]
    fn relative_days() {
        let today = parse("heute", NOW, 60).range.unwrap();
        assert!(today.start_ms <= NOW && NOW < today.end_ms);
        let yesterday = parse("gestern rezept", NOW, 60);
        assert_eq!(yesterday.terms, ["rezept"]);
        assert_eq!(yesterday.range.unwrap().end_ms, today.start_ms);
        // Heutiger Wochentag = heute.
        assert_eq!(parse("mittwoch", NOW, 60).range, Some(today));
        let week = parse("letzte Woche", NOW, 60).range.unwrap();
        assert_eq!(week.end_ms - week.start_ms, 8 * DAY_MS);
        assert_eq!(parse("rust buch", NOW, 60).range, None);
    }

    #[test]
    fn stems_and_fts() {
        assert_eq!(stem("preisen"), "preis");
        assert_eq!(stem("hamburger"), "hamburg");
        assert_eq!(stem("rust"), "rust");
        assert_eq!(stem("wohnungen"), "wohn");
        let terms = vec!["preisen".to_owned(), "c++".to_owned()];
        assert_eq!(fts_query(&terms).unwrap(), "\"preis\"* OR \"c\"*");
        assert_eq!(fts_query(&[]), None);
    }

    #[test]
    fn vectors() {
        let v = vec![0.5f32, -1.25, 3.0];
        assert_eq!(from_blob(&to_blob(&v)), v);
        assert!((cosine(&v, &v) - 1.0).abs() < 1e-6);
        assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
    }

    #[test]
    fn hybrid_ranking() {
        // 1: nur Volltext stark, 2: Volltext schwach + Embedding am besten,
        // 3: Embedding knapp dahinter, 4: Embedding weit dahinter (Rauschen echter Modelle).
        let fts = [(1, -10.0), (2, -2.0)];
        let sem = [(2, 0.72), (3, 0.65), (4, 0.45), (5, 0.1)];
        let ids = hybrid(&fts, &sem);
        assert_eq!(ids[0], 2);
        assert_eq!(ids[1], 1);
        assert!(ids.contains(&3));
        assert!(!ids.contains(&4), "zu weit hinter dem besten");
        assert!(!ids.contains(&5));
        // Nur Embeddings, alle schwach: der beste zählt trotzdem (über der Mindestgrenze).
        assert_eq!(hybrid(&[], &[(7, 0.28), (8, 0.1)]), vec![7]);
    }
}
