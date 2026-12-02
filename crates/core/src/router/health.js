// Lenny Router: Gesundheitswerte einer Seite für die Heuristik nach dem Laden (nur Hauptframe).
// window.__lennyHealth() -> JSON { h, text, media, err, api }
(() => {
  if (window.top !== window || window.__lennyHealth) return;

  // Unbehandelte Skriptfehler zählen (Ladefehler von Bildern o. Ä. zählen nicht).
  let errors = 0;
  window.addEventListener('error', (e) => { if (e instanceof ErrorEvent) errors++; }, true);
  window.addEventListener('unhandledrejection', () => { errors++; });

  // APIs, die Engine A (noch) nicht kann: Aufruf merken. Fehlt die API ganz, gibt es einen
  // Platzhalter, der sauber ablehnt – so merkt die Seite es wie in einem älteren Browser.
  const api = new Set();
  const watch = (name, obj, prop, when) => {
    if (!obj) return;
    const orig = obj[prop];
    const wrapped = function (...args) {
      if (!when || when(args)) api.add(name);
      if (typeof orig === 'function') return orig.apply(this, args);
      return Promise.reject(new DOMException(name + ' wird nicht unterstützt', 'NotSupportedError'));
    };
    try {
      Object.defineProperty(obj, prop, { value: wrapped, configurable: true, writable: true });
    } catch (_) {}
  };
  watch('DRM (EME)', navigator, 'requestMediaKeySystemAccess');
  if (navigator.credentials) {
    const publicKey = (a) => !!(a[0] && a[0].publicKey);
    watch('WebAuthn', navigator.credentials, 'create', publicKey);
    watch('WebAuthn', navigator.credentials, 'get', publicKey);
  }

  Object.defineProperty(window, '__lennyHealth', {
    value: () => {
      const b = document.body;
      return JSON.stringify({
        h: b ? Math.round(b.getBoundingClientRect().height) : 0,
        text: b ? Math.min((b.innerText || '').trim().length, 100000) : 0,
        media: document.querySelectorAll('img,video,canvas,svg,iframe,embed,object').length,
        err: errors,
        api: Array.from(api),
      });
    },
    configurable: false, enumerable: false, writable: false,
  });
})();
