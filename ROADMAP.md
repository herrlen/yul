# Yul – offene Aufgaben

Stand: 3. Dezember 2026. Die Phasen 1–6 aus `SPEC.md` sind umgesetzt; hier steht, was danach kommt.

## Wünsche aus dem Alltagstest

- [ ] **Seitenleiste** mit Verlauf und besuchten Seiten, ein- und ausblendbar. Der Schalter muss in der Leiste gut erkennbar sein.
- [ ] **Zurück / Vor** als Knöpfe links neben der Adressleiste (bisher nur Alt+←/→).
- [ ] **„+“-Knopf** für eine neue Seite im Browser, wie ein neuer Tab.
  - Offen: SPEC Punkt 4 sieht bewusst keine Tabs vor, sondern einen Stapel geparkter Seiten. Entweder legt „+“ eine neue leere Seite an, die alte wandert in den Stapel und die Seitenleiste zeigt alle offenen bzw. geparkten Seiten wie Tabs. Oder Yul bekommt echte Tabs.

## Mac (siehe `.github/workflows/mac.yml`)

- [x] M1: Yul.app (Universal, nur Engine B), DMG als Vorabversion `mac-test`, ab dem nächsten Release öffentlich
- [ ] M2: Werbe- und Tracker-Filter (adblock → WKContentRuleList), Cookie-Banner
- [ ] M3: Bilder im Stapel, Schlüsselbund für API-Keys, Auto-Update für den Mac
- [ ] M4: Servo auf dem Mac

## Allgemein

- [ ] Messziele aus SPEC §4 nachprüfen (Kaltstart < 400 ms, RAM < 120 MB, Prerender-Hit-Rate)
- [ ] Servo: IPv6-Verbindungen, Kompat-Liste erweitern
- [ ] Lokale KI unter Windows einmal echt herunterladen und starten
- [ ] Windows-ZIP auf einem fremden PC testen
- [ ] Code-Signing (Windows: Trusted Signing, Mac: Apple-Entwicklerkonto), sobald Fremde Yul nutzen
