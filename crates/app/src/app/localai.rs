//! Lokales Modell (Punkt 5, Lokal-Modus): Einrichten (Download + Entpacken) und die beiden
//! llama.cpp-Server starten/stoppen. Daten und Prüfsummen: [`yul_core::localai`].
//!
//! - Die Server laufen nur, solange der Schalter auf „Lokal“ steht und das Yul-Modell
//!   eingestellt ist; gestartet wird erst bei Bedarf (erste KI-Anfrage, Embeddings).
//! - Unter Windows hängen sie an einem Job-Objekt: endet Yul (auch per Absturz), beendet
//!   Windows die Server mit.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use egui::RichText;
use yul_core::AiMode;
use yul_core::localai::{self, PARTS};

use super::{Overlay, Yul};
#[cfg(windows)]
use crate::job::Job;

/// Fortschritt der Einrichtung (vom Download-Thread geschrieben).
#[derive(Default, Clone)]
pub struct Progress {
    pub step: String,
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
    pub finished: bool,
}

/// Inhalt des Einrichtungs-Overlays.
pub struct SetupView {
    dir: String,
    run: Option<(Arc<Mutex<Progress>>, Arc<AtomicBool>)>,
}

/// Die beiden Server des Yul-Modells.
#[derive(Default)]
pub struct LocalServers {
    chat: Option<Child>,
    embed: Option<Child>,
    /// Ein Server ist mit Grafikkarte abgestürzt: bis zum Ende dieser Sitzung nur CPU.
    cpu_only: bool,
    #[cfg(windows)]
    job: Option<Job>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Server {
    Chat,
    Embed,
}

impl LocalServers {
    fn slot(&mut self, s: Server) -> &mut Option<Child> {
        match s {
            Server::Chat => &mut self.chat,
            Server::Embed => &mut self.embed,
        }
    }

    pub fn running(&mut self, s: Server) -> bool {
        let Some(child) = self.slot(s).as_mut() else { return false };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                // Chat-Server abgestürzt (z. B. Grafiktreiber): beim nächsten Start nur die CPU.
                if !status.success() && s == Server::Chat && !self.cpu_only {
                    log::warn!("Lokales Modell: Chat-Server beendet ({status}) – nächster Start nur mit CPU");
                    self.cpu_only = true;
                } else {
                    log::warn!("Lokales Modell: {s:?}-Server beendet ({status})");
                }
                *self.slot(s) = None;
                false
            }
            Err(_) => false,
        }
    }

    /// Server starten, falls er nicht läuft.
    fn start(&mut self, dir: &Path, s: Server) -> Result<()> {
        if self.running(s) {
            return Ok(());
        }
        let exe = localai::server_exe(dir);
        let device = match s {
            Server::Embed => Some("none".to_owned()),
            Server::Chat if self.cpu_only => Some("none".to_owned()),
            Server::Chat => std::fs::read_to_string(localai::device_file(dir)).ok().map(|d| d.trim().to_owned()),
        };
        let args = match s {
            Server::Chat => localai::chat_args(dir, device.as_deref()),
            Server::Embed => localai::embed_args(dir),
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(&args).current_dir(exe.parent().unwrap_or(dir));
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().with_context(|| format!("{} starten", exe.display()))?;
        #[cfg(windows)]
        {
            if self.job.is_none() {
                self.job = Job::new().map_err(|e| log::warn!("Job-Objekt: {e:#}")).ok();
            }
            if let Some(job) = &self.job
                && let Err(e) = job.assign(&child)
            {
                log::warn!("Server an Job-Objekt hängen: {e:#}");
            }
        }
        log::info!(
            "Lokales Modell: {s:?}-Server gestartet (PID {}, Gerät {})",
            child.id(),
            device.as_deref().filter(|d| !d.is_empty()).unwrap_or("automatisch")
        );
        *self.slot(s) = Some(child);
        Ok(())
    }

    /// Rechnet das Chat-Modell auf einer eigenen Grafikkarte? Nur Onboard-Grafik (kein Gerät
    /// gewählt), nur CPU oder ein Absturz zählen als langsam.
    pub fn uses_gpu(&self, dir: &Path) -> bool {
        !self.cpu_only
            && std::fs::read_to_string(localai::device_file(dir))
                .is_ok_and(|d| !d.trim().is_empty() && d.trim() != "none")
    }

    pub fn stop_all(&mut self) {
        for s in [Server::Chat, Server::Embed] {
            if let Some(mut c) = self.slot(s).take() {
                let _ = c.kill();
                let _ = c.wait();
                log::info!("Lokales Modell: {s:?}-Server beendet");
            }
        }
    }
}

