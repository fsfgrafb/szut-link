# Isolated Windows PowerShell fixture. Never launch a placeholder executable.
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ('szut-update-test-' + [guid]::NewGuid())
$dir = [IO.Directory]::CreateDirectory("$root\.szut-update").FullName
$target = "$root\My renamed GUI.exe"
$installer = "$PSScriptRoot\..\..\src\gui\update.ps1"
$guiPid = 42
$env:SZUT_VERSION = '0.1.0'
$env:SZUT_ACTION = 'apply'
$env:SZUT_AUTO = '1'
# Neither a stale environment nor the published asset name controls the target.
$env:SZUT_PID = '1'
$env:SZUT_HOME = "$root\other"
$env:SZUT_GUI = "$root\szut-link-gui.exe"
$key = New-Object Security.Cryptography.RSACryptoServiceProvider(2048)
$key.PersistKeyInCsp = $false
$env:SZUT_KEY = $key.ToXmlString($false)
$launches = New-Object 'System.Collections.Generic.List[string]'
$simulateCrash = $false
$changeSignature = $false
function Get-Process($Id) {
    if ($Id -ne 42) {throw 'Unexpected process ID'}
    $running = [pscustomobject]@{Path=$target}
    $running | Add-Member ScriptMethod WaitForExit {
        if ($changeSignature) { [IO.File]::WriteAllBytes("$dir\release.sig", [byte[]]@(1)) }
        return $true
    }
    return $running
}
function Start-Process {
    param($FilePath,$ArgumentList,[switch]$PassThru)
    if ($FilePath -cne $target) {throw 'Unexpected restart path'}
    if ($ArgumentList -notcontains '--updated' -or $ArgumentList -notcontains '--autostart') {
        throw 'Missing restart flags'
    }
    $launches.Add([IO.File]::ReadAllText($FilePath))
    if ($PassThru) {
        if (!$simulateCrash) {
            [IO.File]::WriteAllText("$dir\started-$env:SZUT_CONFIRM",'0.2.0')
        }
        [pscustomobject]@{HasExited=$simulateCrash}
    }
}
function New-TestRelease([string]$tag='v0.2.0', [string]$content='MZnew') {
    [IO.File]::WriteAllText("$dir\gui.download",$content)
    $hash = (Get-FileHash -LiteralPath "$dir\gui.download" -Algorithm SHA256).Hash.ToLowerInvariant()
    $record = [Text.Encoding]::ASCII.GetBytes("$tag $hash`n")
    [IO.File]::WriteAllBytes("$dir\release.sig", $key.SignData($record,'SHA256'))
    [IO.File]::WriteAllText("$dir\ready",$tag)
}
function Assert-Rejected {
    & $installer
    if ([IO.File]::ReadAllText($target) -ne 'old' -or $launches.Count -or
        ![IO.File]::Exists("$dir\warning") -or [IO.File]::Exists("$dir\ready")) {
        throw 'Unexpected handoff with an invalid update'
    }
    [IO.File]::Delete("$dir\warning")
}
try {
    [IO.File]::WriteAllText($target,'old')
    [IO.File]::WriteAllText("$dir\client.zip",'legacy')
    [IO.File]::WriteAllText("$dir\release.txt",'legacy')
    New-TestRelease
    [IO.File]::AppendAllText("$dir\gui.download",'tampered')
    Assert-Rejected
    if ([IO.File]::Exists("$dir\client.zip") -or [IO.File]::Exists("$dir\release.txt")) {
        throw 'Legacy files not cleaned up'
    }
    New-TestRelease
    [IO.File]::WriteAllText("$dir\ready",'v0.3.0')
    Assert-Rejected
    New-TestRelease 'v0.1.0'
    Assert-Rejected
    New-TestRelease 'v0.0.9'
    Assert-Rejected
    New-TestRelease 'v0.2.0' 'PKold-zip'
    Assert-Rejected

    # Claiming a locked marker fails before the existing GUI exits.
    New-TestRelease
    $lock = [IO.File]::OpenRead("$dir\ready")
    try { & $installer } finally { $lock.Dispose() }
    if ($launches.Count -or ![IO.File]::Exists("$dir\ready")) {throw 'Failed preparation restarted GUI'}

    # A locked executable must restart the original, even if warning writes fail.
    $lock = [IO.File]::OpenRead($target)
    $warning = [IO.File]::OpenRead("$dir\warning")
    try { & $installer } finally { $lock.Dispose(); $warning.Dispose() }
    if (($launches -join ',') -ne 'old') {throw 'Old version not restarted'}

    # If verification after replacing the EXE fails, never launch the new one.
    New-TestRelease
    $changeSignature = $true
    & $installer
    $changeSignature = $false
    if (($launches -join ',') -ne 'old,old') {throw 'Missing final signature check'}

    New-TestRelease
    $simulateCrash = $true
    & $installer
    $simulateCrash = $false
    if (($launches -join ',') -ne 'old,old,MZnew,old' -or $env:SZUT_CONFIRM) {
        throw 'Startup crash not rolled back'
    }
    # Successful installation needs only the renamed EXE.
    New-TestRelease
    & $installer
    if (($launches -join ',') -ne 'old,old,MZnew,old,MZnew' -or
        [IO.File]::ReadAllText($target) -cne 'MZnew' -or [IO.Directory]::GetFiles($dir).Count -or
        [IO.Directory]::GetFiles($root).Count -ne 1) {
        throw 'Standalone update failed'
    }
    'Standalone GUI update verification, rollback and restart OK'
} finally {
    $key.Dispose()
    foreach ($name in 'gui.download','gui.old','gui.failed','release.sig','ready','warning','release.txt','client.zip') {
        [IO.File]::Delete("$dir\$name")
    }
    [IO.File]::Delete($target)
    [IO.Directory]::Delete($dir)
    [IO.Directory]::Delete($root)
}
