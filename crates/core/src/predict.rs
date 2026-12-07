//! Vorhersage der nächsten Seite (Punkt 2) – immer lokal, kein LLM.
//!
//! - **Modell:** Häufigkeiten aus dem eigenen Verlauf: `(Domain der aktuellen Seite,
//!   Tageszeit) → nächste URL` (Tabelle `transitions`) und `aktuelle Seite → nächste URL`
//!   (Tabelle `page_transitions`, siehe [`Store::record_transition`]); es zählt der höhere
//!   Wert. Die Domain allein verteilt sich auf großen Seiten auf zu viele Ziele.
//! - **Live-Signale:** Maus verharrt über einem Link, Link im sichtbaren Bereich,
//!   Omnibox-Eingabe passt zu einem Verlaufseintrag.
//! - **Score** = `1 − (1 − Modell) × (1 − Signal)`. Abweichung von der SPEC („Modell ×
//!   Signal“): beim Produkt würde ein nie besuchter Link selbst bei langem Verharren nie
//!   vorgeladen. So reicht ein starkes Signal allein, der Verlauf macht es wahrscheinlicher.
//!   Vorgeladen wird ab [`THRESHOLD`].
//!
//! [`Store::record_transition`]: crate::Store::record_transition

use crate::Store;
use crate::compiler::party::site_of_url;

/// Ab diesem Score wird vorgeladen.
pub const THRESHOLD: f64 = 0.6;

/// Höchstens so viele Seiten gleichzeitig vorgeladen (Einstellung 0–4).
pub const DEFAULT_POOL: u8 = 2;
pub const MAX_POOL: u8 = 4;

/// Live-Signal aus Seite oder Omnibox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Maus > 150 ms über dem Link.
    Hover,
    /// Eingabe in der Omnibox passt zu diesem Verlaufseintrag (bester Vorschlag).
    Omnibox,
    /// Link liegt im sichtbaren Bereich.
    Visible,
}

impl Signal {
    pub fn weight(self) -> f64 {
        match self {
            Signal::Hover | Signal::Omnibox => 0.6,
            Signal::Visible => 0.15,
        }
    }
}

/// Tageszeit in vier Abschnitten (Nacht, Morgen, Mittag, Abend) aus der lokalen Stunde.
pub fn hour_bucket(hour: u32) -> u8 {
    (hour.min(23) / 6) as u8
}

pub fn score(model: f64, signal: f64) -> f64 {
    let (m, s) = (model.clamp(0.0, 1.0), signal.clamp(0.0, 1.0));
    1.0 - (1.0 - m) * (1.0 - s)
}

/// Wörter, bei denen schon das Laden etwas auslösen kann – solche URLs nie vorladen.
const ACTION_WORDS: &[&str] = &[
    "logout", "log-out", "log_out", "signout", "sign-out", "sign_out", "abmelden", "delete",
    "remove", "unsubscribe", "buy", "checkout", "confirm", "purchase", "order", "pay",
    "cart", "warenkorb", "kasse", "bestellen", "kaufen", "loeschen", "löschen",
];

/// Darf `url` vorgeladen werden? Nur http(s), keine Zugangsdaten in der URL, keine
/// Aktionswörter in Pfad oder Query.
pub fn is_safe(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    let tail = format!("{}?{}", u.path(), u.query().unwrap_or_default()).to_lowercase();
    !tail
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .any(|word| ACTION_WORDS.contains(&word))
}

/// URL ohne Fragment – `#abschnitt` ist dieselbe Seite.
pub fn normalize(url: &str) -> String {
    url.split('#').next().unwrap_or(url).to_owned()
}

/// Ein Kandidat zum Vorladen.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub url: String,
    pub score: f64,
}

