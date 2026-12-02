//! Schlüssel für den Cookie-Master-Store aus der OS-Keychain.
//!
//! Windows: Anmeldeinformationsverwaltung (generischer Eintrag „Lenny/cookie-master-key“,
//! nur für diesen Windows-Benutzer lesbar). Beim ersten Start wird ein Zufallsschlüssel erzeugt.

use anyhow::Result;
use lenny_core::cookies::{CookieVault, KEY_LEN};

#[cfg(windows)]
const TARGET: &str = "Lenny/cookie-master-key";

/// Schlüssel lesen oder anlegen.
pub fn cookie_key() -> Result<[u8; KEY_LEN]> {
    #[cfg(windows)]
    {
        if let Some(key) = win::read(TARGET)? {
            return Ok(key);
        }
        let key = CookieVault::generate_key();
        win::write(TARGET, &key)?;
        log::info!("Neuer Schlüssel für den Cookie-Master-Store in der Anmeldeinformationsverwaltung");
        Ok(key)
    }
    #[cfg(not(windows))]
    {
        // TODO(macOS): Schlüsselbund. Bis dahin gilt der Schlüssel nur für diese Sitzung.
        Ok(CookieVault::generate_key())
    }
}

#[cfg(windows)]
mod win {
    use anyhow::{Context, Result, bail};
    use lenny_core::cookies::KEY_LEN;
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR};

    pub fn read(target: &str) -> Result<Option<[u8; KEY_LEN]>> {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        match unsafe { CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut cred) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
            Err(e) => return Err(e).context("Anmeldeinformationsverwaltung lesen"),
        }
        // SAFETY: CredReadW hat bei Erfolg einen gültigen Eintrag geliefert; er wird unten freigegeben.
        let key = unsafe {
            let c = &*cred;
            let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let key: Option<[u8; KEY_LEN]> = blob.try_into().ok();
            CredFree(cred as *const _);
            key
        };
        match key {
            Some(k) => Ok(Some(k)),
            None => bail!("Schlüssel in der Anmeldeinformationsverwaltung hat die falsche Länge"),
        }
    }

    pub fn write(target: &str, key: &[u8; KEY_LEN]) -> Result<()> {
        let mut name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        let mut user: Vec<u16> = "Lenny".encode_utf16().chain(Some(0)).collect();
        let mut blob = *key;
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(name.as_mut_ptr()),
            CredentialBlobSize: KEY_LEN as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.context("Anmeldeinformationsverwaltung schreiben")
    }
}
