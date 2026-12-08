# Mac als Build-Rechner für Servo (Runner)

Servo für den Mac (Engine A, Workflow `.github/workflows/mac-servo.yml`) wird auf einem
eigenen Mac gebaut, nicht auf GitHubs Mac-Rechnern: Ein Servo-Build dauert dort Stunden, und
Mac-Minuten zählen 10-fach. Auf dem eigenen Mac kostet es nichts, und Folge-Builds sind
inkrementell (wenige Minuten).

## Einmal einrichten

1. Terminal öffnen, Apple-Entwicklerwerkzeuge installieren (falls noch nicht da):
   `xcode-select --install`
2. Homebrew installieren, falls es fehlt (Befehl von <https://brew.sh>).
3. Auf GitHub: `herrlen/yul` → *Settings* → *Actions* → *Runners* → *New self-hosted runner*
   → *macOS*, Architektur *ARM64* (Apple Silicon) bzw. *x64* (Intel). Die angezeigten Befehle
   der Reihe nach im Terminal ausführen. Bei `./config.sh` nach den Labels gefragt:
   **`yul-mac`** eingeben, sonst alles mit Enter bestätigen.
4. Als Hintergrunddienst starten (läuft dann auch ohne offenes Terminal und nach Neustart):
   `./svc.sh install` und `./svc.sh start` im selben Ordner.

Rust, uv und die GitHub-CLI installiert der Workflow beim ersten Lauf selbst.

## Was der Workflow ablegt

- `~/yul-build/servo`: Servo-Quellcode und Build (rund 30–40 GB mit beiden Architekturen).
  Löschen ist ungefährlich – der nächste Lauf baut dann von vorn (mehrere Stunden).
- Ergebnis: Vorabversion **mac-servo-test** in `herrlen/yul` mit `Yul-macOS-Servo.dmg`.

## Während eines Builds

Der Mac muss eingeschaltet und aufgeklappt (oder am Strom mit externem Bildschirm) sein. Der
Workflow verhindert selbst, dass er einschläft (`caffeinate`). Der erste Build dauert je nach
Mac 1–3 Stunden pro Architektur.

## Runner entfernen

Im Runner-Ordner `./svc.sh stop`, `./svc.sh uninstall`, dann
`./config.sh remove --token <Token von der GitHub-Seite>`.
