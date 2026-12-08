//! Dialoge, Auswahllisten, Dateiauswahl und Kontextmenü.
//!
//! Servo fragt über `show_embedder_control` (bzw. `request_unload` für „Seite verlassen?“)
//! und wartet auf die Antwort.
//!
//! Windows: native Windows-UI hier im Prozess. Jeder Dialog läuft in einem eigenen Thread –
//! Servos Event-Loop läuft weiter (malen, Netzwerk), und es gibt keine verschachtelten
//! Aufrufe in winit. Das Ergebnis kommt als [`UserEvent::Control`] zurück auf den
//! Hauptthread, wo die wartende Anfrage liegt. (Yul könnte diese UI nicht zeichnen: das
//! Servo-Kindfenster liegt über der Shell.)
//!
//! macOS: Dieser Prozess hat kein sichtbares Fenster. Yul zeigt Dialoge und Menüs nativ an
//! (Ereignis `control`) und schickt die Antwort als Befehl `answer` zurück.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;

use servo::{
    AllowOrDenyRequest, ContextMenu, ContextMenuAction, ContextMenuItem, EmbedderControl,
    EmbedderControlId, SelectElement, SelectElementOptionOrOptgroup, SimpleDialog,
};
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Antwort eines Dialog-Threads.
#[derive(Debug)]
pub enum Answer {
    Cancel,
    Ok,
    Text(String),
    Paths(Vec<PathBuf>),
    /// Gewählter Menüeintrag (Index in der Liste, die der Thread bekommen hat).
    Index(usize),
}

impl Answer {
    /// Antwort von Yul (Befehl `answer`, macOS).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn from_json(v: &serde_json::Value) -> Self {
        if let Some(i) = v["index"].as_u64() {
            return Answer::Index(i as usize);
        }
        if let Some(paths) = v["paths"].as_array() {
            let paths: Vec<PathBuf> = paths.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect();
            return if paths.is_empty() { Answer::Cancel } else { Answer::Paths(paths) };
        }
        if let Some(t) = v["text"].as_str() {
            return Answer::Text(t.to_owned());
        }
        if v["ok"].as_bool() == Some(true) { Answer::Ok } else { Answer::Cancel }
    }
}

#[derive(Clone, Copy)]
pub enum Kind {
    Alert,
    Confirm,
}

pub enum Item {
    Entry { label: String, enabled: bool, checked: bool, index: usize },
    Header(String),
    Separator,
}

/// Was angezeigt werden soll. Menüs: Lage `(x, y)` in physischen Pixeln relativ zur Ansicht.
enum Request {
    Message { title: String, text: String, kind: Kind },
    Prompt { title: String, text: String, value: String },
    Files { filters: Vec<String>, multi: bool, dir: bool },
    Menu { at: (i32, i32), items: Vec<Item> },
}

enum Pending {
    Dialog(SimpleDialog),
    Files(servo::FilePicker),
    Select(SelectElement, Vec<usize>),
    Menu(ContextMenu, Vec<ContextMenuAction>),
    Unload(AllowOrDenyRequest),
}

