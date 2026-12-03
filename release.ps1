# Veröffentlicht ein Lenny-Release auf GitHub (herrlen/lenny-releases, öffentlich).
#   .\release.ps1 -Notes "Was ist neu"            -> baut Lenny, signiert, lädt hoch
#   .\release.ps1 -DryRun                          -> nur Manifest + Liste, nichts hochladen
# Vorher: Version in Cargo.toml erhöhen und committen; servo-host\build.ps1, falls sich
# Servo geändert hat; build.ps1 tools (lenny-release.exe).
# Signaturschlüssel: %USERPROFILE%\.lenny-release\update-signing.key (nie ins Repo!).
# Hochgeladen werden nur Dateien, die sich seit dem letzten Release geändert haben; das
# Manifest verweist für alles andere auf die älteren Releases (die deshalb bleiben müssen).
param([string]$Notes = '', [switch]$DryRun)
$ErrorActionPreference = 'Continue'   # gh/git schreiben auf stderr
$root = $PSScriptRoot
$repo = 'herrlen/lenny-releases'
$dist = if ($env:LENNY_DIST) { $env:LENNY_DIST } else { 'D:\lenny\dist' }
$tools = if ($env:LENNY_TOOLS) { $env:LENNY_TOOLS } else { 'D:\lenny\tools' }
$tool = Join-Path $tools 'lenny-release.exe'
$key = Join-Path $env:USERPROFILE '.lenny-release\update-signing.key'

function Fail($msg) { Write-Host "Abbruch: $msg" -ForegroundColor Red; exit 1 }

$version = [regex]::Match((Get-Content "$root\Cargo.toml" -Raw), '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) { Fail 'Version in Cargo.toml nicht gefunden' }
$tag = "v$version"
if (-not (Test-Path $tool)) { Fail "$tool fehlt – erst .\build.ps1 tools" }
if (-not (Test-Path $key)) { Fail "Signaturschlüssel $key fehlt" }
if (git -C $root status --porcelain) { Fail 'Arbeitskopie nicht sauber – erst committen' }
gh release view $tag --repo $repo *> $null
if ($LASTEXITCODE -eq 0) { Fail "Release $tag gibt es schon – Version in Cargo.toml erhöhen" }

# 1) Lenny in genau dieser Version bauen (Servo baut servo-host\build.ps1 separat).
powershell -NoProfile -ExecutionPolicy Bypass -File "$root\build.ps1"
if ($LASTEXITCODE) { Fail 'Build fehlgeschlagen' }
if (-not (Test-Path "$dist\servo\lenny-servo.exe")) { Fail "Servo fehlt in $dist\servo" }

# 2) Voriges Manifest holen (für Delta), dann neues bauen und signieren.
$work = Join-Path (Split-Path $dist) "release\$tag"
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
if ($DryRun) { Write-Host "Trockenlauf: $($assets.Count) Dateien + Manifest lägen in $work"; exit 0 }

# 4) Als Entwurf anlegen, hochladen, erst dann veröffentlichen – sonst sähe Lenny ein
#    „neuestes“ Release ohne Manifest.
$title = "Lenny $version"
$body = if ($Notes) { $Notes } else { $title }
gh release create $tag --repo $repo --draft --title $title --notes $body
if ($LASTEXITCODE) { Fail 'Release anlegen fehlgeschlagen' }
for ($i = 0; $i -lt $assets.Count; $i += 20) {
  $batch = $assets[$i..([Math]::Min($i + 19, $assets.Count - 1))]
  gh release upload $tag --repo $repo --clobber @batch
  if ($LASTEXITCODE) { Fail "Hochladen fehlgeschlagen – Entwurf $tag bleibt bestehen, Skript erneut starten nach: gh release delete $tag --repo $repo" }
}
gh release upload $tag --repo $repo --clobber "$work\manifest.json" "$work\manifest.json.sig"
if ($LASTEXITCODE) { Fail 'Manifest hochladen fehlgeschlagen' }
gh release edit $tag --repo $repo --draft=false --latest
if ($LASTEXITCODE) { Fail 'Veröffentlichen fehlgeschlagen' }

# 5) Quellstand markieren.
git -C $root tag $tag
git -C $root push origin $tag
Write-Host "Veröffentlicht: https://github.com/$repo/releases/tag/$tag"
