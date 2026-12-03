// Lenny Seiten-Compiler, Stufe 2: Consent-Banner bekannter CMPs ablehnen.
// Grundsatz: Es wird NIE zugestimmt. Nur „Ablehnen“ / „Nur notwendige“, sonst nichts.
(() => {
  if (window.__lennyConsent) return;
  window.__lennyConsent = true;

  const report = (cmp, how) => {
    try { if (window.top === window && window.ipc) window.ipc.postMessage('consent:' + cmp + ':' + how); } catch (_) {}
  };
  const visible = (el) => !!el && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden';
  const click = (selector, root) => {
    const el = (root || document).querySelector(selector);
    if (visible(el)) { el.click(); return true; }
    return false;
  };
  const fn = (o, name) => o && typeof o[name] === 'function';

  const handlers = [
    ['onetrust', () => {
      if (click('#onetrust-reject-all-handler')) return 'button';
      if (fn(window.OneTrust, 'RejectAll') && visible(document.getElementById('onetrust-banner-sdk'))) {
        window.OneTrust.RejectAll(); return 'api';
      }
    }],
    ['cookiebot', () => {
      if (click('#CybotCookiebotDialogBodyButtonDecline')) return 'button';
      const cb = window.Cookiebot;
      if (fn(cb, 'decline') && visible(document.getElementById('CybotCookiebotDialog'))) { cb.decline(); return 'api'; }
    }],
    ['usercentrics', () => {
      const root = document.querySelector('#usercentrics-root, #usercentrics-cmp-ui');
      const shadow = root && root.shadowRoot;
      if (!shadow && !root) return;
      if (shadow && click('[data-testid="uc-deny-all-button"]', shadow)) return 'button';
      const v3 = window.__ucCmp;
      if (fn(v3, 'denyAllConsents')) {
        Promise.resolve(v3.denyAllConsents())
          .then(() => fn(v3, 'saveConsents') && v3.saveConsents())
          .then(() => fn(v3, 'closeCmp') && v3.closeCmp())
          .catch(() => {});
        return 'api-v3';
      }
      const v2 = window.UC_UI;
      if (fn(v2, 'denyAllConsents') && fn(v2, 'isInitialized') && v2.isInitialized()) {
        Promise.resolve(v2.denyAllConsents()).then(() => fn(v2, 'closeCMP') && v2.closeCMP()).catch(() => {});
        return 'api-v2';
      }
    }],
    ['didomi', () => {
      if (click('#didomi-notice-disagree-button')) return 'button';
      const d = window.Didomi;
      if (fn(d, 'setUserDisagreeToAll') && d.notice && fn(d.notice, 'isVisible') && d.notice.isVisible()) {
        d.setUserDisagreeToAll(); return 'api';
      }
    }],
    ['consentmanager', () => {
      if (!visible(document.getElementById('cmpbox'))) return;
      if (click('#cmpbox a.cmpboxbtnno, #cmpbox .cmpboxbtnno')) return 'button';
      if (typeof window.__cmp === 'function') { window.__cmp('setConsent', 0); return 'api'; }
    }],
    // Sourcepoint läuft in einem eigenen iframe; das Skript läuft dort mit.
    ['sourcepoint', () => {
      if (!/privacy-mgmt\.com|sourcepoint/.test(location.hostname)) return;
      if (click('button.sp_choice_type_13, button.sp_choice_type_REJECT_ALL')) return 'button';
    }],
    ['borlabs', () => click('a._brlbs-refuse-btn, ._brlbs-refuse-btn a, [data-cookie-refuse]') && 'button'],
    ['klaro', () => click('.klaro .cm-btn-decline') && 'button'],
    ['cookieyes', () => click('.cky-consent-bar .cky-btn-reject, .cky-btn-reject') && 'button'],
    ['complianz', () => click('.cmplz-cookiebanner .cmplz-deny') && 'button'],
    ['iubenda', () => click('.iubenda-cs-reject-btn') && 'button'],
    ['cookiefirst', () => click('[data-cookiefirst-action="reject"]') && 'button'],
  ];

  const done = new Set();
  let tries = 0;
  const tick = () => {
    for (const [id, run] of handlers) {
      if (done.has(id)) continue;
      try {
        const how = run();
        if (how) { done.add(id); report(id, how); }
      } catch (_) {}
    }
    // CMPs laden oft spät: ca. 12 s lang nachsehen, danach Ruhe.
    if (done.size === 0 && ++tries < 48) setTimeout(tick, 250);
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', tick, { once: true });
  else tick();
})();
