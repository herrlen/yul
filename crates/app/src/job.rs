//! Windows-Job-Objekte für Kindprozesse (lokale KI, Servo).

use std::process::Child;

use anyhow::Result;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};

/// Prozesse im Job enden, sobald Yul ihn schließt (auch wenn Yul abstürzt).
pub struct Job(HANDLE);

impl Job {
    /// Nur „endet mit Yul“.
    pub fn new() -> Result<Self> {
        Self::with(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0)
    }

    /// Für Prozesse, die fremde Inhalte ausführen (Servo): endet mit Yul, darf keine
    /// weiteren Prozesse starten (Schadcode könnte sonst z. B. eine Shell öffnen) und
    /// stürzt bei unbehandelten Ausnahmen still ab statt einen Fehlerdialog zu zeigen.
    pub fn sandbox() -> Result<Self> {
        Self::with(
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            1,
        )
    }

    fn with(flags: JOB_OBJECT_LIMIT, active_processes: u32) -> Result<Self> {
        // SAFETY: Handle gehört danach dieser Struktur; Info-Struktur lebt bis zum Aufruf.
        unsafe {
            let h = CreateJobObjectW(None, None)?;
            let job = Self(h);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = flags;
            info.BasicLimitInformation.ActiveProcessLimit = active_processes;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(job)
        }
    }

    pub fn assign(&self, child: &Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        self.assign_handle(HANDLE(child.as_raw_handle()))
    }

    /// Wie [`assign`](Self::assign), für ein rohes Prozess-Handle.
    pub fn assign_handle(&self, process: HANDLE) -> Result<()> {
        // SAFETY: `self.0` ist gültig; `process` laut Aufrufer ein gültiges Prozess-Handle.
        unsafe { AssignProcessToJobObject(self.0, process)? };
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: eigenes Handle; schließt den Job und beendet damit seine Prozesse.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
