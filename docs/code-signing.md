# Yul signieren (Mac und Windows)

Ohne Signatur warnen beide Systeme beim ersten Start („Der Computer wurde durch Windows
geschützt“, „Apple konnte nicht überprüfen …“). Mit Signatur verschwindet das auf dem Mac
sofort, unter Windows nach und nach (siehe unten).

Zugangsdaten und Zertifikate gehören **nie** ins Repo oder in OneDrive. Sie kommen als
GitHub-Secrets ins Repo `herrlen/yul` (nur Actions kann sie lesen) bzw. bleiben bei Microsoft.

---

## Mac: Developer ID + Beglaubigung (Notarisierung)

Voraussetzung: Mitgliedschaft im **Apple Developer Program** (99 $ im Jahr). Ein normales
Apple-Konto reicht nicht – prüfen unter https://developer.apple.com/account → „Membership
details“. Steht dort „Apple Developer Program“ und eine **Team ID** (10 Zeichen), passt es.

### 1. Zertifikat „Developer ID Application“ anlegen (am Mac, einmalig, ca. 10 min)

1. **Schlüsselbundverwaltung** öffnen → Menü *Schlüsselbundverwaltung → Zertifikatsassistent →
   Zertifikat einer Zertifizierungsinstanz anfordern …*
   - E-Mail: deine Apple-ID, Name: dein Name, **„Auf der Festplatte sichern“** → Datei
     `CertificateSigningRequest.certSigningRequest` auf den Schreibtisch.
2. https://developer.apple.com/account/resources/certificates/add → **Developer ID
   Application** → bei „Profile Type“ **G2 Sub-CA** → die Datei aus Schritt 1 hochladen →
   Zertifikat (`developerID_application.cer`) herunterladen und doppelklicken (landet im
   Schlüsselbund „Anmeldung“).
3. In der Schlüsselbundverwaltung unter *Meine Zertifikate* den Eintrag
   **„Developer ID Application: <Name> (<Team ID>)“** aufklappen, beide Zeilen (Zertifikat +
   privater Schlüssel) markieren → Rechtsklick → **2 Objekte exportieren …** → Format
   „Privater Schlüssel (.p12)“ → `yul-developer-id.p12`, ein **neues Passwort** vergeben.
4. Die `.p12` zusätzlich auf die externe Platte legen (z. B. `D:\Yul-Sicherung`) – ohne sie
   kann man nur mit einem neuen Zertifikat weitersignieren.

### 2. App-spezifisches Passwort für die Beglaubigung

https://account.apple.com → *Anmelden und Sicherheit* → **App-spezifische Passwörter** →
„+“ → Name „Yul Notarisierung“ → das angezeigte Passwort (`xxxx-xxxx-xxxx-xxxx`) notieren.

### 3. Secrets bei GitHub hinterlegen

Am einfachsten im Terminal am Mac (mit installiertem `gh`, angemeldet):

```sh
base64 -i ~/Desktop/yul-developer-id.p12 | gh secret set MAC_CERT_P12 -R herrlen/yul
gh secret set MAC_CERT_PASSWORD  -R herrlen/yul   # Passwort aus Schritt 1.3 eingeben
gh secret set APPLE_ID           -R herrlen/yul   # Apple-ID (E-Mail)
gh secret set APPLE_TEAM_ID      -R herrlen/yul   # Team ID (10 Zeichen)
gh secret set APPLE_APP_PASSWORD -R herrlen/yul   # Passwort aus Schritt 2
```

Ohne `gh`: https://github.com/herrlen/yul/settings/secrets/actions → *New repository secret*,
für `MAC_CERT_P12` den Inhalt von `base64 -i yul-developer-id.p12 | pbcopy` einfügen.

Danach die `.p12` vom Schreibtisch löschen (die Sicherung auf der Platte bleibt).

### 4. Was dann passiert

`.github/workflows/mac.yml` erkennt die Secrets selbst: Es signiert Yul.app mit Developer ID
und Hardened Runtime, lässt App und DMG von Apple beglaubigen (meist 2–10 min) und heftet
das Ticket an. Fehlen die Secrets, signiert es ad hoc wie bisher. Beim ersten so gebauten
Release fragt macOS einmal nach dem Schlüsselbund – danach nicht mehr nach jedem Update.

Das Zertifikat gilt 5 Jahre. Bereits signierte Versionen bleiben auch danach gültig
(Zeitstempel).

---

## Windows

