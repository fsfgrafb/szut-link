param([switch]$PrepareOnly)
$ErrorActionPreference = 'Stop'
$root = Join-Path $PWD 'dist'
$stage = Join-Path $root 'windows'
New-Item -ItemType Directory -Force -Path $stage | Out-Null
$zip = Join-Path $root 'wintun-0.14.1.zip'
if (!(Test-Path $zip)) {
    Invoke-WebRequest 'https://www.wintun.net/builds/wintun-0.14.1.zip' -OutFile $zip
}
if ((Get-FileHash $zip).Hash -ne '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51') {
    throw 'Wintun checksum mismatch'
}
Expand-Archive -LiteralPath $zip -DestinationPath "$root/driver" -Force
if ($PrepareOnly) { return }

# The GUI can start its own workers. The server needs neither Slint nor Wintun.
cargo build --locked --release --no-default-features --features server --bin szut-link-server
if ($LASTEXITCODE) { throw 'Server build failed' }
cargo build --locked --release --no-default-features --features portable,gui --bin szut-link --bin szut-link-gui
if ($LASTEXITCODE) { throw 'Client build failed' }
foreach ($name in 'szut-link.exe','szut-link-gui.exe','szut-link-server.exe') {
    Copy-Item -LiteralPath "target/release/$name" -Destination $stage -Force
}
