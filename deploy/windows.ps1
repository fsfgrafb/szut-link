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
Copy-Item target/release/szut-link-gui.exe $stage
Copy-Item README.md $stage

# Ship the SDK bridge, never the browser runtime. The main GUI works without it.
$wv = Join-Path $root 'wv.zip'
if (!(Test-Path $wv)) {
    Invoke-WebRequest 'https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/1.0.2903.40/microsoft.web.webview2.1.0.2903.40.nupkg' -OutFile $wv
}
if ((Get-FileHash $wv).Hash -ne 'EF128016DD1E51C59178C827ED5B8AA3322C57AFA8675D930F8109505542AD74') {
    throw 'WebView2 SDK checksum mismatch'
}
Expand-Archive -LiteralPath $wv -DestinationPath "$root/wv" -Force
$core = "Microsoft.Web.WebView2.Core.dll"
$forms = "Microsoft.Web.WebView2.WinForms.dll"
Copy-Item "$root/wv/lib/net462/$core","$root/wv/lib/net462/$forms","$root/wv/runtimes/win-x64/native/WebView2Loader.dll" $stage
Copy-Item "$root/wv/LICENSE.txt" "$stage/WebView2-LICENSE.txt"
Copy-Item "$root/wv/NOTICE.txt" "$stage/WebView2-NOTICE.txt"
& "$env:WINDIR/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /codepage:65001 /optimize+ /target:winexe /platform:x64 "/out:$stage/szut-link-qr.exe" "/reference:$stage/$core" "/reference:$stage/$forms" "gui\WeChat.cs"
if ($LASTEXITCODE) { throw 'QR helper build failed' }
$files = 'szut-link.exe','szut-link-gui.exe','szut-link-qr.exe','wintun.dll','Wintun-LICENSE.txt','README.md',$core,$forms,'WebView2Loader.dll','WebView2-LICENSE.txt','WebView2-NOTICE.txt'
Compress-Archive -LiteralPath ($files | ForEach-Object { Join-Path $stage $_ }) -DestinationPath "$root/szut-link-windows-amd64.zip" -Force
