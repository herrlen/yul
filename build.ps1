# Yul – Build über Docker (kein lokales Rust nötig).
#   .\build.ps1            -> Tests + Release-Build, yul.exe landet in %LOCALAPPDATA%\Programs\Yul
#   .\build.ps1 test       -> nur Tests (yul-core, Linux-Container)
#   .\build.ps1 check      -> clippy für das Windows-Ziel
#   .\build.ps1 debug      -> Debug-Build nach %LOCALAPPDATA%\Programs\Yul
#   .\build.ps1 tools      -> yul-release.exe (Release-Werkzeug) nach D:\yul\tools
# Ausgabeordner: $env:YUL_DIST, sonst %LOCALAPPDATA%\Programs\Yul – auf der internen SSD
# (von der USB-Platte D: startete Yul mehrere Sekunden langsamer) und außerhalb des
# OneDrive-Ordners (OneDrive sperrte dort laufende exe-Dateien).
param([ValidateSet('release','test','check','debug','tools')][string]$Task = 'release')
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$dist = if ($env:YUL_DIST) { $env:YUL_DIST } else { Join-Path $env:LOCALAPPDATA 'Programs\Yul' }
New-Item -ItemType Directory -Force $dist | Out-Null

docker image inspect yul-build *> $null
if ($LASTEXITCODE -ne 0) { docker build -t yul-build "$root\docker"; if ($LASTEXITCODE) { exit 1 } }

$win = 'x86_64-pc-windows-gnu'
# Beim GNU-Ziel braucht die exe WebView2Loader.dll daneben; sie liegt dem Crate webview2-com-sys bei.
$loader = 'L=$(ls -d /usr/local/cargo/registry/src/*/webview2-com-sys-*/x64 | sort -V | tail -1)/WebView2Loader.dll && cp $L /out/'
# Docker Desktop bindet später angeschlossene Laufwerke (D:) erst nach einem Neustart ein –
# der Container schreibt deshalb in einen Zwischenordner auf C:, PowerShell kopiert weiter.
$out = Join-Path $env:LOCALAPPDATA 'yul-build\out'
if (Test-Path $out) { Remove-Item "$out\*" -Force }
New-Item -ItemType Directory -Force $out | Out-Null

# Laufende Yul-Instanzen aus dem Ausgabeordner sperren die exe/DLL – vor dem Kopieren beenden.
if ($Task -in 'debug', 'release') {
  Get-Process yul, yul-debug -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -like "$dist\*" } | Stop-Process -Force
  # Bleibt eine beendete Instanz als „Zombie“ hängen (z. B. hält der Virenscanner sie fest),
  # ist die exe weiter gesperrt. Umbenennen geht trotzdem – alte Kopien später aufräumen.
  $old = Join-Path $dist 'old'
  Get-ChildItem $old -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
  foreach ($name in 'yul.exe', 'yul-debug.exe') {
    $f = Join-Path $dist $name
    if (-not (Test-Path $f)) { continue }
    try { [IO.File]::Open($f, 'Open', 'ReadWrite', 'None').Dispose() }
    catch {
      New-Item -ItemType Directory -Force $old | Out-Null
      Move-Item $f (Join-Path $old "$([DateTime]::Now.Ticks)-$name")
    }
  }
}
$cmd = switch ($Task) {
  'test'    { 'cargo test -p yul-core -p yul-compiler -p yul-update' }
  'check'   { "cargo clippy --workspace --target $win -- -D warnings" }
  'debug'   { "cargo build -p yul --target $win && $loader && cp /target/$win/debug/yul.exe /out/yul-debug.exe" }
  'tools'   { "cargo build -p yul-update --bin yul-release --release --target $win && cp /target/$win/release/yul-release.exe /out/" }
  'release' { "cargo test -p yul-core -p yul-compiler -p yul-update && cargo build -p yul --release --target $win && $loader && cp /target/$win/release/yul.exe /out/yul.exe" }
}

docker run --rm `
  -v "${root}:/src" `
  -v "${out}:/out" `
  -v yul-cargo:/usr/local/cargo/registry `
  -v yul-target:/target `
  yul-build sh -c $cmd
if ($LASTEXITCODE) { exit $LASTEXITCODE }
# Das Release-Werkzeug wird nicht ausgeliefert – eigener Ordner.
if ($Task -eq 'tools') { $dist = if ($env:YUL_TOOLS) { $env:YUL_TOOLS } else { 'D:\yul\tools' }; New-Item -ItemType Directory -Force $dist | Out-Null }
foreach ($f in Get-ChildItem $out -File) {
  $target = Join-Path $dist $f.Name
  # Unveränderte Dateien (z. B. WebView2Loader.dll) nicht anfassen – eine laufende Instanz sperrt sie.
  if ((Test-Path $target) -and (Get-FileHash $target).Hash -eq (Get-FileHash $f.FullName).Hash) { continue }
  Copy-Item $f.FullName $target -Force
  Write-Host "$($f.Name) -> $dist"
}
exit 0
