//! Filter für WKWebView (macOS).
//!
//! WebKit legt Requests nicht einzeln zur Entscheidung vor wie WebView2. Es nimmt nur vorab
//! kompilierte Inhaltsblocker-Regeln an (`WKContentRuleList`, JSON). Hier werden die
//! Netzwerkregeln der Filterlisten in dieses Format übersetzt. Kosmetik läuft auf dem Mac
//! wie überall über `COSMETIC_JS` und bleibt deshalb draußen. Das hält die Liste auch unter
//! WebKits Obergrenze.

use std::fs;
use std::path::PathBuf;

use adblock::content_blocking::CbType;
use adblock::lists::{FilterSet, ParseOptions};
use anyhow::{Result, anyhow};

use crate::CONSENT_JS;
use crate::lists::{ListStore, SOURCES, YUL_LIST};

/// So viele Regeln nimmt WebKit höchstens in einer Liste an.
pub const MAX_RULES: usize = 150_000;

/// Übersetzt die Netzwerkregeln der Listen ins WebKit-Format. Gibt das JSON-Array und die
/// Zahl der Regeln zurück.
pub fn rules_json<'a>(lists: impl IntoIterator<Item = &'a str>) -> Result<(String, usize)> {
    let mut set = FilterSet::new(true);
    for text in lists {
        let network: String = text.lines().filter(|l| !is_cosmetic(l)).flat_map(|l| [l, "\n"]).collect();
        set.add_filter_list(network, ParseOptions::default());
    }
    let (rules, _) = set.into_content_blocking().map_err(|()| anyhow!("Filterliste nicht im Debug-Modus"))?;
    // Ausnahmen (ignore-previous-rules) gelten nur für Regeln davor und müssen deshalb am Ende
    // stehen. Wird es zu viel, fallen Sperrregeln weg, nie Ausnahmen.
    let (mut rules, exceptions): (Vec<_>, Vec<_>) =
        rules.into_iter().partition(|r| !matches!(r.action.typ, CbType::IgnorePreviousRules));
    rules.retain(|r| !matches!(r.action.typ, CbType::CssDisplayNone));
    // Eine Regel Platz lassen für die Ausnahme „vollständig laden“.
    let room = MAX_RULES.saturating_sub(exceptions.len() + 1);
    if rules.len() > room {
        log::warn!("WebKit-Filter: {} von {} Regeln passen", room, rules.len());
        rules.truncate(room);
    }
    rules.extend(exceptions);
    Ok((serde_json::to_string(&rules)?, rules.len()))
}

/// Kosmetische Regeln (`##`, `#@#`, `#?#`, `#$#`, `#%#`, …).
fn is_cosmetic(line: &str) -> bool {
    line.contains("##") || line.contains("#@") || line.contains("#?#") || line.contains("#$#") || line.contains("#%#")
}

/// Hängt eine Ausnahme an die Regeln: Gehört die Seite oben im Fenster zu einer dieser Sites
/// („vollständig laden“), greift keine Regel davor.
pub fn with_full_load_exceptions(rules: &str, sites: &[String]) -> String {
    let rules = rules.trim_end();
    let Some(body) = rules.strip_suffix(']') else { return rules.to_owned() };
    if sites.is_empty() {
        return rules.to_owned();
    }
    let top: Vec<String> = sites.iter().map(|s| top_url_pattern(s)).collect();
    let rule = serde_json::json!({
        "trigger": { "url-filter": ".*", "if-top-url": top },
        "action": { "type": "ignore-previous-rules" },
    });
    let sep = if body.trim_end().ends_with('[') { "" } else { "," };
    format!("{body}{sep}{rule}]")
}

/// Muster für `if-top-url`: die Site selbst und alle Subdomains. WebKits Regex-Teilmenge kennt
/// kein `|`, deshalb ein Muster je Site.
fn top_url_pattern(site: &str) -> String {
    let mut p = String::from("^https?://([a-z0-9-]+\\.)*");
    for c in site.to_ascii_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' | '-' => p.push(c),
            // Punkt und alles, was bei Sites aus der PSL-Auswertung nicht vorkommt: wörtlich.
            _ => {
                p.push('\\');
                p.push(c);
            }
        }
    }
    p.push_str("[/:]");
    p
}

impl ListStore {
    fn webkit_path(&self, built_at: u64) -> PathBuf {
        self.dir().join(format!("webkit-{built_at}.json"))
    }

    /// Die Regeln im WebKit-Format für den Listenstand `built_at`. Beim ersten Mal übersetzt
    /// (dauert einige Sekunden), danach aus dem Filterordner.
    pub fn webkit_rules(&self, built_at: u64) -> Result<String> {
        let path = self.webkit_path(built_at);
        if let Ok(json) = fs::read_to_string(&path) {
            return Ok(json);
        }
        let texts: Vec<String> = SOURCES.iter().filter_map(|s| fs::read_to_string(self.list_path(s.id)).ok()).collect();
        let (json, n) = rules_json(texts.iter().map(String::as_str).chain([YUL_LIST]))?;
        log::info!("WebKit-Filter: {n} Regeln übersetzt");
        // Ältere Stände wegräumen.
        if let Ok(dir) = fs::read_dir(self.dir()) {
            for e in dir.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("webkit-") && name.ends_with(".json") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, &json)?;
        fs::rename(&tmp, &path)?;
        Ok(json)
    }
}