Seit 2023 gibt es Code-Signing-Zertifikate nur noch mit dem Schlüssel in Hardware oder in
der Cloud – eine `.pfx`-Datei zum Herunterladen gibt es nicht mehr. Für Yul kommen zwei Wege
in Frage. **Welcher passt, hängt davon ab, ob du ein angemeldetes Gewerbe / eine Firma hast.**

### SmartScreen – was Signieren bringt (und was nicht)

Auch mit Signatur zeigt Windows die blaue Warnung, bis genug Leute die signierte Datei
heruntergeladen haben („Reputation“). Die Reputation hängt am Zertifikat bzw. am
Herausgeber, nicht an der Version – sie wächst also über alle Releases hinweg. Seit 2024
überspringen auch teure EV-Zertifikate diese Phase nicht mehr. Sofort weg ist dagegen
„Unbekannter Herausgeber“: Windows zeigt deinen (Firmen-)Namen.

### Weg A: Azure Artifact Signing (früher „Trusted Signing“) – nur mit Gewerbe/Firma

- Kosten: Basic ca. 10 $ im Monat, keine Hardware, signiert direkt aus `release.ps1`.
- **Einzelpersonen** nimmt Microsoft derzeit nur aus den USA und Kanada. Aus Deutschland geht
  es nur über **„Organization“** – mit Gewerbeanmeldung bzw. Handelsregister und
  Steuernummer/USt-IdNr. Ob ein Einzelunternehmen ohne Registereintrag durchgeht,
  entscheidet Microsofts Prüfung; Berichte von Einzelunternehmern sind gemischt.

Schritte:

1. Azure-Konto anlegen (https://azure.microsoft.com, Kreditkarte nötig) – als
   **Organisation**, nicht als Privatperson.
2. Im Azure-Portal: *Ressourcengruppe* anlegen (z. B. `yul-signing`, Region West Europe) →
   darin **Artifact Signing Account** anlegen (Tarif Basic).
3. Rolle zuweisen: im Signing Account → *Zugriffssteuerung (IAM)* → dir selbst die Rolle
   **„Artifact Signing Identity Verifier“** geben.
4. *Identity validation* → **New identity → Public** → Firmendaten **genau wie im
   Register/der Gewerbeanmeldung** eintragen, Nachweise hochladen. Dauert 1–20 Werktage;
   Rückfragen kommen per E-Mail.
5. Nach der Freigabe: *Certificate profile* → **Public Trust** anlegen (Name z. B. `yul`).
6. Mir Bescheid geben mit: Endpunkt-URL (z. B. `https://weu.codesigning.azure.net`), Name des
   Signing Accounts, Name des Zertifikatsprofils. Ich baue das Signieren dann in
   `release.ps1` ein (Anmeldung per `az login` auf deinem PC; nichts davon landet im Repo).

### Weg B: Zertifikat einer Zertifizierungsstelle – geht auch als Privatperson

Ein **OV-Code-Signing-Zertifikat** („Organization Validation“, für Einzelpersonen auch
„Individual Validation“) mit Schlüssel in der Cloud. Anbieter u. a.:

- **Certum** (Polen) – „Code Signing“ für Einzelpersonen mit *SimplySign* (Schlüssel in der
  Cloud, Freigabe per App am Handy), günstigster Weg; Prüfung per Ausweis.
- **SSL.com** – „eSigner“ (Cloud), Einzelpersonen möglich, teurer.

Ablauf grob: bestellen → Identität nachweisen (Ausweis, ggf. Video-Termin) → Zertifikat liegt
in der Cloud → Signieren über das Werkzeug des Anbieters. Preise vorher auf der Seite des
Anbieters prüfen (je nach Laufzeit grob 100–300 € im Jahr). Sag mir, welchen Anbieter du
nimmst – das Werkzeug unterscheidet sich, ich baue es dann in `release.ps1` ein.

**Meine Empfehlung:** Hast du ein Gewerbe → Weg A (billiger, bequemer, kein Handy-Klick pro
Release). Sonst → Weg B mit Certum.

---

## Danach (mache ich)

- Windows: `release.ps1` signiert `yul.exe`, `yul-servo.exe` und die übrigen eigenen `.exe`
  vor dem Packen; Auto-Update bleibt unverändert (eigene Signatur der Manifeste wie bisher).
- Installationshinweise in den Release-Notizen anpassen („Trotzdem ausführen/öffnen“
  entfällt auf dem Mac, unter Windows erst mit wachsender Reputation).
- ROADMAP-Punkt „Code-Signing“ abhaken.
