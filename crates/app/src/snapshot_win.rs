//! Snapshots für Engine B unter Windows (WebView2).
//!
//! 1. Gleichzeitig: Seitenzustand per `ExecuteScript` (Scroll-Position, Formulare,
//!    Live-Hinweise) und Viewport-Screenshot per DevTools `Page.captureScreenshot` als WebP
//! 2. Vorschaubild für den Stapel (derselbe Ausschnitt, verkleinert)
//!
//! Alles läuft asynchron auf dem UI-Thread; am Ende wird `done` genau einmal aufgerufen.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use base64::Engine as _;
use lenny_core::snapshot::{CAPTURE_JS, PageState, THUMB_WIDTH};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, ExecuteScriptCompletedHandler};
use windows::core::{BOOL, HSTRING, Interface, w};
use wry::WebViewExtWindows;

use crate::engine::Capture;

struct Job {
    core: ICoreWebView2,
    cap: Capture,
    started: Instant,
    with_images: bool,
    /// Offene Schritte der ersten Runde (Seitenzustand, Viewport-Screenshot).
    waiting: u8,
    done: Box<dyn FnOnce(Capture)>,
}

type Slot = Rc<RefCell<Option<Job>>>;

/// `with_images = false`: nur der Seitenzustand (für unsichtbare Live-Seiten – deren
/// Oberfläche wird nicht gezeichnet, ein Screenshot wäre leer).
pub fn capture(view: &wry::WebView, with_images: bool, done: Box<dyn FnOnce(Capture)>) {
    let core = view.webview();
    let mut cap = Capture { url: view.url().unwrap_or_default(), ..Capture::default() };
    if let Ok(c8) = core.cast::<ICoreWebView2_8>() {
        let mut playing = BOOL(0);
        if unsafe { c8.IsDocumentPlayingAudio(&mut playing) }.is_ok() {
            cap.playing_audio = playing.as_bool();
        }
    }
    let waiting = if with_images { 2 } else { 1 };
    let job = Job { core: core.clone(), cap, started: Instant::now(), with_images, waiting, done };
    let slot: Slot = Rc::new(RefCell::new(Some(job)));

    // Seitenzustand und Screenshot laufen parallel; das Vorschaubild braucht danach die
    // Scroll-Position aus dem Zustand.
    let s = slot.clone();
    let handler = ExecuteScriptCompletedHandler::create(Box::new(move |hr, json| {
        if hr.is_ok() {
            with_cap(&s, |c| c.state = PageState::parse(&json));
        }
        step_done(&s);
        Ok(())
    }));
    if let Err(e) = unsafe { core.ExecuteScript(&HSTRING::from(CAPTURE_JS), &handler) } {
        log::warn!("Snapshot: Seitenzustand nicht lesbar: {e}");
        step_done(&slot);
    }
    if with_images {
        let params = r#"{"format":"webp","quality":75}"#;
        devtools_screenshot(&slot, params, |c, bytes| c.full = Some(bytes), step_done);
    }
}

fn step_done(slot: &Slot) {
    let rest = slot.borrow_mut().as_mut().map(|j| {
        j.waiting = j.waiting.saturating_sub(1);
        (j.waiting, j.with_images)
    });
    match rest {
        Some((0, true)) => screenshot_thumb(slot),
        Some((0, false)) => finish(slot),
        _ => {}
    }
}

fn with_cap(slot: &Slot, f: impl FnOnce(&mut Capture)) {
    if let Some(job) = slot.borrow_mut().as_mut() {
        f(&mut job.cap);
    }
}

fn finish(slot: &Slot) {
    let job = slot.borrow_mut().take();
    if let Some(job) = job {
        let mut cap = job.cap;
        cap.took = job.started.elapsed();
        (job.done)(cap);
    }
}

fn screenshot_thumb(slot: &Slot) {
    let viewport = slot.borrow().as_ref().and_then(|j| j.cap.state.as_ref().map(|s| (s.x, s.y, s.w, s.h)));
    let Some((x, y, w, h)) = viewport.filter(|v| v.2 > 0.0 && v.3 > 0.0) else {
        return finish(slot);
    };
    // Der Ausschnitt ist in Dokument-Koordinaten (CSS-Pixel), also inklusive Scroll-Position.
    let params = serde_json::json!({
        "format": "webp",
        "quality": 60,
        "clip": { "x": x, "y": y, "width": w, "height": h, "scale": (THUMB_WIDTH / w).min(1.0) },
    })
    .to_string();
    devtools_screenshot(slot, &params, |c, bytes| c.thumb = Some(bytes), finish);
}

/// Ruft `Page.captureScreenshot` auf, speichert das Bild per `store` und macht mit `next` weiter.
fn devtools_screenshot(
    slot: &Slot,
    params: &str,
    store: impl FnOnce(&mut Capture, Vec<u8>) + 'static,
    next: fn(&Slot),
) {
    let Some(core) = slot.borrow().as_ref().map(|j| j.core.clone()) else { return };
    let s = slot.clone();
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
        match hr.map(|_| decode_screenshot(&json)) {
            Ok(Some(bytes)) => with_cap(&s, |c| store(c, bytes)),
            Ok(None) => log::warn!("Snapshot: unerwartete DevTools-Antwort"),
            Err(e) => log::warn!("Snapshot: Screenshot fehlgeschlagen: {e}"),
        }
        next(&s);
        Ok(())
    }));
    let r = unsafe { core.CallDevToolsProtocolMethod(w!("Page.captureScreenshot"), &HSTRING::from(params), &handler) };
    if let Err(e) = r {
        log::warn!("Snapshot: DevTools nicht verfügbar: {e}");
        next(slot);
    }
}

fn decode_screenshot(json: &str) -> Option<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    base64::engine::general_purpose::STANDARD.decode(v.get("data")?.as_str()?).ok()
}
