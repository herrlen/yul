//! Engine A auf dem Mac: Servo-Ansichten in Yuls Fenster.
//!
//! Servo läuft im eigenen Prozess und zeichnet in eine Core-Animation-Ebene, die er über
//! einen `CAContext` bereitstellt (servo-host/src/mac.rs). Hier zeigt eine eigene NSView
//! diese Ebene mit einem `CALayerHost` an – wie Chromium seine GPU-Prozess-Ebenen. Die
//! NSView nimmt Maus und Tastatur an und schickt sie als JSON an den Servo-Prozess; Yuls
//! Tastenkürzel erkennt sie selbst (sie kommen nie bei der Seite an).
//!
//! Dialoge und Menüs der Seite (alert, `<select>`, Kontextmenü, Dateiauswahl) zeigt Yul
//! nativ an: Der Servo-Prozess hat kein eigenes Fenster.
//!
//! Alles mit AppKit läuft auf dem Hauptthread. Meldungen aus dem Lese-Thread des
//! Servo-Prozesses gehen über die Haupt-Queue ([`on_main`]); Dialoge und Menüs laufen dort
//! außerhalb von winits Ereignisbehandlung, damit ihre eigene Ereignisschleife nichts
//! verschachtelt.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread as _, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSControlStateValueOn, NSCursor, NSEvent, NSEventModifierFlags, NSMenu,
    NSMenuItem, NSResponder, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use serde_json::{Value, json};
use wry::raw_window_handle::RawWindowHandle;

use crate::engine::{EngineEvent, Events, Parent, ViewId};
use crate::keys::Action;
use crate::servo_host::{Stdin, write_line};

/// Führt `f` auf dem Hauptthread aus, sobald die Ereignisschleife wieder frei ist.
pub fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            f(mtm);
        }
    });
}

/// Alles, was eine Ansicht zum Weiterreichen braucht (nur Hauptthread).
pub struct Ivars {
    id: ViewId,
    stdin: Stdin,
    events: Events,
    repaint: egui::Context,
    /// `CALayerHost` mit Servos Ebene, sobald der Prozess die Kennung gemeldet hat.
    host: RefCell<Option<Retained<AnyObject>>>,
    /// Mauszeiger, den die Seite gerade will.
    cursor: RefCell<Option<Retained<NSCursor>>>,
    /// Zuletzt gedrückte Modifikatoren (für `flagsChanged`).
    flags: Cell<usize>,
}

