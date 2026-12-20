$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$app = Get-Process -Id $guiPid
$gui = $app.Path
if (!$gui -or [IO.Path]::GetExtension($gui) -ne '.exe') {exit 1}
$stage = Join-Path ([IO.Path]::GetDirectoryName($gui)) '.szut-update'
$package = Join-Path $stage 'gui.download'
$marker = Join-Path $stage 'ready'
$sig = Join-Path $stage 'release.sig'
if ([IO.Directory]::Exists($stage)) {
    if ([IO.File]::GetAttributes($stage) -band [IO.FileAttributes]::ReparsePoint) {exit 12}
    foreach ($legacy in 'client.zip','release.txt') {
        try { [IO.File]::Delete((Join-Path $stage $legacy)) } catch {}
    }
}
function Confirm-Package([string]$tag, [IO.Stream]$stream) {
    if ($tag -cnotmatch '^v([0-9]+\.[0-9]+\.[0-9]+)\z') {throw 'Invalid release'}
    if ([version]$Matches[1] -le [version]$env:SZUT_VERSION) {throw 'Old release'}
    if ($stream.ReadByte() -ne 0x4D -or $stream.ReadByte() -ne 0x5A) {throw 'Not an executable'}
    $stream.Position = 0
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $digest = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','').ToLowerInvariant() }
    finally { $sha.Dispose() }
    $record = [Text.Encoding]::UTF8.GetBytes("$tag $digest`n")
    $rsa = New-Object Security.Cryptography.RSACryptoServiceProvider
    try {
        $rsa.PersistKeyInCsp = $false
        $rsa.FromXmlString($env:SZUT_KEY)
        if (!$rsa.VerifyData($record, 'SHA256', [IO.File]::ReadAllBytes($sig))) {throw 'Invalid signature'}
    } finally { $rsa.Dispose() }
}
if ($env:SZUT_ACTION -eq 'fetch') {
    # Fetch from the selected host only. Validate the tag before building asset URLs.
    # Do not follow the redirect or execute a URL taken from its Location header.
    $failure = 10
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $base = switch -CaseSensitive ($env:SZUT_SOURCE) {
            'gitee'  { 'https://gitee.com/fsfgrafb/szut-link/releases' }
            'github' { 'https://github.com/fsfgrafb/szut-link/releases' }
            default  { exit 11 }
        }
        $request = [Net.HttpWebRequest]::Create("$base/latest")
        $request.Method = 'HEAD'
        $request.UserAgent = 'SZUT-Link/' + $env:SZUT_VERSION
        $request.Timeout = 10000
        $request.AllowAutoRedirect = $false
        $response = $request.GetResponse()
        try {
            $failure = 11
            if ([int]$response.StatusCode -notin 301,302,303,307,308) {exit 11}
            $url = [Uri]::new($request.RequestUri, $response.Headers['Location'])
            if ($url.AbsoluteUri -cnotmatch ('^' + [regex]::Escape($base) + '/tag/(v([0-9]+\.[0-9]+\.[0-9]+))\z')) {exit 11}
            $tag = $Matches[1]
            $version = [version]$Matches[2]
        } finally { $response.Close() }
        if ($version -le [version]$env:SZUT_VERSION) {exit 0}

        $failure = 12
        [IO.Directory]::CreateDirectory($stage) | Out-Null
        foreach ($file in $marker,$sig,$package) { [IO.File]::Delete($file) }
        $failure = 13
        $download = "$base/download/$tag"
        Invoke-WebRequest ($download + '/release.sig') -UseBasicParsing -OutFile $sig -TimeoutSec 15
        Invoke-WebRequest ($download + '/szut-link-gui.exe') -UseBasicParsing -OutFile $package -TimeoutSec 120
        $failure = 14
        $stream = [IO.File]::OpenRead($package)
        try { Confirm-Package $tag $stream } finally { $stream.Dispose() }
        $failure = 12
        [IO.File]::WriteAllText($marker, $tag)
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
$backup = Join-Path $stage 'gui.old'
$replaced = $false
$restart = $false
$argsList = @('--updated')
if ($env:SZUT_AUTO -eq '1') {$argsList += '--autostart'}
try {
    $tag = [IO.File]::ReadAllText($marker)
    [IO.File]::Delete($marker)
    if ([IO.File]::GetAttributes($package) -band [IO.FileAttributes]::ReparsePoint) {throw 'Invalid file'}
    $stream = [IO.File]::OpenRead($package)
    try {
        Confirm-Package $tag $stream
        [Console]::Out.WriteLine('PREPARED')
        [Console]::Out.Flush()
        if (!$app.WaitForExit(8000)) {throw 'Busy'}
    } finally { $stream.Dispose() }
    $restart = $true
    [IO.File]::Replace($package, $gui, $backup)
    $replaced = $true
    $env:SZUT_CONFIRM = [guid]::NewGuid().ToString('N')
    $receipt = Join-Path $stage ("started-" + $env:SZUT_CONFIRM)
    try {
        # Replace requires closing the download handle. Verify the installed
        # bytes and deny writes until the new process owns the image.
        $stream = [IO.File]::OpenRead($gui)
        try {
            Confirm-Package $tag $stream
            $next = Start-Process -FilePath $gui -ArgumentList $argsList -PassThru
        } finally { $stream.Dispose() }
        $deadline = [Diagnostics.Stopwatch]::StartNew()
        while (!$next.HasExited -and $deadline.Elapsed.TotalSeconds -lt 25) {
            if ([IO.File]::Exists($receipt)) {
                try {
                    if ([IO.File]::ReadAllText($receipt) -ceq $tag.Substring(1)) {
                        foreach ($file in $backup,$sig,(Join-Path $stage 'gui.failed'),(Join-Path $stage 'warning')) {
                            try { [IO.File]::Delete($file) } catch {}
                        }
                        return
                    }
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
    try { [IO.File]::WriteAllText((Join-Path $stage 'warning'),'failed') } catch {}
    if ($replaced) {
        # If restoring fails, keep the backup and never launch the failed image.
        [IO.File]::Replace($backup, $gui, (Join-Path $stage 'gui.failed'))
    }
    if ($restart) {
        Start-Process -FilePath $gui -ArgumentList $argsList
    }
}
