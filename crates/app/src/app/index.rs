//! Suchindex des Stapels (Punkt 5, Stapel-Suche).
//!
//! - Beim Parken landet der Seitentext im Volltextindex – außer auf gesperrten Domains.
//! - Ist die KI an (Lokal; Web erst nach dem bestätigten Hinweis), berechnet ein
//!   Hintergrund-Thread Embeddings für Einträge, die noch keins haben – immer nur ein
//!   Auftrag zur Zeit, in kleinen Paketen.
//! - Die Suche selbst steckt in [`crate::stack`]; hier wird nur [`Semantic`] gebaut.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use yul_core::ai;

use super::Yul;
use super::ai::{embed, embed_endpoint};
use crate::engine::Capture;
use crate::stack::Semantic;

/// So viele Einträge pro Auftrag.
const BATCH: usize = 16;
/// Nichts zu tun: so lange warten, bis wieder nachgesehen wird.
const IDLE: Duration = Duration::from_secs(30);
/// Nach einem Fehler (Server aus, Modell fehlt): so lange warten.
const BACKOFF: Duration = Duration::from_secs(600);

type Batch = Result<(String, Vec<(i64, Vec<f32>)>)>;

pub struct Indexer {
    job: Option<Receiver<Batch>>,
    next: Instant,
    /// Modell der zuletzt berechneten Embeddings (bei „Modell automatisch“ erst danach bekannt).
    pub model: Option<String>,
    pub status: String,
}

impl Indexer {
    /// Neuer Seitentext im Index: beim nächsten Frame nachsehen.
    pub fn wake(&mut self) {
        if self.job.is_none() && self.next > Instant::now() + Duration::from_secs(1) && !self.status.starts_with("Fehler") {
            self.next = Instant::now();
        }
    }
}

impl Default for Indexer {
    fn default() -> Self {
        Self { job: None, next: Instant::now(), model: None, status: "–".into() }
    }
}

impl Yul {
    /// Aus `save_capture`: Seitentext in den Suchindex.
    pub(super) fn index_capture(&self, id: i64, cap: &Capture, title: &str) {
        let text = cap.state.as_ref().map_or("", |s| s.text.as_str());
        let text = if ai::is_blocked(&cap.url, &self.settings.ai_blocked) { "" } else { text };
        if let Err(e) = self.store.index_snapshot(id, title, &cap.url, Some(text)) {
            log::warn!("Suchindex: {e:#}");
        }
    }

    /// Modellname, unter dem die Embeddings stehen (eingestellt oder zuletzt ermittelt).
    fn embed_model_key(&self) -> Option<String> {
        let ep = embed_endpoint(&self.settings, true)?;
        Some(if ep.model.trim().is_empty() { self.indexer.model.clone().unwrap_or_default() } else { ep.model })
    }

    /// Jeder Frame: Ergebnis abholen, ggf. nächstes Paket starten.
    pub(super) fn run_indexer(&mut self) {
        if let Some(rx) = &self.indexer.job {
            match rx.try_recv() {
                Ok(Ok((model, vecs))) => {
                    for (id, v) in &vecs {
                        if let Err(e) = self.store.set_embedding(*id, &model, v) {
                            log::warn!("Embedding speichern: {e:#}");
                        }
                    }
                    log::info!("Stapel-Suche: {} Embeddings ({model})", vecs.len());
                    self.indexer.model = Some(model);
                    self.indexer.next = Instant::now(); // vielleicht wartet noch mehr
                }
                Ok(Err(e)) => {
                    log::warn!("Stapel-Suche, Embeddings: {e:#}");
                    self.indexer.status = format!("Fehler: {e:#}");
                    self.indexer.next = Instant::now() + BACKOFF;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {}
            }
            self.indexer.job = None;
        }
        if Instant::now() < self.indexer.next {
            return;
        }
        self.indexer.next = Instant::now() + IDLE;
        let (Some(ep), Some(key)) = (embed_endpoint(&self.settings, true), self.embed_model_key()) else {
            self.indexer.status = "aus (nur Volltext)".into();
            return;
        };
        let items = self.store.unembedded(&key, BATCH).unwrap_or_default();
        let mut todo = Vec::new();
        for (id, title, url, text) in items {
            if ai::is_blocked(&url, &self.settings.ai_blocked) {
                // Inzwischen gesperrt: Text aus dem Index nehmen statt einzubetten.
                let _ = self.store.index_snapshot(id, &title, &url, Some(""));
            } else {
                todo.push((id, ai::embed_text(&title, &url, &text)));
            }
        }
        if let Ok((text, vec)) = self.store.index_counts(&key) {
            self.indexer.status = format!("{vec} von {text} Seiten mit Embedding");
        }
        if todo.is_empty() {
            return;
        }
        self.ensure_local(super::localai::Server::Embed);
        let (tx, rx) = channel();
        let repaint = self.egui_ctx.clone();
        let spawned = std::thread::Builder::new().name("yul-embed".into()).spawn(move || {
            let inputs: Vec<String> = todo.iter().map(|(_, t)| t.clone()).collect();
            let result = embed(&ep, &inputs)
                .map(|(model, vecs)| (model, todo.iter().map(|(id, _)| *id).zip(vecs).collect()));
            let _ = tx.send(result);
            repaint.request_repaint();
        });
        if spawned.is_ok() {
            self.indexer.job = Some(rx);
        }
    }

    /// KI-Teil der Stapel-Suche (`None` = nur Volltext).
    pub(super) fn semantic(&self) -> Option<Semantic> {
        let mut ep = embed_endpoint(&self.settings, true)?;
        let model = self.embed_model_key().filter(|m| !m.is_empty())?;
        let vectors = self.store.embeddings(&model).ok().filter(|v| !v.is_empty())?;
        ep.model = model; // Anfrage mit genau dem Modell der gespeicherten Vektoren
        Some(Semantic {
            vectors,
            embed: Arc::new(move |q: String| embed(&ep, &[q]).map(|(_, mut v)| v.remove(0))),
        })
    }
}

/// Lokale Zeitzone in Minuten östlich von UTC (MEZ = 60, MESZ = 120).
pub fn local_offset_min() -> i32 {
    #[cfg(windows)]
    {
        use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut tz = TIME_ZONE_INFORMATION::default();
        // SAFETY: füllt nur die übergebene Struktur. 2 = Sommerzeit aktiv.
        let id = unsafe { GetTimeZoneInformation(&mut tz) };
        let extra = if id == 2 { tz.DaylightBias } else { tz.StandardBias };
        -(tz.Bias + extra)
    }
    #[cfg(not(windows))]
    0
}