/// Kandidaten für die Seite `current` (absteigend nach Score, nur ≥ [`THRESHOLD`]).
/// `signals`: Live-Signale (URL, Art); mehrere für dieselbe URL zählen mit dem stärksten.
pub fn candidates(store: &Store, current: &str, bucket: u8, signals: &[(String, Signal)]) -> Vec<Candidate> {
    let here = normalize(current);
    let mut model = site_of_url(current)
        .and_then(|site| store.transition_probs(&site, bucket, 20).ok())
        .unwrap_or_default();
    for (url, p) in store.page_transition_probs(current, 20).unwrap_or_default() {
        match model.iter_mut().find(|(u, _)| normalize(u) == url) {
            Some(m) => m.1 = m.1.max(p),
            None => model.push((url, p)),
        }
    }

    let mut out: Vec<Candidate> = Vec::new();
    let mut consider = |url: &str, p: f64, s: f64| {
        let url = normalize(url);
        if url == here || !is_safe(&url) {
            return;
        }
        match out.iter_mut().find(|c| c.url == url) {
            Some(c) => c.score = c.score.max(score(p, s)),
            None => out.push(Candidate { url, score: score(p, s) }),
        }
    };
    for (url, sig) in signals {
        let p = model.iter().find(|(u, _)| normalize(u) == normalize(url)).map_or(0.0, |(_, p)| *p);
        let s = signals.iter().filter(|(u, _)| u == url).map(|(_, s)| s.weight()).fold(sig.weight(), f64::max);
        consider(url, p, s);
    }
    for (url, p) in &model {
        consider(url, *p, 0.0);
    }
    // Kleine Toleranz: 1 − (1 − 0) × (1 − 0,6) ist in f64 nicht exakt 0,6.
    out.retain(|c| c.score >= THRESHOLD - 1e-9);
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets() {
        assert_eq!(hour_bucket(0), 0);
        assert_eq!(hour_bucket(5), 0);
        assert_eq!(hour_bucket(6), 1);
        assert_eq!(hour_bucket(23), 3);
    }

    #[test]
    fn score_combines_without_zeroing() {
        assert!((score(0.0, 0.6) - 0.6).abs() < 1e-9, "Verharren allein reicht");
        assert!(score(0.0, Signal::Visible.weight()) < THRESHOLD, "nur sichtbar reicht nicht");
        assert!(score(0.55, Signal::Visible.weight()) >= THRESHOLD, "Verlauf + sichtbar reicht");
        assert!((score(1.0, 0.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn unsafe_urls() {
        assert!(is_safe("https://news.test/artikel/123"));
        assert!(is_safe("https://shop.test/produkt?farbe=rot"));
        assert!(!is_safe("https://site.test/logout"));
        assert!(!is_safe("https://site.test/account/sign-out?next=/"));
        assert!(!is_safe("https://shop.test/cart/add?id=5"));
        assert!(!is_safe("https://shop.test/x?action=delete&id=5"));
        assert!(!is_safe("https://user:pw@site.test/"));
        assert!(!is_safe("javascript:alert(1)"));
        assert!(!is_safe("ftp://site.test/"));
        // Wortgrenzen: "payment-info" enthält "pay" nicht als eigenes Wort … aber "pay" allein schon.
        assert!(is_safe("https://site.test/payload-docs"));
        assert!(!is_safe("https://site.test/pay"));
    }

    #[test]
    fn candidates_from_model_and_signals() {
        let store = Store::open_in_memory().unwrap();
        for _ in 0..9 {
            store.record_transition("https://news.test/", "https://news.test/sport", 2).unwrap();
        }
        store.record_transition("https://news.test/", "https://news.test/wetter", 2).unwrap();

        // Ohne Signal: sport hat 9/11 ≈ 0,82 → vorladen; wetter 1/11 nicht.
        let c = candidates(&store, "https://news.test/", 2, &[]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].url, "https://news.test/sport");

        // Andere Tageszeit: das Domain-Modell schweigt, das Seiten-Modell nicht – aber nur
        // für genau diese Seite.
        assert_eq!(candidates(&store, "https://news.test/", 3, &[]), c);
        assert!(candidates(&store, "https://news.test/politik", 3, &[]).is_empty());

        // Verharren über einem unbekannten Link reicht; die aktuelle Seite und Aktionen nie.
        let sig = vec![
            ("https://other.test/a#x".to_owned(), Signal::Hover),
            ("https://news.test/#top".to_owned(), Signal::Hover),
            ("https://news.test/logout".to_owned(), Signal::Hover),
            ("https://news.test/wetter".to_owned(), Signal::Visible),
        ];
        let c = candidates(&store, "https://news.test/", 2, &sig);
        let urls: Vec<&str> = c.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(urls, ["https://news.test/sport", "https://other.test/a"]);
    }

    #[test]
    fn candidates_per_page() {
        let store = Store::open_in_memory().unwrap();
        // Auf der Domain verteilt sich alles, aber von /start geht es immer zu /mail.
        for i in 0..10 {
            store.record_transition(&format!("https://web.test/artikel/{i}"), &format!("https://web.test/x{i}"), 1).unwrap();
        }
        for _ in 0..2 {
            store.record_transition("https://web.test/start", "https://web.test/mail", 1).unwrap();
        }
        // Seite: 2/3 ≥ 0,6, Domain: 2/13 – zu jeder Tageszeit, nur von /start.
        let c = candidates(&store, "https://web.test/start#oben", 3, &[]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].url, "https://web.test/mail");
        assert!((c[0].score - 2.0 / 3.0).abs() < 1e-9);
        assert!(candidates(&store, "https://web.test/artikel/1", 1, &[]).is_empty());
    }
}
