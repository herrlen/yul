//! KI-Funktionen (Punkt 5): Zusammenfassen (Strg+J) und Fragen zur Seite (`?` in der Omnibox).
//!
//! - Bei „Aus“ läuft hier nichts: kein Thread, keine Verbindung.
//! - „Lokal“ spricht nur Endpunkte auf diesem Rechner an (geprüft), „Web“ den eingestellten
//!   Endpunkt mit API-Key aus der Keychain – beim ersten Mal erst nach Bestätigung.
//! - Gesperrte Domains (Einstellungen) bekommen nie KI, auch nicht lokal.
//! - Der Seitentext kommt aus dem Seitenzustand (`tx`, siehe `snapshot.js`); die Anfrage läuft
//!   in einem eigenen Thread, das Ergebnis holt [`Yul::poll_ai`] im UI-Frame ab.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use egui::{Color32, RichText};
use yul_core::AiMode;
use yul_core::ai::{self, Message};

use super::{Yul, Overlay};
use crate::engine::{Capture, ViewId};

/// So lange darf eine Antwort dauern (kleine lokale Modelle auf der CPU sind langsam).
const TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiKind {
    Summarize,
    Question(String),
}

pub enum AiState {
    /// Seitentext wird gelesen.
    Reading,
    Thinking(Receiver<Result<String>>),
    Done(String),
    Failed(String),
}

/// Inhalt des KI-Overlays.
pub struct AiPanel {
    kind: AiKind,
    title: String,
    url: String,
    view: ViewId,
    state: AiState,
    started: Instant,
    /// Wer antwortet („lokal: qwen3:4b“, „Web: api.example.com“).
    source: String,
}

/// Wohin die Anfrage geht.
struct Endpoint {
    base: String,
    model: String,
    key: Option<String>,
}

impl Yul {
    /// Strg+J oder `?`-Frage: Voraussetzungen prüfen, dann Seitentext anfordern.
    pub(super) fn start_ai(&mut self, kind: AiKind) {
        let s = &self.settings;
        let blocked_hint = "Auf dieser Seite ist die KI gesperrt (Einstellungen → KI → Gesperrte Domains).";
        let problem: Option<&'static str> = match s.ai_mode {
            AiMode::Off => Some(
                "Die KI ist aus. Einschalten: Klick auf „KI aus“ oben rechts oder Einstellungen (Strg+,) → KI.",
            ),
            AiMode::Local if !ai::is_local_endpoint(&s.ai_local_url) => Some(
                "Der Lokal-Modus braucht einen Endpunkt auf diesem Rechner (localhost/127.0.0.1) – sonst würden Seiteninhalte den Rechner verlassen.",
            ),
            AiMode::Web if s.ai_web_url.trim().is_empty() => {
                Some("Für den Web-Modus fehlt die Endpunkt-URL (Einstellungen → KI).")
            }
            _ => None,
        };
        if let Some(text) = problem {
            self.overlay = Overlay::Notice(text);
            return;
        }
        let Some(p) = self.active_page() else { return };
        let (view, url, title) = (p.engine.id, p.url.clone(), p.title.clone());
        if ai::is_blocked(&url, &self.settings.ai_blocked) {
            self.overlay = Overlay::Notice(blocked_hint);
            return;
        }
        if self.settings.ai_mode == AiMode::Web && !self.settings.ai_web_confirmed {
            self.overlay = Overlay::AiConsent(kind);
            return;
        }
        let source = match self.settings.ai_mode {
            AiMode::Local => format!("lokal ({})", self.settings.ai_local_url),
            _ => format!(
                "Web ({})",
                url::Url::parse(&self.settings.ai_web_url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_default()
            ),
        };
        log::info!("KI {kind:?} für {url} über {source}");
        self.end_editing(false);
        self.overlay = Overlay::Ai(Box::new(AiPanel {
            kind,
            title,
            url,
            view,
            state: AiState::Reading,
            started: Instant::now(),
            source,
        }));
        // Seitentext über den Seitenzustand holen (Ergebnis in `on_captured`).
        if !self.capturing.contains_key(&view)
            && let Some(p) = self.page(view)
        {
            p.engine.capture(false);
            self.capturing.insert(view, Instant::now());
        }
    }