impl Pending {
    fn id(&self) -> Option<EmbedderControlId> {
        Some(match self {
            Pending::Files(f) => f.id(),
            Pending::Select(s, _) => s.id(),
            Pending::Menu(m, _) => m.id(),
            // Servo verrät die Kennung einfacher Dialoge nicht; sie bleiben bis zur Antwort.
            Pending::Dialog(_) | Pending::Unload(_) => return None,
        })
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub struct Controls {
    proxy: EventLoopProxy<UserEvent>,
    pending: RefCell<HashMap<u64, Pending>>,
    next: Cell<u64>,
    /// Im AppContainer: Dateiauswahl übernimmt Yul (`pick_files` → Befehl `files`) – Servo
    /// darf die Originaldateien nicht lesen, Yul legt Kopien ins Servo-Profil.
    brokered: bool,
}

impl Controls {
    pub fn new(proxy: EventLoopProxy<UserEvent>, brokered: bool) -> Self {
        Self { proxy, pending: RefCell::default(), next: Cell::new(1), brokered }
    }

    /// Antwort von Yul auf `pick_files`.
    pub fn files_from_yul(&self, token: u64, paths: Vec<PathBuf>) {
        let answer = if paths.is_empty() { Answer::Cancel } else { Answer::Paths(paths) };
        self.answer(token, answer);
    }

    /// Merkt sich die Anfrage und zeigt sie an: unter Windows im Dialog-Thread, auf dem Mac
    /// über Yul. `owner`: Kindfenster der Ansicht (Windows), `view`: Yuls Kennung der Ansicht.
    #[cfg(target_os = "macos")]
    fn ask(&self, _owner: isize, view: u64, pending: Pending, req: Request) {
        let token = self.next.replace(self.next.get() + 1);
        self.pending.borrow_mut().insert(token, pending);
        let mut msg = match req {
            Request::Message { title, text, kind } => {
                let kind = match kind {
                    Kind::Alert => "alert",
                    Kind::Confirm => "confirm",
                };
                serde_json::json!({"kind": kind, "title": title, "text": text})
            },
            Request::Prompt { title, text, value } => {
                serde_json::json!({"kind": "prompt", "title": title, "text": text, "value": value})
            },
            Request::Files { filters, multi, dir } => {
                serde_json::json!({"kind": "files", "filters": filters, "multi": multi, "dir": dir})
            },
            Request::Menu { at, items } => {
                let items: Vec<serde_json::Value> = items
                    .into_iter()
                    .map(|i| match i {
                        Item::Entry { label, enabled, checked, index } => serde_json::json!({
                            "label": label, "enabled": enabled, "checked": checked, "index": index,
                        }),
                        Item::Header(h) => serde_json::json!({"header": h}),
                        Item::Separator => serde_json::json!({"sep": true}),
                    })
                    .collect();
                serde_json::json!({"kind": "menu", "x": at.0, "y": at.1, "items": items})
            },
        };
        msg["t"] = "control".into();
        msg["id"] = view.into();
        msg["token"] = token.into();
        crate::emit(msg);
    }

    #[cfg(windows)]
    fn ask(&self, owner: isize, _view: u64, pending: Pending, req: Request) {
        if let Request::Files { filters, multi, dir } = &req
            && self.brokered
        {
            let token = self.next.replace(self.next.get() + 1);
            self.pending.borrow_mut().insert(token, pending);
            crate::emit(serde_json::json!({
                "t": "pick_files", "token": token, "filters": filters, "multi": multi, "dir": dir,
            }));
            return;
        }
        self.spawn(pending, move || match req {
            Request::Message { title, text, kind } => ui::message(owner, &title, &text, kind),
            Request::Prompt { title, text, value } => {
                ui::prompt(owner, &title, &text, &value).map_or(Answer::Cancel, Answer::Text)
            },
            Request::Files { filters, multi, dir } => ui::files(owner, &filters, multi, dir),
            Request::Menu { at, items } => ui::menu(owner, ui::to_screen(owner, at.0, at.1), &items),
        });
    }

    /// Merkt sich die Anfrage und startet den Dialog-Thread.
    #[cfg(windows)]
    fn spawn(&self, pending: Pending, ui: impl FnOnce() -> Answer + Send + 'static) {
        let token = self.next.replace(self.next.get() + 1);
        self.pending.borrow_mut().insert(token, pending);
        let proxy = self.proxy.clone();
        let ok = std::thread::Builder::new().name("yul-dialog".into()).spawn(move || {
            let answer = ui();
            let _ = proxy.send_event(UserEvent::Control(token, answer));
        });
        if ok.is_err() {
            // Ohne Thread keine UI: Anfrage fallen lassen (Servo nimmt dann „abgebrochen“).
            self.pending.borrow_mut().remove(&token);
        }
    }

    /// `owner`: Kindfenster der Ansicht (Windows), `view`: Yuls Kennung der Ansicht,
    /// `site`: Host der Seite (für den Dialogtitel).
    pub fn show(&self, owner: isize, view: u64, site: &str, control: EmbedderControl) {
        match control {
            EmbedderControl::SimpleDialog(d) => {
                let title = format!("{site} meldet");
                let req = match &d {
                    SimpleDialog::Alert(a) => Request::Message { title, text: a.message().to_owned(), kind: Kind::Alert },
                    SimpleDialog::Confirm(c) => {
                        Request::Message { title, text: c.message().to_owned(), kind: Kind::Confirm }
                    },
                    SimpleDialog::Prompt(p) => Request::Prompt {
                        title,
                        text: p.message().to_owned(),
                        value: p.current_value().to_owned(),
                    },
                };
                self.ask(owner, view, Pending::Dialog(d), req);
            },
            EmbedderControl::FilePicker(f) => {
                let filters: Vec<String> = f
                    .filter_patterns()
                    .iter()
                    .map(|p| p.0.trim_start_matches(['*', '.']).to_owned())
                    .filter(|p| !p.is_empty() && !p.contains('/'))
                    .collect();
                let (multi, dir) = (f.allow_select_multiple(), f.select_directory());
                self.ask(owner, view, Pending::Files(f), Request::Files { filters, multi, dir });
            },
            EmbedderControl::SelectElement(s) => {
                let mut items = Vec::new();
                let mut ids = Vec::new();
                let selected = s.selected_options();
                let mut option = |o: &servo::SelectElementOption, indent: bool, items: &mut Vec<Item>| {
                    let label = if indent { format!("    {}", o.label) } else { o.label.clone() };
                    items.push(Item::Entry {
                        label,
                        enabled: !o.is_disabled,
                        checked: selected.contains(&o.id),
                        index: ids.len(),
                    });
                    ids.push(o.id);
                };
                for entry in s.options() {
                    match entry {
                        SelectElementOptionOrOptgroup::Option(o) => option(o, false, &mut items),
                        SelectElementOptionOrOptgroup::Optgroup { label, options } => {
                            items.push(Item::Header(label.clone()));
                            for o in options {
                                option(o, true, &mut items);
                            }
                        },
                    }
                }
                let r = s.position();
                let at = (r.min.x, r.max.y);
                self.ask(owner, view, Pending::Select(s, ids), Request::Menu { at, items });
            },
            EmbedderControl::ContextMenu(m) => {
                let mut items = Vec::new();
                let mut actions = Vec::new();
                for item in m.items() {
                    match item {
                        ContextMenuItem::Item { label, action, enabled } => {
                            items.push(Item::Entry {
                                label: menu_label(*action).map_or_else(|| label.clone(), str::to_owned),
                                enabled: *enabled,
                                checked: false,
                                index: actions.len(),
                            });
                            actions.push(*action);
                        },
                        ContextMenuItem::Separator => items.push(Item::Separator),
                    }
                }
                if actions.is_empty() {
                    m.dismiss();
                    return;
                }
                let r = m.position();
                let at = (r.min.x, r.min.y);
                self.ask(owner, view, Pending::Menu(m, actions), Request::Menu { at, items });
            },
            // Ohne eigenen Farbwähler bleibt die Farbe, wie sie ist.
            EmbedderControl::ColorPicker(c) => c.submit(),
            // IME und Tooltips: noch nicht angebunden (Tooltips zeigt Yul nicht an).
            EmbedderControl::InputMethod(_) | EmbedderControl::Tooltip(_) => {},
        }
    }

    /// „Diese Seite verlassen?“ (`beforeunload` mit Eingaben).
    pub fn unload(&self, owner: isize, view: u64, site: &str, request: AllowOrDenyRequest) {
        let req = Request::Message {
            title: format!("{site} meldet"),
            text: "Diese Seite fragt, ob du sie wirklich verlassen möchtest.\n\
                   Eingegebene Daten werden möglicherweise nicht gespeichert."
                .to_owned(),
            kind: Kind::Confirm,
        };
        self.ask(owner, view, Pending::Unload(request), req);
    }

    /// Servo zieht die Anfrage zurück (z. B. Seite navigiert weg). Ein offener Dialog bleibt
    /// stehen, seine Antwort läuft dann ins Leere.
    pub fn hide(&self, id: EmbedderControlId) {
        self.pending.borrow_mut().retain(|_, p| p.id() != Some(id));
    }

    /// Antwort eines Dialog-Threads an Servo weitergeben.
    pub fn answer(&self, token: u64, answer: Answer) {
        let Some(p) = self.pending.borrow_mut().remove(&token) else { return };
        match (p, answer) {
            (Pending::Dialog(SimpleDialog::Prompt(mut p)), Answer::Text(t)) => {
                p.set_current_value(&t);
                p.confirm();
            },
            (Pending::Dialog(d), Answer::Ok) => d.confirm(),
            (Pending::Dialog(d), _) => d.dismiss(),
            (Pending::Files(mut f), Answer::Paths(paths)) if !paths.is_empty() => {
                f.select(&paths);
                f.submit();
            },
            (Pending::Files(f), _) => f.dismiss(),
            (Pending::Select(mut s, ids), Answer::Index(i)) => {
                if let Some(&id) = ids.get(i) {
                    s.select(vec![id]);
                }
                s.submit();
            },
            // Abgebrochen: Auswahl bleibt wie sie war.
            (Pending::Select(s, _), _) => s.submit(),
            (Pending::Menu(m, actions), Answer::Index(i)) => match actions.get(i) {
                Some(&a) => m.select(a),
                None => m.dismiss(),
            },
            (Pending::Menu(m, _), _) => m.dismiss(),
            (Pending::Unload(r), Answer::Ok) => r.allow(),
            (Pending::Unload(r), _) => r.deny(),
        }
    }
}

/// Deutsche Beschriftung der Standard-Einträge im Kontextmenü.
fn menu_label(a: ContextMenuAction) -> Option<&'static str> {
    Some(match a {
        ContextMenuAction::GoBack => "Zurück",
        ContextMenuAction::GoForward => "Vorwärts",
        ContextMenuAction::Reload => "Neu laden",
        ContextMenuAction::CopyLink => "Link-Adresse kopieren",
        ContextMenuAction::OpenLinkInNewWebView => "Link öffnen",
        ContextMenuAction::CopyImageLink => "Bild-Adresse kopieren",
        ContextMenuAction::OpenImageInNewView => "Bild öffnen",
        ContextMenuAction::Cut => "Ausschneiden",
        ContextMenuAction::Copy => "Kopieren",
        ContextMenuAction::Paste => "Einfügen",
        ContextMenuAction::SelectAll => "Alles auswählen",
        #[allow(unreachable_patterns)]
        _ => return None,
    })
}

/// Die eigentliche Windows-UI. Alles hier läuft im Dialog-Thread.
#[cfg(windows)]
mod ui {
    use std::cell::RefCell;
    use std::num::NonZeroIsize;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::Once;

