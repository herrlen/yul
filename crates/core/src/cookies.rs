//! Cookie-Master-Store (Punkt 1): Lennys eigene Sitzungsverwaltung über beide Engines.
//!
//! Vor jedem Engine-Wechsel liest die Shell die Cookies der Domain aus der bisherigen Engine,
//! schreibt sie hierher und injiziert sie in die Ziel-Engine – so bleibt man eingeloggt.
//! Werte liegen AES-256-GCM-verschlüsselt in SQLite; der Schlüssel kommt aus der
//! OS-Keychain (Windows: Anmeldeinformationsverwaltung) und wird hier nur übergeben.

use std::collections::HashSet;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{Result, anyhow};

use crate::compiler::party::site_of_host;
use crate::store::{CookieRow, Store};

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SameSite {
    #[default]
    None,
    Lax,
    Strict,
}

impl SameSite {
    fn to_i64(self) -> i64 {
        match self {
            SameSite::None => 0,
            SameSite::Lax => 1,
            SameSite::Strict => 2,
        }
    }

    fn from_i64(v: i64) -> Self {
        match v {
            1 => SameSite::Lax,
            2 => SameSite::Strict,
            _ => SameSite::None,
        }
    }
}

/// Ein Cookie, wie es die Engines kennen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Mit führendem Punkt = gilt auch für Subdomains (wie in den Engines üblich).
    pub domain: String,
    pub path: String,
    /// Ablauf als Unix-Zeit in Sekunden; `None` = Sitzungs-Cookie.
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
}

impl Cookie {
    /// Registrierbare Domain, unter der das Cookie im Master-Store liegt.
    pub fn site(&self) -> String {
        site_of_host(&self.domain.trim_start_matches('.').to_ascii_lowercase())
    }

    /// Eindeutig pro Engine: Name, Domain und Pfad.
    pub fn key(&self) -> (String, String, String) {
        (self.name.clone(), self.domain.clone(), self.path.clone())
    }

    fn expired(&self, now: f64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }
}

/// Verschlüsselt und entschlüsselt Cookie-Werte für den Master-Store.
pub struct CookieVault {
    cipher: Aes256Gcm,
}

