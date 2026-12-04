# Veröffentlicht ein Yul-Release auf GitHub (herrlen/yul-releases, öffentlich).
#   .\release.ps1 -Notes "Was ist neu"            -> baut Yul, signiert, lädt hoch
#   .\release.ps1 -DryRun                          -> nur Manifest + Liste, nichts hochladen
# Vorher: Version in Cargo.toml erhöhen und committen; servo-host\build.ps1, falls sich
# Servo geändert hat; build.ps1 tools (yul-release.exe).
# Signaturschlüssel: %USERPROFILE%\.yul-release\update-signing.key (nie ins Repo!).
# Hochgeladen werden nur Dateien, die sich seit dem letzten Release geändert haben; das
# Manifest verweist für alles andere auf die älteren Releases (die deshalb bleiben müssen).
param([string]$Notes = '', [switch]$DryRun)
$ErrorActionPreference = 'Continue'   # gh/git schreiben auf stderr
$root = $PSScriptRoot
$repo = 'herrlen/yul-releases'
$dist = if ($env:YUL_DIST) { $env:YUL_DIST } else { Join-Path $env:LOCALAPPDATA 'Programs\Yul' }
$tools = if ($env:YUL_TOOLS) { $env:YUL_TOOLS } else { 'D:\yul\tools' }
$tool = Join-Path $tools 'yul-release.exe'
$key = Join-Path $env:USERPROFILE '.yul-release\update-signing.key'

function Fail($msg) { Write-Host "Abbruch: $msg" -ForegroundColor Red; exit 1 }

$version = [regex]::Match((Get-Content "$root\Cargo.toml" -Raw), '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) { Fail 'Version in Cargo.toml nicht gefunden' }
$tag = "v$version"
if (-not (Test-Path $tool)) { Fail "$tool fehlt – erst .\build.ps1 tools" }
if (-not (Test-Path $key)) { Fail "Signaturschlüssel $key fehlt" }
if (git -C $root status --porcelain) { Fail 'Arbeitskopie nicht sauber – erst committen' }
# Die Mac-Version baut GitHub Actions (mac.yml) aus origin/main – genau dieser Stand muss dort liegen.
git -C $root fetch -q origin main
$head = "$(git -C $root rev-parse HEAD)".Trim()
if ($head -ne "$(git -C $root rev-parse origin/main)".Trim()) { Fail 'Stand ist nicht auf GitHub (origin/main) – erst git push' }
gh release view $tag --repo $repo *> $null
if ($LASTEXITCODE -eq 0) { Fail "Release $tag gibt es schon – Version in Cargo.toml erhöhen" }

# 1) Yul in genau dieser Version bauen (Servo baut servo-host\build.ps1 separat).
powershell -NoProfile -ExecutionPolicy Bypass -File "$root\build.ps1"
if ($LASTEXITCODE) { Fail 'Build fehlgeschlagen' }
if (-not (Test-Path "$dist\servo\yul-servo.exe")) { Fail "Servo fehlt in $dist\servo" }

# 2) Voriges Manifest holen (für Delta), dann neues bauen und signieren.
$work = Join-Path $env:LOCALAPPDATA "yul-build\release\$tag"
if (Test-Path $work) { Remove-Item $work -Recurse -Force }
New-Item -ItemType Directory -Force "$work\prev", "$work\assets" | Out-Null
$prevArgs = @()
gh release download --repo $repo --pattern 'manifest.json*' --dir "$work\prev" *> $null
if ($LASTEXITCODE -eq 0 -and (Test-Path "$work\prev\manifest.json")) { $prevArgs = @('--prev', "$work\prev\manifest.json") }
else { Write-Host 'Kein voriges Release – alle Dateien werden hochgeladen.' }
& $tool manifest --dir $dist --version $version --base-url "https://github.com/$repo/releases/download/$tag" `
  --key $key --out $work --notes $Notes @prevArgs
if ($LASTEXITCODE) { Fail 'Manifest bauen fehlgeschlagen' }

# 3) Assets unter ihrem Namen bereitlegen (Hardlink, sonst Kopie).
$assets = @()
foreach ($line in Get-Content "$work\uploads.txt") {
  $local, $name = $line -split "`t"
  $dest = Join-Path "$work\assets" $name
  try { New-Item -ItemType HardLink -Path $dest -Target $local -ErrorAction Stop | Out-Null }
  catch { Copy-Item $local $dest }
  $assets += $dest
}
# Zum Herunterladen für Menschen: alles in einem ZIP mit festem Namen, damit
# https://github.com/<repo>/releases/latest/download/Yul-Windows-x64.zip immer die neueste
# Version liefert. Entpacken, yul.exe starten – Updates holt Yul danach selbst.
$zipName = 'Yul-Windows-x64.zip'
$zipDir = Join-Path $work 'zip\Yul'
New-Item -ItemType Directory -Force $zipDir | Out-Null
Get-ChildItem $dist -Force | Where-Object { $_.Name -notin 'old', 'ki', 'yul-debug.exe' -and $_.Name -notlike '*.lenny-old' -and $_.Name -notlike '*.yul-old' } |
  Copy-Item -Destination $zipDir -Recurse -Force
