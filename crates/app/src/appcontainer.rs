//! Servo im AppContainer starten (Windows).
//!
//! Strenger als die niedrige Integritätsstufe: Ein Prozess im AppContainer darf nur auf
//! Dateien und Ordner zugreifen, die ausdrücklich für ihn freigegeben sind – auch lesend.
//! Yul gibt frei: Servos Programmordner (lesen/ausführen), den Filter-Cache (lesen) und das
//! Servo-Profil (lesen/schreiben). Netz: Internet und Heimnetz (Capabilities
//! `internetClient`, `privateNetworkClientServer`); `localhost` sperrt Windows für
//! AppContainer grundsätzlich.
//!
//! Der Prozess startet angehalten, kommt ins Job-Objekt und läuft erst danach los.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::Path;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, REVOKE_ACCESS,
    SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::{CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, FreeSid, GetAce, PSECURITY_DESCRIPTOR,
    NO_INHERITANCE, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::core::{HSTRING, PWSTR};

const NAME: &str = "Yul.Servo";
/// `SE_GROUP_ENABLED` (winnt.h).
const SE_GROUP_ENABLED: u32 = 0x4;
/// `ACCESS_ALLOWED_ACE_TYPE`
const ACCESS_ALLOWED: u8 = 0;

/// Was der AppContainer mit einem Ordner darf.
#[derive(Clone, Copy)]
pub enum Access {
    ReadExecute,
    Full,
}

impl Access {
    fn mask(self) -> u32 {
        match self {
            Access::ReadExecute => FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0,
            Access::Full => FILE_ALL_ACCESS.0,
        }
    }
}

/// SID des AppContainers (wird beim ersten Mal angelegt). Mit `FreeSid` freigeben.
struct Sid(PSID);

impl Sid {
    fn container() -> Result<Self> {
        let name = HSTRING::from(NAME);
        // SAFETY: Zeichenketten leben bis nach dem Aufruf; die SID gehört danach `Sid`.
        unsafe {
            match CreateAppContainerProfile(&name, &HSTRING::from("Yul – Servo"), &HSTRING::from("Servo-Engine von Yul"), None) {
                Ok(sid) => Ok(Self(sid)),
                Err(_) => DeriveAppContainerSidFromAppContainerName(&name)
                    .map(Self)
                    .context("AppContainer-Profil"),
            }
        }
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: SID stammt aus CreateAppContainerProfile/Derive…, freigeben mit FreeSid.
        unsafe { FreeSid(self.0) };
    }
}

/// Hat die DACL schon einen Erlaubt-Eintrag für `sid` mit mindestens `mask`?
///
/// SAFETY: `dacl` muss eine gültige ACL (oder null) sein.
unsafe fn has_grant(dacl: *const ACL, sid: PSID, mask: u32) -> bool {
    if dacl.is_null() {
        return false;
    }
    // SAFETY: laut Aufrufer gültig; GetAce liefert Zeiger in die ACL.
    unsafe {
        for i in 0..u32::from((*dacl).AceCount) {
            let mut ace = std::ptr::null_mut();
            if GetAce(dacl, i, &mut ace).is_err() {
                continue;
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if header.AceType != ACCESS_ALLOWED {
                continue;
            }
            let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
            let ace_sid = PSID(std::ptr::addr_of!((*allowed).SidStart).cast_mut().cast());
            if EqualSid(ace_sid, sid).is_ok() && (*allowed).Mask & mask == mask {
                return true;
            }
        }
    }
    false
}

/// Gibt `path` (vererbt an alles darin) für den AppContainer frei – nur, wenn nötig.
fn grant(path: &Path, sid: &Sid, access: Access) -> Result<()> {
    let wpath = HSTRING::from(path.as_os_str());
    let mask = access.mask();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: Ausgabezeiger auf lokale Variablen; `sd` (enthält `dacl`) wird mit LocalFree
    // freigegeben, ebenso die neue ACL.
    unsafe {
        let rc = GetNamedSecurityInfoW(&wpath, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut dacl), None, &mut sd);
        if rc != ERROR_SUCCESS {
            bail!("Rechte von {} lesen: {rc:?}", path.display());
        }
        let res = if has_grant(dacl, sid.0, mask) {
            Ok(())
        } else {
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: mask,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                Trustee: TRUSTEE_W {
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: PWSTR(sid.0.0.cast()),
                    ..Default::default()
                },
            };
            let mut new: *mut ACL = std::ptr::null_mut();
            let rc = SetEntriesInAclW(Some(&[entry]), Some(dacl), &mut new);
            let res = if rc == ERROR_SUCCESS {
                let rc = SetNamedSecurityInfoW(&wpath, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new), None);
                if rc == ERROR_SUCCESS { Ok(()) } else { Err(anyhow::anyhow!("Rechte von {} setzen: {rc:?}", path.display())) }
            } else {
                Err(anyhow::anyhow!("ACL bauen: {rc:?}"))
            };
            if !new.is_null() {
                let _ = LocalFree(Some(HLOCAL(new.cast())));
            }
            res
        };
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        res
    }
}

