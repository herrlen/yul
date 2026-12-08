//! macOS: Servo zeichnet hier nicht in ein Fenster, sondern in IOSurfaces.
//!
//! Prozessübergreifende Kindfenster wie unter Windows gibt es auf dem Mac nicht. Stattdessen
//! stellt ein `CAContext` (private Core-Animation-API, wie in Chromium) eine Ebene mit dem
//! jeweils fertigen Bild bereit; Yul zeigt sie über die Kennung des Kontexts mit einem
//! `CALayerHost` in seiner eigenen NSView an. Kein Kopieren der Pixel: Yul und WindowServer
//! lesen dieselbe IOSurface.
//!
//! Eingaben kommen nicht über ein Fenster, sondern von Yul als JSON (siehe [`key_event`],
//! `View::input` in main.rs).

// Je nach objc2-Version sind einzelne Core-Animation-Aufrufe `unsafe` oder nicht.
#![allow(unused_unsafe)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Arc;

use euclid::default::Size2D;
use gleam::gl::{self, Gl};
use image::RgbaImage;
use keyboard_types::{Code, Key, KeyState, Location, Modifiers, NamedKey};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSDictionary;
use objc2_quartz_core::{CALayer, CATransaction, CATransform3D};
use serde_json::Value;
use servo::{DeviceIntRect, KeyboardEvent, RenderingContext};
use surfman::{
    Adapter, Connection, Context, ContextAttributeFlags, ContextAttributes, Device, Error, GLApi, GLVersion, Surface,
    SurfaceAccess, SurfaceTexture, SurfaceType,
};
use winit::dpi::PhysicalSize;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// Verbindung dieses Prozesses zum WindowServer (privat, seit Mac OS X 10.0 stabil).
    fn CGSMainConnectionID() -> i32;
}

/// So viele früher angezeigte Bilder bleiben unangetastet, bevor eins wiederverwendet wird
/// (der WindowServer kann das vorige noch lesen). Dazu kommen das angezeigte und das, in das
/// gerade gezeichnet wird – höchstens vier je Ansicht.
const GRACE: usize = 1;

/// Servo-Zeichenfläche einer Ansicht, sichtbar in Yul über [`LayerContext::context_id`].
pub struct LayerContext {
    gleam_gl: Rc<dyn Gl>,
    glow_gl: Arc<glow::Context>,
    device: RefCell<Device>,
    context: RefCell<Context>,
    size: Cell<PhysicalSize<u32>>,
    scale: Cell<f64>,
    /// Gerade angezeigtes Bild.
    front: RefCell<Option<Surface>>,
    /// Früher angezeigte Bilder, älteste zuerst – werden wiederverwendet.
    retired: RefCell<VecDeque<Surface>>,
    /// Wurzelebene im CAContext (Größe in Punkten); darunter `content` mit der IOSurface.
    root: Retained<CALayer>,
    content: Retained<CALayer>,
    /// Hält den CAContext am Leben – ohne ihn verschwindet die Ebene in Yul.
    _ca: Retained<AnyObject>,
    context_id: u32,
}