impl Drop for LocalServers {
    fn drop(&mut self) {
        self.stop_all();
    }
}

impl Yul {
    /// Server des Yul-Modells bei Bedarf starten (nur im Lokal-Modus mit Yul-Modell).
    pub(super) fn ensure_local(&mut self, s: Server) {
        if self.settings.ai_mode != AiMode::Local || !self.settings.local_managed() {
            return;
        }
        let dir = PathBuf::from(self.settings.ai_local_dir.trim());
        if !localai::is_installed(&dir) {
            return;
        }
        if let Err(e) = self.local_servers.start(&dir, s) {
            log::warn!("Lokales Modell: {e:#}");
        }
    }

    /// So viel Seitentext bekommt die KI: weniger bei Yuls eigenem Modell ohne eigene
    /// Grafikkarte (dort kostet jedes Token Einlesezeit auf der CPU).
    pub(super) fn ai_page_chars(&self) -> usize {
        let s = &self.settings;
        if s.ai_mode == AiMode::Local
            && s.local_managed()
            && !self.local_servers.uses_gpu(Path::new(s.ai_local_dir.trim()))
        {
            yul_core::ai::MAX_PAGE_CHARS_SLOW
        } else {
            yul_core::ai::MAX_PAGE_CHARS
        }
    }

    /// Nach einem Wechsel des Schalters: außerhalb von „Lokal“ läuft kein Modell.
    pub(super) fn after_ai_mode_change(&mut self) {
        if self.settings.ai_mode != AiMode::Local {
            self.local_servers.stop_all();
        }
    }

    pub(super) fn open_local_setup(&mut self) {
        self.overlay = Overlay::LocalAi(Box::new(SetupView { dir: default_dir(&self.data_dir).display().to_string(), run: None }));
    }

