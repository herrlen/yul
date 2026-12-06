# Yul – offene Aufgaben

Stand: 6. Dezember 2026. Die Phasen 1–6 aus `SPEC.md` sind umgesetzt; hier steht, was danach kommt.

## Wünsche aus dem Alltagstest

- [x] **Inkognito als Standard**: Yul merkt sich nichts über das Schließen hinaus (kein Verlauf, kein Stapel, keine Cookies/Logins, keine letzte Seite). In den Einstellungen und im Menü abschaltbar (Yul startet dann neu). Vorhandene Daten bleiben liegen und sind wieder da, wenn Inkognito aus ist. Technik: Surf-Datenbank im Arbeitsspeicher, Website-Daten in `privat-<pid>`, wird beim Beenden gelöscht (Reste nach Absturz beim nächsten Start).
- [x] **Menü „☰“** rechts in der Leiste: Neue Seite, Stapel, Einstellungen, Inkognito an/aus.
- [x] **Zurück / Vor** als Knöpfe links neben der Adressleiste.
- [x] **„+“-Knopf** und Strg+T: neue leere Seite, die bisherige wandert in den Stapel (keine echten Tabs, passt zu SPEC Punkt 4).
- [ ] Mac: Inkognito trennt die Website-Daten vom normalen Profil – gebaut am 6. Dezember 2026 (`private::mac`), auf dem Mac noch ungetestet. Vorher nutzte Inkognito den normalen WebKit-Speicher und löschte beim Beenden **alle** Website-Daten, auch die Logins aus dem normalen Modus. Jetzt ab macOS 14 ein eigener WebKit-Speicher je Sitzung, den alle Ansichten teilen (Logins gelten auch im Stapel und beim Vorladen); beim Beenden gelöscht, Reste abgestürzter Sitzungen beim nächsten Start. macOS 11–13: flüchtiger Speicher je Ansicht (ein gemeinsamer geht dort mit wry nicht) – Logins gelten nur in der Ansicht, in der man sich angemeldet hat. Zu prüfen am Mac: Login im normalen Modus → Inkognito an → nicht eingeloggt; Login in Inkognito → Yul beenden → Inkognito aus → normaler Login noch da.
- ~~Seitenleiste mit Verlauf~~ – gestrichen am 4. Dezember 2026, ersetzt durch Inkognito als Standard.

## Design-Sprint: schwarz mit Orange (geplant am 6. Dezember 2026)

Ziel: Yul sieht überall gleich aus – schwarzer Browser, Orange als Akzent für Rahmen und Knöpfe. Blau, Grün und Rot nur als Signalfarben mit fester Bedeutung, nie als Schmuck.

**Farben (Vorschlag, Werte beim Umsetzen abstimmen):**

| Rolle | Farbe | Einsatz |
|---|---|---|
| Hintergrund | Schwarz `#000000`, Flächen `#111111`/`#1b1b1b` | Leiste, Menü, Stapel, Einstellungen, Start- und Fehlerseiten |
| Text | Weiß/Hellgrau `#e6e6e6`, gedämpft `#8a8a8a` | |
| Akzent | Orange `#ff8a00` | Rahmen, Knöpfe, Fokus, aktive Elemente, Auswahl |
| Neutral / Info | Blau `#4da3ff` | Hinweise, Engine-Anzeige, „KI Web“, sonstige Informationen |
| Wichtig / gut | Grün `#3ccf7a` | Update verfügbar, blockierte Tracker, „KI lokal“ |
| Vorsicht | Rot `#ff4d4d` | Zertifikats- und Netzwerkfehler, gefährliche Aktionen, Warnungen |

**Aufgaben:**

