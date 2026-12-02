//! Seiten-Compiler für Engine B unter Windows (WebView2).
//!
//! - `WebResourceRequested` für alle Requests (inkl. iframes/Worker) → Filter + Skript-Budget
//! - `WebResourceResponseReceived` → Größe von Drittanbieter-Skripten fürs Budget
//! - `NavigationStarting` → neue Seite, Consent-Skript je nach Domain an/aus

use std::cell::RefCell;
use std::rc::Rc;

use lenny_core::compiler::{CONSENT_JS, Compiler, ResourceType, ViewId};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, NavigationStartingEventHandler,
    WebResourceRequestedEventHandler, WebResourceResponseReceivedEventHandler, take_pwstr,
};
use windows::Win32::System::Com::IStream;
use windows::core::{HSTRING, Interface, PWSTR, w};
use wry::WebViewExtWindows;

pub fn install(view: &wry::WebView, id: ViewId, compiler: Rc<RefCell<Compiler>>) -> windows::core::Result<()> {
    let core = view.webview();
    let env = view.environment();

    unsafe {
        // Ab WebView2 1.0.2210 lassen sich auch Requests aus iframes und Workern abfangen.
        match core.cast::<ICoreWebView2_22>() {
            Ok(c22) => c22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?,
            Err(_) => core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?,
        }

        let mut token = 0i64;

        // Neue Seite.
        let consent = Rc::new(ConsentScript::default());
        let (c, wv) = (compiler.clone(), core.clone());
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                let active = match c.try_borrow_mut() {
                    Ok(mut c) => {
                        c.begin_page(id, &uri);
                        c.active(id)
                    }
                    Err(_) => true,
                };
                consent.set_enabled(&wv, active);
                Ok(())
            })),
            &mut token,
        )?;

        // Jeder Request: Filter + Budget.
        let c = compiler.clone();
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let req = args.Request()?;
                let mut uri = PWSTR::null();
                req.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                args.ResourceContext(&mut ctx)?;

                let Ok(mut comp) = c.try_borrow_mut() else { return Ok(()) };
                if comp.check_request(id, &uri, map_context(ctx)).is_block() {
                    drop(comp);
                    let resp = env.CreateWebResourceResponse(
                        None::<&IStream>,
                        403,
                        w!("Blocked by Lenny"),
                        w!(""),
                    )?;
                    args.SetResponse(&resp)?;
                }
                Ok(())
            })),
            &mut token,
        )?;

        // Antworten: Größe von Drittanbieter-Skripten.
        if let Ok(core2) = core.cast::<ICoreWebView2_2>() {
            let c = compiler.clone();
            core2.add_WebResourceResponseReceived(
                &WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut uri = PWSTR::null();
                    args.Request()?.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    let len = content_length(&args);
                    if let Ok(mut comp) = c.try_borrow_mut() {
                        comp.on_response(id, &uri, len);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
    }
    Ok(())
}

fn content_length(args: &ICoreWebView2WebResourceResponseReceivedEventArgs) -> Option<u64> {
    unsafe {
        let headers = args.Response().ok()?.Headers().ok()?;
        let mut v = PWSTR::null();
        headers.GetHeader(w!("Content-Length"), &mut v).ok()?;
        take_pwstr(v).trim().parse().ok()
    }
}

fn map_context(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> ResourceType {
    match ctx {
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => ResourceType::Document,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => ResourceType::Stylesheet,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => ResourceType::Image,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_TEXT_TRACK => {
            ResourceType::Media
        }
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => ResourceType::Font,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => ResourceType::Script,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE => ResourceType::Xhr,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_CSP_VIOLATION_REPORT => {
            ResourceType::Ping
        }
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET => ResourceType::Websocket,
        _ => ResourceType::Other,
    }
}

/// Das Consent-Skript wird dynamisch registriert, damit es auf Domains mit
/// „vollständig laden“ (oder bei abgeschaltetem Compiler) nicht läuft.
#[derive(Default)]
struct ConsentScript {
    /// `Some(id)` = registriert, `Some("")` = Registrierung läuft.
    id: Rc<RefCell<Option<String>>>,
}

impl ConsentScript {
    fn set_enabled(&self, wv: &ICoreWebView2, on: bool) {
        let current = self.id.borrow().clone();
        unsafe {
            match (on, current) {
                (true, None) => {
                    *self.id.borrow_mut() = Some(String::new());
                    let slot = self.id.clone();
                    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                        move |hr, id| {
                            *slot.borrow_mut() = if hr.is_ok() { Some(id) } else { None };
                            Ok(())
                        },
                    ));
                    if wv.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(CONSENT_JS), &handler).is_err() {
                        *self.id.borrow_mut() = None;
                    }
                }
                (false, Some(id)) if !id.is_empty() => {
                    let _ = wv.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(id));
                    *self.id.borrow_mut() = None;
                }
                _ => {}
            }
        }
    }
}
