# Lenny – Build über Docker (kein lokales Rust nötig).
#   .\build.ps1            -> Tests + Release-Build, lenny.exe landet in .\dist
#   .\build.ps1 test       -> nur Tests (lenny-core, Linux-Container)
#   .\build.ps1 check      -> clippy für das Windows-Ziel
#   .\build.ps1 debug      -> Debug-Build nach .\dist
param([ValidateSet('release','test','check','debug')][string]$Task = 'release')
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

docker image inspect lenny-build *> $null
if ($LASTEXITCODE -ne 0) { docker build -t lenny-build "$root\docker"; if ($LASTEXITCODE) { exit 1 } }

$win = 'x86_64-pc-windows-gnu'
# Beim GNU-Ziel braucht die exe WebView2Loader.dll daneben; sie liegt dem Crate webview2-com-sys bei.
$loader = 'mkdir -p /src/dist && L=$(ls -d /usr/local/cargo/registry/src/*/webview2-com-sys-*/x64 | sort -V | tail -1)/WebView2Loader.dll && (cmp -s $L /src/dist/WebView2Loader.dll || cp $L /src/dist/)'

# Laufende Lenny-Instanzen aus .\dist sperren die exe/DLL – vor dem Kopieren beenden.
if ($Task -in 'debug', 'release') {
  Get-Process lenny, lenny-debug -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -like "$root\dist\*" } | Stop-Process -Force
  # Bleibt eine beendete Instanz als „Zombie“ hängen (z. B. hält der Virenscanner sie fest),
  # ist die exe weiter gesperrt. Umbenennen geht trotzdem – alte Kopien später aufräumen.
  $old = Join-Path $root 'dist\old'
  Get-ChildItem $old -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
  foreach ($name in 'lenny.exe', 'lenny-debug.exe') {
    $f = Join-Path $root "dist\$name"
    if (-not (Test-Path $f)) { continue }
    try { [IO.File]::Open($f, 'Open', 'ReadWrite', 'None').Dispose() }
    catch {
      New-Item -ItemType Directory -Force $old | Out-Null
      Move-Item $f (Join-Path $old "$([DateTime]::Now.Ticks)-$name")
    }
  }
}
$cmd = switch ($Task) {
  'test'    { 'cargo test -p lenny-core -p lenny-compiler' }
  'check'   { "cargo clippy --workspace --target $win -- -D warnings" }
  'debug'   { "cargo build -p lenny --target $win && $loader && cp /target/$win/debug/lenny.exe /src/dist/lenny-debug.exe" }
  'release' { "cargo test -p lenny-core -p lenny-compiler && cargo build -p lenny --release --target $win && $loader && cp /target/$win/release/lenny.exe /src/dist/lenny.exe" }
}

docker run --rm `
  -v "${root}:/src" `
  -v lenny-cargo:/usr/local/cargo/registry `
  -v lenny-target:/target `
  lenny-build sh -c $cmd
exit $LASTEXITCODE