    pub(super) fn local_setup_ui(&mut self, ui: &mut egui::Ui) {
        let Overlay::LocalAi(view) = &mut self.overlay else { return };
        let mut start = false;
        let mut finished = false;
        let mut close = false;
        ui.set_max_width(720.0);
        ui.heading("Lokales KI-Modell einrichten");
        ui.add_space(8.0);
        ui.label(
            "Yul lädt ein kleines Sprachmodell und den llama.cpp-Server herunter und startet ihn selbst, \
             wenn der Schalter auf „Lokal“ steht. Seiteninhalte verlassen den Rechner dann nicht.",
        );
        ui.add_space(6.0);
        for p in PARTS {
            ui.label(RichText::new(format!("• {} – {}", p.name, mb(p.size))).small());
        }
        ui.label(
            RichText::new(
                "Zusammen ca. 2,7 GB. Im Betrieb braucht das Modell etwa 4–5 GB Speicher – auf der \
                 Grafikkarte, wenn es eine eigene gibt, sonst im Arbeitsspeicher. Eine Zusammenfassung \
                 dauert mit Grafikkarte wenige Sekunden, nur mit dem Prozessor eine Minute oder länger. \
                 Jede Datei wird vor der Nutzung gegen ihre feste SHA-256-Prüfsumme geprüft.",
            )
            .small()
            .weak(),
        );
        ui.add_space(10.0);

        match &view.run {
            // Die festen Download-Dateien (llama.cpp) gibt es hier nur für Windows.
            None if !cfg!(windows) => {
                ui.label(
                    "Auf diesem System lädt Yul noch kein Modell selbst. Installiere Ollama (ollama.com) \
                     oder LM Studio – Yul findet sie unter http://127.0.0.1:11434/v1 bzw. :1234/v1.",
                );
                if ui.button("Schließen").clicked() {
                    close = true;
                }
            }
            None => {
                ui.horizontal(|ui| {
                    let label = ui.label("Ordner").id;
                    ui.add(egui::TextEdit::singleline(&mut view.dir).desired_width(460.0)).labelled_by(label);
                });
                let dir = PathBuf::from(view.dir.trim());
                let need = localai::space_needed(&dir);
                let free = free_space(&dir);
                let enough = free.is_none_or(|f| f > need + 500_000_000);
                ui.label(
                    RichText::new(match free {
                        Some(f) => format!("Noch nötig: {} · frei auf dem Laufwerk: {}", mb(need), mb(f)),
                        None => format!("Noch nötig: {}", mb(need)),
                    })
                    .small(),
                );
                if !enough {
                    ui.colored_label(crate::theme::DANGER, "Zu wenig Platz – bitte einen Ordner auf einem anderen Laufwerk wählen (z. B. D:\\Yul-KI).");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(enough && !view.dir.trim().is_empty(), egui::Button::new("Herunterladen und einrichten")).clicked() {
                        start = true;
                    }
                    if ui.button("Abbrechen").clicked() {
                        close = true;
                    }
                });
            }
            Some((progress, cancel)) => {
                let p = progress.lock().map(|p| p.clone()).unwrap_or_default();
                if let Some(e) = &p.error {
                    ui.colored_label(crate::theme::DANGER, e);
                    ui.horizontal(|ui| {
                        if ui.button("Noch einmal versuchen").clicked() {
                            start = true;
                        }
                        if ui.button("Schließen").clicked() {
                            close = true;
                        }
                    });
                } else if p.finished {
                    ui.label(RichText::new("Fertig. Der Schalter steht auf „Lokal“ – Strg+J probiert es aus.").strong());
                    if ui.button("Zurück zur Seite (Esc)").clicked() {
                        close = true;
                    }
                    finished = true;
                } else {
                    ui.label(&p.step);
                    let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else { 0.0 };
                    let bar = ui.add(egui::ProgressBar::new(frac).show_percentage().desired_width(460.0));
                    ui.ctx().accesskit_node_builder(bar.id, |node| node.set_label("Fortschritt der Einrichtung"));
                    ui.label(RichText::new(format!("{} von {}", mb(p.done), mb(p.total))).small().weak());
                    ui.label(RichText::new("Das Fenster darf geschlossen werden – der Download läuft weiter.").small().weak());
                    if ui.button("Download abbrechen").clicked() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
        }

        if start {
            // Laufende Server sperren ihre Dateien (neue Laufzeit wird darüber entpackt).
            self.local_servers.stop_all();
            let Overlay::LocalAi(view) = &mut self.overlay else { return };
            let dir = PathBuf::from(view.dir.trim());
            let progress = Arc::new(Mutex::new(Progress { step: "Startet …".into(), ..Progress::default() }));
            let cancel = Arc::new(AtomicBool::new(false));
            let (p2, c2, repaint) = (Arc::clone(&progress), Arc::clone(&cancel), self.egui_ctx.clone());
            let spawned = std::thread::Builder::new().name("yul-localai".into()).spawn(move || {
                let r = install(&dir, &p2, &c2);
                if let Ok(mut p) = p2.lock() {
                    match r {
                        Ok(()) => p.finished = true,
                        Err(e) => p.error = Some(format!("{e:#}")),
                    }
                }
                repaint.request_repaint();
            });
            match spawned {
                Ok(_) => view.run = Some((progress, cancel)),
                Err(e) => log::error!("Download-Thread: {e}"),
            }
        }
        if finished && !self.settings.local_managed() {
            // Einstellungen übernehmen: Lokal-Modus mit dem Yul-Modell.
            let Overlay::LocalAi(view) = &self.overlay else { return };
            self.settings.ai_local_dir = view.dir.trim().to_owned();
            self.settings.ai_local_url = localai::chat_url();
            self.settings.ai_local_model.clear();
            self.settings.ai_mode = AiMode::Local;
            if let Err(e) = self.settings.save(&self.profile) {
                log::error!("Einstellungen speichern: {e:#}");
            }
            log::info!("Lokales Modell eingerichtet in {}", self.settings.ai_local_dir);
        }
        if close {
            self.overlay = Overlay::None;
        }
    }
}

/// Herunterladen, prüfen, entpacken (blockierend, im eigenen Thread).
fn install(dir: &Path, progress: &Mutex<Progress>, cancel: &AtomicBool) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let agent = yul_update::agent();
    let total: u64 = PARTS.iter().map(|p| p.size).sum();
    let mut done = 0u64;
    let set = |step: &str, done: u64| {
        if let Ok(mut p) = progress.lock() {
            p.step = step.to_owned();
            p.done = done;
            p.total = total;
            p.error = None;
        }
    };
    for part in PARTS {
        let dest = dir.join(part.file);
        let ready = if part.unzip { localai::runtime_ready(dir) } else { false };
        if !ready {
            set(&format!("Lädt {} …", part.name), done);
            let entry = yul_update::FileEntry {
                path: part.file.to_owned(),
                size: part.size,
                sha256: part.sha256.to_owned(),
                url: part.url.to_owned(),
            };
            let base = done;
            let mut got = 0u64;
            yul_update::download_cancellable(
                &agent,
                &entry,
                &dest,
                &mut |n| {
                    got += n;
                    set(&format!("Lädt {} …", part.name), base + got);
                },
                cancel,
            )
            .with_context(|| part.name.to_owned())?;
            if part.unzip {
                set("Entpackt den llama.cpp-Server …", base + part.size);
                // Ältere Laufzeit (CPU-Variante) vollständig ersetzen.
                let llama = dir.join("llama");
                if llama.is_dir() {
                    std::fs::remove_dir_all(&llama).with_context(|| format!("{} löschen", llama.display()))?;
                }
                unzip(&dest, &llama)?;
                let _ = std::fs::remove_file(&dest);
            }
        }
        done += part.size;
    }
    anyhow::ensure!(localai::is_installed(dir), "Nach dem Download fehlen Dateien in {}", dir.display());
    set("Sucht eine Grafikkarte …", total);
    let device = probe_device(dir);
    log::info!("Lokales Modell: Gerät {}", device.as_deref().unwrap_or("automatisch"));
    std::fs::write(localai::device_file(dir), device.unwrap_or_default())
        .with_context(|| format!("{} schreiben", localai::device_file(dir).display()))?;
    set("Fertig", total);
    Ok(())
}

