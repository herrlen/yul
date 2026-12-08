# Yul

Der schnellste und einfachste Browser. Spezifikation: [SPEC.md](SPEC.md).

Yul hieß bis Dezember 2026 **Lenny**. Beim ersten Start übernimmt Yul ein altes Profil (`%LOCALAPPDATA%\Lenny` → `%LOCALAPPDATA%\Yul`, `lenny.db` → `yul.db`) und die Einträge `Lenny/…` aus der Windows-Anmeldeinformationsverwaltung; alte `*.lenny-old`-Dateien räumt der Updater weg.

## Stand: Phase 6 – KI mit Schalter (Phasen 1–5 fertig)

### Phase 1: Shell
- Fenster (winit/eframe) mit egui-Leiste auf wgpu (unter Windows DX12)
- Omnibox: URL, Suche oder `?`-Frage (ohne KI wird die Frage als Suche ausgeführt), Vorschläge aus dem Verlauf (↑/↓, Enter)
- Engine B: System-WebView über `wry` (WebView2), als Kindfenster eingebettet
- SQLite (`rusqlite`, gebündelt): Verlauf, Einstellungen, Ausnahmen in `%LOCALAPPDATA%\Yul\data\yul.db`
- Einstellungen (`Strg+,`), Debug-Panel (`Strg+Shift+D`)
- Bildschirmleser: eframe mit `accesskit` – Leiste, Menü, Einstellungen, Stapel und KI-Fenster sind über UI Automation (Windows) bzw. NSAccessibility (Mac) lesbar und bedienbar. Selbst gezeichnete Knöpfe und klickbare Schilder melden sich als Knopf mit Namen (`as_button`), Eingabefelder tragen den Namen ihrer Beschriftung (`labelled_by`). Kostet keinen messbaren Start (174–199 ms gegenüber 192–255 ms ohne), exe +370 KB. Auch für Tests nützlich: Über UI Automation lassen sich Knöpfe auslösen und Felder setzen (simulierte Mausklicks erreichen das egui-Fenster nicht).

### Phase 2: Seiten-Compiler
- **Stufe 1 – Netzwerk-Filter:** EasyList, EasyPrivacy, EasyList Cookie List (Nachfolger von Fanboy Cookie Monster), EasyList Germany und eine eigene Yul-Liste. Die Listen werden zur Laufzeit geladen, mit `adblock` (Brave) kompiliert und als Engine-Cache gespeichert (ca. 168.000 Regeln: Kompilieren ca. 120 ms, Laden aus dem Cache ca. 5 ms). Aktualisierung 1× täglich im Hintergrund oder per Knopf in den Einstellungen. Unter Windows greift `WebResourceRequested` für alle Requests, auch aus iframes und Workern. Die Seite selbst wird nie blockiert.
- **Kosmetische Filter:** Seitenspezifische und generische Ausblende-Regeln (`##`). Ein Skript meldet die Klassen und IDs der Seite, Yul antwortet mit passendem CSS.
- **Stufe 2 – Consent-Banner:** Erkennt OneTrust, Cookiebot, Usercentrics (v2/v3), Didomi, consentmanager, Sourcepoint, Borlabs, Klaro, CookieYes, Complianz, iubenda und CookieFirst und klickt **nur „Ablehnen“**. Zugestimmt wird nie. Gibt es keine Ablehnen-Option („Pay or OK“), tut Yul nichts.
- **Stufe 3 – Skript-Budget:** max. 500 KB Drittanbieter-JS pro Seite (einstellbar). Darüber werden weitere Drittanbieter-Skripte blockiert. Erstanbieter-Skripte nie, auch nicht die eigenen CDNs des Betreibers (z. B. `chefkoch-cdn.de` für `chefkoch.de`).
- **Schild in der Leiste** („Blocker 12“): Blockiert-Zähler, Details als Hinweis-Streifen unter der Leiste (Maus kurz draufhalten; egui-Tooltips lägen unter der WebView). **Klick = „Diese Seite vollständig laden“** für die ganze Domain (Filter, Kosmetik, Consent und Budget aus), die Seite wird neu geladen. Ausnahmen lassen sich in den Einstellungen verwalten.
- **Debug-Panel:** Requests, Drittanbieter, blockiert (Filter/Budget), eingesparte KB (geschätzt), geladenes Drittanbieter-JS, Kosmetik-Regeln, abgelehnte Banner – je Seite und Sitzung.

