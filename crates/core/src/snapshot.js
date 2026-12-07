// Yul Snapshots: Seitenzustand sichern und wiederherstellen (nur Hauptframe).
// - window.__yulState()     -> JSON mit Scroll-Position, Formularfeldern, Live-Hinweisen
// - window.__yulRestore(s)  -> Scroll-Position und Formularfelder zurückschreiben
(() => {
  if (window.top !== window || window.__yulState) return;
  const hide = (name, value) =>
    Object.defineProperty(window, name, { value, configurable: false, enumerable: false, writable: false });

  // --- Live-Hinweise: offene WebSockets, beforeunload, Nutzereingaben ---
  const sockets = [];
  const WS = window.WebSocket;
  if (WS) {
    window.WebSocket = new Proxy(WS, {
      construct(target, args, newTarget) {
        const s = Reflect.construct(target, args, newTarget);
        sockets.push(new WeakRef(s));
        return s;
      },
    });
  }
  let beforeunload = false;
  const add = window.addEventListener;
  Object.defineProperty(window, 'addEventListener', {
    value: function (type, ...rest) {
      if (type === 'beforeunload') beforeunload = true;
      return add.call(this, type, ...rest);
    },
    configurable: true, enumerable: false, writable: true,
  });
  // Nur echte Eingaben zählen – Felder, die die Seite selbst per Skript setzt (Einstellungen,
  // Vorbelegungen), werden weder gesichert noch später überschrieben.
  let edited = false;
  const touched = new WeakSet();
  const mark = (e) => {
    if (!e.isTrusted) return;
    edited = true;
    const t = e.composedPath ? e.composedPath()[0] : e.target;
    if (t) touched.add(t);
  };
  document.addEventListener('input', mark, true);
  document.addEventListener('change', mark, true);

  // --- Formularfelder ---
  const SKIP = new Set(['password', 'hidden', 'file', 'submit', 'button', 'image', 'reset']);
  const skip = (el) =>
    SKIP.has((el.type || '').toLowerCase()) ||
    /^cc-|one-time-code/.test((el.getAttribute('autocomplete') || '').toLowerCase());
  const fields = () => Array.from(document.querySelectorAll('input,textarea,select'));
  const keyOf = (el, i) => {
    if (el.id) return { id: el.id };
    if (el.name) {
      const same = document.getElementsByName(el.name);
      return { n: el.name, k: Array.prototype.indexOf.call(same, el), i };
    }
    return { i };
  };
  const find = (k, all) => {
    if (k.id) return document.getElementById(k.id);
    if (k.n != null) return document.getElementsByName(k.n)[k.k] || null;
    return all[k.i] || null;
  };

  hide('__yulState', () => {
    const forms = [];
    const all = fields();
    for (let i = 0; i < all.length && forms.length < 200; i++) {
      const el = all[i];
      if (!touched.has(el) || skip(el)) continue;
      const t = (el.type || '').toLowerCase();
      if (t === 'checkbox' || t === 'radio') {
        if (el.checked !== el.defaultChecked) forms.push({ ...keyOf(el, i), c: el.checked });
      } else if (el.tagName === 'SELECT') {
        const opts = Array.from(el.options);
        if (opts.some((o) => o.selected !== o.defaultSelected)) {
          forms.push({ ...keyOf(el, i), s: opts.filter((o) => o.selected).map((o) => o.value) });
        }
      } else if (el.value !== el.defaultValue && el.value.length <= 20000) {
        forms.push({ ...keyOf(el, i), v: el.value });
      }
    }
    let icon = '';
    const link = document.querySelector('link[rel~="icon"]');
    try { icon = link ? link.href : new URL('/favicon.ico', location.href).href; } catch (_) {}
    let video = false;
    let muted = false;
    for (const m of document.querySelectorAll('video,audio')) {
      if (m.paused || m.ended) continue;
      if (!m.muted && m.volume > 0) video = true;
      else muted = true;
    }
    // Art der Seite (für die Einordnung im Stapel): og:type, schema.org-Typen, großes Video.
    const kind = [];
    const og = document.querySelector('meta[property="og:type"]');
    if (og && og.content) kind.push('og:' + og.content.trim().toLowerCase());
    const addType = (t) => {
      for (const x of [].concat(t || [])) if (typeof x === 'string' && kind.length < 20) kind.push('ld:' + x.toLowerCase());
    };
    const walk = (o, depth) => {
      if (!o || typeof o !== 'object' || depth > 3) return;
      if (Array.isArray(o)) { for (const x of o) walk(x, depth + 1); return; }
      addType(o['@type']);
      if (o['@graph']) walk(o['@graph'], depth + 1);
    };
    for (const sc of Array.from(document.querySelectorAll('script[type="application/ld+json"]')).slice(0, 10)) {
      try { walk(JSON.parse(sc.textContent), 0); } catch (_) {}
    }
    for (const v of document.querySelectorAll('video')) {
      const r = v.getBoundingClientRect();
      if (r.width >= 400 && r.height >= 200) { kind.push('video'); break; }
    }
    return JSON.stringify({
      x: scrollX, y: scrollY, w: innerWidth, h: innerHeight, ki: kind.join(' '),
      title: document.title, icon, forms,
      ws: sockets.filter((r) => { const s = r.deref(); return s && s.readyState <= 1; }).length,
      bu: beforeunload || typeof window.onbeforeunload === 'function',
      edited, media: video, mq: muted && !video,
      tx: document.body ? (document.body.innerText || '').slice(0, 40000) : '',
    });
  });

  hide('__yulRestore', (s) => {
    if (!s) return;
    const all = fields();
    for (const f of s.forms || []) {
      const el = find(f, all);
      if (!el || skip(el)) continue;
      if ('c' in f) el.checked = !!f.c;
      else if ('s' in f && el.options) for (const o of el.options) o.selected = f.s.includes(o.value);
      else if ('v' in f) el.value = f.v;
      else continue;
      // Zurückgeschriebene Eingaben bleiben Eingaben des Nutzers – auch beim nächsten Parken.
      touched.add(el);
      edited = true;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
    }
    // Inhalte, die nachladen, machen die Seite erst später lang genug: ein paar Versuche.
    let tries = 0;
    const scroll = () => {
      window.scrollTo(s.x || 0, s.y || 0);
      if (Math.abs(scrollY - (s.y || 0)) > 2 && ++tries < 8) setTimeout(scroll, 150 * tries);
    };
    scroll();
  });
})();