define_class!(
    // SAFETY: NSView darf erweitert werden; überschrieben werden nur Ereignismethoden mit
    // ihren AppKit-Signaturen. Keine eigenen Dealloc-Regeln.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "YulServoView"]
    #[ivars = Ivars]
    pub struct ServoNsView;

    impl ServoNsView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.send("blur", json!({}));
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(w) = self.window() {
                w.makeFirstResponder(Some(self));
            }
            // Ctrl+Klick ist auf dem Mac ein Rechtsklick.
            let button = if event.modifierFlags().contains(NSEventModifierFlags::Control) { 1 } else { 0 };
            self.mouse(event, "down", button);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let button = if event.modifierFlags().contains(NSEventModifierFlags::Control) { 1 } else { 0 };
            self.mouse(event, "up", button);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            if let Some(w) = self.window() {
                w.makeFirstResponder(Some(self));
            }
            self.mouse(event, "down", 1);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.mouse(event, "up", 1);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.mouse(event, "down", event.buttonNumber().max(2) as u64);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.mouse(event, "up", event.buttonNumber().max(2) as u64);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.mouse(event, "move", 0);
            self.apply_cursor();
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, "move", 0);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, "move", 0);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.mouse(event, "move", 0);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            self.mouse(event, "leave", 0);
            NSCursor::arrowCursor().set();
        }

        #[unsafe(method(cursorUpdate:))]
        fn cursor_update(&self, _event: &NSEvent) {
            self.apply_cursor();
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (x, y) = self.position(event);
            let precise = event.hasPreciseScrollingDeltas();
            let scale = if precise { self.scale() } else { 1.0 };
            let mut msg = json!({
                "dx": event.scrollingDeltaX() * scale,
                "dy": event.scrollingDeltaY() * scale,
                "mode": if precise { "px" } else { "line" },
                "x": x, "y": y,
            });
            add_modifiers(&mut msg, event.modifierFlags());
            self.send("wheel", msg);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if let Some(action) = shortcut(event) {
                if !event.isARepeat() {
                    let _ = self.ivars().events.send((self.ivars().id, EngineEvent::Shortcut(action)));
                    self.ivars().repaint.request_repaint();
                }
                return;
            }
            self.key(event, true);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            if shortcut(event).is_some() {
                return;
            }
            self.key(event, false);
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let flags = event.modifierFlags();
            let code = event.keyCode();
            let Some((name, flag)) = modifier_key(code) else { return };
            let down = flags.contains(flag);
            self.ivars().flags.set(flags.0);
            let mut msg = json!({"down": down, "key": name, "code": key_code(code), "repeat": false});
            add_modifiers(&mut msg, flags);
            self.send("key", msg);
        }

        // Steht im Hauptmenü „Bearbeiten“ mit Cmd+C usw., landet die Aktion hier statt als
        // Taste: als Tastendruck an die Seite weitergeben.
        #[unsafe(method(copy:))]
        fn copy(&self, _sender: Option<&AnyObject>) {
            self.command_key("c", "KeyC", false);
        }

        #[unsafe(method(cut:))]
        fn cut(&self, _sender: Option<&AnyObject>) {
            self.command_key("x", "KeyX", false);
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            self.command_key("v", "KeyV", false);
        }

        #[unsafe(method(selectAll:))]
        fn select_all(&self, _sender: Option<&AnyObject>) {
            self.command_key("a", "KeyA", false);
        }

        #[unsafe(method(undo:))]
        fn undo(&self, _sender: Option<&AnyObject>) {
            self.command_key("z", "KeyZ", false);
        }

        #[unsafe(method(redo:))]
        fn redo(&self, _sender: Option<&AnyObject>) {
            self.command_key("z", "KeyZ", true);
        }
    }
);