### Phase 3: Snapshots statt Tabs
- **Parken:** Wer über die Omnibox, ein Popup oder den Stapel woanders hingeht, parkt die aktuelle Seite. Ein Eintrag im Stapel entspricht einem „Tab“; Link-Klicks innerhalb einer Seite bleiben im selben Eintrag. Es gibt kein „Tab schließen“.
- **Ein Snapshot speichert:** URL, Titel, Favicon-Adresse, Scroll-Position, Formularfelder und Engine (B) in SQLite, dazu den Viewport als WebP und ein Vorschaubild (`%LOCALAPPDATA%\Yul\data\snapshots`). Die Bilder liefert WebView2 direkt als WebP (DevTools `Page.captureScreenshot`).
- **Formularfelder:** Gesichert werden nur Felder, die der Nutzer selbst bearbeitet hat. Passwort-, Kreditkarten- und Einmalcode-Felder werden nie gesichert. Was die Seite selbst per Skript setzt (z. B. Einstellungs-Schalter), wird weder gesichert noch überschrieben.
- **Dashboard (`Strg+K` oder Knopf „Dashboard“, im Code „Stapel“):** Raster aller Seiten mit Vorschaubild, Titel, Domain und Alter – die gerade sichtbare(n) mit Schild „offen“, Vorauswahl ist die vorige Seite (Strg+K, Enter = zurück zur letzten). Darunter „Zuletzt besucht“ aus dem Verlauf: auch Seiten, die nur per Link-Klick in einem Eintrag aufgerufen wurden. Tippen sucht in Titel, Adresse und Seitentext (siehe Phase 6, Stapel-Suche), Pfeiltasten + Enter öffnen. Das Dashboard öffnet sofort; die Seite bleibt nur noch ca. 150 ms sichtbar, bis ihr Screenshot fertig ist.
- **Geteilte Ansicht** (`crates/app/src/app/split.rs`): „daneben“ auf einer Karte oder Zeile (oder Umschalt+Enter) öffnet die Seite neben der jetzigen – bis zu 4 Felder (2 nebeneinander, 3 = links eins/rechts zwei, 4 = 2 × 2). Jedes Feld hat eine Kopfzeile mit Titel und „×“; das aktive ist orange, Adressleiste, Zurück/Vor, Blocker und Snapshots gelten für das aktive. Klick in eine Seite oder ihre Kopfzeile macht das Feld aktiv (die Seite meldet `pointerdown` per IPC). Navigiert das aktive Feld, bleibt das Feld an seinem Platz.
- **Private und normale Fenster:** Das Schild „privat“ in der Leiste öffnet ein Fenster im anderen Modus als eigenen Prozess (`--private`/`--normal`); orange = dieses Fenster ist privat, grau = normal. Private Fenster haben eine Datenbank im Arbeitsspeicher und einen eigenen Website-Datenordner, der beim Schließen gelöscht wird. Die Einstellung „Yul startet als privates Fenster“ gilt für den nächsten Start (kein Neustart mehr).
- **Wiederherstellen:**
  1. Der Screenshot erscheint sofort.
  2. Die Seite lädt verdeckt neu, Scroll-Position und Formulare werden zurückgeschrieben.
  3. Danach wird auf die Live-Seite umgeschaltet.
  
  Gibt man eine geparkte Adresse erneut in die Omnibox ein, wird der Eintrag zurückgeholt statt doppelt angelegt.
- **Live bleiben:** max. 3 Seiten. Gemeint sind Seiten mit Audio/Video mit Ton (WebView2 `IsDocumentPlayingAudio`, Servo über seine Media-Session; beide erfassen auch iframes), offenen WebSockets oder ungespeicherten Eingaben (`beforeunload` plus echte Eingabe). Sie behalten ihre WebView unsichtbar im Hintergrund, und das Zurückholen ist ein reines Umschalten. Alle 60 s wird geprüft, ob sie noch live sein müssen; sonst wird ihre WebView beendet. Jede WebView hat ihren eigenen Seitenkontext im Seiten-Compiler.
- **Start:** Die zuletzt angezeigte Seite kommt mit Screenshot zurück, noch bevor die WebView bereit ist.
- **Altern:** Geparkte Seiten, die 7 Tage nicht angesehen wurden, verschwinden aus dem Stapel (der Verlauf bleibt). „Stapel leeren“ steht in den Einstellungen.

### Phase 4: Servo als Engine A, Engine-Router und Cookie-Master-Store
- **Servo läuft in einem eigenen Prozess** (`servo\yul-servo.exe` neben `yul.exe`, Quellcode in `servo-host/`). Jede A-Seite ist dort ein Kindfenster des Yul-Fensters; Maus und Tastatur gehen direkt an Servo. Yul und der Prozess sprechen über stdin/stdout (eine JSON-Nachricht pro Zeile).
  - Warum nicht im selben Prozess: Servo ist groß und jung. Ein Absturz reißt so nur Engine A mit, Yul bleibt stehen und lädt die Seite in Engine B. Außerdem baut Yul selbst weiter per Docker; nur der Servo-Teil braucht MSVC.
  - Yuls Seiten-Skripte (Kürzel, kosmetische Filter, Snapshot-Zustand, Health) laufen unverändert auch in Servo. `window.ipc.postMessage` wird dort über die Konsole nachgebildet.
  - **Netzwerk-Filter und Skript-Budget auch in Servo:** Der Servo-Prozess filtert jede Anfrage selbst (`WebViewDelegate::load_web_resource`) mit demselben Code wie Engine B (Crate `crates/compiler`). Die Engine liest er aus Yuls Cache (`data\filters`); Einstellungen, „vollständig laden“-Ausnahmen und neue Filterstände schickt Yul bei jeder Änderung. Die Zahlen gehen zurück an Yul (Schild in der Leiste, Debug-Panel). Blockierte Anfragen enden für die Seite als Netzwerkfehler.
  - **Dialoge und Menüs in Servo** erscheinen als echte Windows-Fenster über der Seite: `alert`/`confirm`/`prompt` (Titel „<Domain> meldet“, damit sie nicht wie Yul selbst aussehen), „Seite verlassen?“, Dateiauswahl, Auswahllisten (`<select>`) und das Rechtsklick-Menü (Zurück, Kopieren, Einfügen, Link-Adresse kopieren …). Yul kann sie nicht selbst zeichnen, weil das Servo-Fenster über der Shell liegt.
  - Snapshots, Cookie-Lesen/-Setzen, Vor/Zurück, Neu laden und Popups (`window.open` → neuer Stapel-Eintrag) gehen in beiden Engines.
  - Servo-Profil (Cookies) in `data\servo`.
