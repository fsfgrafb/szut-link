# Isolated fixture. Never start the placeholder executables.
$ErrorActionPreference='Stop'
$root=Join-Path ([IO.Path]::GetTempPath()) ("szut-update-test-"+[guid]::NewGuid())
$env:SZUT_HOME=$root
$env:SZUT_VERSION='0.1.0'
$env:SZUT_PID='0'
$env:SZUT_ACTION='apply'
$key=New-Object Security.Cryptography.RSACryptoServiceProvider(2048)
$key.PersistKeyInCsp=$false
$env:SZUT_KEY=$key.ToXmlString($false)
function Start-Process {param($FilePath,$ArgumentList)}
$dir=New-Item -ItemType Directory -Path "$root\.szut-update" -Force
New-Item -ItemType Directory -Path "$root\source" | Out-Null
foreach($f in 'szut-link.exe','szut-link-gui.exe','wintun.dll'){
    [IO.File]::WriteAllText("$root\$f",'old')
    [IO.File]::WriteAllText("$root\source\$f",'new')
}
Compress-Archive -Path "$root\source\*" -DestinationPath "$dir\client.zip"
$hash=(Get-FileHash "$dir\client.zip").Hash
[IO.File]::WriteAllText("$dir\release.txt","v0.2.0 $hash")
[IO.File]::WriteAllBytes("$dir\release.sig",$key.SignData([IO.File]::ReadAllBytes("$dir\release.txt"),'SHA256'))
$env:SZUT_PID=2147483647
[IO.File]::AppendAllText("$dir\release.txt","bad")
& "$PSScriptRoot\..\..\src\gui\update.ps1"
if ((Get-Content "$root\szut-link.exe") -ne 'old' -or !(Test-Path "$dir\warning")){throw 'tamper guard'}
[IO.File]::WriteAllText("$dir\release.txt","v0.2.0 $hash")
& "$PSScriptRoot\..\..\src\gui\update.ps1"
if ((Get-Content "$root\szut-link.exe") -ne 'new'){throw 'valid update failed'}
$key.Dispose()
'Signature checks OK'