    use raw_window_handle::{
        DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
        Win32WindowHandle, WindowHandle,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, DEFAULT_GUI_FONT, GetStockObject};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use super::{Answer, Item, Kind};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Menüs: `&` würde sonst als Tastenkürzel-Markierung verschluckt.
    fn menu_text(s: &str) -> Vec<u16> {
        let s: String = s.chars().filter(|c| !c.is_control()).collect::<String>().replace('&', "&&");
        let s = if s.chars().count() > 80 { s.chars().take(79).chain(Some('…')).collect() } else { s };
        wide(&s)
    }

    /// Punkt im Kindfenster (physische Pixel) → Bildschirmkoordinaten.
    pub fn to_screen(owner: isize, x: i32, y: i32) -> (i32, i32) {
        let mut p = POINT { x, y };
        // SAFETY: `owner` ist ein Fenster-Handle dieses Prozesses (oder 0 – dann schlägt der
        // Aufruf fehl und der Punkt bleibt, wie er ist).
        unsafe { ClientToScreen(owner as HWND, &mut p) };
        (p.x, p.y)
    }

    pub fn message(owner: isize, title: &str, text: &str, kind: Kind) -> Answer {
        let flags = match kind {
            Kind::Alert => MB_OK | MB_ICONINFORMATION,
            Kind::Confirm => MB_OKCANCEL | MB_ICONQUESTION,
        };
        let (title, text) = (wide(title), wide(text));
        // SAFETY: Zeiger auf nullterminierte UTF-16-Puffer, die bis zum Ende leben.
        let r = unsafe { MessageBoxW(owner as HWND, text.as_ptr(), title.as_ptr(), flags | MB_SETFOREGROUND) };
        if r == IDOK { Answer::Ok } else { Answer::Cancel }
    }

