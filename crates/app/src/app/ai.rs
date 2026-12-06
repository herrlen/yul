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
use egui::RichText;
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
    /// Anfrage läuft; `partial` ist der bisher gestreamte, sichtbare Text.
    Thinking { rx: Receiver<AiMsg>, partial: String },
    /// Antwort und Dauer bis dahin.
    Done(String, Duration),
    Failed(String),
}

/// Nachricht aus dem KI-Thread.
pub enum AiMsg {
    /// Bisheriger sichtbarer Text (komplett, nicht nur das neue Stück).
    Partial(String),
    Done(Result<String>),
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
#[derive(Clone)]
pub struct Endpoint {
    base: String,
    /// Leer = erstes Modell, das der Endpunkt anbietet.
    pub(super) model: String,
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
        self.ensure_local(super::localai::Server::Chat);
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
        if let Err(e) = self.settings.save(&self.profile) {
            log::error!("Einstellungen speichern: {e:#}");
        }
        self.start_ai(kind);
    }

    /// Aus `on_captured`: wartet das KI-Overlay auf den Text dieser Seite?
    pub(super) fn ai_on_captured(&mut self, view: ViewId, cap: &Capture) {
        let max_chars = self.ai_page_chars();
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
            AiKind::Summarize => ai::summarize_messages(&panel.title, &panel.url, text, max_chars),
            AiKind::Question(q) => ai::question_messages(&panel.title, &panel.url, text, q, max_chars),
        };
        if max_chars < ai::MAX_PAGE_CHARS {
            log::info!("KI: Seitentext auf {max_chars} Zeichen gekürzt (Modell ohne eigene Grafikkarte)");
        }
        let Some(ep) = endpoint_for(&self.settings, false) else { return };
        let (tx, rx) = channel();
        let repaint = self.egui_ctx.clone();
        let spawned = std::thread::Builder::new().name("yul-ai".into()).spawn(move || {
            let r = request(&ep, &messages, &mut |partial| {
                let _ = tx.send(AiMsg::Partial(partial));
                repaint.request_repaint();
            });
            let _ = tx.send(AiMsg::Done(r));
            repaint.request_repaint();
        });
        panel.state = match spawned {
            Ok(_) => AiState::Thinking { rx, partial: String::new() },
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
        let AiState::Thinking { rx, partial } = &mut panel.state else { return };
        let next = loop {
            match rx.try_recv() {
                Ok(AiMsg::Partial(text)) => {
                    if partial.is_empty() && !text.is_empty() {
                        log::info!("KI: erster Text nach {:?}", panel.started.elapsed());
                    }
                    *partial = text;
                }
                Ok(AiMsg::Done(Ok(answer))) => {
                    log::info!("KI-Antwort nach {:?}", panel.started.elapsed());
                    break AiState::Done(answer, panel.started.elapsed());
                }
                Ok(AiMsg::Done(Err(e))) => {
                    log::warn!("KI: {e:#}");
                    break AiState::Failed(format!("{e:#}"));
                }
                Err(TryRecvError::Empty) => {
                    // Sekundenanzeige weiterzählen.
                    self.egui_ctx.request_repaint_after(Duration::from_millis(500));
                    return;
                }
                Err(TryRecvError::Disconnected) => break AiState::Failed("Anfrage abgebrochen".into()),
            }
        };
        panel.state = next;
    }