impl LayerContext {
    pub fn new(size: PhysicalSize<u32>, scale: f64) -> Result<Self, String> {
        let size = PhysicalSize::new(size.width.max(1), size.height.max(1));
        let connection = Connection::new().map_err(|e| format!("surfman-Verbindung: {e:?}"))?;
        // Stromsparende Grafik (bei zwei GPUs die eingebaute), wie Safari für Webseiten.
        let adapter = connection
            .create_low_power_adapter()
            .or_else(|_| connection.create_adapter())
            .map_err(|e| format!("Grafikadapter: {e:?}"))?;
        let mut device = connection.create_device(&adapter).map_err(|e| format!("GL-Gerät: {e:?}"))?;
        let flags = ContextAttributeFlags::ALPHA | ContextAttributeFlags::DEPTH | ContextAttributeFlags::STENCIL;
        let version = match connection.gl_api() {
            GLApi::GLES => GLVersion { major: 3, minor: 0 },
            GLApi::GL => GLVersion { major: 3, minor: 2 },
        };
        let descriptor = device
            .create_context_descriptor(&ContextAttributes { flags, version })
            .map_err(|e| format!("GL-Kontextbeschreibung: {e:?}"))?;
        let mut context = device.create_context(&descriptor, None).map_err(|e| format!("GL-Kontext: {e:?}"))?;
        if let Err(e) = device.make_context_current(&context) {
            let _ = device.destroy_context(&mut context);
            return Err(format!("GL-Kontext aktivieren: {e:?}"));
        }
        // SAFETY: Der Kontext ist aktuell; die Funktionszeiger gelten für seine Lebensdauer,
        // und die Lader leben so lange wie dieses Objekt.
        let gleam_gl = unsafe { gl::GlFns::load_with(|f| device.get_proc_address(&context, f)) };
        // SAFETY: wie oben.
        let glow_gl = unsafe { glow::Context::from_loader_function(|f| device.get_proc_address(&context, f)) };

        let surface = device
            .create_surface(&context, SurfaceAccess::GPUOnly, SurfaceType::Generic { size: to_surfman(size) })
            .map_err(|e| format!("IOSurface: {e:?}"))?;
        device
            .bind_surface_to_context(&mut context, surface)
            .map_err(|(e, _)| format!("IOSurface binden: {e:?}"))?;

        let (root, content, ca, context_id) = layers()?;
        let this = Self {
            gleam_gl,
            glow_gl: Arc::new(glow_gl),
            device: RefCell::new(device),
            context: RefCell::new(context),
            size: Cell::new(size),
            scale: Cell::new(scale),
            front: RefCell::new(None),
            retired: RefCell::new(VecDeque::new()),
            root,
            content,
            _ca: ca,
            context_id,
        };
        this.layout();
        Ok(this)
    }

    /// Kennung für Yuls `CALayerHost`.
    pub fn context_id(&self) -> u32 {
        self.context_id
    }

    /// Neue Lage aus Yul: Größe in physischen Pixeln und Skalierung (Retina = 2).
    pub fn set_scale(&self, scale: f64) {
        if scale > 0.0 && (self.scale.replace(scale) - scale).abs() > f64::EPSILON {
            self.layout();
        }
    }

    pub fn set_hidden(&self, hidden: bool) {
        // SAFETY: Ebenen dieses Objekts, auf dem Hauptthread.
        unsafe {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.root.setHidden(hidden);
            CATransaction::commit();
        }
    }

    /// Ebenen auf die aktuelle Größe (in Punkten) bringen. Das Bild aus OpenGL steht auf
    /// dem Kopf (Ursprung unten links) – die Inhaltsebene wird gespiegelt.
    fn layout(&self) {
        let size = self.size.get();
        let scale = self.scale.get();
        let points = CGSize::new(size.width as f64 / scale, size.height as f64 / scale);
        let frame = CGRect::new(CGPoint::new(0.0, 0.0), points);
        // SAFETY: wie in `set_hidden`.
        unsafe {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.root.setFrame(frame);
            self.content.setFrame(frame);
            self.content.setContentsScale(scale);
            self.content.setTransform(CATransform3D::new_scale(1.0, -1.0, 1.0));
            CATransaction::commit();
        }
    }

    fn create_surface(&self, size: PhysicalSize<u32>) -> Result<Surface, Error> {
        let mut device = self.device.borrow_mut();
        let context = self.context.borrow();
        device.create_surface(&context, SurfaceAccess::GPUOnly, SurfaceType::Generic { size: to_surfman(size) })
    }

    fn destroy(&self, mut surface: Surface) {
        let device = self.device.borrow();
        let mut context = self.context.borrow_mut();
        let _ = device.destroy_surface(&mut context, &mut surface);
    }

    /// Nächste Zeichenfläche: ein früheres Bild, das sicher nicht mehr gelesen wird (das
    /// vorletzte), sonst eine neue.
    fn next_back(&self) -> Option<Surface> {
        let size = to_surfman(self.size.get());
        if self.retired.borrow().len() > GRACE {
            while let Some(s) = self.retired.borrow_mut().pop_front() {
                if self.device.borrow().surface_info(&s).size == size {
                    return Some(s);
                }
                self.destroy(s);
            }
        }
        match self.create_surface(self.size.get()) {
            Ok(s) => Some(s),
            Err(e) => {
                log::error!("IOSurface anlegen: {e:?}");
                None
            },
        }
    }

    fn framebuffer(&self) -> u32 {
        let device = self.device.borrow();
        let context = self.context.borrow();
        device
            .context_surface_info(&context)
            .ok()
            .flatten()
            .and_then(|i| i.framebuffer_object)
            .map_or(0, |fb| fb.0.get())
    }
}

