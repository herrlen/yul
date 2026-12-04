//! Seiten-Compiler für Engine B auf dem Mac (WKWebView).
//!
//! WKWebView legt Requests nicht einzeln vor wie WebView2 (`compiler_win`). Deshalb:
//! - Netzwerkfilter: die Filterlisten als `WKContentRuleList`. Yul übersetzt sie einmal je
//!   Listenstand (`webkit::rules_json`), WebKit kompiliert sie und hebt sie unter einer
//!   Kennung auf. Sites mit „vollständig laden“ stehen als Ausnahme am Ende der Liste.
//! - Consent: das Ablehnen-Skript als `WKUserScript` in allen Frames. Es prüft selbst, ob die
//!   Seite zu einer Site mit „vollständig laden“ gehört.
//! - Kosmetik läuft wie überall über `COSMETIC_JS` und IPC.
//!
//! WebKit meldet nicht, was es blockiert. Die Leiste zählt auf dem Mac deshalb nur Kosmetik
//! und Consent, und das Skript-Budget für Drittanbieter gibt es hier nicht.
//!
//! Alles läuft im Hauptthread: `install` für jede neue Ansicht, `sync` in jedem Frame.

use std::cell::{OnceCell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::{Retained, Weak};
use objc2_foundation::{NSArray, NSError, NSString};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKUserContentController, WKUserScript, WKUserScriptInjectionTime,
};
use wry::WebViewExtMacOS;
use yul_core::compiler::{Compiler, ListStore, webkit};

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Filterstand plus Ausnahmen – daraus wird eine kompilierte Liste.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Rules {
    built_at: u64,
    sites: Vec<String>,
}

impl Rules {
    /// Kennung im Speicher von WebKit; ändert sich mit Listenstand und Ausnahmen.
    fn identifier(&self) -> String {
        let mut h = DefaultHasher::new();
        self.sites.hash(&mut h);
        format!("{PREFIX}{}-{:016x}", self.built_at, h.finish())
    }
}

const PREFIX: &str = "yul-";

/// Antworten von WebKit (kommen im Hauptthread, aber außerhalb von `sync`).
enum Done {
    Found(Rules, Option<Retained<WKContentRuleList>>),
    Compiled(Rules, Result<Retained<WKContentRuleList>, String>),
}

struct State {
    filters: PathBuf,
    wake: Wake,
    views: Vec<Weak<WKUserContentController>>,
    /// Consent-Skript in allen Ansichten mit den Sites, für die es nicht greift.
    /// `None` = Compiler aus.
    consent: Option<(Vec<String>, Retained<WKUserScript>)>,
    /// Kompilierte Regeln in allen Ansichten.
    applied: Option<(Rules, Retained<WKContentRuleList>)>,
    /// In Arbeit (nachschlagen, übersetzen, kompilieren) – oder gescheitert, dann bis sich
    /// der Wunsch ändert.
    pending: Option<Rules>,
    json_tx: Sender<(Rules, anyhow::Result<String>)>,
    json_rx: Receiver<(Rules, anyhow::Result<String>)>,
}

thread_local! {
    static STATE: OnceCell<RefCell<State>> = const { OnceCell::new() };
    static DONE: RefCell<Vec<Done>> = const { RefCell::new(Vec::new()) };
}

/// Einmal beim Start: Filterordner und wie die Oberfläche geweckt wird.
pub fn init(filters: PathBuf, wake: Wake) {
    let (json_tx, json_rx) = channel();
    STATE.with(|s| {
        let _ = s.set(RefCell::new(State {
            filters,
            wake,
            views: Vec::new(),
            consent: None,
            applied: None,
            pending: None,
            json_tx,
            json_rx,
        }));
    });
}

/// Hängt Filter und Consent-Skript an eine neue Ansicht.
pub fn install(view: &wry::WebView) {
    let manager = view.manager();
    with_state(|s| {
        // SAFETY: Hauptthread; Skript und Liste leben, solange sie in `State` stehen.
        unsafe {
            if let Some((_, script)) = &s.consent {
                manager.addUserScript(script);
            }
            if let Some((_, list)) = &s.applied {
                manager.addContentRuleList(list);
            }
        }
        s.views.retain(|w| w.load().is_some());
        s.views.push(Weak::from_retained(&manager));
    });
}