$zip = Join-Path "$work\assets" $zipName
Compress-Archive -Path $zipDir -DestinationPath $zip -CompressionLevel Optimal -Force
$assets += $zip
Write-Host "${zipName}: $([math]::Round((Get-Item $zip).Length / 1MB)) MB"

# Mac-Version (nur Engine B): liegt als Vorabversion „mac-test“ im Quell-Repo und muss vom
# selben Commit stammen – sonst den Mac-Build starten und abwarten.
$srcRepo = 'herrlen/yul'
$dmgName = 'Yul-macOS.dmg'
$macSha = "$(gh release view mac-test --repo $srcRepo --json targetCommitish --jq .targetCommitish)".Trim()
if ($macSha -ne $head) {
  Write-Host 'Mac-Version für diesen Stand fehlt – starte den Mac-Build (ca. 10 min) …'
  gh workflow run mac.yml --repo $srcRepo --ref main
  if ($LASTEXITCODE) { Fail 'Mac-Build starten fehlgeschlagen' }
  $run = $null
  for ($i = 0; $i -lt 20 -and -not $run; $i++) {
    Start-Sleep 5
    $run = gh run list --repo $srcRepo --workflow mac.yml --limit 5 --json databaseId,headSha | ConvertFrom-Json |
      Where-Object { $_.headSha -eq $head } | Select-Object -First 1
  }
  if (-not $run) { Fail 'Mac-Build nicht gefunden' }
  gh run watch $run.databaseId --repo $srcRepo --exit-status --interval 30 *> $null
  if ($LASTEXITCODE) { Fail "Mac-Build fehlgeschlagen: https://github.com/$srcRepo/actions/runs/$($run.databaseId)" }
}
gh release download mac-test --repo $srcRepo --pattern $dmgName --dir "$work\assets" --clobber
if ($LASTEXITCODE -or -not (Test-Path "$work\assets\$dmgName")) { Fail 'Mac-Version herunterladen fehlgeschlagen' }
$assets += Join-Path "$work\assets" $dmgName
Write-Host "${dmgName}: $([math]::Round((Get-Item "$work\assets\$dmgName").Length / 1MB)) MB"