- [ ] Farbpalette als Konstanten an einer Stelle (z. B. `crates/app/src/theme.rs`) statt verstreuter `Color32::from_rgb(…)` in `app.rs` und `stack.rs`; egui-`Visuals` daraus ableiten (Hintergrund, Rahmen, Hover, Auswahl).
- [ ] Leiste: schwarzer Grund, Adressleiste mit orangem Rahmen (Fokus kräftiger), Knöpfe Zurück/Vor, „+“, „☰“ einheitlich (orangener Rahmen, Hover gefüllt).
- [ ] Bestehende Signalfarben zuordnen: Update-/KI-/Engine-/Blocker-Anzeigen (`app.rs`) und Stapel-Markierungen (`stack.rs`) auf Blau/Grün/Rot nach obiger Tabelle. Zu entscheiden: Inkognito-Lila (`PRIVATE_COLOR`) und Gelb-Orange beim Engine-Rückfall – passen nicht mehr ins Schema bzw. verwechselbar mit dem Akzent.
- [ ] Menü „☰“, Einstellungen, Debug-Panel (Strg+Shift+D) und Stapel im selben Stil (Rahmen, Abstände, Ecken).
- [ ] Leere Seite / Vorlade-Hintergrund (`engine.rs`, derzeit `#1b1b1b`) auf das neue Schwarz.
- [ ] Fehlerseiten `servo-host/resources/badcert.html` und `neterror.html`: schwarz, Überschrift/Warnung in Rot, Knöpfe orange.
- [ ] Mac: dieselben Farben in der Mac-Leiste prüfen.
- [ ] Kontrast prüfen (Text auf Schwarz, Schwarz auf Orange/Grün mind. WCAG AA), Farbe nie als einziges Signal (Text/Symbol dazu).
- [ ] Vorher/Nachher-Screenshots von Leiste, Menü, Stapel, Einstellungen und Fehlerseiten.

## Mac (siehe `.github/workflows/mac.yml`)

- [x] M1: Yul.app (Universal, nur Engine B), DMG als Vorabversion `mac-test`, ab dem nächsten Release öffentlich
- [x] M2: Werbe- und Tracker-Filter (adblock → WKContentRuleList), Cookie-Banner (`compiler_mac.rs`, `webkit.rs`, seit v0.1.3). Grenzen: WebKit meldet keine Blockaden (Leiste zählt nur Kosmetik/Consent), kein Skript-Budget für Drittanbieter.
- [ ] M3: Bilder im Stapel, Schlüsselbund für API-Keys, Auto-Update für den Mac – gebaut (`snapshot_mac.rs`, `keychain.rs`, `updater.rs`, `manifest-macos.json` aus `release.ps1`), auf dem Mac noch ungetestet. Grenzen: Bilder verlustfrei (größer als unter Windows, höchstens 1600 px breit); nach jedem Update fragt macOS einmal nach dem Schlüsselbund-Zugriff (ad-hoc-Signatur); Auto-Update erst ab der Version nach 0.1.3 und nur, wenn Yul.app in „Programme“ liegt.
- [ ] M4: Servo auf dem Mac

## Ladezeit (gemessen am 5. Dezember 2026, DuckDuckGo-Suche; seit v0.1.4)

