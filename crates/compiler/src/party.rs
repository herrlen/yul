//! Erst- vs. Drittanbieter: Vergleich über die registrierbare Domain (eTLD+1).

use url::Url;

/// Host einer URL in Kleinbuchstaben, nur für http(s).
pub fn host_of(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase())
}

/// Registrierbare Domain eines Hosts, z. B. `www.spiegel.de` → `spiegel.de`,
/// `a.b.example.co.uk` → `example.co.uk`. IPs und unbekannte Endungen bleiben unverändert.
pub fn site_of_host(host: &str) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<std::net::IpAddr>().is_ok() || !host.contains('.') {
        return host.to_owned();
    }
    psl::domain_str(host).unwrap_or(host).to_owned()
}

/// Gehört `other` erkennbar zum selben Betreiber wie `page`? Erfasst eigene CDNs wie
/// `chefkoch-cdn.de` zu `chefkoch.de` oder `bildstatic.de` zu `bild.de`.
/// Bewusst vorsichtig: Der Name der Seite muss am Anfang des anderen Namens stehen und
/// mindestens 4 Zeichen lang sein.
pub fn related_sites(other: &str, page: &str) -> bool {
    if other == page {
        return true;
    }
    let label = |site: &str| -> String {
        let suffix_len = psl::suffix_str(site).map_or(0, |s| s.len() + 1);
        site[..site.len().saturating_sub(suffix_len)].replace('-', "")
    };
    let (o, p) = (label(other), label(page));
    p.len() >= 4 && o.starts_with(&p)
}

pub fn site_of_url(url: &str) -> Option<String> {
    host_of(url).map(|h| site_of_host(&h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites() {
        assert_eq!(site_of_url("https://www.spiegel.de/x").as_deref(), Some("spiegel.de"));
        assert_eq!(site_of_url("https://a.b.example.co.uk/").as_deref(), Some("example.co.uk"));
        assert_eq!(site_of_url("http://localhost:3000/").as_deref(), Some("localhost"));
        assert_eq!(site_of_url("http://192.168.0.1/").as_deref(), Some("192.168.0.1"));
        assert_eq!(site_of_url("about:blank"), None);
        assert_eq!(site_of_url("data:text/html,hi"), None);
    }

    #[test]
    fn related() {
        assert!(related_sites("chefkoch-cdn.de", "chefkoch.de"));
        assert!(related_sites("bildstatic.de", "bild.de"));
        assert!(related_sites("wettercomassets.com", "wetter.com"));
        assert!(related_sites("spiegel.de", "spiegel.de"));
        assert!(!related_sites("criteo.net", "chefkoch.de"));
        assert!(!related_sites("webads.de", "web.de"), "zu kurzer Name");
        assert!(!related_sites("t-online.de", "tstat.net"));
    }
}