impl Drop for LayerContext {
    fn drop(&mut self) {
        let device = self.device.get_mut();
        let context = self.context.get_mut();
        if let Ok(Some(mut s)) = device.unbind_surface_from_context(context) {
            let _ = device.destroy_surface(context, &mut s);
        }
        for mut s in self.front.get_mut().take().into_iter().chain(self.retired.get_mut().drain(..)) {
            let _ = device.destroy_surface(context, &mut s);
        }
        let _ = device.destroy_context(context);
    }
}

impl RenderingContext for LayerContext {
    fn prepare_for_rendering(&self) {
        self.gleam_gl.bind_framebuffer(gl::FRAMEBUFFER, self.framebuffer());
    }

    fn read_to_image(&self, rect: DeviceIntRect) -> Option<RgbaImage> {
        let gl = &self.gleam_gl;
        gl.bind_framebuffer(gl::FRAMEBUFFER, self.framebuffer());
        gl.bind_vertex_array(0);
        let mut pixels =
            gl.read_pixels(rect.min.x, rect.min.y, rect.width(), rect.height(), gl::RGBA, gl::UNSIGNED_BYTE);
        // OpenGL liefert die Zeilen von unten nach oben.
        let rect = rect.to_usize();
        let stride = rect.width() * 4;
        let height = rect.height();
        for y in 0..height / 2 {
            let (top, bottom) = pixels.split_at_mut((height - y - 1) * stride);
            top[y * stride..(y + 1) * stride].swap_with_slice(&mut bottom[..stride]);
        }
        RgbaImage::from_raw(rect.width() as u32, rect.height() as u32, pixels)
    }

    fn size(&self) -> PhysicalSize<u32> {
        self.size.get()
    }

    fn resize(&self, size: PhysicalSize<u32>) {
        let size = PhysicalSize::new(size.width.max(1), size.height.max(1));
        if self.size.replace(size) == size {
            return;
        }
        // Gebundene Fläche durch eine in der neuen Größe ersetzen; alte Bilder verwerfen
        // (das gerade angezeigte bleibt bis zum nächsten `present` stehen).
        let old = {
            let device = self.device.borrow();
            let mut context = self.context.borrow_mut();
            device.unbind_surface_from_context(&mut context).ok().flatten()
        };
        if let Some(s) = old {
            self.destroy(s);
        }
        let retired: Vec<Surface> = self.retired.borrow_mut().drain(..).collect();
        for s in retired {
            self.destroy(s);
        }
        match self.create_surface(size) {
            Ok(s) => {
                let device = self.device.borrow();
                let mut context = self.context.borrow_mut();
                if let Err((e, _)) = device.bind_surface_to_context(&mut context, s) {
                    log::error!("IOSurface binden: {e:?}");
                }
            },
            Err(e) => log::error!("IOSurface anlegen: {e:?}"),
        }
        self.layout();
    }

    /// Fertiges Bild an die Ebene geben und eine neue Zeichenfläche binden.
    fn present(&self) {
        let back = {
            let device = self.device.borrow();
            let mut context = self.context.borrow_mut();
            // Wartet, bis die GPU fertig ist – danach darf der WindowServer lesen.
            match device.unbind_surface_from_context(&mut context) {
                Ok(Some(s)) => s,
                _ => return,
            }
        };
        let io = self.device.borrow().native_surface(&back).0;
        // SAFETY: wie in `set_hidden`; die IOSurface hält die Ebene selbst fest.
        unsafe {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.content.setContents(Some(io.as_ref()));
            CATransaction::commit();
            CATransaction::flush();
        }
        if let Some(old) = self.front.borrow_mut().replace(back) {
            self.retired.borrow_mut().push_back(old);
        }
        if let Some(next) = self.next_back() {
            let device = self.device.borrow();
            let mut context = self.context.borrow_mut();
            if let Err((e, _)) = device.bind_surface_to_context(&mut context, next) {
                log::error!("IOSurface binden: {e:?}");
            }
        }
    }

    fn make_current(&self) -> Result<(), Error> {
        let device = self.device.borrow();
        let context = self.context.borrow();
        device.make_context_current(&context)
    }

    fn gleam_gl_api(&self) -> Rc<dyn Gl> {
        self.gleam_gl.clone()
    }

    fn glow_gl_api(&self) -> Arc<glow::Context> {
        self.glow_gl.clone()
    }

