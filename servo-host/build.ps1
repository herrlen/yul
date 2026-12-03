# Baut lenny-servo.exe (Engine A) im Servo-Checkout auf D: und kopiert sie nach D:\lenny\dist\servo
# (bzw. $env:LENNY_DIST\servo), also neben lenny.exe.
#   .\servo-host\build.ps1          -> Release
# Voraussetzungen: Servo unter D:\lenny\servo (mach bootstrap gelaufen), D:\lenny\servo-env.ps1.
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$servo = 'D:\lenny\servo'
$link = Join-Path $servo 'ports\lenny-host'

# 1) Dieser Ordner als Mitglied des Servo-Workspaces (Junction, kein Kopieren),
#    dazu Lennys Seiten-Compiler als Pfad-Abhängigkeit.
if (-not (Test-Path $link)) { New-Item -ItemType Junction -Path $link -Target $here | Out-Null }
$compLink = Join-Path $servo 'ports\lenny-compiler'
$compSrc = Join-Path (Split-Path $here) 'crates\compiler'
if (-not (Test-Path $compLink)) { New-Item -ItemType Junction -Path $compLink -Target $compSrc | Out-Null }
$toml = Join-Path $servo 'Cargo.toml'
$text = [IO.File]::ReadAllText($toml)
if ($text -notmatch '"ports/lenny-host"') {
  $text = $text -replace '(members = \[\r?\n)', "`$1    `"ports/lenny-host`",`n"
  [IO.File]::WriteAllText($toml, $text)
}

# 2) Bauen (mach setzt GStreamer-, LLVM- und MSVC-Umgebung).
. D:\lenny\servo-env.ps1
# cargo schreibt auf stderr; PowerShell 5.1 würde das mit 'Stop' als Fehler werten.
$ErrorActionPreference = 'Continue'
$log = .\mach.ps1 build --release --manifest-path ports\lenny-host\Cargo.toml 2>&1 | ForEach-Object { "$_" } | Tee-Object -Variable null
$log | Where-Object { $_ -notmatch '^\s+Compiling ' } | Write-Host
if ($LASTEXITCODE) {
  # mach kopiert nach dem Bauen DLLs neben servoshell; ist eine davon gesperrt (laufende
  # Servo-Instanz), schlägt nur dieser Schritt fehl – die exe ist trotzdem fertig.
  if (-not ($log -match 'Finished `release` profile')) { exit 1 }
  Write-Warning 'mach meldet einen Fehler beim DLL-Kopieren; lenny-servo.exe ist aber gebaut.'
}
$ErrorActionPreference = 'Stop'

# 3) exe + DLLs neben Lenny legen.
$dist = Join-Path $(if ($env:LENNY_DIST) { $env:LENNY_DIST } else { 'D:\lenny\dist' }) 'servo'
New-Item -ItemType Directory -Force $dist | Out-Null
Get-Process lenny-servo -ErrorAction SilentlyContinue |
  Where-Object { $_.Path -like "$dist\*" } | Stop-Process -Force
$rel = Join-Path $servo 'target\release'
Copy-Item (Join-Path $rel 'lenny-servo.exe') $dist -Force
Get-ChildItem $rel -Filter *.dll | Copy-Item -Destination $dist -Force
Write-Host "lenny-servo.exe -> $dist"
