$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$base = $env:SZUT_HOME
$stage = Join-Path $base '.szut-update'
$zip = Join-Path $stage 'client.zip'
$meta = Join-Path $stage 'release.txt'
$sig = Join-Path $stage 'release.sig'
$names = @('szut-link.exe', 'wintun.dll', 'szut-link-gui.exe')
function Confirm-Package([string]$expectedTag) {
    $rsa = New-Object Security.Cryptography.RSACryptoServiceProvider
    $rsa.PersistKeyInCsp = $false
    $rsa.FromXmlString($env:SZUT_KEY)
    if (!$rsa.VerifyData([IO.File]::ReadAllBytes($meta), 'SHA256', [IO.File]::ReadAllBytes($sig))) { throw 'Invalid signature' }
    $manifest = [IO.File]::ReadAllText($meta).Trim()
    if ($manifest -notmatch '^v(\d+\.\d+\.\d+) ([0-9a-f]{64})$') {throw 'Invalid release'}
    if ([version]$Matches[1] -le [version]$env:SZUT_VERSION) {throw 'Old release'}
    if ($expectedTag -and $expectedTag -cne ('v' + $Matches[1])) {throw 'Unexpected version'}
    $digest = $Matches[2]
    $stream = [IO.File]::OpenRead($zip)
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $actual = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','') }
        finally { $sha.Dispose() }
    } finally { $stream.Dispose() }
    if ($actual -ne $digest) {throw 'Invalid digest'}
    $script:packageVersion = $manifest.Split(' ')[0].Substring(1)
}
if ($env:SZUT_ACTION -eq 'fetch') {
    # GitHub's public latest-release link works independently of shared REST quotas.
    # Do not follow the redirect or execute a URL taken from its Location header.
    $failure = 10
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $request = [Net.HttpWebRequest]::Create('https://github.com/fsfgrafb/szut-link/releases/latest')
        $request.Method = 'HEAD'
        $request.UserAgent = 'SZUT-Link/' + $env:SZUT_VERSION
        $request.Timeout = 10000
        $request.AllowAutoRedirect = $false
        $response = $request.GetResponse()
        try {
            $failure = 11
            if ([int]$response.StatusCode -notin 301,302,303,307,308) {exit 11}
            $url = [Uri]::new($request.RequestUri, $response.Headers['Location'])
            if ($url.AbsoluteUri -cnotmatch '^https://github\.com/fsfgrafb/szut-link/releases/tag/(v([0-9]+\.[0-9]+\.[0-9]+))$') {exit 11}
            $tag = $Matches[1]
            $version = [version]$Matches[2]
        } finally { $response.Close() }
        if ($version -le [version]$env:SZUT_VERSION) {exit 0}

        $failure = 12
        [IO.Directory]::CreateDirectory($stage) | Out-Null
        $failure = 13
        $download = 'https://github.com/fsfgrafb/szut-link/releases/download/' + $tag
        Invoke-WebRequest ($download + '/release.txt') -UseBasicParsing -OutFile $meta -TimeoutSec 15
        Invoke-WebRequest ($download + '/release.sig') -UseBasicParsing -OutFile $sig -TimeoutSec 15
        Invoke-WebRequest ($download + '/szut-link-windows-amd64.zip') -UseBasicParsing -OutFile $zip -TimeoutSec 120
        $failure = 14
        Confirm-Package $tag
        $failure = 12
        [IO.File]::WriteAllText((Join-Path $stage 'ready'), $tag)
        exit 0
    } catch {
        # Return only stable error codes, never a URL, signed query or response body.
        $cause = $_.Exception.GetBaseException()
        if ($cause -is [UnauthorizedAccessException]) {exit 12}
        if ($cause -is [Net.WebException]) {
            if ($cause.Response) {exit ([int]$cause.Response.StatusCode)}
            if ($cause.Status -eq 'Timeout') {exit 15}
            if ($cause.Status -in 'TrustFailure','SecureChannelFailure') {exit 16}
        }
        exit $failure
    }
}
if ($env:SZUT_ACTION -ne 'apply') {exit 1}
$marker = Join-Path $stage 'ready'
$done = @()
$restart = $false
$argsList = @('--updated')
if ($env:SZUT_AUTO -eq '1') {$argsList += '--autostart'}
$gui = Join-Path $base 'szut-link-gui.exe'
try {
    [IO.File]::Delete($marker)
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        Confirm-Package
        foreach ($name in $names) {
            if (![IO.File]::Exists((Join-Path $base $name))) {throw 'Incomplete installation'}
            $entry = $archive.GetEntry($name)
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $stage $name),$true)
        }
    } finally { $archive.Dispose() }
    $app = Get-Process -Id $env:SZUT_PID -ErrorAction SilentlyContinue
    [Console]::Out.WriteLine('PREPARED')
    [Console]::Out.Flush()
    if ($app -and !$app.WaitForExit(8000)) {throw 'Busy'}
    $restart = $true
    foreach ($name in $names) {
        $dest = Join-Path $base $name
        [IO.File]::Replace((Join-Path $stage $name),$dest,(Join-Path $stage "$name.old"))
        $done += $name
    }
    $env:SZUT_CONFIRM = [guid]::NewGuid().ToString('N')
    $receipt = Join-Path $stage ("started-" + $env:SZUT_CONFIRM)
    try {
        $next = Start-Process -FilePath $gui -ArgumentList $argsList -PassThru
        $deadline = [Diagnostics.Stopwatch]::StartNew()
        while (!$next.HasExited -and $deadline.Elapsed.TotalSeconds -lt 25) {
            if ([IO.File]::Exists($receipt)) {
                try {
                    if ([IO.File]::ReadAllText($receipt) -ceq $script:packageVersion) { return }
                } catch [IO.IOException] { }
            }
            Start-Sleep -Milliseconds 100
        }
        if (!$next.HasExited) {
            # Only the instance launched by this installer can be stopped.
            $next.Kill()
            if (!$next.WaitForExit(5000)) { throw 'New client still busy' }
        }
        throw 'New client did not finish startup'
    } finally {
        $env:SZUT_CONFIRM = $null
        try { [IO.File]::Delete($receipt) } catch {}
    }
} catch {
    # One failed restore must not prevent the remaining files from being restored.
    [Array]::Reverse($done)
    foreach ($name in $done) {
        try {
            [IO.File]::Replace((Join-Path $stage "$name.old"),(Join-Path $base $name),(Join-Path $stage "$name.failed"))
        } catch {
            # Retain the .old backup for manual recovery.
        }
    }
    try { [IO.File]::WriteAllText((Join-Path $stage 'warning'),'failed') } catch {}
    if ($restart) {
        Start-Process -FilePath $gui -ArgumentList $argsList
    }
}
