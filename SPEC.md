# Yul – Spezifikation v0.1

> Der schnellste und einfachste Browser. Ein Eingabefeld, keine Wartezeit, keine Ballast-Skripte.

Zielplattformen: **macOS + Windows** zuerst, Linux danach (gleiche Codebasis).
Sprache: **Rust** durchgehend.

---

## 1. Architektur auf einen Blick

```
┌─────────────────────────────────────────────────────────────┐
│  Yul-Shell (Rust, winit + egui)                           │
│  ┌───────────────────────────────────────────────────────┐  │
│  │  Omnibox (einziges UI-Element)                        │  │
│  └───────────────────────────────────────────────────────┘  │
│  ┌──────────────────────┐   ┌────────────────────────────┐  │
│  │ Engine A: Servo      │◄─►│ Engine B: System-WebView   │  │
│  │ (servo crate)        │   │ (wry: WKWebView/WebView2)  │  │
│  └──────────────────────┘   └────────────────────────────┘  │
│        ▲            Engine-Router (Punkt 1)        ▲        │
│        └──────── Seiten-Compiler (Punkt 3) ────────┘        │
│  Prerender-Pool (Punkt 2) · Snapshot-Store (Punkt 4)        │
│  KI-Modul mit Schalter Aus / Lokal / Web (Punkt 5)          │
│  Cookie-Master-Store (eigene Sitzungsverwaltung)            │
└─────────────────────────────────────────────────────────────┘
```

| Baustein | Crate / Technik |
|---|---|
| Fenster + Event-Loop | `winit` |
| Shell-UI (Omnibox, Overlays) | `egui` + `wgpu` |
| Engine A | `servo` (crates.io) |
| Engine B | `wry` (System-WebView) |
| Filter-Matching | `adblock` (Brave adblock-rust) |
| Speicher (Verlauf, Snapshots, Einstellungen) | `rusqlite` + Dateien unter App-Data |
| Lokale KI | `llama.cpp` über OpenAI-kompatiblen Endpunkt (z. B. Ollama, LM Studio) |
| Web-KI | beliebiger OpenAI-kompatibler Endpunkt (Cloud-API oder eigener GPU-Server) |

---

## 2. Die 5 Funktionen

### Punkt 1 – Zwei Engines, ein Fenster

**Ziel:** Servo rendert standardmäßig, die System-WebView springt automatisch ein, wenn eine Seite in Servo nicht funktioniert.

**Router-Logik (Reihenfolge):**
1. **Kompat-Liste** (`compat.json`, mitgeliefert + per Update): Domains, die direkt in Engine B gehen (z. B. Google Docs, Banking, Video-Plattformen mit DRM).
2. **Lernliste:** Domains, bei denen der Nutzer schon einmal gewechselt hat → merken.
3. **Heuristik nach dem Laden in Servo** (innerhalb von 1,5 s):
   - Seite bleibt leer / Layout-Höhe < 50 px
   - Panic oder Crash des Servo-WebViews
   - JS-Fehler-Rate über Schwellenwert
   - Seite verlangt nicht unterstützte API (DRM/EME, WebAuthn o. Ä.)
   → automatischer Wechsel auf Engine B, kleiner Hinweis-Badge "B".
4. **Manuell:** Tastenkürzel `Cmd/Ctrl + E` wechselt die Engine für die aktuelle Seite.

**Sitzungen über beide Engines (Pflicht, sonst ist man nach dem Wechsel ausgeloggt):**
- Yul hält einen **eigenen Cookie-Master-Store** (SQLite, verschlüsselt mit OS-Keychain-Schlüssel).
- Vor jedem Engine-Wechsel: Cookies der Domain aus der aktiven Engine lesen → in Master schreiben → in Ziel-Engine injizieren.
  - macOS: `WKHTTPCookieStore`
  - Windows: `CoreWebView2CookieManager`
  - Servo: Cookie-API des Embedding-Interfaces (aktuellen Stand prüfen)
- localStorage/IndexedDB werden **nicht** synchronisiert (v0.1). Bekannte Einschränkung.

**Risiko:** Hoch. Wird in Phase 3 isoliert prototypisiert.

---

### Punkt 2 – Navigation in 0 ms (Vorab-Rendern)

**Ziel:** Die wahrscheinlich nächste Seite ist bereits fertig gerendert, bevor der Nutzer klickt.

