//! Cookies einer WebView2-Instanz lesen und schreiben (`ICoreWebView2CookieManager`).
//!
//! Der Cookie-Speicher gehört zum Profil (Datenordner), nicht zur einzelnen WebView: Jede
//! WebView desselben Profils sieht dieselben Cookies.

use lenny_core::cookies::{Cookie, SameSite};
use webview2_com::GetCookiesCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{BOOL, HSTRING, Interface, PWSTR};
use wry::WebViewExtWindows;

fn manager(view: &wry::WebView) -> windows::core::Result<ICoreWebView2CookieManager> {
    unsafe { view.webview().cast::<ICoreWebView2_2>()?.CookieManager() }
}

/// Liest alle Cookies des Profils; `done` wird genau einmal aufgerufen (leer bei Fehlern).
pub fn read_all(view: &wry::WebView, done: Box<dyn FnOnce(Vec<Cookie>)>) {
    let mgr = match manager(view) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("CookieManager nicht verfügbar: {e}");
            return done(Vec::new());
        }
    };
    // Der Handler darf `done` nur einmal verbrauchen; bei einem Aufruffehler übernimmt der
    // Fehlerzweig unten.
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(done)));
    let s = slot.clone();
    let handler = GetCookiesCompletedHandler::create(Box::new(move |hr, list| {
        let cookies = match (hr, list) {
            (Ok(()), Some(list)) => convert(&list),
            (Err(e), _) => {
                log::warn!("Cookies lesen: {e}");
                Vec::new()
            }
            _ => Vec::new(),
        };
        if let Some(done) = s.borrow_mut().take() {
            done(cookies);
        }
        Ok(())
    }));
    // Leere URI = alle Cookies des Profils.
    if let Err(e) = unsafe { mgr.GetCookies(&HSTRING::new(), &handler) } {
        log::warn!("GetCookies: {e}");
        if let Some(done) = slot.borrow_mut().take() {
            done(Vec::new());
        }
    }
}

fn convert(list: &ICoreWebView2CookieList) -> Vec<Cookie> {
    let mut n = 0u32;
    if unsafe { list.Count(&mut n) }.is_err() {
        return Vec::new();
    }
    (0..n)
        .filter_map(|i| unsafe { list.GetValueAtIndex(i) }.ok())
        .filter_map(|c| read_cookie(&c).ok())
        .collect()
}

fn read_cookie(c: &ICoreWebView2Cookie) -> windows::core::Result<Cookie> {
    let text = |f: &dyn Fn(*mut PWSTR) -> windows::core::Result<()>| -> windows::core::Result<String> {
        let mut p = PWSTR::null();
        f(&mut p)?;
        // Übernimmt den Speicher (CoTaskMemFree beim Drop).
        Ok(webview2_com::CoTaskMemPWSTR::from(p).to_string())
    };
    unsafe {
        let mut expires = 0.0;
        c.Expires(&mut expires)?;
        let (mut session, mut secure, mut http_only) = (BOOL(0), BOOL(0), BOOL(0));
        c.IsSession(&mut session)?;
        c.IsSecure(&mut secure)?;
        c.IsHttpOnly(&mut http_only)?;
        let mut same = COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE;
        c.SameSite(&mut same)?;
        Ok(Cookie {
            name: text(&|p| c.Name(p))?,
            value: text(&|p| c.Value(p))?,
            domain: text(&|p| c.Domain(p))?,
            path: text(&|p| c.Path(p))?,
            expires: (!session.as_bool() && expires > 0.0).then_some(expires),
            secure: secure.as_bool(),
            http_only: http_only.as_bool(),
            same_site: match same {
                COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX => SameSite::Lax,
                COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT => SameSite::Strict,
                _ => SameSite::None,
            },
        })
    }
}

/// Setzt `cookies` und löscht `removed` (synchron). Gibt die Zahl der gesetzten Cookies zurück.
pub fn write(view: &wry::WebView, cookies: &[Cookie], removed: &[Cookie]) -> usize {
    let mgr = match manager(view) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("CookieManager nicht verfügbar: {e}");
            return 0;
        }
    };
    for c in removed {
        let r = unsafe {
            mgr.DeleteCookiesWithDomainAndPath(&HSTRING::from(&c.name), &HSTRING::from(&c.domain), &HSTRING::from(&c.path))
        };
        if let Err(e) = r {
            log::debug!("Cookie {} löschen: {e}", c.name);
        }
    }
    cookies
        .iter()
        .filter(|c| match set_cookie(&mgr, c) {
            Ok(()) => true,
            Err(e) => {
                log::debug!("Cookie {} ({}) setzen: {e}", c.name, c.domain);
                false
            }
        })
        .count()
}

fn set_cookie(mgr: &ICoreWebView2CookieManager, c: &Cookie) -> windows::core::Result<()> {
    unsafe {
        let wc = mgr.CreateCookie(
            &HSTRING::from(&c.name),
            &HSTRING::from(&c.value),
            &HSTRING::from(&c.domain),
            &HSTRING::from(&c.path),
        )?;
        if let Some(exp) = c.expires {
            wc.SetExpires(exp)?;
        }
        wc.SetIsSecure(c.secure)?;
        wc.SetIsHttpOnly(c.http_only)?;
        wc.SetSameSite(match c.same_site {
            SameSite::Lax => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
            SameSite::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
            SameSite::None => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
        })?;
        mgr.AddOrUpdateCookie(&wc)
    }
}