impl ServoNsView {
    fn new(mtm: MainThreadMarker, ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ivars);
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(16.0, 16.0));
        // SAFETY: -[NSView initWithFrame:].
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.setWantsLayer(true);
        // Mausbewegungen und Zeiger nur im sichtbaren Teil, Fläche folgt der Größe selbst.
        let options = NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::CursorUpdate
            | NSTrackingAreaOptions::ActiveInKeyWindow
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: Besitzer ist die View selbst; die Fläche hält ihn nicht fest (wie in AppKit üblich).
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        view
    }

    fn send(&self, t: &str, mut msg: Value) {
        msg["t"] = json!(t);
        msg["id"] = json!(self.ivars().id);
        write_line(&self.ivars().stdin, &msg.to_string());
    }

    fn scale(&self) -> f64 {
        self.window().map_or(2.0, |w| w.backingScaleFactor())
    }

    /// Lage des Ereignisses in physischen Pixeln relativ zur Ansicht (oben links = 0, 0).
    fn position(&self, event: &NSEvent) -> (f64, f64) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let s = self.scale();
        (p.x * s, p.y * s)
    }

    fn mouse(&self, event: &NSEvent, kind: &str, button: u64) {
        let (x, y) = self.position(event);
        self.send("mouse", json!({"kind": kind, "button": button, "x": x, "y": y}));
    }

    fn key(&self, event: &NSEvent, down: bool) {
        let flags = event.modifierFlags();
        let code = event.keyCode();
        let key = named_key(code).map_or_else(|| typed_text(event, flags), str::to_owned);
        let mut msg = json!({"down": down, "key": key, "code": key_code(code), "repeat": event.isARepeat()});
        add_modifiers(&mut msg, flags);
        self.send("key", msg);
    }

    /// Cmd+Taste als Druck und Loslassen (für Menübefehle wie „Kopieren“).
    fn command_key(&self, key: &str, code: &str, shift: bool) {
        for down in [true, false] {
            self.send("key", json!({"down": down, "key": key, "code": code, "meta": true, "shift": shift}));
        }
    }

    fn apply_cursor(&self) {
        match &*self.ivars().cursor.borrow() {
            Some(c) => c.set(),
            None => NSCursor::arrowCursor().set(),
        }
    }

    /// Zeigt Servos Ebene an (Kennung des CAContext aus dem Servo-Prozess).
    fn attach(&self, context_id: u32) {
        let Some(class) = AnyClass::get(c"CALayerHost") else {
            log::error!("CALayerHost fehlt – Servo-Ansicht bleibt leer");
            return;
        };
        let Some(layer) = self.layer() else { return };
        // SAFETY: Private API wie in Chromium: -[CALayerHost setContextId:(uint32_t)].
        let host: Retained<AnyObject> = unsafe { msg_send![class, new] };
        // SAFETY: wie oben; Ebenen der eigenen View auf dem Hauptthread.
        unsafe {
            let _: () = msg_send![&*host, setContextId: context_id];
            let _: () = msg_send![&*host, setFrame: layer.bounds()];
            layer.setMasksToBounds(true);
            if let Some(old) = self.ivars().host.borrow_mut().take() {
                let _: () = msg_send![&*old, removeFromSuperlayer];
            }
            let _: () = msg_send![&*layer, addSublayer: &*host];
        }
        *self.ivars().host.borrow_mut() = Some(host);
    }

    fn layout_host(&self) {
        let (Some(layer), Some(host)) = (self.layer(), self.ivars().host.borrow().clone()) else { return };
        // SAFETY: Ebene der eigenen View, Hauptthread.
        unsafe {
            let _: () = msg_send![&*host, setFrame: layer.bounds()];
        }
    }
}

thread_local! {
    /// Lebende Ansichten (nur Hauptthread) – für Meldungen aus dem Servo-Prozess.
    static VIEWS: RefCell<HashMap<ViewId, Retained<ServoNsView>>> = RefCell::default();
}

fn view(id: ViewId) -> Option<Retained<ServoNsView>> {
    VIEWS.with_borrow(|v| v.get(&id).cloned())
}

/// Yuls Seite einer Servo-Ansicht auf dem Mac (lebt auf dem Hauptthread).
pub struct MacView {
    view: Retained<ServoNsView>,
}

impl MacView {
    /// Neue, noch leere NSView im Yul-Fenster; Servos Ebene kommt mit [`attach`].
    pub fn new(parent: &Parent, id: ViewId, stdin: Stdin, events: Events, repaint: egui::Context) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(h) = parent.raw() else { return None };
        // SAFETY: Yuls Hauptfenster (und seine Inhalts-View) leben so lange wie die App.
        let parent_view: &NSView = unsafe { h.ns_view.cast::<NSView>().as_ref() };
        let ivars = Ivars {
            id,
            stdin,
            events,
            repaint,
            host: RefCell::default(),
            cursor: RefCell::default(),
            flags: Cell::new(0),
        };
        let view = ServoNsView::new(mtm, ivars);
        parent_view.addSubview(&view);
        VIEWS.with_borrow_mut(|v| v.insert(id, view.clone()));
        Some(Self { view })
    }

    /// Lage in logischen Pixeln (= Punkten) relativ zum Fensterinhalt, oben links = 0, 0.
    pub fn set_bounds(&self, x: f32, y: f32, w: f32, h: f32) {
        let Some(parent) = (unsafe { self.view.superview() }) else { return };
        let (x, w, h) = (f64::from(x), f64::from(w.max(1.0)), f64::from(h.max(1.0)));
        let y = if parent.isFlipped() { f64::from(y) } else { parent.frame().size.height - f64::from(y) - h };
        self.view.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)));
        self.view.layout_host();
    }

    pub fn scale(&self) -> f64 {
        self.view.scale()
    }

    pub fn set_visible(&self, visible: bool) {
        self.view.setHidden(!visible);
    }

    pub fn focus(&self) {
        if let Some(w) = self.view.window() {
            w.makeFirstResponder(Some(&self.view));
        }
    }
}

