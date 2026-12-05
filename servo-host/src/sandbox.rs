//! Rechte des Servo-Prozesses einschränken (Windows).
//!
//! Servo führt fremden Code aus (JavaScript, Bilder, Schriften, Videos) und hat in Yul keine
//! Sandbox wie WebView2. Damit ein ausgenutzter Fehler nicht die vollen Benutzerrechte erbt,
//! senkt sich der Prozess beim Start auf die **niedrige Integritätsstufe** (wie früher der
//! geschützte Modus des Internet Explorers):
//! - Schreiben geht nur noch in Ordner mit niedriger Stufe – das eigene Profil wird vorher
//!   so markiert; Dokumente, Desktop, Autostart, Registry (HKCU) usw. sind gesperrt.
//! - Fenster und Prozesse höherer Stufe (Yul, Explorer, andere Programme) lassen sich weder
//!   fernsteuern noch mit Nachrichten oder Tastendrücken beschicken (UIPI).
//! Lesen bleibt erlaubt (Datei-Upload funktioniert weiter). Dazu startet Yul den Prozess in
//! einem Job-Objekt, in dem er keine weiteren Prozesse starten darf.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, GetLengthSid, GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `SE_GROUP_INTEGRITY` (winnt.h).
const SE_GROUP_INTEGRITY: u32 = 0x20;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

fn last_error(what: &str) -> String {
    // SAFETY: liest nur den Fehlercode des Threads.
    format!("{what}: Fehler {}", unsafe { GetLastError() })
}

/// Markiert `dir` (samt allem, was darin entsteht) mit niedriger Integritätsstufe, damit der
/// abgesenkte Prozess dort weiter schreiben kann. Muss vor [`lower_integrity`] laufen.
pub fn allow_writes(dir: &Path) -> Result<(), String> {
    // ML = Mandatory Label, OICI = vererbt an Dateien und Ordner, NW = „No Write Up“, LW = Low.
    let sddl = wide("S:(ML;OICI;NW;;;LW)");
    let path = wide(dir.as_os_str());
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: Zeiger auf lokale, nullterminierte Puffer; `sd` wird unten mit LocalFree freigegeben.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(last_error("SDDL"));
        }
        let (mut present, mut defaulted) = (0, 0);
        let mut sacl: *mut ACL = std::ptr::null_mut();
        let res = if GetSecurityDescriptorSacl(sd, &mut present, &mut sacl, &mut defaulted) == 0 {
            Err(last_error("SACL lesen"))
        } else {
            let rc = SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                LABEL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                sacl,
            );
            if rc == 0 { Ok(()) } else { Err(format!("Ordner markieren: Fehler {rc}")) }
        };
        LocalFree(sd);
        res
    }
}

/// Läuft der Prozess schon in einem AppContainer (von Yul so gestartet)? Dann ist er bereits
/// auf niedriger Stufe und darf ohnehin nur, was Yul freigegeben hat.
pub fn in_appcontainer() -> bool {
    use windows_sys::Win32::Security::{GetTokenInformation, TokenIsAppContainer};
    // SAFETY: Ausgabezeiger auf lokale Variablen; Handle wird geschlossen.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut is: u32 = 0;
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenIsAppContainer, std::ptr::from_mut(&mut is).cast(), 4, &mut len);
        CloseHandle(token);
        ok != 0 && is != 0
    }
}

/// Senkt den eigenen Prozess auf die niedrige Integritätsstufe. Gilt sofort und lässt sich
/// nicht rückgängig machen.
pub fn lower_integrity() -> Result<(), String> {
    // SAFETY: Handles und SID werden in jedem Pfad wieder freigegeben; die Label-Struktur
    // lebt bis nach SetTokenInformation.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token) == 0 {
            return Err(last_error("Token öffnen"));
        }
        let low = wide("S-1-16-4096"); // Mandatory Label\Low Mandatory Level
        let mut sid: PSID = std::ptr::null_mut();
        let res = if ConvertStringSidToSidW(low.as_ptr(), &mut sid) == 0 {
            Err(last_error("SID"))
        } else {
            let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY } };
            let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
            let ok = SetTokenInformation(token, TokenIntegrityLevel, std::ptr::from_ref(&label).cast(), size);
            LocalFree(sid);
            if ok == 0 { Err(last_error("Integritätsstufe setzen")) } else { Ok(()) }
        };
        CloseHandle(token);
        res
    }
}
