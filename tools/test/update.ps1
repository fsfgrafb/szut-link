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
$launches = New-Object 'System.Collections.Generic.List[string]'
$simulateCrash = $false
function Start-Process {
    param($FilePath,$ArgumentList,[switch]$PassThru)
    if ($ArgumentList -notcontains '--updated') { throw 'Missing restart guard' }
    $launches.Add([IO.File]::ReadAllText($FilePath))
    if ($PassThru) {
        if (!$simulateCrash) {
            [IO.File]::WriteAllText("$dir\started-$env:SZUT_CONFIRM",'0.2.0')
        }
        [pscustomobject]@{HasExited=$simulateCrash}
    }
}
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
if ((Get-Content "$root\szut-link.exe") -ne 'old' -or !(Test-Path "$dir\warning") -or $launches.Count){throw 'tamper guard'}
[IO.File]::WriteAllText("$dir\release.txt","v0.2.0 $hash")
function Assert-OldFiles {
    foreach($f in 'szut-link.exe','szut-link-gui.exe','wintun.dll'){
        if ([IO.File]::ReadAllText("$root\$f") -ne 'old') { throw "Rollback failed for $f" }
    }
}
# A locked marker prevents handoff. The original process stays alive.
[IO.File]::WriteAllText("$dir\ready","v0.2.0")
$lock=[IO.File]::OpenRead("$dir\ready")
try { & "$PSScriptRoot\..\..\src\gui\update.ps1" } finally { $lock.Dispose() }
Assert-OldFiles
if ($launches.Count -or !(Test-Path "$dir\ready")) { throw 'unexpected restart on failed preparation' }
# Simulate a busy DLL after the first replacement and a locked warning file.
$lock=[IO.File]::OpenRead("$root\wintun.dll")
$warning=[IO.File]::OpenRead("$dir\warning")
try { & "$PSScriptRoot\..\..\src\gui\update.ps1" } finally { $lock.Dispose(); $warning.Dispose() }
Assert-OldFiles
if (($launches -join ',') -ne 'old') {throw 'old version not restarted'}
$simulateCrash=$true
[IO.File]::WriteAllText("$dir\ready","v0.2.0")
& "$PSScriptRoot\..\..\src\gui\update.ps1"
Assert-OldFiles
if (($launches -join ',') -ne 'old,new,old' -or $env:SZUT_CONFIRM) {throw 'startup crash not rolled back'}
$simulateCrash=$false
[IO.File]::WriteAllText("$dir\ready","v0.2.0")
& "$PSScriptRoot\..\..\src\gui\update.ps1"
if ((Get-Content "$root\szut-link.exe") -ne 'new' -or ($launches -join ',') -ne 'old,new,old,new'){throw 'valid update failed'}
$key.Dispose()
'Update verification, rollback and restart OK'