impl Drop for MacView {
    fn drop(&mut self) {
        VIEWS.with_borrow_mut(|v| v.remove(&self.view.ivars().id));
        self.view.removeFromSuperview();
    }
}

/// Servo meldet die Ebene einer neuen Ansicht (aus dem Lese-Thread).
pub fn attach(id: ViewId, context_id: u32) {
    on_main(move |_| {
        if let Some(v) = view(id) {
            v.attach(context_id);
        }
    });
}

/// Mauszeiger, den die Seite will (Name wie Servos `Cursor`).
pub fn cursor(id: ViewId, name: String) {
    on_main(move |_| {
        let Some(v) = view(id) else { return };
        *v.ivars().cursor.borrow_mut() = Some(ns_cursor(&name));
        v.apply_cursor();
    });
}

/// Dialog oder Menü der Seite anzeigen; die Antwort geht als `answer` an Servo zurück.
pub fn control(stdin: Stdin, v: Value) {
    on_main(move |mtm| {
        let token = v["token"].as_u64().unwrap_or_default();
        let id = v["id"].as_u64().and_then(|i| ViewId::try_from(i).ok()).unwrap_or_default();
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let mut answer = match text("kind").as_str() {
            "alert" | "confirm" => json!({"ok": alert(mtm, &text("title"), &text("text"), text("kind") == "confirm")}),
            "prompt" => match prompt(mtm, &text("title"), &text("text"), &text("value")) {
                Some(t) => json!({"text": t}),
                None => json!({"ok": false}),
            },
            "files" => {
                let filters: Vec<String> =
                    v["filters"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                let paths = pick_files(&filters, v["multi"].as_bool() == Some(true), v["dir"].as_bool() == Some(true));
                json!({"paths": paths})
            }
            "menu" => match view(id).and_then(|view| menu(mtm, &view, &v)) {
                Some(i) => json!({"index": i}),
                None => json!({"ok": false}),
            },
            _ => json!({"ok": false}),
        };
        answer["t"] = json!("answer");
        answer["token"] = json!(token);
        write_line(&stdin, &answer.to_string());
    });
}

/// `alert`/`confirm`: `true` = OK.
fn alert(mtm: MainThreadMarker, title: &str, text: &str, cancel: bool) -> bool {
    let a = NSAlert::new(mtm);
    a.setMessageText(&NSString::from_str(title));
    a.setInformativeText(&NSString::from_str(text));
    a.addButtonWithTitle(&NSString::from_str("OK"));
    if cancel {
        a.addButtonWithTitle(&NSString::from_str("Abbrechen"));
    }
    a.runModal() == NSAlertFirstButtonReturn
}

/// `prompt`: eingegebener Text, `None` = abgebrochen.
fn prompt(mtm: MainThreadMarker, title: &str, text: &str, value: &str) -> Option<String> {
    let a = NSAlert::new(mtm);
    a.setMessageText(&NSString::from_str(title));
    a.setInformativeText(&NSString::from_str(text));
    a.addButtonWithTitle(&NSString::from_str("OK"));
    a.addButtonWithTitle(&NSString::from_str("Abbrechen"));
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 24.0)),
    );
    field.setStringValue(&NSString::from_str(value));
    a.setAccessoryView(Some(&field));
    a.window().setInitialFirstResponder(Some(&field));
    (a.runModal() == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

fn pick_files(filters: &[String], multi: bool, dir: bool) -> Vec<PathBuf> {
    let mut d = rfd::FileDialog::new();
    if !filters.is_empty() {
        d = d.add_filter("Erlaubte Dateien", filters);
    }
    if dir {
        d.pick_folder().into_iter().collect()
    } else if multi {
        d.pick_files().unwrap_or_default()
    } else {
        d.pick_file().into_iter().collect()
    }
}

define_class!(
    // SAFETY: einfaches NSObject mit einer Aktionsmethode für Menüeinträge.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "YulMenuTarget"]
    #[ivars = Cell<isize>]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &NSMenuItem) {
            self.ivars().set(sender.tag());
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(-1));
        // SAFETY: -[NSObject init].
        unsafe { msg_send![super(this), init] }
    }
}