- [x] Zeitmessung im Log: `Ladezeiten` (DNS, Verbindung, Server, erster Inhalt, fertig) und `Seite fertig` je Seite, Zeitstempel in ms.
- [x] Servo führte Yuls Seiten-Skripte im selben Dokument bis zu 24× aus (u. a. Tastenkürzel vielfach) – jetzt je Skript nur einmal.
- [x] Suchmaschinen laden in Engine B: dort fertig nach 1,0–1,2 s, in Servo nach 1,6–1,9 s (erster Inhalt in beiden ~0,8 s). Servo-Prozessstart selbst nur ~0,2 s, Inkognito ohne messbaren Einfluss.
- [x] Startseite ohne `https://` wird beim Speichern ergänzt.
- [x] Servo lädt Seiten nach dem ersten Inhalt langsamer fertig als WebView2. Untersucht am 6. Dezember 2026 (Navigation Timing in beiden Engines, DuckDuckGo, Wikipedia, heise): Das `load`-Ereignis kommt in Servo kaum später als in WebView2 (kalt DuckDuckGo 1,46 s gegenüber 1,40 s, warm 0,9 s gegenüber 0,7 s). Langsam ist nur die **erste Seite in einem frischen Servo-Prozess**: Der erste Inhalt erscheint erst nach ~0,75–0,9 s, 500–600 ms nach dem fertigen Dokument (bei Wikipedia sogar nach `load`). Danach im selben Prozess 80–150 ms. Ursache: WebRender übersetzt seine Shader beim ersten Zeichnen (die ersten Bilder brauchen 190 + 135 + 40 ms statt ~5 ms). Am AppContainer liegt es nicht (ohne ihn gleich). Alles vorab zu übersetzen (`gfx_precache_shaders`) blockiert den Start ~3,5 s – unbrauchbar. Gebaut: Shader-Binärcache auf der Platte (Patch `servo-host/patches/shader-cache.patch`: WebRender `ProgramCache`, Unterordner je Grafiktreiber, Ordner `servo-shaders` im Datenordner – bleibt auch bei Inkognito, enthält keine Surf-Daten). Ergebnis: Die ersten Bilder brauchen 8–25 ms statt 190 + 135 + 40 ms; sichtbar wird die erste Servo-Seite im Schnitt ~0,15–0,2 s früher (stark schwankend). Getestet im AppContainer und im Rückfall mit niedrigen Rechten, auch im Wechsel. **Rest offen:** Zwischen fertigem Dokument und erstem Bild vergehen im frischen Prozess weiter ~0,45 s. Servos Zeit-Profiler zeigt: Layout läuft ab 72 ms etwa alle 25 ms, gezeichnet wird erst ab ~665 ms. Ausgeschlossen: Shader (Cache warm), kalter HTTP-Cache (en.wikipedia im warmen Prozess, Cache kalt: keine Lücke), Systemschriften (Startseite mit unsichtbarem Text in sans-serif/serif/monospace: keine Änderung), AppContainer. **Aufgeklärt (Diagnose-Build mit Zeitstempeln):** Servo hat die erste Anzeigeliste schon ~110 ms nach Seitenstart fertig; das Servo-Fenster zeichnet aber erst, wenn Yul es zeigt. Beim Engine-Wechsel (Strg+E, so lief jede Messung „frischer Prozess“) zeigt Yul absichtlich den Screenshot, bis die Seite fertig ist, schreibt die Scroll-Position zurück und blendet nach weiteren 120 ms (`REVEAL_SETTLE`) über – daher „erstes Bild nach `load`“. Bei normaler Navigation in Servo: erster Inhalt nach 125–170 ms. Kein Servo-Problem.
- [x] Servo meldete für dieselbe Seite mehrfach „gestartet/fertig“ (Wikipedia 3×, DuckDuckGo-Ergebnisseite ~30 Hilfsdokumente): Servo schickt `HeadParsed` bei jedem `<body>` und `Complete` bei jedem fertigen Dokument im Hauptfenster – auch für Hilfsdokumente, die Seitenskripte anlegen (`createHTMLDocument`, `DOMParser`). Patch `servo-host/patches/load-status.patch`: nur noch das echte Dokument der Seite, `HeadParsed` nur solange es lädt. Getestet: Wikipedia (3 Seiten) und DuckDuckGo je genau einmal `Started → HeadParsed → Complete`.
- [x] DuckDuckGo warf in Servo JavaScript-Fehler (`can't access property "searchExperiments", window.Bootstrap is undefined`, gemeldet an improving.duckduckgo.com). Kein Filterproblem: Servo macht beim Seitenwechsel das neue Dokument aktiv, bevor das alte `pagehide`/`unload` bekommt – `window` zeigte in DuckDuckGos Abschieds-Handlern schon auf die neue Seite (betrifft jede Seite mit solchen Handlern, auch Wikipedia). Patch `servo-host/patches/unload-window.patch`: Servo stellt `window` für diese Handler kurz auf das alte Fenster zurück. Getestet: DuckDuckGo (Suche, Wechsel zur Startseite) ohne Fehler, Wikipedia-Navigationen ohne Absturz.
- [x] Wikipedia meldete in Servo `IntersectionObserver is not defined` (ganze Skriptpakete brachen ab). Servo hat ihn, aber als experimentell abgeschaltet. Entscheidung (6. Dezember 2026): nur diese experimentelle Funktion einschalten (`dom_intersection_observer_enabled` in servo-host) – Kern fertig, WPT ohne Abstürze, fehlende Randfälle (`overflow: clip`, iframes aus anderen Prozessen, Sichtbarkeit v2) geben höchstens ungenaue Werte; gibt Seiten nur Lage-Infos ihrer eigenen Elemente. Andere experimentelle Funktionen (IndexedDB, Benachrichtigungen, WebGPU, Zwischenablage …) bleiben aus. Getestet: Wikipedia (3 Seiten) und DuckDuckGo ohne Konsolenfehler, ohne Absturz.
- [x] Auf der DuckDuckGo-Startseite in Servo scheiterten manchmal alle Skripte (`client error (SendRequest)`) – die Seite stand dann ohne JavaScript da. Ursache: DuckDuckGo schließt HTTP/2-Verbindungen ordnungsgemäß (`GOAWAY`, `NO_ERROR`); Anfragen, die der Server dabei nicht mehr angenommen hat, wiederholen Browser auf einer neuen Verbindung – Servo (hyper) nicht. Patch `servo-host/patches/goaway-retry.patch`: solche Anfragen ohne Body einmal neu senden. Getestet: 5 Läufe Suche → Startseite, in 2 davon schloss DuckDuckGo die Verbindung (33 bzw. 54 Anfragen wiederholt), keine gescheiterte Anfrage.
- Verworfen: Vorverbindung beim Tippen (DNS 0–18 ms, Verbindung + TLS ~70–90 ms, höchstens ~0,1 s Gewinn).