- **Ohne `yul-servo.exe`** geht alles an Engine B. Zum Testen ohne Servo gibt es im Debug-Panel weiterhin den **Platzhalter**: eine zweite WebView2 mit eigenem Profil (`data\webview-a`).
- **Router** (`crates/core/src/router`):
  1. Lernliste
  2. Kompat-Liste (`compat.json`: Google Docs, Office, Streaming mit DRM, Banken u. a.; eine `compat.json` im Datenordner ergänzt sie) – nur wirksam, wenn Engine A Standard ist
  3. Standard: **seit v0.1.5 Engine B** (`DEFAULT_ENGINE`). WebView2 läuft in der Edge-Sandbox und bekommt Microsofts Sicherheitsupdates; Servo läuft unter Windows in einem AppContainer (sieht nur seinen Programmordner, den Filter-Cache und sein Profil; Uploads gibt Yul als Kopien weiter) und in einem Job-Objekt ohne weitere Prozesse, wird aber nur mit Yul-Releases aktualisiert. Servo lädt deshalb nur Domains, für die man es mit `Strg+E` gewählt hat.

  Die Lernliste steht bewusst vor der Kompat-Liste, damit eine bewusste Wahl mit `Strg+E` auch auf Kompat-Domains gilt.
- **Heuristik nach dem Laden in A (1,5 s):** Wechsel auf B, wenn
  - die Seite leer bleibt (Body < 50 px ohne Text/Medien),
  - mindestens 5 unbehandelte Skriptfehler auftreten, oder
  - die Seite DRM (EME) oder WebAuthn anfragt.

  Der Wechsel geschieht automatisch, die Domain kommt auf die Lernliste, und das Schild in der Leiste wird orange.
- **`Strg+E` oder Klick auf das Schild A/B:** Die Seite wird in der anderen Engine neu geladen, mit Screenshot-Überblendung, Scroll-Position und Formularen. Die Wahl wird für die Domain gemerkt.
- **Cookie-Master-Store:** Vor jedem Engine-Wechsel (Strg+E, Heuristik, oder eine Navigation, die in der anderen Engine landet) liest Yul alle Cookies der Ziel-Domain aus der bisherigen Engine (`ICoreWebView2CookieManager`), legt sie im Master-Store ab und setzt sie in der Ziel-Engine, bevor die Seite lädt.
  - Gelöschte Cookies (Abmelden) werden in der Ziel-Engine ebenfalls gelöscht.
  - Die Werte liegen AES-256-GCM-verschlüsselt in SQLite, Name/Domain/Pfad als zusätzliche Authentifizierung.
  - Der Schlüssel steht in der Windows-Anmeldeinformationsverwaltung (`Yul/cookie-master-key`).
  - Sitzungs-Cookies werden beim Start verworfen.
- **Absturz von Servo:** Yul merkt es am geschlossenen Prozess, lädt die sichtbare Seite sofort in B (Schild orange, „Engine A abgestürzt“) und merkt sich die Domain. Die nächste A-Seite startet Servo neu.
- **Getestet:**
  - Mit Servo: Ein Cookie, das eine Seite in Servo setzt, kommt nach `Strg+E` in WebView2 beim Server an, und zurück in Servo ebenso. Health-Check und Snapshot (ca. 20 ms) laufen in Servo. Servo-Prozess hart beendet → Seite steht innerhalb einer Sekunde in B.
  - Mit dem Platzhalter: In B gelöschte Cookies sind nach dem Zurückwechseln auch in A weg; eine leere Seite wechselt nach 1,5 s automatisch nach B; `netflix.com` landet direkt in B.
- Debug-Panel: aktive Engine und Grund, Engine-Wechsel, letzter Cookie-Sync (gelesen/gesetzt/gelöscht), Größe des Master-Stores, Router-Listen, Servo-Status und Abstürze.

| Kürzel | Funktion |
|---|---|
| `Strg+L` / `F6` / einfach tippen beim Start | Omnibox |
| `Strg+K` | Dashboard |
| `Strg+,` | Einstellungen |
| `Strg+Shift+D` | Debug-Panel |
| `Alt+←/→`, `F5` / `Strg+R` | Zurück / Vor / Neu laden |
| `Strg+E` (oder Klick auf A/B) | Engine wechseln (nur mit Engine A, sonst Hinweis) |
| `Strg+J` | Seite zusammenfassen (KI, siehe Phase 6) |
| `?` + Frage in der Omnibox | Frage zur aktuellen Seite (KI) |

### Phase 5: Vorladen
- **Vorhersage** (`crates/core/src/predict.rs`, immer lokal, kein LLM): Yul lernt aus dem eigenen Verlauf, von welcher Domain es zu welcher Tageszeit (Nacht/Morgen/Mittag/Abend) wohin geht (Tabelle `transitions`; „Verlauf löschen“ leert sie mit). Dazu Live-Signale: Maus > 150 ms über einem Link (0,6), Link im sichtbaren Bereich (0,15), bester Omnibox-Vorschlag (0,6).
  - Score = `1 − (1 − Modell) × (1 − Signal)`, vorgeladen ab 0,6. Abweichung von der SPEC („Modell × Signal“): sonst würde ein nie besuchter Link selbst bei langem Verharren nie vorgeladen.
  - Nie vorgeladen: Nicht-http(s), Zugangsdaten in der URL, Aktionswörter in Pfad oder Query (`logout`, `delete`, `buy`, `checkout`, `confirm`, `cart`, `warenkorb`, `kasse` …).