/// Gleicht alle Ansichten mit dem Compiler ab (an/aus, Filterstand, „vollständig laden“).
/// Billig, wenn sich nichts geändert hat – läuft in jedem Frame.
pub fn sync(comp: &Compiler) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let done = DONE.with_borrow_mut(std::mem::take);
    with_state(|s| {
        let sites = comp.full_load_sites();

        // Consent.
        let consent = comp.enabled.then(|| sites.clone());
        if consent.as_ref() != s.consent.as_ref().map(|(k, _)| k) {
            s.set_consent(consent, mtm);
        }

        // Antworten von WebKit und vom Übersetzer.
        for d in done {
            match d {
                Done::Found(r, Some(list)) if s.pending.as_ref() == Some(&r) => s.apply(r, list, mtm),
                Done::Found(r, None) if s.pending.as_ref() == Some(&r) => s.translate(r),
                Done::Compiled(r, Ok(list)) if s.pending.as_ref() == Some(&r) => {
                    log::info!("WebKit-Filter kompiliert ({})", r.identifier());
                    s.apply(r, list, mtm);
                }
                Done::Compiled(r, Err(e)) if s.pending.as_ref() == Some(&r) => {
                    log::error!("WebKit-Filter nicht kompilierbar: {e}");
                }
                _ => {}
            }
        }
        while let Ok((r, json)) = s.json_rx.try_recv() {
            if s.pending.as_ref() != Some(&r) {
                continue;
            }
            match json {
                Ok(json) => compile(r, &json, mtm, s.wake.clone()),
                Err(e) => log::error!("WebKit-Filter nicht übersetzbar: {e:#}"),
            }
        }

        // Regeln.
        let wanted = match &comp.lists {
            Some(info) if comp.enabled => Some(Rules { built_at: info.built_at, sites }),
            _ => None,
        };
        match wanted {
            None => {
                s.pending = None;
                s.remove_rules();
            }
            Some(r) => {
                let applied = s.applied.as_ref().map(|(k, _)| k);
                if applied != Some(&r) && s.pending.as_ref() != Some(&r) {
                    s.pending = Some(r.clone());
                    look_up(r, mtm, s.wake.clone());
                }
            }
        }
    });
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(s) = s.get()
            && let Ok(mut s) = s.try_borrow_mut()
        {
            f(&mut s);
        }
    });
}

/// Meldet eine Antwort von WebKit für das nächste `sync`.
fn push_done(d: Done, wake: &Wake) {
    DONE.with_borrow_mut(|v| v.push(d));
    wake();
}

impl State {
    fn managers(&mut self) -> Vec<Retained<WKUserContentController>> {
        self.views.retain(|w| w.load().is_some());
        self.views.iter().filter_map(Weak::load).collect()
    }

    fn set_consent(&mut self, sites: Option<Vec<String>>, mtm: MainThreadMarker) {
        let script = sites.as_ref().map(|sites| {
            let source = NSString::from_str(&webkit::consent_script_except(sites));
            // SAFETY: Hauptthread, gültiger String.
            unsafe {
                WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                    mtm.alloc(),
                    &source,
                    WKUserScriptInjectionTime::AtDocumentStart,
                    false,
                )
            }
        });
        let old = self.consent.take().map(|(_, s)| s);
        for m in self.managers() {
            // SAFETY: Hauptthread. Einzeln entfernen kann WebKit Skripte nicht: alle raus und
            // alle außer dem alten Consent-Skript in derselben Reihenfolge wieder rein.
            unsafe {
                if let Some(old) = &old {
                    let all = m.userScripts();
                    m.removeAllUserScripts();
                    for s in all.iter() {
                        if !std::ptr::eq(Retained::as_ptr(&s), Retained::as_ptr(old)) {
                            m.addUserScript(&s);
                        }
                    }
                }
                if let Some(new) = &script {
                    m.addUserScript(new);
                }
            }
        }
        self.consent = sites.zip(script);
    }

    fn apply(&mut self, rules: Rules, list: Retained<WKContentRuleList>, mtm: MainThreadMarker) {
        self.remove_rules();
        for m in self.managers() {
            // SAFETY: Hauptthread.
            unsafe { m.addContentRuleList(&list) };
        }
        self.pending = None;
        remove_others(&rules.identifier(), mtm);
        self.applied = Some((rules, list));
    }

    fn remove_rules(&mut self) {
        let Some((_, list)) = self.applied.take() else { return };
        for m in self.managers() {
            // SAFETY: Hauptthread.
            unsafe { m.removeContentRuleList(&list) };
        }
    }

    /// Übersetzt die Listen im Hintergrund (beim ersten Mal ein paar Sekunden).
    fn translate(&self, rules: Rules) {
        let (dir, tx, wake) = (self.filters.clone(), self.json_tx.clone(), self.wake.clone());
        let spawned = std::thread::Builder::new().name("yul-webkit-filter".into()).spawn(move || {
            let json = ListStore::new(dir)
                .and_then(|store| store.webkit_rules(rules.built_at))
                .map(|json| webkit::with_full_load_exceptions(&json, &rules.sites));
            let _ = tx.send((rules, json));
            wake();
        });
        if let Err(e) = spawned {
            log::error!("WebKit-Filter: Thread nicht gestartet: {e}");
        }
    }
}

