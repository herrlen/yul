// Lenny Seiten-Compiler: kosmetische Filter (Elemente ausblenden).
// Meldet die URL und alle CSS-Klassen/IDs an Lenny; Lenny antwortet mit passendem CSS.
(() => {
  if (window.top !== window || window.__lennyHide || !window.ipc) return;
  const send = (m) => { try { window.ipc.postMessage(m); } catch (_) {} };

  let sheet = null;
  window.__lennyHide = (css) => {
    if (!sheet) {
      sheet = document.createElement('style');
      sheet.id = '__lenny-hide';
      (document.head || document.documentElement).appendChild(sheet);
    }
    sheet.appendChild(document.createTextNode(css));
  };

  send('cosmetic-url:' + location.href);

  const seenC = new Set(), seenI = new Set();
  let newC = [], newI = [], timer = 0;
  const LIMIT = 20000;
  const add = (el) => {
    if (el.id && !seenI.has(el.id)) { seenI.add(el.id); newI.push(el.id); }
    const cl = el.classList;
    if (cl) for (let k = 0; k < cl.length; k++) {
      const c = cl[k];
      if (!seenC.has(c)) { seenC.add(c); newC.push(c); }
    }
  };
  const flush = () => {
    timer = 0;
    if (!newC.length && !newI.length) return;
    send('cosmetic-classes:' + JSON.stringify({ c: newC, i: newI }));
    newC = []; newI = [];
  };
  const scan = (root) => {
    if (seenC.size + seenI.size > LIMIT) return;
    add(root);
    root.querySelectorAll('[id],[class]').forEach(add);
    if (!timer) timer = setTimeout(flush, 50);
  };
  const start = () => {
    scan(document.documentElement);
    new MutationObserver((records) => {
      for (const r of records) for (const n of r.addedNodes) if (n.nodeType === 1) scan(n);
    }).observe(document.documentElement, { childList: true, subtree: true });
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
  else start();
})();