/// Kontextmenü / Auswahlliste an der Stelle `x`, `y` (physische Pixel in der Ansicht).
/// Gibt den Index des gewählten Eintrags zurück.
fn menu(mtm: MainThreadMarker, view: &ServoNsView, v: &Value) -> Option<usize> {
    let target = MenuTarget::new(mtm);
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for item in v["items"].as_array().into_iter().flatten() {
        if item["sep"].as_bool() == Some(true) {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let header = item["header"].as_str();
        let label = header.or_else(|| item["label"].as_str()).unwrap_or_default();
        // SAFETY: Titel und leeres Tastenkürzel als NSString; Aktion setzt `pick:` unten.
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(label),
                None,
                &NSString::from_str(""),
            )
        };
        if header.is_some() {
            entry.setEnabled(false);
        } else {
            // SAFETY: `target` lebt bis nach dem Menü (lokal, unten noch gelesen).
            unsafe {
                entry.setTarget(Some(&target));
                entry.setAction(Some(sel!(pick:)));
            }
            entry.setTag(item["index"].as_i64().unwrap_or(-1) as isize);
            entry.setEnabled(item["enabled"].as_bool() != Some(false));
            if item["checked"].as_bool() == Some(true) {
                entry.setState(NSControlStateValueOn);
            }
        }
        menu.addItem(&entry);
    }
    let s = view.scale();
    let at = NSPoint::new(v["x"].as_f64().unwrap_or(0.0) / s, v["y"].as_f64().unwrap_or(0.0) / s);
    menu.popUpMenuPositioningItem_atLocation_inView(None, at, Some(view));
    usize::try_from(target.ivars().get()).ok()
}

// Die neuen Größen-Zeiger (`columnResizeCursorInDirections:` usw.) gibt es erst ab macOS 15.
#[allow(deprecated)]
fn ns_cursor(name: &str) -> Retained<NSCursor> {
    match name {
        "Pointer" => NSCursor::pointingHandCursor(),
        "Text" => NSCursor::IBeamCursor(),
        "VerticalText" => NSCursor::IBeamCursorForVerticalLayout(),
        "Crosshair" | "Cell" => NSCursor::crosshairCursor(),
        "Grab" => NSCursor::openHandCursor(),
        "Grabbing" | "Move" | "AllScroll" => NSCursor::closedHandCursor(),
        "NotAllowed" | "NoDrop" => NSCursor::operationNotAllowedCursor(),
        "ContextMenu" => NSCursor::contextualMenuCursor(),
        "Copy" => NSCursor::dragCopyCursor(),
        "Alias" => NSCursor::dragLinkCursor(),
        "EResize" | "WResize" | "EwResize" | "ColResize" => NSCursor::resizeLeftRightCursor(),
        "NResize" | "SResize" | "NsResize" | "RowResize" => NSCursor::resizeUpDownCursor(),
        _ => NSCursor::arrowCursor(),
    }
}

fn add_modifiers(msg: &mut Value, f: NSEventModifierFlags) {
    msg["shift"] = json!(f.contains(NSEventModifierFlags::Shift));
    msg["ctrl"] = json!(f.contains(NSEventModifierFlags::Control));
    msg["alt"] = json!(f.contains(NSEventModifierFlags::Option));
    msg["meta"] = json!(f.contains(NSEventModifierFlags::Command));
    msg["caps"] = json!(f.contains(NSEventModifierFlags::CapsLock));
}