**Vorhersage (immer lokal, kein LLM, unabhängig vom KI-Schalter):**
- Kleines Markov-Modell auf dem eigenen Verlauf: `(aktuelle Domain, Uhrzeit-Bucket) → nächste URL` mit Häufigkeiten.
- Plus Live-Signale auf der Seite: Maus bewegt sich > 150 ms über einen Link, Link im sichtbaren Bereich, Omnibox-Eingabe matcht einen Verlaufseintrag.
- Score = Modell-Wahrscheinlichkeit × Live-Signal. Prerender ab Score ≥ 0,6.

**Prerender-Pool:**
- Max. **2** versteckte WebViews gleichzeitig (Einstellung 0–4).
- Nur GET, nur Seiten ohne Query-Parameter mit bekannten Aktionsmustern (`logout`, `delete`, `buy`, `checkout`, `confirm` → nie vorladen).
- Klick auf vorgeladene URL = WebView tauschen (Ziel: < 16 ms sichtbar).
- Nicht genutzte Prerenders nach 30 s verwerfen.

**Sparmodus (automatisch):** Akku < 20 %, Energiesparmodus des OS, getaktete Verbindung → Pool = 0.

**Messgröße:** Anteil der Navigationen, die aus dem Pool bedient werden ("Hit-Rate"), lokal im Debug-Panel.

---

### Punkt 3 – Seiten-Compiler

**Ziel:** Ballast wird entfernt, bevor er Zeit kostet.

**Stufe 1 – Netzwerk-Filter (vor dem Laden):**
- Filterlisten: EasyList, EasyPrivacy, Fanboy Cookie Monster (bzw. aktuelle Nachfolger), eigene Yul-Liste.
- Ein Rust-Compiler übersetzt die Listen in das **native Format jeder Engine**:
  - Servo → Request-Interception im Embedding-Delegate, Matching mit `adblock`
  - macOS WKWebView → `WKContentRuleList` (JSON, vom System vorkompiliert, sehr schnell)
  - Windows WebView2 → `WebResourceRequested`-Filter, Matching mit `adblock`
- Listen-Update: 1× täglich im Hintergrund, kompiliertes Ergebnis wird gecacht.

**Stufe 2 – Consent-Banner:**
- Injected Script beim Dokumentstart: bekannte CMPs (Usercentrics, Cookiebot, OneTrust, Didomi u. a.) erkennen → **"Nur notwendige" ablehnen**, Banner ausblenden.
- Kein automatisches Akzeptieren. Wichtig für DSGVO-Kompatibilität des eigenen Produkts.

**Stufe 3 – Skript-Budget:**
- Pro Seite max. **500 KB** Drittanbieter-JS (Einstellung).
- Skripte über Budget werden geblockt, First-Party-Skripte nie.
- Pro Domain abschaltbar über Kontextmenü "Diese Seite vollständig laden".

**Messgröße:** eingesparte Requests und KB pro Seite, im Debug-Panel.

---

### Punkt 4 – Keine Tabs, nur Snapshots

**Ziel:** Ein Fenster, ein Eingabefeld. Alles Offene kostet keinen RAM.

**Bedienung:**
- `Cmd/Ctrl + L` oder einfach Tippen → Omnibox.
- `Cmd/Ctrl + K` → **Stapel**: Rasteransicht aller geparkten Seiten (Screenshot + Titel), Tippen filtert.
- Verlassen einer Seite = automatisch geparkt. Kein "Tab schließen", Snapshots altern nach 7 Tagen in den Verlauf.

**Was ein Snapshot speichert:**
- URL, Titel, Favicon
- Screenshot (WebP, Viewport-Größe)
- Scroll-Position
- Inhalte von Formularfeldern (nicht Passwortfelder)
- Engine (A/B)

**Wiederherstellen:**
1. Screenshot erscheint sofort (< 50 ms).
2. Seite lädt im Hintergrund neu, Scroll-Position und Formulare werden zurückgeschrieben.
3. Überblendung vom Screenshot auf die Live-Seite, sobald fertig.

**Ehrliche Einschränkung:** Der echte JS-Zustand einer Seite (z. B. ungespeicherter Editor-Inhalt in einer Web-App) lässt sich nicht einfrieren. Deshalb: Seiten mit aktivem Audio/Video, offenen WebSockets oder `beforeunload`-Handler bleiben **live** (max. 3 gleichzeitig), alle anderen werden geparkt.

---

### Punkt 5 – KI mit Schalter

**Schalter (Omnibox-Leiste rechts + Einstellungen), drei Stellungen:**