    /// Hinweis zum Web-Modus bestätigt.
    pub(super) fn confirm_web_ai(&mut self, kind: AiKind) {
        self.settings.ai_web_confirmed = true;
        if let Err(e) = self.settings.save(&self.store) {
            log::error!("Einstellungen speichern: {e:#}");
        }
        self.start_ai(kind);
    }

    /// Aus `on_captured`: wartet das KI-Overlay auf den Text dieser Seite?
    pub(super) fn ai_on_captured(&mut self, view: ViewId, cap: &Capture) {
        let Overlay::Ai(panel) = &mut self.overlay else { return };
        if panel.view != view || !matches!(panel.state, AiState::Reading) {
            return;
        }
        let text = cap.state.as_ref().map(|s| s.text.as_str()).unwrap_or_default();
        if text.trim().is_empty() {
            panel.state = AiState::Failed("Auf der Seite wurde kein Text gefunden.".into());
            return;
        }
        let messages = match &panel.kind {
            AiKind::Summarize => ai::summarize_messages(&panel.title, &panel.url, text),
            AiKind::Question(q) => ai::question_messages(&panel.title, &panel.url, text, q),
        };
        let s = &self.settings;
        let ep = match s.ai_mode {
            AiMode::Local => Endpoint { base: s.ai_local_url.clone(), model: s.ai_local_model.clone(), key: None },
            AiMode::Web => {
                Endpoint { base: s.ai_web_url.clone(), model: s.ai_web_model.clone(), key: crate::keychain::ai_key() }
            }
            AiMode::Off => return,
        };
        let (tx, rx) = channel();
        let repaint = self.egui_ctx.clone();
        let spawned = std::thread::Builder::new().name("yul-ai".into()).spawn(move || {
            let _ = tx.send(request(&ep, &messages));
            repaint.request_repaint();
        });
        panel.state = match spawned {
            Ok(_) => AiState::Thinking(rx),
            Err(e) => AiState::Failed(format!("Thread: {e}")),
        };
    }

    /// Der Seitentext kam nicht (Seite lädt noch oder hängt).
    pub(super) fn ai_capture_failed(&mut self, view: ViewId) {
        if let Overlay::Ai(panel) = &mut self.overlay
            && panel.view == view
            && matches!(panel.state, AiState::Reading)
        {
            panel.state = AiState::Failed(
                "Der Seitentext ließ sich nicht lesen – lädt die Seite noch? Gleich noch einmal versuchen.".into(),
            );
        }
    }

    /// Antwort abholen (jeder Frame, solange das Overlay offen ist).
    pub(super) fn poll_ai(&mut self) {
        let Overlay::Ai(panel) = &mut self.overlay else { return };
        let AiState::Thinking(rx) = &panel.state else { return };
        let next = match rx.try_recv() {
            Ok(Ok(answer)) => {
                log::info!("KI-Antwort nach {:?}", panel.started.elapsed());
                AiState::Done(answer)
            }
            Ok(Err(e)) => {
                log::warn!("KI: {e:#}");
                AiState::Failed(format!("{e:#}"))
            }
            Err(TryRecvError::Empty) => {
                // Sekundenanzeige weiterzählen.
                self.egui_ctx.request_repaint_after(Duration::from_millis(500));
                return;
            }
            Err(TryRecvError::Disconnected) => AiState::Failed("Anfrage abgebrochen".into()),
        };
        panel.state = next;
    }