/// Yul-Kürzel (Cmd statt Strg): dieselben wie in [`crate::keys`], dazu die Mac-üblichen
/// Cmd+[ / Cmd+] für Zurück/Vor und Cmd+R für Neu laden.
fn shortcut(event: &NSEvent) -> Option<Action> {
    let f = event.modifierFlags();
    if f.contains(NSEventModifierFlags::Option) || f.contains(NSEventModifierFlags::Control) {
        return None;
    }
    if !f.contains(NSEventModifierFlags::Command) {
        return (event.keyCode() == 0x61 && !f.contains(NSEventModifierFlags::Shift)).then_some(Action::FocusOmnibox);
    }
    let shift = f.contains(NSEventModifierFlags::Shift);
    // Tastenbelegung zählt (deutsches Layout: „,“ liegt woanders als auf US).
    let c = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
    Some(match (c.as_str(), shift) {
        ("d", true) => Action::Debug,
        ("l", false) => Action::FocusOmnibox,
        ("k", false) => Action::Stack,
        ("e", false) => Action::SwitchEngine,
        ("j", false) => Action::Summarize,
        (",", false) => Action::Settings,
        ("t", false) => Action::NewPage,
        ("r", false) => Action::Reload,
        ("[", false) => Action::Back,
        ("]", false) => Action::Forward,
        _ => return None,
    })
}

/// Eingegebenes Zeichen. Mit Ctrl liefert macOS Steuerzeichen – dann die Taste ohne
/// Modifikatoren (wie Browser auf dem Mac).
fn typed_text(event: &NSEvent, f: NSEventModifierFlags) -> String {
    let chars = if f.contains(NSEventModifierFlags::Control) || f.contains(NSEventModifierFlags::Command) {
        event.charactersIgnoringModifiers()
    } else {
        event.characters()
    };
    let s = chars.map(|s| s.to_string()).unwrap_or_default();
    // Funktionstasten liegen im privaten Bereich U+F700…U+F8FF (nicht als Text weitergeben).
    if s.chars().any(|c| ('\u{F700}'..='\u{F8FF}').contains(&c) || c.is_control()) { String::new() } else { s }
}

/// Modifikatortaste zu `flagsChanged`: W3C-Name und zugehöriges Flag.
fn modifier_key(code: u16) -> Option<(&'static str, NSEventModifierFlags)> {
    Some(match code {
        0x38 | 0x3C => ("Shift", NSEventModifierFlags::Shift),
        0x3B | 0x3E => ("Control", NSEventModifierFlags::Control),
        0x3A | 0x3D => ("Alt", NSEventModifierFlags::Option),
        0x37 | 0x36 => ("Meta", NSEventModifierFlags::Command),
        0x39 => ("CapsLock", NSEventModifierFlags::CapsLock),
        _ => return None,
    })
}

/// Benannte Tasten (W3C `key`) nach macOS-Tastencode.
fn named_key(code: u16) -> Option<&'static str> {
    Some(match code {
        0x24 | 0x4C => "Enter",
        0x30 => "Tab",
        0x33 => "Backspace",
        0x35 => "Escape",
        0x75 => "Delete",
        0x73 => "Home",
        0x77 => "End",
        0x74 => "PageUp",
        0x79 => "PageDown",
        0x7B => "ArrowLeft",
        0x7C => "ArrowRight",
        0x7D => "ArrowDown",
        0x7E => "ArrowUp",
        0x72 => "Insert",
        0x7A => "F1",
        0x78 => "F2",
        0x63 => "F3",
        0x76 => "F4",
        0x60 => "F5",
        0x61 => "F6",
        0x62 => "F7",
        0x64 => "F8",
        0x65 => "F9",
        0x6D => "F10",
        0x67 => "F11",
        0x6F => "F12",
        _ => return None,
    })
}

