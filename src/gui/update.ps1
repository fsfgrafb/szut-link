$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$base = $env:SZUT_HOME
$stage = Join-Path $base '.szut-update'
$zip = Join-Path $stage 'client.zip'
$meta = Join-Path $stage 'release.txt'
$sig = Join-Path $stage 'release.sig'
$names = @('szut-link.exe', 'wintun.dll', 'szut-link-gui.exe')
function Confirm-Package {
    $rsa = New-Object Security.Cryptography.RSACryptoServiceProvider
    $rsa.PersistKeyInCsp = $false
    $rsa.FromXmlString($env:SZUT_KEY)
    if (!$rsa.VerifyData([IO.File]::ReadAllBytes($meta), 'SHA256', [IO.File]::ReadAllBytes($sig))) { throw 'Invalid signature' }
    $manifest = [IO.File]::ReadAllText($meta).Trim()
    if ($manifest -notmatch '^v(\d+\.\d+\.\d+) ([0-9a-f]{64})$') {throw 'Invalid release'}
    if ([version]$Matches[1] -le [version]$env:SZUT_VERSION) {throw 'Old release'}
    $digest = $Matches[2]
    if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $digest) {throw 'Invalid digest'}
}
if ($env:SZUT_ACTION -eq 'fetch') {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $release = Invoke-RestMethod 'https://api.github.com/repos/fsfgrafb/szut-link/releases/latest' -TimeoutSec 10
    $tag = $release.tag_name
    if ($tag -notmatch '^v(\d+\.\d+\.\d+)$' -or [version]$Matches[1] -le [version]$env:SZUT_VERSION) {exit 0}
    $url = "https://github.com/fsfgrafb/szut-link/releases/download/$tag"
    [IO.Directory]::CreateDirectory($stage) | Out-Null
    Invoke-WebRequest "$url/release.txt" -UseBasicParsing -OutFile $meta -TimeoutSec 15
    Invoke-WebRequest "$url/release.sig" -UseBasicParsing -OutFile $sig -TimeoutSec 15
    Invoke-WebRequest "$url/szut-link-windows-amd64.zip" -UseBasicParsing -OutFile $zip -TimeoutSec 120
    Confirm-Package
    [IO.File]::WriteAllText((Join-Path $stage 'ready'), $tag)
    exit 0
}
if ($env:SZUT_ACTION -ne 'apply') {exit 1}
$marker = Join-Path $stage 'ready'
$done = @()
$ok = $false
try {
    [IO.File]::Delete($marker)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        Confirm-Package
        foreach ($name in $names) {
            $entry = $archive.GetEntry($name)
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $stage $name),$true)
        }
    } finally { $archive.Dispose() }
    $app = Get-Process -Id $env:SZUT_PID -ErrorAction SilentlyContinue
    if ($app -and !$app.WaitForExit(8000)) {throw 'Busy'}
    foreach ($name in $names) {
        $dest = Join-Path $base $name
        [IO.File]::Replace((Join-Path $stage $name),$dest,(Join-Path $stage "$name.old"))
        $done += $name
    }
    $ok = $true
} catch {
    foreach ($name in $done) {
        [IO.File]::Replace((Join-Path $stage "$name.old"),(Join-Path $base $name),(Join-Path $stage "$name.failed"))
    }
}
if (!$ok) {[IO.File]::WriteAllText((Join-Path $stage 'warning'),'failed')}
if (!(Test-Path -LiteralPath $marker)) {
    $argsList = @('--updated')
    if ($env:SZUT_AUTO -eq '1') {$argsList += '--autostart'}
    Start-Process -FilePath (Join-Path $base 'szut-link-gui.exe') -ArgumentList $argsList
}