/// Nimmt die Freigabe von `path` für den AppContainer wieder weg (auch die vererbten Einträge
/// darin) – nur, wenn es eine gibt.
///
/// Nötig, bevor Servo mit niedrigen Rechten statt im AppContainer startet: Was die Freigabe
/// erbt, kann der Prozess nach dem Absenken nicht mehr öffnen (Ordner: `create_dir_all`
/// meldet `AlreadyExists`; DLLs aus dem Programmordner laden nicht) und Servo stürzt ab.
/// Woran Windows dabei scheitert, ist unklar; eine Freigabe für „Alle Anwendungspakete“ oder
/// nur am Ordner selbst stört nicht. Der nächste Start im AppContainer gibt wieder frei.
pub fn revoke(path: &Path) -> Result<()> {
    let name = HSTRING::from(NAME);
    // SAFETY: Name lebt bis nach dem Aufruf; die SID gehört danach `Sid`.
    let sid = Sid(unsafe { DeriveAppContainerSidFromAppContainerName(&name) }.context("AppContainer-SID")?);
    let wpath = HSTRING::from(path.as_os_str());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: wie in `grant`.
    unsafe {
        let rc = GetNamedSecurityInfoW(&wpath, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut dacl), None, &mut sd);
        if rc != ERROR_SUCCESS {
            bail!("Rechte von {} lesen: {rc:?}", path.display());
        }
        let res = if has_grant(dacl, sid.0, 0) {
            let entry = EXPLICIT_ACCESS_W {
                grfAccessMode: REVOKE_ACCESS,
                grfInheritance: NO_INHERITANCE,
                Trustee: TRUSTEE_W {
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: PWSTR(sid.0.0.cast()),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut new: *mut ACL = std::ptr::null_mut();
            let rc = SetEntriesInAclW(Some(&[entry]), Some(dacl), &mut new);
            let res = if rc == ERROR_SUCCESS {
                // Setzen ohne den Eintrag nimmt auch die vererbten Kopien darunter weg.
                let rc = SetNamedSecurityInfoW(&wpath, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new), None);
                if rc == ERROR_SUCCESS { Ok(()) } else { Err(anyhow::anyhow!("Rechte von {} setzen: {rc:?}", path.display())) }
            } else {
                Err(anyhow::anyhow!("ACL bauen: {rc:?}"))
            };
            if !new.is_null() {
                let _ = LocalFree(Some(HLOCAL(new.cast())));
            }
            res
        } else {
            Ok(())
        };
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        res
    }
}

/// Capability-SIDs (Netz). Mit LocalFree freigeben.
struct Capabilities(Vec<SID_AND_ATTRIBUTES>);

impl Capabilities {
    fn network() -> Result<Self> {
        let mut list = Vec::new();
        // internetClient, privateNetworkClientServer
        for s in ["S-1-15-3-1", "S-1-15-3-3"] {
            let mut sid = PSID::default();
            // SAFETY: Ausgabezeiger auf lokale Variable; freigegeben in Drop.
            unsafe { ConvertStringSidToSidW(&HSTRING::from(s), &mut sid) }.context("Capability-SID")?;
            list.push(SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_ENABLED });
        }
        Ok(Self(list))
    }
}

impl Drop for Capabilities {
    fn drop(&mut self) {
        for c in &self.0 {
            // SAFETY: von ConvertStringSidToSidW angelegt.
            let _ = unsafe { LocalFree(Some(HLOCAL(c.Sid.0))) };
        }
    }
}

/// Ein im AppContainer laufender Prozess samt Pipes.
pub struct Contained {
    process: HANDLE,
    pub stdin: File,
    pub stdout: File,
}

impl Contained {
    pub fn exited(&self) -> bool {
        // SAFETY: eigenes, gültiges Prozess-Handle.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 }
    }

    pub fn pid(&self) -> u32 {
        // SAFETY: eigenes, gültiges Prozess-Handle.
        unsafe { windows::Win32::System::Threading::GetProcessId(self.process) }
    }

    pub fn kill(&self) {
        // SAFETY: wie oben.
        let _ = unsafe { TerminateProcess(self.process, 1) };
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        // SAFETY: eigenes Handle.
        let _ = unsafe { CloseHandle(self.process) };
    }
}

