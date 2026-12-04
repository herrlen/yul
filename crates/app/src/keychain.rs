//! Geheimnisse in der OS-Keychain.
//!
//! Windows: Anmeldeinformationsverwaltung (generische Einträge „Yul/…“, nur für diesen
//! Windows-Benutzer lesbar).
//! - `Yul/cookie-master-key`: Schlüssel des Cookie-Master-Stores (beim ersten Start erzeugt).
//! - `Yul/ai-web-key`: API-Key für den KI-Web-Modus (optional).
//!
//! macOS: Schlüsselbund „Anmeldung“, generisches Passwort Dienst „Yul“, Account
//! `ai-web-key`. Weil Yul nur ad-hoc signiert ist, fragt macOS nach jedem Update einmal,
//! ob Yul den Eintrag lesen darf („Immer erlauben“). Deshalb wird der Key erst gelesen,
//! wenn die KI ihn braucht; [`has_ai_key`] prüft nur, ob es ihn gibt (ohne Rückfrage).
//! Der Cookie-Master-Store braucht auf dem Mac noch keinen festen Schlüssel – er dient dem
//! Wechsel zu Servo, und Servo gibt es dort noch nicht.

use anyhow::Result;
use yul_core::cookies::{CookieVault, KEY_LEN};

#[cfg(windows)]
const COOKIE_KEY: &str = "Yul/cookie-master-key";
#[cfg(windows)]
const AI_KEY: &str = "Yul/ai-web-key";
/// Yul hieß früher Lenny – alte Einträge werden beim ersten Lesen übernommen.
#[cfg(windows)]
const OLD_PREFIX: (&str, &str) = ("Yul/", "Lenny/");

/// Schlüssel lesen oder anlegen.
pub fn cookie_key() -> Result<[u8; KEY_LEN]> {
    #[cfg(windows)]
    {
        if let Some(blob) = win::read_migrating(COOKIE_KEY)? {
            let Ok(key) = <[u8; KEY_LEN]>::try_from(blob.as_slice()) else {
                anyhow::bail!("Schlüssel in der Anmeldeinformationsverwaltung hat die falsche Länge");
            };
            return Ok(key);
        }
        let key = CookieVault::generate_key();
        win::write(COOKIE_KEY, &key)?;
        log::info!("Neuer Schlüssel für den Cookie-Master-Store in der Anmeldeinformationsverwaltung");
        Ok(key)
    }
    #[cfg(not(windows))]
    {
        // Ohne Servo (Mac) gibt es keinen Engine-Wechsel – ein Sitzungsschlüssel genügt.
        Ok(CookieVault::generate_key())
    }
}

/// API-Key für den Web-Modus (`None` = keiner hinterlegt).
pub fn ai_key() -> Option<String> {
    #[cfg(windows)]
    {
        match win::read_migrating(AI_KEY) {
            Ok(Some(b)) => String::from_utf8(b).ok().filter(|s| !s.is_empty()),
            Ok(None) => None,
            Err(e) => {
                log::warn!("API-Key lesen: {e:#}");
                None
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        match mac::read(mac::AI_ACCOUNT) {
            Ok(Some(b)) => String::from_utf8(b).ok().filter(|s| !s.is_empty()),
            Ok(None) => None,
            Err(e) => {
                log::warn!("API-Key lesen: {e:#}");
                None
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}

/// Ist ein API-Key hinterlegt? Liest ihn auf dem Mac nicht (keine Rückfrage beim Start).
pub fn has_ai_key() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::exists(mac::AI_ACCOUNT)
    }
    #[cfg(not(target_os = "macos"))]
    {
        ai_key().is_some()
    }
}

/// API-Key speichern; leer = löschen.
pub fn set_ai_key(key: &str) -> Result<()> {
    #[cfg(windows)]
    {
        if key.is_empty() {
            // Auch den alten Lenny-Eintrag, sonst käme er beim nächsten Lesen zurück.
            win::delete(&AI_KEY.replacen(OLD_PREFIX.0, OLD_PREFIX.1, 1))?;
            win::delete(AI_KEY)
        } else {
            win::write(AI_KEY, key.as_bytes())
        }
    }
    #[cfg(target_os = "macos")]
    {
        if key.is_empty() { mac::delete(mac::AI_ACCOUNT) } else { mac::write(mac::AI_ACCOUNT, key.as_bytes()) }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = key;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Context, Result};
    use security_framework::item::{ItemClass, ItemSearchOptions};
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    const SERVICE: &str = "Yul";
    pub const AI_ACCOUNT: &str = "ai-web-key";
    /// `errSecItemNotFound`
    const NOT_FOUND: i32 = -25300;

    pub fn read(account: &str) -> Result<Option<Vec<u8>>> {
        match get_generic_password(SERVICE, account) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e).context("Schlüsselbund lesen"),
        }
    }

    /// Nur die Attribute abfragen – dafür fragt macOS nicht nach.
    pub fn exists(account: &str) -> bool {
        ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(account)
            .load_attributes(true)
            .search()
            .is_ok_and(|r| !r.is_empty())
    }

    pub fn write(account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password(SERVICE, account, secret).context("Schlüsselbund schreiben")
    }

    pub fn delete(account: &str) -> Result<()> {
        match delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(e) => Err(e).context("Schlüsselbund löschen"),
        }
    }
}

#[cfg(windows)]
mod win {
    use anyhow::{Context, Result};
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
        CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR};

    /// Lesen; fehlt der Eintrag, den gleichnamigen alten Lenny-Eintrag übernehmen.
    pub fn read_migrating(target: &str) -> Result<Option<Vec<u8>>> {
        if let Some(b) = read(target)? {
            return Ok(Some(b));
        }
        let (new, old) = super::OLD_PREFIX;
        let Some(b) = read(&target.replacen(new, old, 1))? else { return Ok(None) };
        write(target, &b)?;
        log::info!("Eintrag {target} aus der Lenny-Zeit übernommen");
        Ok(Some(b))
    }

    pub fn read(target: &str) -> Result<Option<Vec<u8>>> {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        match unsafe { CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut cred) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
            Err(e) => return Err(e).context("Anmeldeinformationsverwaltung lesen"),
        }
        // SAFETY: CredReadW hat bei Erfolg einen gültigen Eintrag geliefert; er wird unten freigegeben.
        let blob = unsafe {
            let c = &*cred;
            let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
            CredFree(cred as *const _);
            blob
        };
        Ok(Some(blob))
    }

    pub fn write(target: &str, secret: &[u8]) -> Result<()> {
        let mut name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut user: Vec<u16> = "Yul".encode_utf16().chain(Some(0)).collect();
        let mut blob = secret.to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: u32::try_from(blob.len()).context("Geheimnis zu lang")?,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.context("Anmeldeinformationsverwaltung schreiben")
    }

    pub fn delete(target: &str) -> Result<()> {
        match unsafe { CredDeleteW(&HSTRING::from(target), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(e) => Err(e).context("Anmeldeinformationsverwaltung löschen"),
        }
    }
}