| Stellung | Verhalten |
|---|---|
| **Aus** | Kein KI-Code läuft, kein Modell wird geladen. Standard bei Erststart. |
| **Lokal** | Modell läuft auf dem Gerät. Keine Seiteninhalte verlassen den Rechner. |
| **Web** | Anfragen gehen an einen konfigurierten Endpunkt (Cloud-API oder eigener Server). |

- Aktiver Zustand ist immer sichtbar (Icon: durchgestrichen / Chip / Wolke).
- Beim ersten Wechsel auf **Web**: einmaliger Hinweis, welche Daten gesendet werden (Seitentext, URL), mit Bestätigung.
- **Pro-Domain-Sperre:** Liste von Domains, auf denen KI nie aktiv ist, auch nicht lokal (vorbelegt: Banking, Gesundheit, Webmail).
- Der Schalter steuert **nur** die LLM-Funktionen. Prerender-Vorhersage (Punkt 2) ist kein LLM und läuft immer lokal.

**Lokal-Modus:**
- Yul spricht einen OpenAI-kompatiblen Endpunkt auf `localhost` an (Ollama, LM Studio, llama.cpp-Server).
- Findet Yul keinen, bietet er an, ein kleines Modell (3–4B, quantisiert) herunterzuladen und selbst zu starten.

**Web-Modus:**
- Einstellung: Endpunkt-URL + API-Key (Key in der OS-Keychain).
- Funktioniert mit Cloud-Anbietern und mit einem eigenen GPU-Server gleichermaßen.

**KI-Funktionen v0.1:**
1. `?` am Anfang der Omnibox-Eingabe → Frage zur aktuellen Seite.
2. **Zusammenfassen** (`Cmd/Ctrl + J`): Seitentext → 5 Stichpunkte im Overlay.
3. **Stapel-Suche:** natürliche Sprache über alle Snapshots ("die Seite mit den Hamburger Coworking-Preisen von Dienstag").
   - Embeddings werden im Lokal-Modus lokal berechnet; im Web-Modus über den Endpunkt; bei **Aus** nur Volltextsuche.

---

## 3. Phasen

| Phase | Inhalt | Ergebnis |
|---|---|---|
| **1** | Shell (winit + egui), Omnibox, nur Engine B (wry), Einstellungen, SQLite | Startet, surft, < 1 s Kaltstart |
| **2** | Seiten-Compiler Stufe 1–3 | Messbar weniger Requests/KB |
| **3** | Snapshots + Stapel (Punkt 4) | Tab-freies Arbeiten |
| **4** | Servo als Engine A, Router, Cookie-Master-Store (Punkt 1) | Zwei-Engine-Betrieb |
| **5** | Vorhersage + Prerender-Pool (Punkt 2) | Navigation aus dem Pool |
| **6** | KI-Modul mit Schalter (Punkt 5) | Aus / Lokal / Web |

Jede Phase endet mit einem lauffähigen Build. Engine B kommt bewusst zuerst: so ist ab Phase 1 jede Seite benutzbar, Servo wird danach als Turbo dazugeschaltet.

---

## 4. Messziele (Debug-Panel `Cmd/Ctrl + Shift + D`)

| Metrik | Ziel v0.1 |
|---|---|
| Kaltstart bis Omnibox bereit | < 400 ms |
| RAM im Leerlauf | < 120 MB |
| Snapshot wiederherstellen (sichtbar) | < 50 ms |
| Navigation aus Prerender-Pool | < 16 ms |
| Prerender-Hit-Rate | > 30 % |
| Geladene Drittanbieter-Requests ggü. ohne Filter | um > 40 % verringert auf Top-100-DE-Seiten |

---

## 5. Bekannte Risiken

1. **Cookie-Sync zwischen Engines** – Logins können beim Wechsel verloren gehen. Prototyp in Phase 4 zuerst.
2. **Servo-Kompatibilität** – viele Seiten landen anfangs auf Engine B. Kompat-Liste ist entscheidend.
3. **Prerender-Nebenwirkungen** – Seiten, die beim Laden Aktionen auslösen. Strikte Ausschlussregeln, nur GET.
4. **Updates/Sicherheit** – Engine B wird vom OS gepatcht, Servo muss Yul selbst aktuell halten (Auto-Update ab Phase 4 Pflicht).
5. **Code-Signing** – macOS Notarisierung und Windows-Signatur einplanen, sonst warnt das OS beim Installieren.
