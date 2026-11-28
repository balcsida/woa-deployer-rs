<#
.SYNOPSIS
A stand-in for the catalog of Windows builds, for testing the window without
the network.

.DESCRIPTION
Answers the questions the window puts to the catalog (see uup\src\catalog.rs)
from the files in tests\catalog, on a port of this computer only. window.ps1
starts it, points the window at it with WOA_DEPLOYER_CATALOG, and stops it.

It answers like the real one where the tests need it to:

  - which builds, languages and editions there are: from the files;
  - the editions in Hungarian: the first time with "you are asking too
    often", as the real catalog does to a caller in a hurry;
  - the files of a build: with "Microsoft no longer offers this build", so
    that nothing is ever downloaded; or, when the folder holds a files.json
    (window.ps1 -RealFiles writes one), with that;
  - the list of ready-made disc images (/isos.md, which the window is
    pointed at with WOA_DEPLOYER_ISO_LIST): from isos.md.

Every question is noted in the log, one line each.
#>
param(
    [Parameter(Mandatory)][string]$Folder,
    [Parameter(Mandatory)][string]$PortFile,
    [Parameter(Mandatory)][string]$Log
)

$ErrorActionPreference = 'Stop'
$listener = New-Object System.Net.Sockets.TcpListener ([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
Set-Content -Path $PortFile -Value $listener.LocalEndpoint.Port
$refused = $false

while ($true) {
    $client = $listener.AcceptTcpClient()
    try {
        $stream = $client.GetStream()
        $reader = New-Object System.IO.StreamReader($stream, [System.Text.Encoding]::ASCII)
        $request = $reader.ReadLine()
        while (-not [string]::IsNullOrEmpty($reader.ReadLine())) { }
        if (-not $request) { continue }
        Add-Content -Path $Log -Value $request

        $question = ($request -split ' ')[1]
        $status = '200 OK'
        if ($question -like '/isos.md*') {
            $body = Get-Content -Raw (Join-Path $Folder 'isos.md')
        } elseif ($question -like '/listid.php*') {
            $body = Get-Content -Raw (Join-Path $Folder 'builds.json')
        } elseif ($question -like '/listlangs.php*') {
            $body = Get-Content -Raw (Join-Path $Folder 'languages.json')
        } elseif ($question -like '/listeditions.php*lang=hu-hu*' -and -not $refused) {
            $refused = $true
            $status = '429 Too Many Requests'
            $body = '{"response":{"error":"USER_RATE_LIMITED"},"jsonApiVersion":"0.2.3"}'
        } elseif ($question -like '/listeditions.php*') {
            $body = Get-Content -Raw (Join-Path $Folder 'editions.json')
        } elseif ($question -like '/get.php*' -and (Test-Path (Join-Path $Folder 'files.json'))) {
            $body = Get-Content -Raw (Join-Path $Folder 'files.json')
        } elseif ($question -like '/get.php*') {
            $status = '400 Bad Request'
            $body = '{"response":{"error":"EMPTY_FILELIST"},"jsonApiVersion":"0.2.3"}'
        } else {
            $status = '404 Not Found'
            $body = '{}'
        }
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($body)
        $head = "HTTP/1.1 $status`r`nContent-Type: application/json`r`nContent-Length: $($bytes.Length)`r`nConnection: close`r`n`r`n"
        $head = [System.Text.Encoding]::ASCII.GetBytes($head)
        $stream.Write($head, 0, $head.Length)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()
    } catch {
        # A caller that hangs up early is no reason to stop answering the next one.
    } finally {
        $client.Close()
    }
}
