//! Snapshots für Engine B auf dem Mac (WKWebView).
//!
//! Gleichzeitig: Seitenzustand per Skript (Scroll-Position, Formulare, Live-Hinweise) und
//! Bild der sichtbaren Seite per `takeSnapshotWithConfiguration`. Das Bild wird auf dem
//! UI-Thread nur in Pixel umgerechnet; das WebP-Kodieren läuft in einem eigenen Thread.
//!
//! `image-webp` kodiert nur verlustfrei – die Dateien sind deshalb größer als unter Windows
//! (dort liefert WebView2 verlustbehaftetes WebP). Breiter als [`MAX_WIDTH`] wird das Bild
//! nicht gespeichert; der Stapel verkleinert es ohnehin.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::NSImage;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGInterpolationQuality,
};
use objc2_foundation::NSError;
use objc2_web_kit::WKSnapshotConfiguration;
use wry::WebViewExtMacOS;
use yul_core::snapshot::{CAPTURE_JS, PageState};

use crate::engine::Capture;

/// Größte gespeicherte Bildbreite in Pixeln (Retina-Fenster liefern doppelt so viele).
const MAX_WIDTH: usize = 1600;

/// Bild als RGB-Pixel, noch nicht kodiert.
struct Pixels {
    rgb: Vec<u8>,
    w: u32,
    h: u32,
}

struct Job {
    cap: Capture,
    pixels: Option<Pixels>,
    started: Instant,
    /// Offene Schritte (Seitenzustand, Bild).
    waiting: u8,
    done: Option<Box<dyn FnOnce(Capture) + Send>>,
}

type Slot = Arc<Mutex<Job>>;

/// `with_images = false`: nur der Seitenzustand (für unsichtbare Live-Seiten).
pub fn capture(view: &wry::WebView, with_images: bool, done: Box<dyn FnOnce(Capture) + Send>) {
    let cap = Capture { url: view.url().unwrap_or_default(), ..Capture::default() };
    let mtm = MainThreadMarker::new();
    let with_images = with_images && mtm.is_some();
    let waiting = if with_images { 2 } else { 1 };
    let slot: Slot = Arc::new(Mutex::new(Job { cap, pixels: None, started: Instant::now(), waiting, done: Some(done) }));

    let s = Arc::clone(&slot);
    if let Err(e) = view.evaluate_script_with_callback(CAPTURE_JS, move |json| {
        if let Ok(mut j) = s.lock() {
            j.cap.state = PageState::parse(&json);
        }
        step_done(&s);
    }) {
        log::warn!("Snapshot: Seitenzustand nicht lesbar: {e}");
        step_done(&slot);
    }

    let Some(mtm) = mtm.filter(|_| with_images) else { return };
    let s = Arc::clone(&slot);
    // Der Block kann laut WebKit nur einmal kommen; `Fn` verlangt trotzdem wiederholbar.
    let once = std::cell::Cell::new(true);
    let block = RcBlock::new(move |img: *mut NSImage, err: *mut NSError| {
        if !once.replace(false) {
            return;
        }
        // SAFETY: WebKit übergibt gültige Objekte oder null.
        match unsafe { img.as_ref() } {
            Some(img) => match pixels(img) {
                Some(p) => {
                    if let Ok(mut j) = s.lock() {
                        j.pixels = Some(p);
                    }
                }
                None => log::warn!("Snapshot: Bild nicht lesbar"),
            },
            None => {
                let why = unsafe { err.as_ref() }.map(|e| e.localizedDescription().to_string()).unwrap_or_default();
                log::warn!("Snapshot: kein Bild ({why})");
            }
        }
        step_done(&s);
    });
    // SAFETY: Konfiguration und Block leben bis zum Aufruf; WebKit kopiert den Block.
    unsafe {
        let config = WKSnapshotConfiguration::new(mtm);
        view.webview().takeSnapshotWithConfiguration_completionHandler(Some(&config), &block);
    }
}

fn step_done(slot: &Slot) {
    let finished = match slot.lock() {
        Ok(mut j) => {
            j.waiting = j.waiting.saturating_sub(1);
            j.waiting == 0
        }
        Err(_) => false,
    };
    if finished {
        finish(slot);
    }
}

/// Bild kodieren (im Hintergrund) und das Ergebnis abliefern.
fn finish(slot: &Slot) {
    let Ok(mut j) = slot.lock() else { return };
    let Some(done) = j.done.take() else { return };
    let mut cap = std::mem::take(&mut j.cap);
    let pixels = j.pixels.take();
    let started = j.started;
    drop(j);
    let work = move || {
        if let Some(p) = pixels {
            cap.full = encode(&p);
        }
        cap.took = started.elapsed();
        done(cap);
    };
    if let Err(e) = std::thread::Builder::new().name("yul-snapshot".into()).spawn(work) {
        log::warn!("Snapshot: Thread: {e}");
    }
}

fn encode(p: &Pixels) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match image_webp::WebPEncoder::new(&mut out).encode(&p.rgb, p.w, p.h, image_webp::ColorType::Rgb8) {
        Ok(()) => Some(out),
        Err(e) => {
            log::warn!("Snapshot: WebP: {e}");
            None
        }
    }
}

/// NSImage → RGB-Pixel, höchstens [`MAX_WIDTH`] breit.
fn pixels(img: &NSImage) -> Option<Pixels> {
    // SAFETY: null-Rechteck = ganzes Bild; Kontext und Hinweise sind optional.
    let cg = unsafe { img.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }?;
    let (sw, sh) = (CGImage::width(Some(&cg)), CGImage::height(Some(&cg)));
    if sw == 0 || sh == 0 {
        return None;
    }
    let (w, h) = scaled(sw, sh);
    let mut rgba = vec![0u8; w * h * 4];
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: Puffer gehört uns und ist groß genug (w * h * 4); er lebt länger als der Kontext.
    let ctx = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::High);
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    CGContext::draw_image(Some(&ctx), rect, Some(&cg));
    drop(ctx);
    let rgb = rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
    Some(Pixels { rgb, w: u32::try_from(w).ok()?, h: u32::try_from(h).ok()? })
}

/// Zielgröße: höchstens [`MAX_WIDTH`] breit, Seitenverhältnis bleibt.
fn scaled(w: usize, h: usize) -> (usize, usize) {
    if w <= MAX_WIDTH {
        return (w, h);
    }
    (MAX_WIDTH, (h * MAX_WIDTH / w).max(1))
}