## Sicherheit (Durchsicht am 5. Dezember 2026)

- [x] Engine B (WebView2, Edge-Sandbox, Updates von Microsoft) ist Standard; Servo nur noch für Domains, die man mit Strg+E gewählt hat. Servo-Prozess startet erst dann.
- [x] Build-Verweise `D:\yul\servo\ports\yul-host` und `yul-compiler` zeigen wieder auf den Ordner „Yul Browser“ (zeigten noch auf „Lenny Browser“).
- [x] Servo-Prozess eingeschränkt: niedrige Integritätsstufe (schreibt nur ins eigene Profil, kann andere Programme nicht fernsteuern) und Job-Objekt (keine weiteren Prozesse, endet mit Yul). Getestet: Seiten, DuckDuckGo, Video.
- [x] AppContainer für Servo (Standard; abschaltbar mit `YUL_SERVO_NO_APPCONTAINER`, dann niedrige Rechte wie vorher – ebenso, wenn der Start im AppContainer scheitert): Servo sieht nur seinen Programmordner, den Filter-Cache und sein Profil – kein Lesen fremder Dateien, kein `localhost`. Fenster hängt Yul ins eigene Fenster um (Windows verbietet Servo das prozessübergreifend), Datei-Uploads wählt Yul aus und gibt Servo Kopien (max. 2 GB, beim nächsten Start gelöscht). Getestet: Seiten, Schriften, DuckDuckGo (0,7 s wie vorher), Video, Zertifikatsfehlerseite, keine Prozessreste; Upload, Menüs, Dialoge, Tastatur vom Nutzer (5. Dezember 2026).
- [x] Servo-Absturz im AppContainer bei Anfragen mit Body (POST, `fetch` mit Daten, `sendBeacon`, Blobs): Servo legt dafür Named Pipes an (ipc-channel), das verbietet Windows im AppContainer („Zugriff verweigert“) – der Skript-Thread starb, die Seite blieb halb geladen stehen (DuckDuckGo-Startseite jedes Mal). Vermutlich auch der einmalige „Send failed (Disconnected)“ aus dem ersten Handtest. Behoben mit ipc-channel-Feature `force-inprocess` in servo-host (Servo läuft ohnehin in einem Prozess; servoshell macht das auf OHOS genauso). Getestet: DuckDuckGo (Start, Suche), Wikipedia, WebSocket, Zertifikatsfehlerseite – ohne Panic.
- [ ] Servo regelmäßig neu bauen (Sicherheitskorrekturen kommen nur so in Yul). Zuletzt am 6. Dezember 2026 auf Servo `119506632` (14 Commits neuer, u. a. rustls 0.23.48, wgpu 31); keine Anpassung nötig, alle Patches passen. Getestet: Wikipedia, DuckDuckGo, Shader-Cache. Ablauf: im Servo-Ordner alle Patches aus `servo-host/patches` mit `git apply --reverse` zurücknehmen, `Cargo.toml`/`Cargo.lock` verwerfen, `git pull --ff-only`, dann `servo-host\build.ps1` (setzt Patches und yul-host wieder ein). Am 5. Dezember (`34fde6787`) angepasst: Servo trennt Daten- und Cache-Ordner; IndexedDB & Co. liegen unter `client-storage-v1` statt `clientstorage\default_v1` – servo-host zieht alte Profile beim Start um.
- [x] Servo-Ansicht lag beim langsamen ersten Start (frische exe, Virenscanner) manchmal über Yuls Leiste oder blieb schwarz: Die Lage kam an, bevor Yul das Fenster umgehängt hatte. Jetzt bestätigt Yul das Umhängen (`reparented`), erst dann setzt servo-host die Lage. Getestet: 5 Erststarts mit frischer Kopie.
- [x] Rückfall auf niedrige Rechte (AppContainer scheitert oder `YUL_SERVO_NO_APPCONTAINER`) stürzte ab, sobald Servo schon einmal im AppContainer lief: Was die vererbte AppContainer-Freigabe trägt, kann der abgesenkte Prozess nicht öffnen (Profil-Ordner, `libEGL.dll`, Filter-Cache) – warum, ist unklar. Jetzt entfernt Yul vor diesem Start die Freigaben (`appcontainer::revoke`); der nächste AppContainer-Start setzt sie wieder. Auch im Rückfall liegen TEMP und Servos Fehlerausgabe jetzt in `servo\tmp`. Getestet: Wechsel Rückfall ↔ AppContainer mehrfach, Seiten laden, Filter aktiv. Der erste Start nach einem Wechsel dauert 1–3 s länger (Rechte werden neu gesetzt).
- [x] Seiten können keine Yul-Befehle mehr vortäuschen: Kürzel kommen unter Windows aus WebView2 (`AcceleratorKeyPressed`) bzw. aus dem Servo-Fenster, `key:`-Nachrichten aus Seiten werden ignoriert (Mac: nur bei wirklich gedrückten Tasten). Getestet: vorgetäuschte Kürzel in beiden Engines ignoriert, echtes Strg+K in Engine B. Echte Kürzel in Servo vom Nutzer geprüft (5. Dezember 2026).
- [x] Pop-ups nur nach echtem Klick oder Tastendruck (WebView2 `IsUserInitiated`, Servo: echte Eingabe im Fenster < 1 s vorher). Getestet: ohne Klick in beiden Engines blockiert, mit Tastendruck in Engine B geöffnet. In Servo mit Klick vom Nutzer geprüft.
- [x] Servo lehnt ungültige Zertifikate ab (badssl.com: abgelaufen, selbstsigniert, falscher Host). Eigene deutsche Fehlerseiten für Zertifikats- und Netzwerkfehler (`servo-host/resources`), „Trotzdem öffnen“ nur unter „Erweitert“.
- [ ] Sicherungskopie des Update-Signaturschlüssels (`%USERPROFILE%\.yul-release`) – Aufgabe des Nutzers.