fn wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Umgebung des Kindes: wie Yuls, mit `overrides` (Schlüssel ohne Rücksicht auf Groß/klein).
fn env_block(overrides: &[(&str, &OsStr)]) -> Vec<u16> {
    let mut vars: BTreeMap<String, (OsString, OsString)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.to_str()?.to_uppercase(), (k, v))))
        .collect();
    for (k, v) in overrides {
        vars.insert(k.to_uppercase(), (OsString::from(k), v.to_os_string()));
    }
    let mut block = Vec::new();
    for (k, v) in vars.values() {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Startet `exe` mit `args` im AppContainer. `grants`: freizugebende Pfade. Der Prozess
/// kommt vor dem ersten Befehl in `job`. `stderr`: Datei für Fehlerausgaben (Panics).
pub fn spawn(
    exe: &Path,
    args: &[&OsStr],
    grants: &[(&Path, Access)],
    env: &[(&str, &OsStr)],
    stderr: Option<&Path>,
    job: &crate::job::Job,
) -> Result<Contained> {
    use std::os::windows::io::AsRawHandle;
    // Lebt bis nach CreateProcessW; das Kind hat dann eine eigene Kopie des Handles.
    let err_file = stderr.and_then(|p| File::create(p).ok());
    let err_handle = err_file.as_ref().map(|f| HANDLE(f.as_raw_handle()));
    if let Some(h) = err_handle {
        // SAFETY: gültiges Handle der eben geöffneten Datei.
        unsafe { windows::Win32::Foundation::SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }
            .context("stderr-Vererbung")?;
    }
    let sid = Sid::container()?;
    for (path, access) in grants {
        grant(path, &sid, *access)?;
    }
    let mut caps = Capabilities::network()?;
    let sc = SECURITY_CAPABILITIES {
        AppContainerSid: sid.0,
        Capabilities: caps.0.as_mut_ptr(),
        CapabilityCount: caps.0.len() as u32,
        Reserved: 0,
    };

    let mut cmd = format!("\"{}\"", exe.display());
    for a in args {
        cmd.push_str(" \"");
        cmd.push_str(&a.to_string_lossy());
        cmd.push('"');
    }
    let mut cmd = wide_nul(OsStr::new(&cmd));
    let envb = env_block(env);
    let cwd = exe.parent().unwrap_or(Path::new("."));

    // SAFETY: Alle Handles und Puffer leben bis nach CreateProcessW; Kind-Enden der Pipes
    // werden danach geschlossen, Eltern-Enden gehören den `File`s.
    unsafe {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let (mut in_r, mut in_w, mut out_r, mut out_w) = (HANDLE::default(), HANDLE::default(), HANDLE::default(), HANDLE::default());
        CreatePipe(&mut in_r, &mut in_w, Some(&sa), 0).context("Pipe")?;
        CreatePipe(&mut out_r, &mut out_w, Some(&sa), 0).context("Pipe")?;
        let close_all = |hs: &[HANDLE]| {
            for h in hs {
                let _ = CloseHandle(*h);
            }
        };
        // Eltern-Enden nicht vererben.
        if let Err(e) = windows::Win32::Foundation::SetHandleInformation(in_w, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
            .and_then(|()| windows::Win32::Foundation::SetHandleInformation(out_r, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)))
        {
            close_all(&[in_r, in_w, out_r, out_w]);
            return Err(e).context("Pipe-Vererbung");
        }

        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
        let mut buf = vec![0usize; size.div_ceil(size_of::<usize>()) + 1];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
        let handles: Vec<HANDLE> = [in_r, out_w].into_iter().chain(err_handle).collect();
        let prepared = InitializeProcThreadAttributeList(Some(list), 2, None, &mut size)
            .and_then(|()| {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                    Some(std::ptr::from_ref(&sc).cast()),
                    size_of::<SECURITY_CAPABILITIES>(),
                    None,
                    None,
                )
            })
            .and_then(|()| {
                // Nur diese Handles erbt das Kind – nichts sonst aus Yul.
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    Some(handles.as_ptr().cast()),
                    size_of_val(handles.as_slice()),
                    None,
                    None,
                )
            });
        if let Err(e) = prepared {
            close_all(&[in_r, in_w, out_r, out_w]);
            return Err(e).context("Prozess-Attribute");
        }

        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = in_r;
        si.StartupInfo.hStdOutput = out_w;
        si.StartupInfo.hStdError = err_handle.unwrap_or_default();
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            Some(envb.as_ptr().cast()),
            &HSTRING::from(cwd.as_os_str()),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        close_all(&[in_r, out_w]);
        drop(err_file);
        if let Err(e) = created {
            close_all(&[in_w, out_r]);
            return Err(e).with_context(|| format!("{} im AppContainer starten", exe.display()));
        }
        if let Err(e) = job.assign_handle(pi.hProcess) {
            // Ohne Job kein Start: lieber gar nicht als halb eingesperrt.
            let _ = TerminateProcess(pi.hProcess, 1);
            close_all(&[pi.hThread, pi.hProcess, in_w, out_r]);
            return Err(e).context("Job-Objekt");
        }
        ResumeThread(pi.hThread);
        let _ = CloseHandle(pi.hThread);
        Ok(Contained {
            process: pi.hProcess,
            stdin: File::from_raw_handle(in_w.0),
            stdout: File::from_raw_handle(out_r.0),
        })
    }
}