impl CookieVault {
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
        Self { cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key)) }
    }

    /// Neuer Zufallsschlüssel (beim ersten Start, landet in der OS-Keychain).
    pub fn generate_key() -> [u8; KEY_LEN] {
        Aes256Gcm::generate_key(&mut OsRng).into()
    }

    fn aad(c: &Cookie) -> Vec<u8> {
        // Name/Domain/Pfad liegen unverschlüsselt in der Datenbank, sind aber an den Wert gebunden:
        // Ein Wert lässt sich nicht unbemerkt einem anderen Cookie unterschieben.
        format!("{}\0{}\0{}", c.name, c.domain, c.path).into_bytes()
    }

    fn seal(&self, c: &Cookie) -> Result<Vec<u8>> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let aad = Self::aad(c);
        let ct = self
            .cipher
            .encrypt(&nonce, Payload { msg: c.value.as_bytes(), aad: &aad })
            .map_err(|_| anyhow!("Cookie verschlüsseln"))?;
        let mut out = nonce.to_vec();
        out.extend(ct);
        Ok(out)
    }

    fn open(&self, c: &Cookie, blob: &[u8]) -> Option<String> {
        if blob.len() < NONCE_LEN {
            return None;
        }
        let (nonce, ct) = blob.split_at(NONCE_LEN);
        let aad = Self::aad(c);
        let plain = self.cipher.decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad: &aad }).ok()?;
        String::from_utf8(plain).ok()
    }

    /// Ersetzt alle Cookies von `site` durch `cookies` (frisch aus der Engine gelesen).
    /// Gibt zurück, was vorher da war und jetzt fehlt – das wurde in der Engine gelöscht
    /// (z. B. beim Abmelden) und muss auch in der Ziel-Engine weg.
    pub fn replace_site(&self, store: &Store, site: &str, cookies: &[Cookie]) -> Result<Vec<Cookie>> {
        let before = self.site_cookies(store, site)?;
        let now_keys: HashSet<_> = cookies.iter().map(Cookie::key).collect();
        let removed = before.into_iter().filter(|c| !now_keys.contains(&c.key())).collect();
        let now = unix_now();
        let rows = cookies
            .iter()
            .filter(|c| c.site() == site && !c.expired(now))
            .map(|c| {
                Ok(CookieRow {
                    name: c.name.clone(),
                    domain: c.domain.clone(),
                    path: c.path.clone(),
                    value: self.seal(c)?,
                    expires: c.expires,
                    secure: c.secure,
                    http_only: c.http_only,
                    same_site: c.same_site.to_i64(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        store.replace_cookie_rows(site, &rows)?;
        Ok(removed)
    }

    /// Cookies von `site` (ohne abgelaufene). Nicht entschlüsselbare Einträge (anderer
    /// Schlüssel) werden übersprungen.
    pub fn site_cookies(&self, store: &Store, site: &str) -> Result<Vec<Cookie>> {
        let now = unix_now();
        Ok(store
            .cookie_rows(site)?
            .into_iter()
            .filter_map(|r| {
                let mut c = Cookie {
                    name: r.name,
                    value: String::new(),
                    domain: r.domain,
                    path: r.path,
                    expires: r.expires,
                    secure: r.secure,
                    http_only: r.http_only,
                    same_site: SameSite::from_i64(r.same_site),
                };
                c.value = self.open(&c, &r.value)?;
                (!c.expired(now)).then_some(c)
            })
            .collect())
    }
}

/// Teilt eine Cookie-Liste (z. B. alle Cookies einer Engine) nach registrierbarer Domain auf
/// und behält nur `site`.
pub fn for_site(cookies: Vec<Cookie>, site: &str) -> Vec<Cookie> {
    cookies.into_iter().filter(|c| c.site() == site).collect()
}

pub fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, value: &str, domain: &str) -> Cookie {
        Cookie {
            name: name.into(),
            value: value.into(),
            domain: domain.into(),
            path: "/".into(),
            expires: Some(unix_now() + 3600.0),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
        }
    }

    #[test]
    fn roundtrip_encrypted() -> Result<()> {
        let store = Store::open_in_memory()?;
        let vault = CookieVault::new(&CookieVault::generate_key());
        let sid = cookie("sid", "geheim-123", ".example.org");
        let removed = vault.replace_site(&store, "example.org", &[sid.clone(), cookie("x", "1", "www.example.org")])?;
        assert!(removed.is_empty());
        let back = vault.site_cookies(&store, "example.org")?;
        assert_eq!(back.len(), 2);
        assert!(back.contains(&sid));

        // Im Klartext steht der Wert nirgends in der Datenbank.
        let raw = store.cookie_rows("example.org")?;
        assert!(raw.iter().all(|r| !String::from_utf8_lossy(&r.value).contains("geheim")));

        // Anderer Schlüssel: nichts lesbar, aber auch kein Fehler.
        let other = CookieVault::new(&CookieVault::generate_key());
        assert!(other.site_cookies(&store, "example.org")?.is_empty());
        Ok(())
    }

    #[test]
    fn replace_reports_removed_and_skips_foreign_and_expired() -> Result<()> {
        let store = Store::open_in_memory()?;
        let vault = CookieVault::new(&CookieVault::generate_key());
        vault.replace_site(&store, "example.org", &[cookie("sid", "1", ".example.org"), cookie("pref", "a", ".example.org")])?;

        let mut old = cookie("old", "x", ".example.org");
        old.expires = Some(1.0);
        let fresh = [cookie("pref", "b", ".example.org"), cookie("fremd", "x", ".other.net"), old];
        let removed = vault.replace_site(&store, "example.org", &fresh)?;
        assert_eq!(removed.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["sid"]);
        let now: Vec<_> = vault.site_cookies(&store, "example.org")?;
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].value, "b");
        assert!(vault.site_cookies(&store, "other.net")?.is_empty());
        Ok(())
    }

    #[test]
    fn session_cookies_end_with_the_session() -> Result<()> {
        let store = Store::open_in_memory()?;
        let vault = CookieVault::new(&CookieVault::generate_key());
        let mut session = cookie("s", "1", "example.org");
        session.expires = None;
        vault.replace_site(&store, "example.org", &[session, cookie("p", "2", "example.org")])?;
        assert_eq!(store.cookie_count()?, 2);
        store.delete_session_cookies()?;
        assert_eq!(vault.site_cookies(&store, "example.org")?.len(), 1);
        store.clear_cookies()?;
        assert_eq!(store.cookie_count()?, 0);
        Ok(())
    }

    #[test]
    fn sites() {
        assert_eq!(cookie("a", "", ".www.Example.co.uk").site(), "example.co.uk");
        assert_eq!(cookie("a", "", "localhost").site(), "localhost");
        let all = vec![cookie("a", "", ".a.de"), cookie("b", "", "x.b.de")];
        assert_eq!(for_site(all, "b.de").len(), 1);
    }
}