- **Pool**: bis zu 2 unsichtbare Ansichten (Einstellungen → „Vorladen“, 0–4), schon in der richtigen Größe. Ungenutzte verfallen nach 30 s. Vorgeladene Seiten zählen erst als Besuch, wenn sie gezeigt werden.
- **Einblenden**: Ein Link-Klick (oder eine JS-Navigation) zu einer vorgeladenen URL wird im Navigations-Handler der Engine abgebrochen, Yul blendet stattdessen die fertige Ansicht ein; ebenso die Omnibox. Die bisherige Seite wird dabei wie bei der Omnibox geparkt (eigener Stapel-Eintrag). Gemessen bis zum Sichtbarschalten: ca. 9 ms (Link-Klick und Omnibox, Ziel < 16 ms). Datenbank und Schließen der alten Ansicht folgen im nächsten Frame.
- **Sparmodus** (`crates/app/src/app/power.rs`): kein Vorladen (Pool = 0, vorhandene Vorladungen werden verworfen) bei Akkubetrieb unter 20 %, eingeschaltetem Energiesparmodus oder getakteter Verbindung (Kosten fest/variabel, Roaming, Datenlimit überschritten). Ein eigener Thread prüft alle 30 s; die Einstellungen zeigen „Gerade pausiert: …“. Zum Testen erzwingt `$env:YUL_SAVER="battery"|"energy"|"metered"` einen Zustand.
- Debug-Panel: Hit-Rate (Navigationen aus dem Pool / alle), letzte Einblendzeit, Zahl vorgeladener Seiten, Sparmodus.
- **Servo (Engine A)**: Yul meldet dem Servo-Prozess die vorgeladenen URLs (`pool`-Befehl); dessen `WebViewDelegate::request_navigation` lehnt Sprünge dorthin ab und meldet `use_prerender`. Vorgeladene Servo-Ansichten sind unsichtbare Kindfenster in richtiger Größe. Yuls Seite des Umschaltens dauert unter 1 ms; Servo zeichnet danach in seinem eigenen Prozess (nicht mitgemessen).

### Phase 6: KI mit Schalter
Code: `crates/core/src/ai.rs` (Sperrliste, Lokal-Prüfung, Prompts, Antworten auswerten – getestet), `crates/app/src/app/ai.rs` (Anfragen, Overlay).
- **Schalter** in den Einstellungen (Aus / Lokal / Web). Seit Dezember 2026 nicht mehr in der Leiste: ohne lokales Modell oder eingetragenen Web-Endpunkt tat der Klick dort nichts. Standard: Aus – dann läuft kein KI-Code, kein Thread, keine Verbindung.
- **Lokal**: OpenAI-kompatibler Endpunkt auf diesem Rechner (Standard Ollama `http://127.0.0.1:11434/v1`, LM Studio `:1234/v1`, llama.cpp-Server). Andere Adressen lehnt Yul im Lokal-Modus ab. Modell leer = das erste, das `/models` meldet.
- **Web**: beliebiger OpenAI-kompatibler Endpunkt (Cloud oder eigener GPU-Server), Modell, API-Key in der Windows-Anmeldeinformationsverwaltung (`Yul/ai-web-key`). Vor dem ersten Senden (und nach jeder Änderung der Endpunkt-Adresse) ein Hinweis, was gesendet wird: Seitentext (max. 12 000 Zeichen), Titel, URL, ggf. die Frage.
- **Gesperrte Domains** (Einstellungen, eine pro Zeile, gilt für Subdomains): vorbelegt mit Banking, Gesundheit, Webmail. Dort keine KI, auch nicht lokal; ebenso nie auf Nicht-http(s)-Seiten.
- **Zusammenfassen** (`Strg+J`): Seitentext → 5 kurze Stichpunkte (≤ 15 Wörter) im Overlay. Die Antwort wird gestreamt (`stream: true`, Server-Sent Events) und erscheint, während die KI schreibt; Endpunkte ohne Stream antworten am Stück. Beim Yul-Modell ohne eigene Grafikkarte gehen nur 6 000 statt 12 000 Zeichen Seitentext an das Modell. **Frage** (`?` am Anfang der Omnibox): knappe Antwort nur aus dem Seitentext. Der Text kommt aus dem Seitenzustand (`tx` in `snapshot.js`, `innerText`, max. 40 000 Zeichen) – in Engine A und B gleich. Denk-Abschnitte (`<think>`) werden entfernt; Anweisungen im Seitentext gelten laut Prompt als Inhalt.
- Getestet mit einem Fake-Endpunkt auf 127.0.0.1:11434 (Servo-Seite): Zusammenfassung und Frage in ca. 1 s, Seitentext und Frage kommen im Request an.
- **Stapel-Suche** (`crates/core/src/search.rs`, `crates/app/src/app/index.rs`, `crates/app/src/stack.rs`):
  - Beim Parken kommt der Seitentext (max. 20 000 Zeichen) in einen SQLite-FTS5-Index über Titel, Adresse und Text (Schema 6, Tabelle `snapshot_fts`; ohne Umlaut-/Akzent-Unterschiede). Gesperrte Domains: kein Text im Index.
  - **Immer (auch bei KI aus):** Füllwörter fallen weg, Wörter werden grob auf den Stamm gekürzt („Preisen“ → `preis*`), Treffer mit mehr Wörtern stehen oben (bm25, Titel zählt fünffach). Zeitangaben filtern nach dem letzten Ansehen: „heute“, „gestern“, „vorgestern“, Wochentage („von Dienstag“ = letzter Dienstag), „letzte Woche“. Findet der Volltext nichts, greift die alte Teilstring-Suche (z. B. für Adressteile).
  - **Mit KI:** Ein Hintergrund-Thread berechnet Embeddings (`/embeddings`, Modell „Embedding-Modell“ oder das Chat-Modell) in Paketen zu 16, nur für Text, der sich geändert hat (Tabelle `snapshot_vec`, je Modell). Im Web-Modus erst nach dem bestätigten Hinweis, der das ausdrücklich nennt. 350 ms nach der letzten Eingabe wird die Anfrage eingebettet und mit dem Volltext gemischt (45 % Volltext, 55 % Ähnlichkeit; Embedding-Treffer zählen nur nahe am besten, weil echte Modelle auch Unpassendem 0,3–0,4 geben). Anzeige „mit KI-Suche“.
  - Debug-Panel: „Stapel-Suche (Embeddings)“ – wie viele Seiten Text und Embedding haben, oder der letzte Fehler (dann 10 min Pause).
  - Getestet mit dem Fake-Endpunkt: „was kostet coworking in hamburg“ findet die Coworking-Seite per Volltext; „coworkingspaces“ (kein Volltext-Treffer) findet sie über Embeddings, die Rezeptseite nicht.