    pub(super) fn ai_ui(&mut self, ui: &mut egui::Ui) {
        let Overlay::Ai(panel) = &self.overlay else { return };
        let mut close = false;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_max_width(720.0);
            match &panel.kind {
                AiKind::Summarize => ui.heading("Zusammenfassung"),
                AiKind::Question(q) => ui.heading(format!("Frage: {q}")),
            };
            ui.label(RichText::new(&panel.title).strong());
            ui.label(RichText::new(&panel.url).small().weak());
            ui.add_space(12.0);
            match &panel.state {
                AiState::Reading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Seitentext wird gelesen …");
                    });
                }
                AiState::Thinking(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("KI denkt nach … {} s", panel.started.elapsed().as_secs()));
                    });
                }
                AiState::Done(answer) => {
                    match panel.kind {
                        AiKind::Summarize => {
                            for b in ai::bullets(answer, 5) {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("•");
                                    ui.label(RichText::new(b).size(15.0));
                                });
                                ui.add_space(4.0);
                            }
                        }
                        AiKind::Question(_) => {
                            ui.label(RichText::new(answer).size(15.0));
                        }
                    }
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("KI {} · {:.1} s", panel.source, panel.started.elapsed().as_secs_f32()))
                            .small()
                            .weak(),
                    );
                }
                AiState::Failed(e) => {
                    ui.colored_label(Color32::LIGHT_RED, e);
                    ui.label(RichText::new(format!("Endpunkt: {}", panel.source)).small().weak());
                }
            }
            ui.add_space(16.0);
            if ui.button("Zurück zur Seite (Esc)").clicked() {
                close = true;
            }
        });
        if close {
            self.overlay = Overlay::None;
        }
    }

    pub(super) fn ai_consent_ui(&mut self, ui: &mut egui::Ui) {
        let Overlay::AiConsent(kind) = &self.overlay else { return };
        let kind = kind.clone();
        let host = url::Url::parse(&self.settings.ai_web_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| self.settings.ai_web_url.clone());
        let mut choice = None;
        ui.set_max_width(640.0);
        ui.heading("KI im Web-Modus");
        ui.add_space(8.0);
        ui.label(format!(
            "Für KI-Funktionen schickt Yul den Text der aktuellen Seite (höchstens {} Zeichen), \
             ihren Titel und ihre URL – bei Fragen auch die Frage – an {host}.",
            ai::MAX_PAGE_CHARS
        ));
        ui.label(
            "Gesendet wird nur, wenn du eine KI-Funktion auslöst (Strg+J oder ? in der Omnibox), \
             nie im Hintergrund. Gesperrte Domains (Banking, Gesundheit, Webmail …) sind ausgenommen.",
        );
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button("Verstanden, senden").clicked() {
                choice = Some(true);
            }
            if ui.button("Abbrechen").clicked() {
                choice = Some(false);
            }
        });
        match choice {
            Some(true) => self.confirm_web_ai(kind),
            Some(false) => self.overlay = Overlay::None,
            None => {}
        }
    }
}

/// Anfrage an `/chat/completions` (blockierend, im KI-Thread).
fn request(ep: &Endpoint, messages: &[Message]) -> Result<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .user_agent(concat!("Yul/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let auth = ep.key.as_ref().map(|k| format!("Bearer {k}"));
    let model = if ep.model.trim().is_empty() {
        let mut req = agent.get(&ai::endpoint(&ep.base, "models"));
        if let Some(a) = &auth {
            req = req.header("Authorization", a);
        }
        let mut resp = req.call().with_context(|| connect_hint(&ep.base))?;
        let body = resp.body_mut().with_config().limit(1 << 20).read_to_string()?;
        ai::parse_models(&body)
            .into_iter()
            .next()
            .context("Der Endpunkt bietet kein Modell an – Modell in den Einstellungen eintragen.")?
    } else {
        ep.model.trim().to_owned()
    };
    let body = serde_json::to_string(&ai::ChatRequest { model: &model, messages, temperature: 0.2, stream: false })?;
    let mut req = agent.post(&ai::endpoint(&ep.base, "chat/completions")).header("Content-Type", "application/json");
    if let Some(a) = &auth {
        req = req.header("Authorization", a);
    }
    let mut resp = req.send(body).with_context(|| connect_hint(&ep.base))?;
    let status = resp.status();
    let text = resp.body_mut().with_config().limit(4 << 20).read_to_string()?;
    match ai::parse_chat(&text) {
        Ok(answer) if !answer.is_empty() => Ok(answer),
        Ok(_) => bail!("Leere Antwort vom Modell {model}"),
        Err(e) if status.is_success() => Err(e),
        Err(e) => bail!("HTTP {status}: {e:#}"),
    }
}

fn connect_hint(base: &str) -> String {
    format!("Keine Verbindung zu {base} – läuft der KI-Server (z. B. Ollama oder LM Studio)?")
}