/// Consent-Skript für Engines, die Skripte nicht je Seite an- und abschalten können
/// (WKWebView). Es läuft immer mit und prüft selbst, ob die Seite oben im Fenster zu einer
/// Site mit „vollständig laden“ gehört. In iframes nennt `location.ancestorOrigins` die Seite oben.
pub fn consent_script_except(sites: &[String]) -> String {
    if sites.is_empty() {
        return CONSENT_JS.to_owned();
    }
    let off = serde_json::to_string(sites).unwrap_or_else(|_| "[]".into());
    format!(
        "(() => {{\n  const off = {off};\n  let host = location.hostname;\n  try {{\n    const a = location.ancestorOrigins;\n    if (a && a.length) host = new URL(a[a.length - 1]).hostname;\n  }} catch (_) {{}}\n  if (off.some((s) => host === s || host.endsWith('.' + s))) return;\n{CONSENT_JS}\n}})();\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "[Adblock Plus 2.0]\n! Title: T\n||ads.example^\n||track.example^$third-party\n@@||ads.example/ok.js\n##.banner\nnews.test#@#.ad\nnews.test##+js(noop)\n";

    fn parse(json: &str) -> Vec<serde_json::Value> {
        serde_json::from_str(json).expect("gültiges JSON")
    }

    #[test]
    fn translates_network_rules_only() {
        let (json, n) = rules_json([LIST]).unwrap();
        let rules = parse(&json);
        assert_eq!(rules.len(), n);
        let types: Vec<&str> = rules.iter().map(|r| r["action"]["type"].as_str().unwrap()).collect();
        assert!(types.contains(&"block"), "{json}");
        assert!(!types.contains(&"css-display-none"), "Kosmetik gehört nicht hinein: {json}");
        assert!(json.contains("ads\\\\.example"), "{json}");
        // Ausnahmen stehen hinter allen Sperrregeln.
        let first_exception = types.iter().position(|t| *t == "ignore-previous-rules").expect("Ausnahme");
        assert!(types[first_exception..].iter().all(|t| *t == "ignore-previous-rules"), "{types:?}");
    }

    #[test]
    fn cosmetic_lines_are_recognised() {
        for l in ["##.ad", "x.de##.ad", "x.de#@#.ad", "x.de#?#.ad:has(a)", "x.de#$#.ad { }", "x.de##+js(noop)"] {
            assert!(is_cosmetic(l), "{l}");
        }
        for l in ["||ads.example^", "@@||x.de^$document", "/banner/*/img^"] {
            assert!(!is_cosmetic(l), "{l}");
        }
    }

    #[test]
    fn full_load_exception_goes_last() {
        let (json, n) = rules_json([LIST]).unwrap();
        assert_eq!(with_full_load_exceptions(&json, &[]), json);
        let out = with_full_load_exceptions(&json, &["spiegel.de".into(), "bbc.co.uk".into()]);
        let rules = parse(&out);
        assert_eq!(rules.len(), n + 1);
        let last = &rules[n];
        assert_eq!(last["action"]["type"], "ignore-previous-rules");
        assert_eq!(last["trigger"]["url-filter"], ".*");
        let top = last["trigger"]["if-top-url"].as_array().unwrap();
        assert_eq!(top[0], "^https?://([a-z0-9-]+\\.)*spiegel\\.de[/:]");
        assert_eq!(top[1], "^https?://([a-z0-9-]+\\.)*bbc\\.co\\.uk[/:]");
        // Leere Liste bleibt gültig.
        assert_eq!(parse(&with_full_load_exceptions("[]", &["a.de".into()])).len(), 1);
    }

    #[test]
    fn consent_script_checks_full_load_sites() {
        assert_eq!(consent_script_except(&[]), CONSENT_JS);
        let js = consent_script_except(&["spiegel.de".into()]);
        assert!(js.contains(r#"const off = ["spiegel.de"];"#), "{js}");
        assert!(js.contains("ancestorOrigins"));
        assert!(js.contains(CONSENT_JS));
    }

    /// Mit echten Listen: `YUL_LISTS=<Filterordner> cargo test -- --ignored real_lists`
    #[test]
    #[ignore]
    fn real_lists() -> Result<()> {
        let dir = std::env::var("YUL_LISTS")?;
        let t = std::time::Instant::now();
        let texts: Vec<String> =
            SOURCES.iter().filter_map(|s| fs::read_to_string(format!("{dir}/{}.txt", s.id)).ok()).collect();
        let (json, n) = rules_json(texts.iter().map(String::as_str).chain([YUL_LIST]))?;
        println!("{n} Regeln, {} KB, {} ms", json.len() / 1024, t.elapsed().as_millis());
        assert!(n > 1000 && n <= MAX_RULES);
        Ok(())
    }

    #[test]
    fn webkit_rules_are_cached() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("yul-webkit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = ListStore::new(&dir)?;
        fs::write(store.list_path("easylist"), LIST)?;
        fs::write(dir.join("webkit-1.json"), "alt")?;
        let json = store.webkit_rules(2)?;
        assert!(!parse(&json).is_empty());
        assert!(!dir.join("webkit-1.json").exists(), "alter Stand bleibt liegen");
        // Zweiter Aufruf liest die Datei.
        fs::write(dir.join("webkit-2.json"), "[]")?;
        assert_eq!(store.webkit_rules(2)?, "[]");
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