# Auto-Update auf dem Mac: dieselbe Yul.app ungepackt holen und ein eigenes Manifest
# (manifest-macos.json, Pfade relativ zu Yul.app/Contents) bauen und signieren.
$macDir = Join-Path $work 'mac'
New-Item -ItemType Directory -Force $macDir, "$work\mac-manifest" | Out-Null
gh release download mac-test --repo $srcRepo --pattern 'Yul-macOS-app.tar.gz' --dir $macDir --clobber
if ($LASTEXITCODE) { Fail 'Mac-App (tar.gz) herunterladen fehlgeschlagen – mac.yml neu laufen lassen' }
tar -xzf "$macDir\Yul-macOS-app.tar.gz" -C $macDir
if ($LASTEXITCODE) { Fail 'Mac-App entpacken fehlgeschlagen' }
$contents = Join-Path $macDir 'Yul.app\Contents'
if ((Get-Content "$contents\Info.plist" -Raw) -notmatch "<string>$([regex]::Escape($version))</string>") {
  Fail "Mac-App hat nicht Version $version"
}
$macPrev = @()
gh release download --repo $repo --pattern 'manifest-macos.json*' --dir "$work\prev" *> $null
if ($LASTEXITCODE -eq 0 -and (Test-Path "$work\prev\manifest-macos.json")) { $macPrev = @('--prev', "$work\prev\manifest-macos.json") }
& $tool manifest --layout mac --name manifest-macos.json --dir $contents --version $version `
  --base-url "https://github.com/$repo/releases/download/$tag" --key $key --out "$work\mac-manifest" --notes $Notes @macPrev
if ($LASTEXITCODE) { Fail 'Mac-Manifest bauen fehlgeschlagen' }
foreach ($line in Get-Content "$work\mac-manifest\uploads.txt") {
  $local, $name = $line -split "`t"
  $dest = Join-Path "$work\assets" $name
  if (Test-Path $dest) { continue }   # gleicher Inhalt wie eine Windows-Datei
  Copy-Item $local $dest
  $assets += $dest
}
if ($DryRun) { Write-Host "Trockenlauf: $($assets.Count) Dateien + Manifest lägen in $work"; exit 0 }

# 4) Als Entwurf anlegen, hochladen, erst dann veröffentlichen – sonst sähe Yul ein
#    „neuestes“ Release ohne Manifest.
$title = "Yul $version"
$install = @"
## Installieren (Windows 10/11, 64 Bit)

1. **[$zipName](https://github.com/$repo/releases/latest/download/$zipName)** herunterladen
2. Entpacken, z. B. nach ``%LOCALAPPDATA%\Programs\Yul``
3. ``yul.exe`` starten. Windows warnt beim ersten Start („Der Computer wurde durch Windows geschützt“), weil Yul noch nicht signiert ist: **Weitere Informationen → Trotzdem ausführen**.

Updates lädt Yul danach selbst.

## Installieren (macOS 11 oder neuer, Apple Silicon und Intel) – Vorschau

1. **[$dmgName](https://github.com/$repo/releases/latest/download/$dmgName)** herunterladen und öffnen
2. Yul in „Programme“ ziehen
3. Yul starten. macOS meldet, dass Yul nicht auf Schadsoftware überprüft werden konnte (Yul ist noch nicht von Apple signiert): Meldung mit **Fertig** schließen, dann **Systemeinstellungen → Datenschutz & Sicherheit → Trotzdem öffnen**.

Auf dem Mac gibt es bisher nur die System-Engine (noch kein Servo). Updates lädt Yul ab Version 0.1.4 selbst, wenn es in „Programme“ liegt.

Die übrigen Dateien dieses Releases sind für den Auto-Updater.
"@
$body = if ($Notes) { "$Notes`n`n$install" } else { $install }
gh release create $tag --repo $repo --draft --title $title --notes $body
if ($LASTEXITCODE) { Fail 'Release anlegen fehlgeschlagen' }
for ($i = 0; $i -lt $assets.Count; $i += 20) {
  $batch = $assets[$i..([Math]::Min($i + 19, $assets.Count - 1))]
  gh release upload $tag --repo $repo --clobber @batch
  if ($LASTEXITCODE) { Fail "Hochladen fehlgeschlagen – Entwurf $tag bleibt bestehen, Skript erneut starten nach: gh release delete $tag --repo $repo" }
}
gh release upload $tag --repo $repo --clobber "$work\manifest.json" "$work\manifest.json.sig" `
  "$work\mac-manifest\manifest-macos.json" "$work\mac-manifest\manifest-macos.json.sig"
if ($LASTEXITCODE) { Fail 'Manifest hochladen fehlgeschlagen' }
gh release edit $tag --repo $repo --draft=false --latest
if ($LASTEXITCODE) { Fail 'Veröffentlichen fehlgeschlagen' }

# 5) Quellstand markieren.
git -C $root tag $tag
git -C $root push origin $tag
Write-Host "Veröffentlicht: https://github.com/$repo/releases/tag/$tag"