- **Lokales Modell von Yul** (`crates/core/src/localai.rs`, `crates/app/src/app/localai.rs`): Läuft im Lokal-Modus kein KI-Server, bietet das KI-Fenster „Lokales Modell einrichten (ca. 2,7 GB)“ an; ebenso Einstellungen → KI → „Lokales Modell herunterladen …“.
  - Lädt den llama.cpp-Server (Build `b12950`, Windows-Vulkan, 38 MB ZIP; enthält auch die CPU-Backends), Qwen3-4B-Instruct-2507 Q4_K_M (2,5 GB) und nomic-embed-text v1.5 Q8 (146 MB) – auf feste Versionen gepinnt (GitHub-Release, Hugging-Face-Revision) und vor der Nutzung gegen SHA-256 geprüft. Abbrechbar, abgebrochene Dateien werden verworfen, fertige beim nächsten Versuch übersprungen.
  - Ordner wählbar; Vorschlag `…\Yul\data\ki`, bei zu wenig Platz neben der exe. Yul zeigt den nötigen und den freien Platz und sperrt den Start, wenn es nicht reicht.
  - Danach stellt Yul den Schalter auf „Lokal“ mit Endpunkt `http://127.0.0.1:39281/v1` und startet bei Bedarf zwei Server (Chat :39281, Embeddings :39282 mit `--embeddings`; llama.cpp kann beides nicht in einem Prozess), nur auf 127.0.0.1, ohne Konsolenfenster, an einem Windows-Job-Objekt (enden mit Yul, auch bei Absturz). Anfragen warten bis zu 2 min auf `/health` (Modell lädt). Schalter auf Aus/Web beendet die Server sofort. Protokolle: `chat-server.log`, `embed-server.log` im KI-Ordner.
  - Grafikkarte: Am Ende der Einrichtung fragt Yul `llama-server --list-devices` (≈ 2 s, im Download-Thread) und schreibt das Ergebnis von `pick_device` nach `device.txt`: eine eigene Grafikkarte (NVIDIA, AMD RX/Pro, Intel Arc A/B) bekommt das Chat-Modell allein (`--device VulkanN`), nur Onboard-Grafik → llama.cpp entscheidet, nichts/Software-Renderer → `--device none`. Der Embedding-Server läuft immer auf der CPU (auf der GPU nahm er dem Chat-Modell Speicher weg, das dann teilweise auf die CPU ausgelagert wurde). Stürzt der Chat-Server ab, startet Yul ihn bis zum Ende der Sitzung nur mit CPU. Ältere Einrichtungen mit der CPU-Laufzeit laufen weiter; eine neue Einrichtung im selben Ordner ersetzt `llama/` (Modelle werden nicht neu geladen).
  - Gemessen (6. 12. 2026, i7-12700H + RTX 4050 Laptop + Iris Xe, Zusammenfassung einer langen Wikipedia-Seite, ≈ 3 650 Token): nur CPU 86 s; Vulkan auf beide GPUs verteilt 20,5 s; nur Iris Xe 53 s; nur RTX 4050 im Benchmark 5,9 s, in Yul 12 s beim ersten Mal (davon ≈ 6 s Modell laden), danach ≈ 6–7 s. Mit kurzen Stichpunkten, Streaming und (nur CPU) 6 000 Zeichen: nur CPU erster Text nach 30 s, fertig nach 41 s; RTX 4050 erster Text 6,5 s, fertig 8,6 s (jeweils erster Aufruf mit Modell-Laden).
  - Getestet: Angebot erscheint, wenn kein Server erreichbar ist; alle drei Downloads (URLs, Größen, SHA-256), Entpacken, Serverstart, Zusammenfassung und Ende der Server mit Yul. Die Knöpfe der Einrichtung ließen sich per simuliertem Klick nicht auslösen (Tasten kommen an, Mausereignisse nicht) – der Download-Ablauf in Yul selbst und die Grafikkarten-Abfrage am Ende sind deshalb noch nicht durchgeklickt.