/// `llama-server --list-devices` fragen und daraus das Gerät wählen ([`localai::pick_device`]).
/// Hängt der Grafiktreiber, gibt es nach 30 s keine Grafikkarte (nur CPU).
fn probe_device(dir: &Path) -> Option<String> {
    let exe = localai::server_exe(dir);
    let out = dir.join("devices.txt");
    let run = || -> Result<String> {
        let file = std::fs::File::create(&out)?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--list-devices")
            .current_dir(exe.parent().unwrap_or(dir))
            .stdin(std::process::Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(file);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn()?;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while child.try_wait()?.is_none() {
            if std::time::Instant::now() > until {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("keine Antwort nach 30 s");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(std::fs::read_to_string(&out)?)
    };
    match run() {
        Ok(list) => localai::pick_device(&list),
        Err(e) => {
            log::warn!("Grafikkarten abfragen: {e:#} – nur CPU");
            Some("none".to_owned())
        }
    }
}

fn unzip(zip: &Path, to: &Path) -> Result<()> {
    let file = std::fs::File::open(zip)?;
    let mut archive = zip::ZipArchive::new(file).context("ZIP lesen")?;
    std::fs::create_dir_all(to)?;
    // `extract` prüft die Pfade (kein Schreiben außerhalb von `to`).
    archive.extract(to).context("ZIP entpacken")?;
    Ok(())
}

/// Vorschlag für den Ordner: im Profil, wenn dort genug Platz ist, sonst neben der exe.
fn default_dir(data_dir: &Path) -> PathBuf {
    let need = localai::total_size() + 1_000_000_000;
    let profile = data_dir.join("ki");
    if free_space(&profile).is_none_or(|f| f > need) {
        return profile;
    }
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join("ki")))
        .filter(|d| free_space(d).is_some_and(|f| f > need))
        .unwrap_or(profile)
}

/// Freier Platz auf dem Laufwerk von `path` (Ordner muss nicht existieren).
fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        use windows::core::HSTRING;
        let mut p = path.to_path_buf();
        while !p.exists() {
            p = p.parent()?.to_path_buf();
        }
        let mut free = 0u64;
        // SAFETY: schreibt nur in `free`.
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(p.as_os_str()), Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn mb(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9).replace('.', ",")
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}