## Allgemein

- [x] Kaltstart und RAM (SPEC §4, gemessen am 6. Dezember 2026, frisches Profil, je 5 Starts): Mit DX12 brauchte Yul **2,4 s** bis zur Omnibox und **~210 MB** – wgpu legt beim Start auf jeder Grafikkarte testweise ein D3D12-Gerät an und lädt dabei auch den NVIDIA-Treiber, obwohl am Ende die Intel-GPU zeichnet (Vulkan: 3,1 s, ~370 MB). Jetzt zeichnet Yul unter Windows mit OpenGL: **165–190 ms** und **~105 MB** (Yul-Prozess; samt WebView2-Prozessen ~400 MB). Im Leerlauf kein messbarer Mehrverbrauch der NVIDIA-GPU. Startet OpenGL auf einem Rechner nicht, startet Yul sich selbst mit DX12 neu; `WGPU_BACKEND=dx12` erzwingt DX12. Geprüft: Leiste, Engine B, Servo, Maximieren/Wiederherstellen. Der DX12-Rückfall selbst ließ sich hier nicht auslösen.
- [ ] Übrige Messziele aus SPEC §4: Snapshot wiederherstellen < 50 ms, Navigation aus dem Prerender-Pool < 16 ms, Prerender-Hit-Rate > 30 %, blockierte Drittanbieter-Requests > 40 % (Werte stehen im Debug-Panel Strg+Shift+D; brauchen echtes Surfen).
- [x] Servo und IPv6: Servo probierte die Adressen einer Seite strikt nacheinander (Happy Eyeballs abgeschaltet, 15 s Timeout geteilt durch die Zahl der Adressen; WebSockets ganz ohne Timeout). Bei kaputtem IPv6 also ~7,5 s Verzögerung pro Verbindung. Jetzt per Patch `servo-host/patches/happy-eyeballs.patch` (wendet `servo-host\build.ps1` an): nach 300 ms parallel IPv4, WebSockets über denselben Connector. Getestet: IPv6 wird weiter genutzt, wenn es geht (Wikipedia), WebSocket-Echo, Seiten. Kaputtes IPv6 selbst ließ sich hier ohne Adminrechte nicht nachstellen. Der frühere example.org-Fehler tritt nicht mehr auf.
- [ ] Kompat-Liste erweitern
- [ ] Lokale KI unter Windows einmal echt herunterladen und starten
- [ ] Windows-ZIP auf einem fremden PC testen
- [ ] Code-Signing (Windows: Trusted Signing, Mac: Apple-Entwicklerkonto), sobald Fremde Yul nutzen
