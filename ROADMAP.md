# Yul – offene Aufgaben

Stand: 4. Dezember 2026. Die Phasen 1–6 aus `SPEC.md` sind umgesetzt; hier steht, was danach kommt.

## Wünsche aus dem Alltagstest

- [x] **Inkognito als Standard**: Yul merkt sich nichts über das Schließen hinaus (kein Verlauf, kein Stapel, keine Cookies/Logins, keine letzte Seite). In den Einstellungen und im Menü abschaltbar (Yul startet dann neu). Vorhandene Daten bleiben liegen und sind wieder da, wenn Inkognito aus ist. Technik: Surf-Datenbank im Arbeitsspeicher, Website-Daten in `privat-<pid>`, wird beim Beenden gelöscht (Reste nach Absturz beim nächsten Start).
- [x] **Menü „☰“** rechts in der Leiste: Neue Seite, Stapel, Einstellungen, Inkognito an/aus.
- [x] **Zurück / Vor** als Knöpfe links neben der Adressleiste.
- [x] **„+“-Knopf** und Strg+T: neue leere Seite, die bisherige wandert in den Stapel (keine echten Tabs, passt zu SPEC Punkt 4).
- [ ] Mac: Inkognito trennt die Website-Daten noch nicht vom normalen Profil (WKWebView kennt keinen Datenordner) – Yul löscht sie dort nur beim Beenden. Sauber wäre ein gemeinsamer nicht-persistenter `WKWebsiteDataStore`.
- ~~Seitenleiste mit Verlauf~~ – gestrichen am 4. Dezember 2026, ersetzt durch Inkognito als Standard.

## Mac (siehe `.github/workflows/mac.yml`)

- [x] M1: Yul.app (Universal, nur Engine B), DMG als Vorabversion `mac-test`, ab dem nächsten Release öffentlich
- [ ] M2: Werbe- und Tracker-Filter (adblock → WKContentRuleList), Cookie-Banner – gebaut (`compiler_mac.rs`, `webkit.rs`), Test auf dem Mac steht aus. Grenzen: WebKit meldet keine Blockaden (Leiste zählt nur Kosmetik/Consent), kein Skript-Budget für Drittanbieter.
- [ ] M3: Bilder im Stapel, Schlüsselbund für API-Keys, Auto-Update für den Mac
- [ ] M4: Servo auf dem Mac

## Allgemein

- [ ] Messziele aus SPEC §4 nachprüfen (Kaltstart < 400 ms, RAM < 120 MB, Prerender-Hit-Rate)
- [ ] Servo: IPv6-Verbindungen, Kompat-Liste erweitern
- [ ] Lokale KI unter Windows einmal echt herunterladen und starten
- [ ] Windows-ZIP auf einem fremden PC testen
- [ ] Code-Signing (Windows: Trusted Signing, Mac: Apple-Entwicklerkonto), sobald Fremde Yul nutzen