fn store(mtm: MainThreadMarker) -> Option<Retained<WKContentRuleListStore>> {
    // SAFETY: Hauptthread.
    unsafe { WKContentRuleListStore::defaultStore(mtm) }
}

/// Schon kompiliert (früherer Start)? Antwort als `Done::Found`.
fn look_up(rules: Rules, mtm: MainThreadMarker, wake: Wake) {
    let Some(store) = store(mtm) else { return };
    let id = NSString::from_str(&rules.identifier());
    let block = RcBlock::new(move |list: *mut WKContentRuleList, _err: *mut NSError| {
        // SAFETY: WebKit übergibt eine gültige Liste oder null.
        let list = unsafe { Retained::retain(list) };
        push_done(Done::Found(rules.clone(), list), &wake);
    });
    // SAFETY: Hauptthread, gültige Argumente.
    unsafe { store.lookUpContentRuleListForIdentifier_completionHandler(Some(&id), Some(&*block)) };
}

/// Lässt WebKit die Regeln kompilieren. Antwort als `Done::Compiled`.
fn compile(rules: Rules, json: &str, mtm: MainThreadMarker, wake: Wake) {
    let Some(store) = store(mtm) else { return };
    let id = NSString::from_str(&rules.identifier());
    let json = NSString::from_str(json);
    let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
        // SAFETY: WebKit übergibt gültige Objekte oder null.
        let result = match unsafe { Retained::retain(list) } {
            Some(list) => Ok(list),
            None => Err(unsafe { err.as_ref() }
                .map(|e| e.localizedDescription().to_string())
                .unwrap_or_else(|| "unbekannter Fehler".into())),
        };
        push_done(Done::Compiled(rules.clone(), result), &wake);
    });
    // SAFETY: Hauptthread, gültige Argumente.
    unsafe {
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&id),
            Some(&json),
            Some(&*block),
        );
    }
}

/// Räumt ältere Yul-Listen aus dem Speicher von WebKit.
fn remove_others(keep: &str, mtm: MainThreadMarker) {
    let Some(store) = store(mtm) else { return };
    let keep = keep.to_owned();
    let s = store.clone();
    let block = RcBlock::new(move |ids: *mut NSArray<NSString>| {
        // SAFETY: WebKit übergibt ein gültiges Array oder null.
        let Some(ids) = (unsafe { ids.as_ref() }) else { return };
        for id in ids.iter() {
            let name = id.to_string();
            if name.starts_with(PREFIX) && name != keep {
                let done = RcBlock::new(|_err: *mut NSError| {});
                // SAFETY: Hauptthread (WebKit ruft im Hauptthread zurück).
                unsafe { s.removeContentRuleListForIdentifier_completionHandler(Some(&id), Some(&*done)) };
            }
        }
    });
    // SAFETY: Hauptthread.
    unsafe { store.getAvailableContentRuleListIdentifiers(Some(&*block)) };
}
