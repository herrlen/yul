//! Omnibox: entscheidet, ob eine Eingabe eine URL, eine Suche oder eine KI-Frage ist.

use url::Url;

/// Ergebnis der Omnibox-Auswertung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// Direkt ladbare URL.
    Url(String),
    /// Suchanfrage (noch nicht in eine URL übersetzt).
    Search(String),
    /// Eingabe mit `?`-Präfix: Frage zur aktuellen Seite (KI, Phase 6).
    Question(String),
}

/// Schemata, die wir direkt laden. Alles andere (z. B. `localhost:3000`, das `url`
/// als Schema `localhost` parsen würde) wird als Host behandelt.
const DIRECT_SCHEMES: &[&str] = &["http", "https", "file", "about", "data"];

/// Wertet eine Omnibox-Eingabe aus. Gibt `None` für leere Eingaben zurück.
pub fn resolve(input: &str) -> Option<Resolved> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    if let Some(q) = input.strip_prefix('?') {
        let q = q.trim();
        return (!q.is_empty()).then(|| Resolved::Question(q.to_owned()));
    }

    if let Some(url) = explicit_url(input) {
        return Some(Resolved::Url(url));
    }

    if input.chars().any(char::is_whitespace) {
        return Some(Resolved::Search(input.to_owned()));
    }

    if let Some(url) = host_like(input) {
        return Some(Resolved::Url(url));
    }

    Some(Resolved::Search(input.to_owned()))
}

/// Baut aus einer Suchanfrage die URL. `{}` im Template wird durch die kodierte Anfrage ersetzt.
pub fn search_url(template: &str, query: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    if template.contains("{}") {
        template.replace("{}", &encoded)
    } else {
        format!("{template}{encoded}")
    }
}

/// Löst eine Eingabe vollständig in eine ladbare URL auf (Fragen werden – solange die KI
/// aus ist – als Suche behandelt).
pub fn to_url(input: &str, search_template: &str) -> Option<String> {
    Some(match resolve(input)? {
        Resolved::Url(u) => u,
        Resolved::Search(q) | Resolved::Question(q) => search_url(search_template, &q),
    })
}

fn explicit_url(input: &str) -> Option<String> {
    let colon = input.find(':')?;
    let scheme = &input[..colon];
    if !DIRECT_SCHEMES.iter().any(|s| s.eq_ignore_ascii_case(scheme)) {
        return None;
    }
    Url::parse(input).ok().map(String::from)
}

fn host_like(input: &str) -> Option<String> {
    let parsed = Url::parse(&format!("http://{input}")).ok()?;
    let host = parsed.host()?;
    let local = match host {
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => true,
        url::Host::Domain(d) => {
            if d == "localhost" || d.ends_with(".localhost") {
                true
            } else if is_plausible_domain(d) {
                false
            } else {
                return None;
            }
        }
    };
    // Lokale Ziele ohne TLS, alles andere per HTTPS.
    let scheme = if local { "http" } else { "https" };
    Some(format!("{scheme}://{input}"))
        .and_then(|s| Url::parse(&s).ok())
        .map(String::from)
}

fn is_plausible_domain(d: &str) -> bool {
    let d = d.trim_end_matches('.');
    let Some((rest, tld)) = d.rsplit_once('.') else {
        return false;
    };
    if rest.is_empty() || rest.split('.').any(str::is_empty) {
        return false;
    }
    tld.starts_with("xn--") || (tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Option<Resolved> {
        Some(Resolved::Url(s.to_owned()))
    }
    fn search(s: &str) -> Option<Resolved> {
        Some(Resolved::Search(s.to_owned()))
    }

    #[test]
    fn empty_is_none() {
        assert_eq!(resolve("   "), None);
        assert_eq!(resolve("?  "), None);
    }

    #[test]
    fn explicit_urls() {
        assert_eq!(resolve("https://example.com"), url("https://example.com/"));
        assert_eq!(resolve("HTTP://Example.com/a?b=1"), url("http://example.com/a?b=1"));
        assert_eq!(resolve("about:blank"), url("about:blank"));
        assert_eq!(resolve("file:///C:/x.html"), url("file:///C:/x.html"));
    }

    #[test]
    fn bare_domains_get_https() {
        assert_eq!(resolve("example.com"), url("https://example.com/"));
        assert_eq!(resolve("spiegel.de/politik"), url("https://spiegel.de/politik"));
        assert_eq!(resolve("münchen.de"), url("https://xn--mnchen-3ya.de/"));
    }

    #[test]
    fn local_targets_get_http() {
        assert_eq!(resolve("localhost:3000"), url("http://localhost:3000/"));
        assert_eq!(resolve("192.168.0.1"), url("http://192.168.0.1/"));
        assert_eq!(resolve("app.localhost"), url("http://app.localhost/"));
    }

    #[test]
    fn searches() {
        assert_eq!(resolve("rust egui"), search("rust egui"));
        assert_eq!(resolve("hallo"), search("hallo"));
        assert_eq!(resolve("v1.2"), search("v1.2"));
        assert_eq!(resolve("example.com ist toll"), search("example.com ist toll"));
        assert_eq!(resolve("javascript:alert(1)"), search("javascript:alert(1)"));
    }

    #[test]
    fn questions() {
        assert_eq!(
            resolve("? worum geht es"),
            Some(Resolved::Question("worum geht es".into()))
        );
    }

    #[test]
    fn search_url_encoding() {
        assert_eq!(
            search_url("https://duckduckgo.com/?q={}", "a&b ü"),
            "https://duckduckgo.com/?q=a%26b+%C3%BC"
        );
        assert_eq!(search_url("https://x.test/?q=", "a"), "https://x.test/?q=a");
    }
}
