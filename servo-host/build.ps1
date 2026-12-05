# Baut yul-servo.exe (Engine A) im Servo-Checkout auf D: und kopiert sie nach
# %LOCALAPPDATA%\Programs\Yul\servo (bzw. $env:YUL_DIST\servo), also neben yul.exe.
#   .\servo-host\build.ps1          -> Release
# Voraussetzungen: Servo unter D:\yul\servo (mach bootstrap gelaufen), D:\yul\servo-env.ps1.
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$servo = 'D:\yul\servo'
$link = Join-Path $servo 'ports\yul-host'

# 1) Dieser Ordner als Mitglied des Servo-Workspaces (Junction, kein Kopieren),
#    dazu Yuls Seiten-Compiler als Pfad-Abhängigkeit.
# Zeigt eine Junction woandershin (z. B. nach Umbenennen des Projektordners), wird sie neu
# angelegt. `rmdir` entfernt nur die Junction, nie den Inhalt dahinter.
function Set-Junction($path, $target) {
  $item = Get-Item $path -Force -ErrorAction SilentlyContinue
  if ($item -and $item.LinkType -eq 'Junction' -and "$($item.Target)" -eq $target) { return }
  if ($item) {
    if ($item.LinkType -ne 'Junction') { throw "$path ist keine Junction - bitte pruefen" }
    cmd /c rmdir "$path"
  }
  New-Item -ItemType Junction -Path $path -Target $target | Out-Null
}
Set-Junction $link $here
$compLink = Join-Path $servo 'ports\yul-compiler'
Set-Junction $compLink (Join-Path (Split-Path $here) 'crates\compiler')
$toml = Join-Path $servo 'Cargo.toml'
$text = [IO.File]::ReadAllText($toml)
if ($text -notmatch '"ports/yul-host"') {
  $text = $text -replace '(members = \[\r?\n)', "`$1    `"ports/yul-host`",`n"
  [IO.File]::WriteAllText($toml, $text)
}

# Yuls Änderungen an Servo selbst (servo-host\patches). Schon angewandte überspringen;
# passt einer nach einem Servo-Update nicht mehr, bricht der Build ab – Patch anpassen.
$ErrorActionPreference = 'Continue'  # git schreibt auf stderr
foreach ($patch in Get-ChildItem (Join-Path $here 'patches') -Filter *.patch -ErrorAction SilentlyContinue) {
  git -C $servo apply --check --reverse $patch.FullName 2>$null
  if ($LASTEXITCODE -eq 0) { continue }
  git -C $servo apply $patch.FullName
  if ($LASTEXITCODE) { Write-Error "Patch $($patch.Name) passt nicht auf diesen Servo-Stand"; exit 1 }
  Write-Host "Patch angewandt: $($patch.Name)"
}
$ErrorActionPreference = 'Stop'

# 2) Bauen (mach setzt GStreamer-, LLVM- und MSVC-Umgebung).
. D:\yul\servo-env.ps1
# cargo schreibt auf stderr; PowerShell 5.1 würde das mit 'Stop' als Fehler werten.
$ErrorActionPreference = 'Continue'
$log = .\mach.ps1 build --release --manifest-path ports\yul-host\Cargo.toml 2>&1 | ForEach-Object { "$_" } | Tee-Object -Variable null
$log | Where-Object { $_ -notmatch '^\s+Compiling ' } | Write-Host
if ($LASTEXITCODE) {
  # mach kopiert nach dem Bauen DLLs neben servoshell; ist eine davon gesperrt (laufende
  # Servo-Instanz), schlägt nur dieser Schritt fehl – die exe ist trotzdem fertig.
  if (-not ($log -match 'Finished `release` profile')) { exit 1 }
  Write-Warning 'mach meldet einen Fehler beim DLL-Kopieren; yul-servo.exe ist aber gebaut.'
}
$ErrorActionPreference = 'Stop'

# 3) exe + DLLs neben Yul legen.
$dist = Join-Path $(if ($env:YUL_DIST) { $env:YUL_DIST } else { Join-Path $env:LOCALAPPDATA 'Programs\Yul' }) 'servo'
New-Item -ItemType Directory -Force $dist | Out-Null
Get-Process yul-servo -ErrorAction SilentlyContinue |
  Where-Object { $_.Path -like "$dist\*" } | Stop-Process -Force
$rel = Join-Path $servo 'target\release'
Copy-Item (Join-Path $rel 'yul-servo.exe') $dist -Force
Get-ChildItem $rel -Filter *.dll | Copy-Item -Destination $dist -Force
Write-Host "yul-servo.exe -> $dist"