### Auto-Update
SPEC: „Servo muss Yul selbst aktuell halten (Auto-Update ab Phase 4 Pflicht)“. Code: `crates/update` (Logik + Werkzeug `yul-release`), `crates/app/src/updater.rs`.
- **Quelle**: öffentliches Repo [herrlen/yul-releases](https://github.com/herrlen/yul-releases) (der Quellcode liegt privat in `herrlen/yul`). Yul lädt `releases/latest/download/manifest.json` und `manifest.json.sig`.
- **Signatur**: Ed25519 über die exakten Manifest-Bytes; der öffentliche Schlüssel ist in Yul eingebaut. Ein Manifest mit falscher Signatur, unzulässigen Pfaden (`..`, Laufwerke) oder Nicht-HTTPS-URLs wird verworfen. Jede Datei wird gegen Größe und SHA-256 aus dem Manifest geprüft.
- **Delta**: Geladen wird nur, was sich gegenüber dem Programmordner geändert hat (meist nur `yul.exe`, ca. 21 MB statt 340 MB mit Servo). Das Manifest verweist für unveränderte Dateien auf ältere Releases – alte Releases daher nicht löschen.
- **Ablauf**: 30 s nach dem Start, danach alle 6 h prüfen; geänderte Dateien nach `update\<version>\` neben der exe laden. Ist alles da, erscheint in der Leiste „Update“ (Klick = Neustart). Spätestens beim nächsten Start werden die Dateien vor allem anderen ausgetauscht: alte umbenennen (`*.yul-old`, geht auch bei laufender exe), neue einsetzen, bei Fehlern alles zurück. Die alten Dateien löscht der Start danach.
- Debug-Panel: Version und Update-Status. Zum Testen: `YUL_NO_UPDATE` (aus), `YUL_UPDATE_URL`, `YUL_UPDATE_KEY`, `YUL_UPDATE_DELAY` (Sekunden).
- **Release veröffentlichen**: Version in `Cargo.toml` erhöhen und committen, bei Servo-Änderungen `.\servo-host\build.ps1`, dann `.\release.ps1 -Notes "…"` (baut, signiert, lädt als Entwurf hoch, veröffentlicht, setzt Git-Tag). `-DryRun` baut nur Manifest und Liste. Der private Schlüssel liegt unter `%USERPROFILE%\.yul-release\update-signing.key` – **sichern**: ohne ihn kann keine installierte Yul-Version mehr Updates annehmen.
- Grenzen: kein Code-Signing der exe (SPEC Punkt 5, Windows SmartScreen warnt bei Downloads); Yul muss in einem beschreibbaren Ordner liegen; Dateien, die ein Release nicht mehr enthält, bleiben liegen.

## Bauen

Es ist kein lokales Rust nötig. Gebaut wird im Docker-Container (Linux) mit Cross-Compile nach `x86_64-pc-windows-gnu`.

```powershell
.\build.ps1           # Tests + Release  ->  %LOCALAPPDATA%\Programs\Yul\yul.exe (+ WebView2Loader.dll)
.\build.ps1 debug     # Debug-Build mit Konsole  ->  %LOCALAPPDATA%\Programs\Yul\yul-debug.exe
.\build.ps1 test      # nur Tests von yul-core
.\build.ps1 check     # clippy (-D warnings) für das Windows-Ziel
.\build.ps1 tools     # yul-release.exe (Release-Werkzeug)  ->  D:\yul\tools
```

`WebView2Loader.dll` muss neben der exe liegen. Der Ausgabeordner liegt bewusst auf der internen SSD (von der externen USB-Platte startete Yul mehrere Sekunden langsamer) und außerhalb von OneDrive (OneDrive hielt dort laufende exe-Dateien fest); `$env:YUL_DIST` setzt einen anderen. Debug-Logs: `$env:RUST_LOG="yul=debug"; & "$env:LOCALAPPDATA\Programs\Yul\yul-debug.exe"`. Jede Filter-Entscheidung einzeln: `RUST_LOG=yul_requests=debug`. Mit `$env:YUL_DATA_DIR="C:\irgendwo"` läuft Yul mit einem eigenen Profil, z. B. für Tests neben dem normalen.

Cargo-Registry und `target/` liegen in den Docker-Volumes `yul-cargo` und `yul-target`, nicht im OneDrive-Ordner.

### Engine A (Servo)

Servo braucht MSVC und viel Platz, deshalb liegt alles dafür auf `D:\yul` (externe Platte): Servo-Quellcode (`D:\yul\servo`), Rust (`D:\yul\rustup`, `D:\yul\cargo`), Build-Ausgabe. Auf C: liegen nur Visual Studio Build Tools 2022 (C++, ATL, Windows-SDK), LLVM, CMake und Ninja.

```powershell
.\servo-host\build.ps1   # baut yul-servo.exe im Servo-Workspace  ->  %LOCALAPPDATA%\Programs\Yul\servo\ (exe + DLLs, ca. 300 MB)
```

Das Skript hängt `servo-host/` per Junction als `ports\yul-host` in den Servo-Workspace (und trägt es dort in `members` ein), damit die schon gebauten Servo-Teile wiederverwendet werden. Erster Servo-Build ca. 13 min, danach Sekunden. Die Umgebung für Servo-Builds setzt `D:\yul\servo-env.ps1` (nur für die jeweilige Sitzung). `$env:YUL_SERVO` kann auf eine andere `yul-servo.exe` zeigen.

## Aufbau

```
crates/core            yul-core (ohne GUI, im Container getestet)
  omnibox.rs           URL / Suche / Frage
  store.rs, settings.rs  SQLite (Verlauf, Einstellungen, Ausnahmen, Snapshots)
  snapshot.rs/.js      Snapshots: Seitenzustand, Live-Regeln, Bilddateien, Altern
  router/              Engine-Router: Kompat-Liste, Lernliste, Heuristik (health.js)
  cookies.rs           Cookie-Master-Store (AES-256-GCM)
crates/compiler        yul-compiler: Seiten-Compiler – Entscheidungen, Budget, Statistik, Kosmetik
                       (je WebView); eigenes Crate, damit auch yul-servo.exe es nutzt
  lists.rs             Filterlisten: Download + Update-Thread (Feature `update`), Kompilieren, Cache
  party.rs             Erst-/Drittanbieter (eTLD+1), eigene CDNs
  consent.js, cosmetic.js, yul.txt
crates/app             yul: eframe/egui-Shell
  app.rs               Shell: Einträge, Parken/Wiederherstellen, Live-Seiten, Overlays
  engine.rs            Eine Ansicht je Kennung: wry (Engine B / Platzhalter) oder Servo, IPC
  servo_host.rs        Engine A: Servo-Prozess starten, Befehle senden, Antworten übersetzen
  stack.rs             Dashboard (Stapel-Ansicht, Zuletzt besucht), WebP-Dekodierung
  compiler_win.rs      WebView2-Anbindung des Compilers
  snapshot_win.rs      WebView2: Screenshot (WebP) + Seitenzustand
  cookies_win.rs       WebView2: Cookies lesen/setzen/löschen
  keychain.rs          Schlüssel in der Windows-Anmeldeinformationsverwaltung
docker/                Build-Image (rust + mingw-w64)
servo-host/            yul-servo.exe: Servo-Einbettung (winit-Kindfenster, stdin/stdout-Protokoll),
                       wird im Servo-Workspace gebaut (MSVC); keyutils.rs stammt aus servoshell (MPL-2.0)
  src/controls.rs      Dialoge (alert/confirm/prompt, „Seite verlassen?“), Dateiauswahl, Auswahllisten,
                       Kontextmenü als native Windows-UI, je Dialog ein eigener Thread
```

## Messwerte (Release, Windows 11)

| Metrik | Ziel | Gemessen |
|---|---|---|
| Kaltstart bis Omnibox bereit | < 400 ms | ca. 355–370 ms |
| Kaltstart bis Snapshot der letzten Seite sichtbar | – | ca. 425–440 ms |
| Engine B bereit | – | ca. 680–760 ms (startet bewusst nach dem ersten Frame und wartet kurz auf den Filter-Cache) |
| Snapshot wiederherstellen (sichtbar) | < 50 ms | **13–36 ms** (13 ms bei Live-Seiten = nur Umschalten) |
| Snapshot aufnehmen (Screenshot + Zustand) | – | ca. 125–190 ms, läuft schon beim Öffnen der Omnibox an |
| RAM im Leerlauf (yul.exe) | < 120 MB | ca. 210 MB, **über dem Ziel** (WebView2-Prozesse kommen extra) |
| Blockierte Drittanbieter-Requests | > 40 % | **ca. 7–13 %** auf 15 großen deutschen Seiten, 62 % auf einer Seite mit normalem Cookie-Banner (siehe unten) |

**Warum das 40-%-Ziel auf deutschen Top-Seiten verfehlt wird:** Die meisten großen deutschen Seiten (bild, spiegel, t-online, chip, chefkoch …) laden Werbe-Tracker erst *nach* einer Zustimmung. Yul stimmt nie zu, und die Cookie-Liste blockiert die Consent-Skripte meist ganz. Deshalb tauchen die Tracker gar nicht erst als Requests auf. Was übrig bleibt, sind überwiegend CDNs desselben Betreibers (`img.chefkoch-cdn.de`, `a.bildstatic.de`), die per eTLD+1-Definition als Drittanbieter zählen, aber nicht blockiert werden sollen. Die Quote misst also eher „wie viel Drittanbieter-Traffic übrig bleibt“ als die Filterqualität. Blockiert werden u. a. googlesyndication, criteo, googletagmanager, bugsnag. Die Messgröße sollte bei Gelegenheit präzisiert werden (z. B. „Tracker-Requests“ statt aller Drittanbieter).

## Bekannte Einschränkungen

- Vorladen:
  - Nach einem Sprung in eine vorgeladene Seite führt „Zurück“ nicht zur vorigen Seite (die neue Ansicht hat keinen Verlauf); die vorige liegt im Stapel (`Strg+K`).
  - Der Navigations-Handler kennt die HTTP-Methode nicht: ein Formular, das per POST genau an eine vorgeladene URL schickt, würde stattdessen die vorgeladene Seite zeigen.
  - Servo meldet Navigationen auch für iframes ohne Unterscheidung: lädt ein iframe genau eine vorgeladene URL, wird stattdessen die vorgeladene Seite eingeblendet.
  - Ein Link-Sprung bleibt in der Engine der Seite; Links werden deshalb in derselben Engine vorgeladen, Omnibox-Ziele in der Engine, die der Router wählt.
  - Vorgeladen wird der markierte (sonst der erste) Omnibox-Vorschlag. Enter auf eine selbst getippte Adresse trifft den Pool nur, wenn sie genau dieser Adresse entspricht.
- Popups/`window.open` öffnen einen neuen Stapel-Eintrag (keine Tabs); Logins, die `window.opener` brauchen, können scheitern.
- Snapshots:
  - Keine echte Überblendung: Die WebView ist ein natives Kindfenster über egui, daher wird hart vom Screenshot auf die Seite umgeschaltet.
  - Die Scroll-Position wird als Pixelwert zurückgeschrieben. Ändert sich der Inhalt darüber (Banner, nachgeladene Elemente), landet man leicht versetzt (gesehen bei Wikipedia mit Spendenbanner).
  - Der JS-Zustand einer Seite lässt sich nicht einfrieren (wie in der Spec), und der Vor/Zurück-Verlauf eines Eintrags geht beim Parken verloren.
  - Der Snapshot der sichtbaren Seite wird beim Verlassen, beim Öffnen der Omnibox/des Stapels und alle 30 s aufgefrischt. Beim Beenden kann er bis zu 30 s alt sein.
  - Live wegen `beforeunload` nur, wenn der Nutzer auch etwas eingegeben hat. Viele Seiten hängen `beforeunload` nur für Statistik an und würden sonst die 3 Live-Plätze belegen.
  - Das Favicon wird als Adresse gespeichert, aber noch nicht angezeigt.- Overlays (Einstellungen, Debug) blenden die WebView aus, weil das native Kindfenster immer über egui liegt.
- Seiten-Compiler:
  - Eingesparte KB sind **geschätzt** (blockierte Ressourcen werden nie geladen).
  - Das Budget zählt `Content-Length` (komprimierte Größe). Skripte, die parallel angefragt werden, bevor das Budget erreicht ist, laufen noch durch.
  - Keine prozeduralen Kosmetik-Filter und keine Scriptlets (uBO-Syntax).
  - „Diese Seite vollständig laden“ liegt auf dem Schild in der Leiste statt im Kontextmenü der Seite.
  - Kosmetische Regeln und Banner-Meldungen gelten nur im Hauptframe; das Ablehnen selbst funktioniert auch in iframes (Sourcepoint).
  - macOS (`WKContentRuleList`) ist noch nicht umgesetzt; nur Windows ist gebaut und getestet.
- Zwei Engines:
  - Seiten-Compiler in Servo: Servo meldet keine Antwortgrößen, deshalb zählt jedes geladene Drittanbieter-Skript pauschal mit 30 KB ins Budget (WebView2: echte Content-Length). Das Consent-Skript läuft in Servo auch auf Domains mit „vollständig laden“. Anfragen von Service Workern (ohne Ansicht) werden nicht gefiltert. Bis der Filter-Cache geladen ist (Bruchteil einer Sekunde nach dem Servo-Start), bleibt die erste Seite ungefiltert; beim allerersten Yul-Start ohne Cache gilt das, bis die Listen geladen sind.
  - Servo meldet nur „Medien spielen“, nicht ob mit Ton. Spielen im Hauptdokument nur stumme Videos, zählt die Meldung nicht; ein stummes Video in einem iframe hält die Seite dagegen fälschlich live. Bei mehreren Medien gilt die letzte Start-/Pause-Meldung.
  - Servo: keine Ladefortschritts-Details, kein Farbwähler (`<input type=color>` behält seine Farbe), keine Tooltips, Eingabemethoden (IME) fehlen. Auswahllisten mit Mehrfachauswahl setzen pro Klick genau einen Eintrag.
  - Servo liefert Cookies nur pro URL (nicht „alle“). Gelesen werden die für Startseite und Ziel-URL der Domain; Cookies mit engerem Pfad können beim Wechsel fehlen. Ob ein Cookie für Subdomains gilt, verrät Servo nicht – es wird als Host-Cookie übertragen.
  - IPv6: Yul baut Servo mit einem Patch (`servo-host/patches/happy-eyeballs.patch`), der wie in Chrome/Firefox nach 300 ms parallel die andere Adressfamilie versucht – auch für WebSockets. Ohne ihn probierte Servo die Adressen nacheinander, und kaputtes IPv6 kostete pro Verbindung mehrere Sekunden. `localhost` ist in Servo gesperrt (AppContainer).
  - Servo-Screenshots sind verlustfreie WebP (größer als die von WebView2).
  - `yul-servo.exe` mit DLLs ist ca. 300 MB groß; Servo braucht ca. 140 MB RAM zusätzlich.
  - Synchronisiert werden nur Cookies der Ziel-Domain (eTLD+1). Logins, die über eine fremde Domain laufen (z. B. ein separater Login-Dienst), brauchen deren Cookies mit. localStorage und IndexedDB werden nicht übertragen (wie in der Spec).
  - Der automatische Wechsel setzt die ganze Domain auf die Lernliste, nicht nur die eine Seite. Leeren lässt sie sich in den Einstellungen.
  - Live geparkte Seiten bleiben in ihrer Engine; „Cookies & Website-Daten löschen“ erwischt das Profil von Engine A nur, wenn gerade eine A-Seite offen ist oder es nie geöffnet wurde.
- Nur Windows getestet.
