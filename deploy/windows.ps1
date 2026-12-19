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
Copy-Item "$root/driver/wintun/bin/amd64/wintun.dll" $stage
Copy-Item "$root/driver/wintun/LICENSE.txt" "$stage/Wintun-LICENSE.txt"
Copy-Item target/release/szut-link.exe $stage
Copy-Item gui/client.py "$stage/szut-link-gui.pyw"
Copy-Item README.md $stage
Compress-Archive -LiteralPath "$stage/szut-link.exe","$stage/szut-link-gui.pyw","$stage/wintun.dll","$stage/Wintun-LICENSE.txt","$stage/README.md" -DestinationPath "$root/szut-link-windows-amd64.zip" -Force