    pub(super) fn ai_ui(&mut self, ui: &mut egui::Ui) {
        let Overlay::Ai(panel) = &self.overlay else { return };
        let mut close = false;
        let mut setup = false;
        let offer_setup = self.settings.ai_mode == AiMode::Local && !self.settings.local_managed();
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
                AiState::Thinking { partial, .. } => {
                    // Gestreamter Text erscheint schon während die KI schreibt.
                    if !partial.is_empty() {
                        answer_ui(ui, &panel.kind, partial);
                        ui.add_space(8.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let what = if partial.is_empty() { "KI denkt nach" } else { "KI schreibt" };
                        ui.label(format!("{what} … {} s", panel.started.elapsed().as_secs()));
                    });
                }
                AiState::Done(answer, took) => {
                    answer_ui(ui, &panel.kind, answer);
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("KI {} · {:.1} s", panel.source, took.as_secs_f32())).small().weak(),
                    );
                }
                AiState::Failed(e) => {
                    ui.colored_label(crate::theme::DANGER, e);
                    ui.label(RichText::new(format!("Endpunkt: {}", panel.source)).small().weak());
                    // Lokal ohne erreichbaren Server: anbieten, ein Modell einzurichten.
                    if offer_setup {
                        ui.add_space(8.0);
                        ui.label("Kein KI-Programm auf diesem Rechner? Yul kann selbst ein kleines Modell einrichten.");
                        if ui.button("Lokales Modell einrichten (ca. 2,7 GB) …").clicked() {
                            setup = true;
                        }
                    }
                }
            }
            ui.add_space(16.0);
            if ui.button("Zurück zur Seite (Esc)").clicked() {
                close = true;
            }
        });
        if setup {
            self.open_local_setup();
        } else if close {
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
            "Zusammenfassen und Fragen senden nur, wenn du sie auslöst (Strg+J oder ? in der Omnibox). \
             Für die Stapel-Suche in natürlicher Sprache gehen außerdem im Hintergrund die Texte \
             geparkter Seiten (Titel, Adresse, Textanfang) und deine Suchanfragen an den Endpunkt. \
             Gesperrte Domains (Banking, Gesundheit, Webmail …) sind immer ausgenommen.",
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

/// Antwort anzeigen: Zusammenfassung als Stichpunkte, Frage als Text (auch unvollständig).
fn answer_ui(ui: &mut egui::Ui, kind: &AiKind, answer: &str) {
    match kind {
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
}

/// Endpunkt für die aktuelle Stellung des Schalters (`None` = KI aus oder unvollständig).
/// `background`: für Anfragen, die der Nutzer nicht direkt auslöst (Embeddings) – im
/// Web-Modus erst nach dem bestätigten Hinweis.
pub(super) fn endpoint_for(s: &yul_core::Settings, background: bool) -> Option<Endpoint> {
    match s.ai_mode {
        AiMode::Off => None,
        AiMode::Local if !ai::is_local_endpoint(&s.ai_local_url) => None,
        AiMode::Local => Some(Endpoint { base: s.ai_local_url.clone(), model: s.ai_local_model.clone(), key: None }),
        AiMode::Web if s.ai_web_url.trim().is_empty() || (background && !s.ai_web_confirmed) => None,
        AiMode::Web => {
            Some(Endpoint { base: s.ai_web_url.clone(), model: s.ai_web_model.clone(), key: crate::keychain::ai_key() })
        }
    }
}

/// Modell für Embeddings: eigenes Embedding-Modell, sonst das Chat-Modell. Beim Yul-Modell
/// (llama.cpp) läuft dafür ein eigener Server.
pub(super) fn embed_endpoint(s: &yul_core::Settings, background: bool) -> Option<Endpoint> {
    let mut ep = endpoint_for(s, background)?;
    if s.ai_mode == AiMode::Local && s.local_managed() {
        ep.base = yul_core::localai::embed_url();
        ep.model.clear();
    } else if !s.ai_embed_model.trim().is_empty() {
        ep.model = s.ai_embed_model.trim().to_owned();
    }
    Some(ep)
}

/// Beim Yul-Modell: warten, bis der Server das Modell geladen hat (`/health` = 200).
fn wait_ready(ep: &Endpoint) -> Result<()> {
    if !yul_core::localai::is_managed_url(&ep.base) {
        return Ok(());
    }
    let health = format!("{}/health", ep.base.trim_end_matches('/').trim_end_matches("/v1"));
    let agent = agent(Duration::from_secs(5));
    let until = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        if agent.get(&health).call().is_ok_and(|r| r.status().is_success()) {
            return Ok(());
        }
        if std::time::Instant::now() > until {
            bail!("Das lokale Modell startet nicht – Protokoll im KI-Ordner (chat-server.log/embed-server.log).");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("Yul/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn auth(ep: &Endpoint) -> Option<String> {
    ep.key.as_ref().map(|k| format!("Bearer {k}"))
}

/// Eingestelltes Modell oder das erste, das `/models` meldet.
fn resolve_model(agent: &ureq::Agent, ep: &Endpoint) -> Result<String> {
    if !ep.model.trim().is_empty() {
        return Ok(ep.model.trim().to_owned());
    }
    let mut req = agent.get(&ai::endpoint(&ep.base, "models"));
    if let Some(a) = auth(ep) {
        req = req.header("Authorization", &a);
    }
    let mut resp = req.call().with_context(|| connect_hint(&ep.base))?;
    let body = resp.body_mut().with_config().limit(1 << 20).read_to_string()?;
    ai::parse_models(&body)
        .into_iter()
        .next()
        .context("Der Endpunkt bietet kein Modell an – Modell in den Einstellungen eintragen.")
}

/// Embeddings für `inputs` (blockierend). Gibt das benutzte Modell mit zurück – Vektoren
/// verschiedener Modelle passen nicht zusammen.
pub(super) fn embed(ep: &Endpoint, inputs: &[String]) -> Result<(String, Vec<Vec<f32>>)> {
    wait_ready(ep)?;
    let agent = agent(Duration::from_secs(120));
    let model = resolve_model(&agent, ep)?;
    let body = serde_json::to_string(&ai::EmbedRequest { model: &model, input: inputs })?;
    let mut req = agent.post(&ai::endpoint(&ep.base, "embeddings")).header("Content-Type", "application/json");
    if let Some(a) = auth(ep) {
        req = req.header("Authorization", &a);
    }
    let mut resp = req.send(body).with_context(|| connect_hint(&ep.base))?;
    let status = resp.status();
    let text = resp.body_mut().with_config().limit(64 << 20).read_to_string()?;
    let vecs = ai::parse_embeddings(&text).map_err(|e| anyhow::anyhow!("Embeddings ({model}, HTTP {status}): {e:#}"))?;
    if vecs.len() != inputs.len() {
        bail!("Embeddings: {} statt {} Vektoren", vecs.len(), inputs.len());
    }
    Ok((model, vecs))
}

/// Anfrage an `/chat/completions` (blockierend, im KI-Thread). Fragt gestreamt an und meldet
/// den bisherigen Text über `on_partial`; Endpunkte, die nicht streamen, antworten am Stück.
fn request(ep: &Endpoint, messages: &[Message], on_partial: &mut dyn FnMut(String)) -> Result<String> {
    wait_ready(ep)?;
    let agent = agent(TIMEOUT);
    let model = resolve_model(&agent, ep)?;
    let body = serde_json::to_string(&ai::ChatRequest { model: &model, messages, temperature: 0.2, stream: true })?;
    let mut req = agent.post(&ai::endpoint(&ep.base, "chat/completions")).header("Content-Type", "application/json");
    if let Some(a) = auth(ep) {
        req = req.header("Authorization", &a);
    }
    let mut resp = req.send(body).with_context(|| connect_hint(&ep.base))?;
    let status = resp.status();
    let sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    if status.is_success() && sse {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(resp.body_mut().with_config().limit(4 << 20).reader());
        let mut raw = String::new();
        let mut shown = String::new();
        for line in reader.lines() {
            let line = line.context("Antwort lesen")?;
            match ai::parse_sse_line(&line).with_context(|| format!("Modell {model}"))? {
                Some(ai::StreamEvent::Delta(d)) => {
                    raw.push_str(&d);
                    let visible = ai::visible_answer(&raw);
                    if visible != shown {
                        shown.clone_from(&visible);
                        on_partial(visible);
                    }
                }
                Some(ai::StreamEvent::Done) => break,
                None => {}
            }
        }
        let answer = ai::visible_answer(&raw);
        if answer.is_empty() {
            bail!("Leere Antwort vom Modell {model}");
        }
        return Ok(answer);
    }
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