    // WebGL: Flächen anderer Kontexte als Textur lesen (wie Servos eigene Kontexte).
    fn create_texture(&self, surface: Surface) -> Option<(SurfaceTexture, u32, euclid::default::Size2D<i32>)> {
        let device = self.device.borrow();
        let mut context = self.context.borrow_mut();
        let size = device.surface_info(&surface).size;
        let texture = device.create_surface_texture(&mut context, surface).ok()?;
        let id = device.surface_texture_object(&texture).map_or(0, |t| t.0.get());
        Some((texture, id, size))
    }

    fn destroy_texture(&self, texture: SurfaceTexture) -> Option<Surface> {
        let device = self.device.borrow();
        let mut context = self.context.borrow_mut();
        device.destroy_surface_texture(&mut context, texture).map_err(|(e, _)| e).ok()
    }

    fn connection(&self) -> Option<Connection> {
        Some(self.device.borrow().connection())
    }

    fn adapter(&self) -> Option<Adapter> {
        Some(self.device.borrow().adapter())
    }
}

fn to_surfman(size: PhysicalSize<u32>) -> Size2D<i32> {
    Size2D::new(size.width as i32, size.height as i32)
}

/// Wurzel- und Inhaltsebene in einem neuen `CAContext`; dazu dessen Kennung für Yul.
fn layers() -> Result<(Retained<CALayer>, Retained<CALayer>, Retained<AnyObject>, u32), String> {
    let class = AnyClass::get(c"CAContext").ok_or("CAContext fehlt")?;
    let root = CALayer::new();
    let content = CALayer::new();
    // SAFETY: neue, eigene Ebenen.
    unsafe {
        content.setAnchorPoint(CGPoint::new(0.5, 0.5));
        content.setOpaque(true);
        root.addSublayer(&content);
    }
    let options = NSDictionary::<AnyObject, AnyObject>::new();
    // SAFETY: Private API, Signatur wie in Chromium (ui/base/cocoa/remote_layer_api.h):
    // +[CAContext contextWithCGSConnection:(CGSConnectionID) options:(NSDictionary*)].
    let ca: Option<Retained<AnyObject>> =
        unsafe { msg_send![class, contextWithCGSConnection: CGSMainConnectionID(), options: &*options] };
    let ca = ca.ok_or("CAContext anlegen fehlgeschlagen")?;
    // SAFETY: -[CAContext setLayer:(CALayer*)] und -[CAContext contextId] → uint32_t.
    let id: u32 = unsafe {
        let _: () = msg_send![&*ca, setLayer: &*root];
        msg_send![&*ca, contextId]
    };
    if id == 0 {
        return Err("CAContext ohne Kennung".into());
    }
    Ok((root, content, ca, id))
}

/// Tastaturereignis aus Yul: `code` und `key` als W3C-Namen (Yul übersetzt die macOS-
/// Tastencodes), Modifikatoren einzeln.
pub fn key_event(v: &Value) -> KeyboardEvent {
    let state = if v["down"].as_bool() == Some(false) { KeyState::Up } else { KeyState::Down };
    let code_name = v["code"].as_str().unwrap_or_default();
    let code = Code::from_str(code_name).unwrap_or(Code::Unidentified);
    let key = match v["key"].as_str().unwrap_or_default() {
        "" => Key::Named(NamedKey::Unidentified),
        k => NamedKey::from_str(k).map_or_else(|_| Key::Character(k.to_owned()), Key::Named),
    };
    let location = if code_name.ends_with("Left") && !code_name.starts_with("Arrow") {
        Location::Left
    } else if code_name.ends_with("Right") && !code_name.starts_with("Arrow") {
        Location::Right
    } else if code_name.starts_with("Numpad") {
        Location::Numpad
    } else {
        Location::Standard
    };
    KeyboardEvent::new_without_event(
        state,
        key,
        code,
        location,
        modifiers(v),
        v["repeat"].as_bool().unwrap_or(false),
        false,
    )
}

pub fn modifiers(v: &Value) -> Modifiers {
    let mut m = Modifiers::empty();
    let on = |k: &str| v[k].as_bool() == Some(true);
    m.set(Modifiers::SHIFT, on("shift"));
    m.set(Modifiers::CONTROL, on("ctrl"));
    m.set(Modifiers::ALT, on("alt"));
    m.set(Modifiers::META, on("meta"));
    m.set(Modifiers::CAPS_LOCK, on("caps"));
    m
}