/// Physische Taste (W3C `code`) nach macOS-Tastencode (ANSI-Belegung, wie in Chromium).
fn key_code(code: u16) -> &'static str {
    match code {
        0x00 => "KeyA",
        0x01 => "KeyS",
        0x02 => "KeyD",
        0x03 => "KeyF",
        0x04 => "KeyH",
        0x05 => "KeyG",
        0x06 => "KeyZ",
        0x07 => "KeyX",
        0x08 => "KeyC",
        0x09 => "KeyV",
        0x0A => "IntlBackslash",
        0x0B => "KeyB",
        0x0C => "KeyQ",
        0x0D => "KeyW",
        0x0E => "KeyE",
        0x0F => "KeyR",
        0x10 => "KeyY",
        0x11 => "KeyT",
        0x12 => "Digit1",
        0x13 => "Digit2",
        0x14 => "Digit3",
        0x15 => "Digit4",
        0x16 => "Digit6",
        0x17 => "Digit5",
        0x18 => "Equal",
        0x19 => "Digit9",
        0x1A => "Digit7",
        0x1B => "Minus",
        0x1C => "Digit8",
        0x1D => "Digit0",
        0x1E => "BracketRight",
        0x1F => "KeyO",
        0x20 => "KeyU",
        0x21 => "BracketLeft",
        0x22 => "KeyI",
        0x23 => "KeyP",
        0x24 => "Enter",
        0x25 => "KeyL",
        0x26 => "KeyJ",
        0x27 => "Quote",
        0x28 => "KeyK",
        0x29 => "Semicolon",
        0x2A => "Backslash",
        0x2B => "Comma",
        0x2C => "Slash",
        0x2D => "KeyN",
        0x2E => "KeyM",
        0x2F => "Period",
        0x30 => "Tab",
        0x31 => "Space",
        0x32 => "Backquote",
        0x33 => "Backspace",
        0x35 => "Escape",
        0x36 => "MetaRight",
        0x37 => "MetaLeft",
        0x38 => "ShiftLeft",
        0x39 => "CapsLock",
        0x3A => "AltLeft",
        0x3B => "ControlLeft",
        0x3C => "ShiftRight",
        0x3D => "AltRight",
        0x3E => "ControlRight",
        0x41 => "NumpadDecimal",
        0x43 => "NumpadMultiply",
        0x45 => "NumpadAdd",
        0x47 => "NumLock",
        0x4B => "NumpadDivide",
        0x4C => "NumpadEnter",
        0x4E => "NumpadSubtract",
        0x51 => "NumpadEqual",
        0x52 => "Numpad0",
        0x53 => "Numpad1",
        0x54 => "Numpad2",
        0x55 => "Numpad3",
        0x56 => "Numpad4",
        0x57 => "Numpad5",
        0x58 => "Numpad6",
        0x59 => "Numpad7",
        0x5B => "Numpad8",
        0x5C => "Numpad9",
        0x60 => "F5",
        0x61 => "F6",
        0x62 => "F7",
        0x63 => "F3",
        0x64 => "F8",
        0x65 => "F9",
        0x67 => "F11",
        0x6D => "F10",
        0x6F => "F12",
        0x72 => "Insert",
        0x73 => "Home",
        0x74 => "PageUp",
        0x75 => "Delete",
        0x76 => "F4",
        0x77 => "End",
        0x78 => "F2",
        0x79 => "PageDown",
        0x7A => "F1",
        0x7B => "ArrowLeft",
        0x7C => "ArrowRight",
        0x7D => "ArrowDown",
        0x7E => "ArrowUp",
        _ => "Unidentified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_have_codes() {
        for code in 0u16..0x80 {
            if let Some(name) = named_key(code) {
                assert_ne!(key_code(code), "Unidentified", "{name}");
            }
        }
    }
}