    /// Kontextmenü / Auswahlliste an `at` (Bildschirmkoordinaten).
    pub fn menu(owner: isize, at: (i32, i32), items: &[Item]) -> Answer {
        // SAFETY: Alle Handles entstehen und sterben in diesem Thread; Texte sind
        // nullterminiert und leben bis nach dem jeweiligen Aufruf.
        unsafe {
            // TrackPopupMenu braucht ein Fenster dieses Threads, das im Vordergrund steht.
            let class = wide("STATIC");
            let helper = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_POPUP,
                at.0,
                at.1,
                1,
                1,
                owner as HWND,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if helper.is_null() {
                return Answer::Cancel;
            }
            SetForegroundWindow(helper);
            let menu = CreatePopupMenu();
            for item in items {
                match item {
                    Item::Entry { label, enabled, checked, index } => {
                        let mut f = MF_STRING;
                        if !enabled {
                            f |= MF_GRAYED;
                        }
                        if *checked {
                            f |= MF_CHECKED;
                        }
                        AppendMenuW(menu, f, index + 1, menu_text(label).as_ptr());
                    },
                    Item::Header(label) => {
                        AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, menu_text(label).as_ptr());
                    },
                    Item::Separator => {
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                    },
                }
            }
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN,
                at.0,
                at.1,
                0,
                helper,
                null(),
            );
            DestroyMenu(menu);
            DestroyWindow(helper);
            if cmd > 0 { Answer::Index(cmd as usize - 1) } else { Answer::Cancel }
        }
    }

    /// Fenster-Handle für rfd (Eltern des Dateidialogs).
    struct Owner(isize);

    impl HasWindowHandle for Owner {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let hwnd = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
            let raw = RawWindowHandle::Win32(Win32WindowHandle::new(hwnd));
            // SAFETY: Das Kindfenster lebt, solange die Ansicht offen ist; schließt sie
            // während des Dialogs, wird das Handle nur noch als (ungültiger) Besitzer benutzt.
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }

    impl HasDisplayHandle for Owner {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }

    pub fn files(owner: isize, filters: &[String], multi: bool, dir: bool) -> Answer {
        let mut d = rfd::FileDialog::new().set_parent(&Owner(owner));
        if !filters.is_empty() {
            d = d.add_filter("Erlaubte Dateien", filters);
        }
        let paths: Vec<PathBuf> = if dir {
            d.pick_folder().into_iter().collect()
        } else if multi {
            d.pick_files().unwrap_or_default()
        } else {
            d.pick_file().into_iter().collect()
        };
        if paths.is_empty() { Answer::Cancel } else { Answer::Paths(paths) }
    }

    // ---------- prompt(): kleines Eingabefenster ----------

    const ID_EDIT: i32 = 100;
    const CLASS: &str = "YulPrompt";

    thread_local! {
        static RESULT: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    unsafe extern "system" fn prompt_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: Standard-Fensterprozedur; alle Aufrufe mit Handles dieses Fensters.
        unsafe {
            match msg {
                WM_COMMAND => {
                    let id = (wp & 0xffff) as i32;
                    if id == IDOK {
                        let edit = GetDlgItem(hwnd, ID_EDIT);
                        let len = GetWindowTextLengthW(edit).max(0) as usize;
                        let mut buf = vec![0u16; len + 1];
                        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
                        RESULT.with_borrow_mut(|r| *r = Some(String::from_utf16_lossy(&buf[..n])));
                        DestroyWindow(hwnd);
                    } else if id == IDCANCEL {
                        DestroyWindow(hwnd);
                    }
                    0
                },
                WM_CLOSE => {
                    DestroyWindow(hwnd);
                    0
                },
                WM_DESTROY => {
                    PostQuitMessage(0);
                    0
                },
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }

    pub fn prompt(owner: isize, title: &str, text: &str, value: &str) -> Option<String> {
        static REGISTER: Once = Once::new();
        let class = wide(CLASS);
        // SAFETY: Fensterklasse und Fenster dieses Threads; alle Texte nullterminiert und
        // bis nach dem jeweiligen Aufruf gültig.
        unsafe {
            let inst = GetModuleHandleW(null());
            REGISTER.call_once(|| {
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(prompt_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: inst,
                    hIcon: null_mut(),
                    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                    // COLOR_BTNFACE (15) + 1
                    hbrBackground: 16usize as _,
                    lpszMenuName: null(),
                    lpszClassName: class.as_ptr(),
                };
                RegisterClassW(&wc);
            });
            RESULT.with_borrow_mut(|r| *r = None);

            let (w, h) = (440, 170);
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let (x, y) = if GetWindowRect(owner as HWND, &mut rc) != 0 {
                ((rc.left + rc.right - w) / 2, (rc.top + rc.bottom - h) / 2)
            } else {
                (CW_USEDEFAULT, CW_USEDEFAULT)
            };
            let win = CreateWindowExW(
                WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
                class.as_ptr(),
                wide(title).as_ptr(),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                x,
                y,
                w,
                h,
                owner as HWND,
                null_mut(),
                inst,
                null(),
            );
            if win.is_null() {
                return None;
            }
            let font = GetStockObject(DEFAULT_GUI_FONT);
            let child = |class: &str, text: &str, style: u32, ex: u32, id: i32, r: (i32, i32, i32, i32)| {
                let c = CreateWindowExW(
                    ex,
                    wide(class).as_ptr(),
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    r.0,
                    r.1,
                    r.2,
                    r.3,
                    win,
                    id as isize as _,
                    inst,
                    null(),
                );
                SendMessageW(c, WM_SETFONT, font as usize, 1);
                c
            };
            child("STATIC", text, 0, 0, 0, (12, 10, w - 30, 40));
            let edit = child(
                "EDIT",
                value,
                WS_TABSTOP | ES_AUTOHSCROLL as u32,
                WS_EX_CLIENTEDGE,
                ID_EDIT,
                (12, 54, w - 30, 24),
            );
            child("BUTTON", "OK", WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, IDOK, (w - 200, 92, 84, 26));
            child("BUTTON", "Abbrechen", WS_TABSTOP, 0, IDCANCEL, (w - 108, 92, 84, 26));
            ShowWindow(win, SW_SHOW);
            SetForegroundWindow(win);
            SetFocus(edit);
            const EM_SETSEL: u32 = 0x00B1;
            SendMessageW(edit, EM_SETSEL, 0, -1);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                // Enter = OK, Esc = Abbrechen, Tab wechselt.
                if IsDialogMessageW(win, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            RESULT.with_borrow_mut(Option::take)
        }
    }
}
