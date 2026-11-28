<#
.SYNOPSIS
Tests the window by operating it.

.DESCRIPTION
Starts woa-deployer-gui.exe several times and works its controls the way a
user would: choosing from lists, typing a path, moving a slider, pressing
buttons, answering its dialogs. It checks what the window then shows and
what ended up on disk.

It needs no administrator rights, no network and no device: disks are the
made-up ones the window offers for dry runs, the image file is a header and
an image list with no image data, the one script that runs for real only
copies a file, and the catalog of Windows builds is a stand-in on this
computer (catalog-server.ps1) that never lets anything be downloaded.

Windows open and close on screen while it runs; leave them alone.

Build first:

    cargo build

.PARAMETER Online
Also download the published device list and dry-run one of its scripts.

.PARAMETER RealImage
Also fetch a real Windows image through the window: asks the real catalog,
downloads about 3 GB from Microsoft, stops half way, continues, and makes
the image. Needs about 12 GB of room in the work folder and some minutes.

.PARAMETER RealFiles
A folder with the files of Windows 10 22H2 (19045.7850) for ARM64, English
(United Kingdom), Pro, as downloaded earlier: the UUPs folder of a UUP dump
download, or the files folder of a fetch. Also makes a real image of them
through the window, after stopping it half way and after closing the window
half way. Nothing is downloaded and the real catalog is not asked; the
folder is only read (its files are copied).
Needs about 14 GB of room in the work folder and some minutes.

.PARAMETER Shots
Folder to save pictures of the window in.
#>
param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$Exe,
    [string]$Work = (Join-Path $env:TEMP 'woa-deployer-window-test'),
    [string]$Shots,
    [switch]$Online,
    [switch]$RealImage,
    [string]$RealFiles
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'window-driver.ps1')
if (-not $Exe) { $Exe = Join-Path $Repo 'target\debug\woa-deployer-gui.exe' }
if (-not (Test-Path $Exe)) { throw "Not built yet: $Exe. Run 'cargo build' first." }

# Control identifiers, as in src\gui\window.rs. A requirement's controls are
# numbered from 1000 + 10 * its position among the requirements.
$Devices = 101; $Update = 102; $DryRun = 105; $Deploy = 106; $Offline = 107; $Log = 108; $Status = 110
$GoAhead = 100; $Cancel = 2; $Ok = 1
# The window for choosing an image to fetch, as in src\gui\fetch.rs.
$Search = 301; $Find = 302; $ListHeading = 303; $Builds = 304; $Languages = 306; $Editions = 308; $Folder = 310; $Fast = 312; $Note = 313; $FetchIt = 314
$Source = 316

$script:failures = @()
function Check([string]$Name, [bool]$Passed, [string]$Detail = '') {
    Write-Host ("  {0,-66} {1}" -f $Name, $(if ($Passed) { 'ok' } else { 'FAILED' }))
    if (-not $Passed) {
        $script:failures += $Name
        if ($Detail) { Write-Host "      $($Detail -replace "`r?`n", "`n      ")" }
    }
}

function Shot([IntPtr]$Window, [string]$Name) {
    if ($Shots) {
        New-Item -ItemType Directory -Force -Path $Shots | Out-Null
        Save-Window $Window (Join-Path $Shots "$Name.png")
    }
}

function Start-Window([string[]]$Arguments) {
    # The program keeps its own things under the user's profile: the catalog's
    # answers, and fetched images unless told otherwise. Here it gets a
    # profile of its own, so that the test neither sees nor changes the real one.
    $real = $env:LOCALAPPDATA
    $env:LOCALAPPDATA = $ownData
    try {
        $process = Start-Process -FilePath $Exe -ArgumentList ($Arguments -join ' ') -PassThru
    } finally {
        $env:LOCALAPPDATA = $real
    }
    $main = (Wait-Window $process.Id 'WoaDeployerMain').Handle
    # The disks are read in the background; a made-up one is always offered.
    Start-Sleep -Milliseconds 700
    return [pscustomobject]@{ Process = $process; Main = $main }
}

# Run one scenario; whatever happens, its window is closed afterwards.
function Scenario([string]$Name, [string[]]$Arguments, [scriptblock]$Body) {
    Write-Host "`n$Name"
    $window = $null
    try {
        $window = Start-Window $Arguments
        & $Body $window.Main $window.Process
    } catch {
        Check "ran to the end" $false "$($_.Exception.Message)`n$($_.ScriptStackTrace)"
    } finally {
        if ($window) {
            # A dialog left open by a failure would refuse the polite request.
            Get-Windows $window.Process.Id | Where-Object { $_.Class -eq '#32770' } | ForEach-Object { Invoke-DialogButton $_.Handle $Cancel }
            Stop-Program $window.Process
        }
    }
}

function Quote([string]$Text) { return "`"$Text`"" }

# A small disc image (.iso, in the ISO 9660 format) whose one file is
# SOURCES\INSTALL.WIM with the given content.
function New-DiscImage([string]$Path, [byte[]]$Content) {
    $sector = 2048
    $out = New-Object System.IO.MemoryStream
    function Both16([int]$n) { return [byte[]](($n -band 0xFF), (($n -shr 8) -band 0xFF), (($n -shr 8) -band 0xFF), ($n -band 0xFF)) }
    function Both32([int]$n) {
        $little = [BitConverter]::GetBytes([uint32]$n)
        return [byte[]]($little + $little[3..0])
    }
    function Big32([int]$n) { $little = [BitConverter]::GetBytes([uint32]$n); return [byte[]]$little[3..0] }
    function Record([byte[]]$name, [int]$at, [int]$length, [bool]$folder) {
        $flags = 0; if ($folder) { $flags = 2 }
        $body = [byte[]](0) + (Both32 $at) + (Both32 $length) + [byte[]](126, 11, 28, 12, 0, 0, 0, $flags, 0, 0) + (Both16 1) + [byte[]]($name.Length) + $name
        if ($body.Length % 2 -eq 0) { $body += [byte]0 }
        return [byte[]](@([byte]($body.Length + 1)) + $body)
    }
    function PathEntry([byte[]]$name, [int]$at, [bool]$big) {
        if ($big) { $where = (Big32 $at) + [byte[]](0, 1) } else { $where = [BitConverter]::GetBytes([uint32]$at) + [byte[]](1, 0) }
        $entry = [byte[]]($name.Length, 0) + $where + $name
        if ($name.Length % 2 -eq 1) { $entry += [byte]0 }
        return [byte[]]$entry
    }
    function Text([string]$value, [int]$width) { return [System.Text.Encoding]::ASCII.GetBytes($value.PadRight($width)) }
    function Put([byte[]]$data) {
        if ($data.Length -gt $sector) { throw 'more than a sector' }
        $out.Write($data, 0, $data.Length)
        $out.Write((New-Object byte[] ($sector - $data.Length)), 0, $sector - $data.Length)
    }
    $rootAt = 20; $sourcesAt = 21; $fileAt = 22
    $fileSectors = [int][Math]::Ceiling($Content.Length / $sector)
    $self = [byte[]](0); $parent = [byte[]](1)
    $sources = [System.Text.Encoding]::ASCII.GetBytes('SOURCES')
    $root = (Record $self $rootAt $sector $true) + (Record $parent $rootAt $sector $true) + (Record $sources $sourcesAt $sector $true)
    $inside = (Record $self $sourcesAt $sector $true) + (Record $parent $rootAt $sector $true) +
        (Record ([System.Text.Encoding]::ASCII.GetBytes('INSTALL.WIM;1')) $fileAt $Content.Length $false)
    $little = (PathEntry $self $rootAt $false) + (PathEntry $sources $sourcesAt $false)
    $big = (PathEntry $self $rootAt $true) + (PathEntry $sources $sourcesAt $true)
    $stamp = [System.Text.Encoding]::ASCII.GetBytes('2026112812000000') + [byte[]](0)
    $never = [System.Text.Encoding]::ASCII.GetBytes('0000000000000000') + [byte[]](0)
    $descriptor = [byte[]](1) + [System.Text.Encoding]::ASCII.GetBytes('CD001') + [byte[]](1, 0) + (Text '' 32) + (Text 'TEST_IMAGE' 32) +
        (New-Object byte[] 8) + (Both32 ($fileAt + $fileSectors)) + (New-Object byte[] 32) + (Both16 1) + (Both16 1) + (Both16 $sector) +
        (Both32 $little.Length) + [BitConverter]::GetBytes([uint32]18) + (New-Object byte[] 4) + (Big32 19) + (New-Object byte[] 4) +
        (Record $self $rootAt $sector $true) + (Text '' (128 * 4 + 37 * 3)) + $stamp + $stamp + $never + $never + [byte[]](1, 0)
    $out.Write((New-Object byte[] (16 * $sector)), 0, 16 * $sector)
    Put ([byte[]]$descriptor)
    Put ([byte[]](@([byte]255) + [System.Text.Encoding]::ASCII.GetBytes('CD001') + [byte[]](1)))
    Put ([byte[]]$little); Put ([byte[]]$big); Put ([byte[]]$root); Put ([byte[]]$inside)
    $out.Write($Content, 0, $Content.Length)
    $rest = $fileSectors * $sector - $Content.Length
    $out.Write((New-Object byte[] $rest), 0, $rest)
    [System.IO.File]::WriteAllBytes($Path, $out.ToArray())
}

# Start the stand-in catalog and return where it listens and what it notes.
function Start-Catalog([string]$Answers = (Join-Path $PSScriptRoot 'catalog'), [string]$Name = 'catalog') {
    $portFile = Join-Path $Work "$Name-port.txt"
    $log = Join-Path $Work "$Name-log.txt"
    $server = Join-Path $PSScriptRoot 'catalog-server.ps1'
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$server`" -Folder `"$Answers`" -PortFile `"$portFile`" -Log `"$log`""
    $process = Start-Process -FilePath 'powershell.exe' -ArgumentList $arguments -WindowStyle Hidden -PassThru
    if (-not (Wait-Until { Test-Path $portFile } 30)) { throw 'the stand-in catalog did not start' }
    Start-Sleep -Milliseconds 300
    return [pscustomobject]@{ Process = $process; Url = "http://127.0.0.1:$((Get-Content $portFile).Trim())"; Log = $log }
}

# How many questions the stand-in catalog has been asked.
function Get-Asked($Catalog) {
    if (Test-Path $Catalog.Log) { return @(Get-Content $Catalog.Log).Count }
    return 0
}

# Press the button for fetching an image and wait for the window it opens.
function Open-Chooser([IntPtr]$Main, $Process, [int]$Button) {
    Invoke-Button $Main $Button
    return (Wait-Window $Process.Id 'WoaDeployerFetch').Handle
}

# A file with the header and image list of a Windows image and nothing else:
# image 1 is for x64, image 2 for ARM64.
function New-ImageFile([string]$Path) {
    $xml = '<WIM><TOTALBYTES>5000</TOTALBYTES>' +
        '<IMAGE INDEX="1"><TOTALBYTES>9500000000</TOTALBYTES><WINDOWS><ARCH>9</ARCH><VERSION><BUILD>19041</BUILD></VERSION></WINDOWS><NAME>Windows 10 Home</NAME></IMAGE>' +
        '<IMAGE INDEX="2"><TOTALBYTES>9800000000</TOTALBYTES><WINDOWS><ARCH>12</ARCH><VERSION><BUILD>19041</BUILD></VERSION></WINDOWS><NAME>Windows 10 Pro</NAME></IMAGE>' +
        '</WIM>'
    $body = [byte[]](0xFF, 0xFE) + [System.Text.Encoding]::Unicode.GetBytes($xml)
    $header = New-Object byte[] 208
    [System.Text.Encoding]::ASCII.GetBytes('MSWIM').CopyTo($header, 0)
    [BitConverter]::GetBytes([uint32]208).CopyTo($header, 8)
    $entry = [BitConverter]::GetBytes([uint64]$body.Length)
    $entry[7] = 2
    $entry.CopyTo($header, 72)
    [BitConverter]::GetBytes([uint64]208).CopyTo($header, 80)
    [BitConverter]::GetBytes([uint64]$body.Length).CopyTo($header, 88)
    [System.IO.File]::WriteAllBytes($Path, [byte[]]($header + $body))
}

# --- what the scenarios work with -------------------------------------------------
Remove-Item $Work -Recurse -Force -ErrorAction SilentlyContinue
$ownData = Join-Path $Work 'own data'
New-Item -ItemType Directory -Force -Path (Join-Path $Work 'harmless'), (Join-Path $Work 'broken'), (Join-Path $Work 'no feed'), $ownData | Out-Null
$image = Join-Path $Work 'two editions.wim'
New-ImageFile $image
$phone = Join-Path $Repo 'examples\scripts\phone\Main.txt'
$harmless = Join-Path $Work 'harmless\Main.txt'
Set-Content -Path $harmless -Encoding utf8 -Value @'
// Requires Double:1:2:5 "Copies" As "A number that ends up in the name of the copy"

Main
{
	'Copying'
	Copy("from.txt", "copy {Copies}.txt");
	DisplayMarkdown("notes.md");
}
'@
Set-Content -Path (Join-Path $Work 'harmless\from.txt') -Value 'payload'
Set-Content -Path (Join-Path $Work 'harmless\notes.md') -Value "# Notes`n`nThe copy was made."
$broken = Join-Path $Work 'broken\Main.txt'
Set-Content -Path $broken -Encoding utf8 -Value "Main`n{`n`tNoSuchFunction();`n}"
$noFeed = Join-Path $Work 'no feed'

# --- 1 ----------------------------------------------------------------------------
Scenario 'A dry run of the example phone script on a made-up phone' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
    param($main, $process)
    # This script asks for an image (1000), a disk (1010) and a size (1020).
    $imagePath = 1001; $images = 1004; $disks = 1011; $size = 1021; $sizeText = 1022
    Check 'the script is selected' ((Get-Selected $main $Devices) -like 'phone\Main.txt*') (Get-Selected $main $Devices)
    Check 'the log explains what to do' ((Get-ControlText $main $Log) -like 'Fill in what the script needs*')
    Check 'the disk that runs Windows is not offered' (@(Get-ListItems $main $disks | Where-Object { $_ -like 'Disk 0:*' }).Count -eq 0)
    Check 'nothing is chosen until the user chooses' ((Get-Selected $main $disks) -eq '')

    Invoke-Button $main $DryRun
    $asked = Wait-Window $process.Id '#32770'
    Check 'a dry run without an image asks for one' ((Get-DialogText $asked.Handle) -like '*Choose the Windows image first*') (Get-DialogText $asked.Handle)
    Invoke-DialogButton $asked.Handle $Ok
    Start-Sleep -Milliseconds 300

    Set-Text $main $imagePath 'C:\Downloads\windows.iso'
    Invoke-Button $main $DryRun
    $asked = Wait-Window $process.Id '#32770'
    Check 'a disc image typed in as the image is turned away' ((Get-DialogText $asked.Handle) -like '*That is a disc image, not a Windows image*') (Get-DialogText $asked.Handle)
    Invoke-DialogButton $asked.Handle $Ok
    Start-Sleep -Milliseconds 300

    Set-Text $main $imagePath (Quote $image)
    Send-FocusLost $main $imagePath
    $listed = (Get-ListItems $main $images) -join '|'
    Check 'the images in the file are listed' ($listed -eq '1: Windows 10 Home (x64, build 19041, 9.5 GB)|2: Windows 10 Pro (ARM64, build 19041, 9.8 GB)') $listed
    Select-ListItem $main $disks 'Simulated phone' | Out-Null
    Set-Slider $main $size 4
    Check 'the slider shows its value and range' ((Get-ControlText $main $sizeText) -eq '18   (14 to 25)') (Get-ControlText $main $sizeText)
    Set-CheckBox $main $Offline $true
    Shot $main 'window-filled-in'

    Invoke-Button $main $DryRun
    $text = Wait-Text $main $Log 'Dry run finished|error:'
    Check 'the dry run finishes' ($text -match 'Dry run finished: 18 steps, 0 warnings\. Nothing was changed\.') $text
    Check 'it used the size from the slider' ($text -match "shrink partition 4 'Data' of disk \d+ from 27\.97 GB to 9\.97 GB") $text
    Check 'it used the first image' ($text -match '/Index:1 ') $text
    Check 'it says the image is not for ARM64' ($text -match 'Note:   image 1 of .* is for x64\.') $text
    Check 'the status line shows the result' ((Get-ControlText $main $Status) -like 'Dry run finished: 18 steps*')
    Shot $main 'window-dry-run'

    Select-ListItem $main $images 'Windows 10 Pro' | Out-Null
    Invoke-Button $main $DryRun
    Start-Sleep -Milliseconds 300
    $text = Wait-Text $main $Log 'Dry run finished|error:'
    Check 'choosing another image changes the run' ($text -match '/Index:2 ' -and $text -notmatch 'Note:   image') $text

    # Devices come and go; the choice of disk survives the list being read again.
    [Native]::PostMessageW($main, 0x0219, [IntPtr]7, [IntPtr]::Zero) | Out-Null
    Start-Sleep -Milliseconds 1800
    Check 'the disk stays chosen when devices change' ((Get-Selected $main $disks) -like 'Simulated phone*') (Get-Selected $main $disks)

    Invoke-Button $main $Deploy
    $refused = Wait-Window $process.Id '#32770'
    Check 'a made-up disk cannot be deployed to' ((Get-DialogText $refused.Handle) -like '*only there for dry runs*') (Get-DialogText $refused.Handle)
    Invoke-DialogButton $refused.Handle $Ok
}

# --- 2 ----------------------------------------------------------------------------
Scenario 'A script that only copies a file, run for real' @('--script', (Quote $harmless), '--feed', (Quote $noFeed)) {
    param($main, $process)
    $copies = 1001; $copy = Join-Path $Work 'harmless\copy 4.txt'
    # The slider goes from 1 to 5 in quarters; twelve steps up from 1 is 4.
    Set-Slider $main $copies 12
    Invoke-Button $main $Deploy
    $question = Wait-Window $process.Id '#32770'
    $asked = Get-DialogText $question.Handle
    Check 'it asks before doing anything' ($asked -like '*Run this script for real?*') $asked
    Shot $question.Handle 'window-confirmation'
    Invoke-DialogButton $question.Handle $Cancel
    $text = Wait-Text $main $Log 'Cancelled|Finished|error:'
    Check 'Cancel means nothing is done' ($text -match 'Cancelled\. Nothing was done\.' -and -not (Test-Path $copy)) $text

    Invoke-Button $main $Deploy
    $question = Wait-Window $process.Id '#32770'
    Invoke-DialogButton $question.Handle $GoAhead
    $text = Wait-Text $main $Log 'Finished|error:'
    Check 'the script runs' ($text -match 'Finished: 1 step, 0 warnings\.') $text
    Check 'the file was copied, named after the slider' ((Test-Path $copy) -and ((Get-Content $copy) -eq 'payload'))
    $done = Wait-Window $process.Id '#32770'
    Check 'the result is announced' ((Get-DialogText $done.Handle) -like '*Finished: 1 step*') (Get-DialogText $done.Handle)
    Invoke-DialogButton $done.Handle $Ok
    $document = Wait-Window $process.Id 'WoaDeployerDocument'
    $shown = (Get-Children $document.Handle | Select-Object -First 1).Handle
    Check 'the document the script shows is opened' ($document.Title -eq 'notes.md' -and (Get-HandleText $shown) -like '*The copy was made.*')
    Shot $document.Handle 'window-document'
    [Native]::PostMessageW($document.Handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
    Check 'the buttons work again afterwards' (Wait-Until { Test-ControlEnabled $main $DryRun })
}

# --- 3 ----------------------------------------------------------------------------
Scenario 'Started the way the program restarts itself to deploy' @('--script', (Quote $harmless), '--feed', (Quote $noFeed), '--set', 'Copies=5', '--deploy') {
    param($main, $process)
    $question = Wait-Window $process.Id '#32770'
    Check 'it goes straight to the confirmation' ((Get-DialogText $question.Handle) -like '*Run this script for real?*')
    Check 'with the values it was given' ((Get-ControlText $main 1002) -eq '5   (1 to 5)') (Get-ControlText $main 1002)
    Invoke-DialogButton $question.Handle $Cancel
    $text = Wait-Text $main $Log 'Cancelled|Finished|error:'
    Check 'and still takes no for an answer' ($text -match 'Cancelled\. Nothing was done\.' -and -not (Test-Path (Join-Path $Work 'harmless\copy 5.txt'))) $text
}

# --- 4 ----------------------------------------------------------------------------
Scenario 'A script with a mistake in it' @('--script', (Quote $broken), '--feed', (Quote $noFeed)) {
    param($main, $process)
    $text = Get-ControlText $main $Log
    Check 'the mistake is pointed out' ($text -match 'Main\.txt:3:\d+: error: .*NoSuchFunction' -and $text -match 'cannot be run') $text
    Check 'it cannot be run' (-not (Test-ControlEnabled $main $DryRun) -and -not (Test-ControlEnabled $main $Deploy))
    Shot $main 'window-broken-script'
}

# --- 5 ----------------------------------------------------------------------------
Scenario 'No device list yet' @('--feed', (Quote $noFeed)) {
    param($main, $process)
    Check 'the log says how to get one' ((Get-ControlText $main $Log) -like 'The device list has not been downloaded yet*')
    Check 'there is nothing to run' (-not (Test-ControlEnabled $main $DryRun) -and -not (Test-ControlEnabled $main $Deploy))
    Shot $main 'window-empty'
}

# --- 6 ----------------------------------------------------------------------------
$catalog = Start-Catalog
$env:WOA_DEPLOYER_CATALOG = $catalog.Url
# The list of ready-made disc images comes from the stand-in too, and where
# the window would open a page in the browser it only says so.
$env:WOA_DEPLOYER_ISO_LIST = "$($catalog.Url)/isos.md"
$env:WOA_DEPLOYER_NO_BROWSER = '1'
try {
    Scenario 'Choosing a Windows image to fetch, from a stand-in catalog' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        # This script asks for an image first (1000): its path, Browse, Fetch and the list of images.
        $imagePath = 1001; $images = 1004; $fetch = 1005
        $kept = Join-Path $Work 'Images'
        $build = '14a71780-0e53-4d34-a7a0-7a5b9eba8d63'
        Check 'the image can be fetched as well as browsed for' ((Get-ControlText $main $fetch) -like 'Fe&tch image*')

        $chooser = Open-Chooser $main $process $fetch
        Check 'the main window waits meanwhile' (-not [Native]::IsWindowEnabled($main))
        Check 'the builds arrive' (Wait-Until { (Get-ListLines $chooser $Builds).Count -gt 0 }) (Get-ControlText $chooser $Note)
        $lines = Get-ListLines $chooser $Builds
        $expected = @(
            "Windows 10, version 22H2 (19045.7850)  $([char]0x2013)  2026-11-13",
            "Windows 10, version 22H2 (19045.7846)  $([char]0x2013)  2026-11-10",
            "Windows 10, version 22H2 (19045.7811)  $([char]0x2013)  2026-10-26")
        Check 'whole builds for ARM64 are listed, newest first' (($lines -join '|') -eq ($expected -join '|')) ($lines -join "`n")
        Check 'the newest is selected' ((Get-SelectedLine $chooser $Builds) -eq $expected[0])
        Check 'its languages and editions follow' (Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 }) (Get-ControlText $chooser $Note)
        $offered = Get-ListItems $chooser $Languages
        Check 'the languages are listed by name' ($offered.Count -eq 6 -and $offered[0] -eq 'English (United Kingdom)  (en-gb)') ($offered -join ' | ')
        Check 'Windows Pro is proposed' ((Get-Selected $chooser $Editions) -eq 'Windows Pro  (professional)') (Get-Selected $chooser $Editions)
        Check 'a folder to keep images in is proposed' ((Get-ControlText $chooser $Folder) -like '*\woa-deployer\Images') (Get-ControlText $chooser $Folder)
        Check 'the note says what fetching involves' ((Get-ControlText $chooser $Note) -like "The files come from Microsoft's servers*")
        Check 'three questions were enough' ((Get-Asked $catalog) -eq 3) (Get-Content $catalog.Log | Out-String)
        Check 'and only builds for ARM64 were asked for' ((Get-Content $catalog.Log)[0] -like 'GET /listid.php?search=Windows%2010%2C%20version%2022H2%20arm64&*')
        Shot $chooser 'window-fetch'

        # The stand-in refuses the first question about Hungarian, as the real catalog does when asked too often.
        Select-ListItem $chooser $Languages 'Hungarian' | Out-Null
        $waiting = Wait-Text $chooser $Note 'Asking again in \d+ s|did not work' 15
        Check 'a catalog that asks for patience is given it' ($waiting -match 'limits how often it may be asked.*Asking again in \d+ s') $waiting
        Check 'nothing can be fetched while the editions are unknown' (-not (Test-ControlEnabled $chooser $FetchIt))
        Check 'and it is asked again by itself' (Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } 40) (Get-ControlText $chooser $Note)

        Select-ListItem $chooser $Languages 'English (United Kingdom)' | Out-Null
        Check 'another language has its own editions' (Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 })
        Select-ListLine $chooser $Builds '19045.7811' | Out-Null
        Check 'another build has its own languages, in the language just chosen' (Wait-Until { (Get-Selected $chooser $Languages) -like 'English (United Kingdom)*' -and (Get-ListItems $chooser $Editions).Count -gt 0 })
        Select-ListLine $chooser $Builds '19045.7850' | Out-Null
        Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } | Out-Null
        Set-Text $chooser $Folder $kept
        Set-CheckBox $chooser $Fast $true
        $asked = Get-Asked $catalog
        Invoke-Button $chooser $Cancel
        Check 'Cancel closes it and changes nothing' ((Wait-Until { -not [Native]::IsWindow($chooser) }) -and [Native]::IsWindowEnabled($main) -and (Get-ControlText $main $imagePath) -eq '')

        $chooser = Open-Chooser $main $process $fetch
        Start-Sleep -Milliseconds 400
        Check 'opened again, it shows what was chosen' ((Get-SelectedLine $chooser $Builds) -eq $expected[0] -and (Get-Selected $chooser $Languages) -like 'English (United Kingdom)*' -and (Get-ControlText $chooser $Folder) -eq $kept)
        Check 'without asking the catalog again' ((Get-Asked $catalog) -eq $asked) (Get-Content $catalog.Log | Out-String)

        Set-Text $chooser $Folder 'Images'
        Invoke-Button $chooser $FetchIt
        $refused = Wait-Window $process.Id '#32770'
        Check 'a folder without a drive is not accepted' ((Get-DialogText $refused.Handle) -like '*with its drive*') (Get-DialogText $refused.Handle)
        Invoke-DialogButton $refused.Handle $Ok
        Set-Text $chooser $Folder $kept

        # The stand-in has no files for any build.
        Invoke-Button $chooser $FetchIt
        $text = Wait-Text $main $Log 'error:|The image is ready|Stopped' 30
        Check 'what is being fetched is named' ($text -like 'Fetching Windows 10, version 22H2 (19045.7850), English (United Kingdom), Windows Pro*') $text
        Check 'a build that is no longer offered is explained' ($text -match "error: Microsoft's servers no longer offer this build") $text
        Check 'nothing is left behind for it' (-not (Test-Path (Join-Path $kept "${build}_en-gb_professional")))
        Check 'the buttons work again afterwards' (Wait-Until { (Test-ControlEnabled $main $DryRun) -and (Get-ControlText $main $fetch) -like 'Fe&tch image*' })

        # An image that was fetched earlier is found where fetching keeps it.
        $made = Join-Path $kept "${build}_en-gb_professional"
        New-Item -ItemType Directory -Force -Path $made | Out-Null
        New-ImageFile (Join-Path $made 'install.wim')
        Set-Content -Path (Join-Path $made 'winre.wim') -Value 'stand-in'
        $asked = Get-Asked $catalog
        $chooser = Open-Chooser $main $process $fetch
        Start-Sleep -Milliseconds 400
        Invoke-Button $chooser $FetchIt
        $text = Wait-Text $main $Log 'error:|The image is ready|Stopped' 30
        Check 'an image fetched earlier is used as it is' ($text -match 'was fetched before' -and (Get-Asked $catalog) -eq $asked) $text
        Check 'it is put where it was asked for' ((Get-ControlText $main $imagePath) -eq (Join-Path $made 'install.wim')) (Get-ControlText $main $imagePath)
        Check 'and its images are listed' ((Get-ListItems $main $images).Count -eq 2 -and (Get-Selected $main $images) -like '1: Windows 10 Home*') ((Get-ListItems $main $images) -join ' | ')
        Check 'the status line says so' ((Get-ControlText $main $Status) -eq 'The image is ready: install.wim') (Get-ControlText $main $Status)
        Shot $main 'window-fetched'
    }

    Scenario 'A ready-made disc image that only a browser can download' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        $imagePath = 1001; $images = 1004; $fetch = 1005
        $kept = Join-Path $Work 'Disc images'
        $english = 'SW_DVD9_Win_Pro_10_22H2.31_Arm64_English_Stand_In.iso'
        $made = Join-Path $kept 'sw_dvd9_win_pro_10_22h2.31_arm64_english_stand_in'
        $asked = Get-Asked $catalog
        $chooser = Open-Chooser $main $process $fetch
        Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } | Out-Null
        Check 'there are two places to get an image from' ((Get-ListItems $chooser $Source).Count -eq 2 -and (Get-Selected $chooser $Source) -like "Microsoft's update servers*") ((Get-ListItems $chooser $Source) -join ' | ')

        Select-ListItem $chooser $Source 'ready-made disc image' | Out-Null
        Check 'the list of disc images is read' (Wait-Until { (Get-ListLines $chooser $Builds).Count -gt 0 }) (Get-ControlText $chooser $Note)
        $dash = [char]0x2013
        $expected = @(
            "Windows 11 Consumer 25H2 (26200.6584)  $dash  from Microsoft's server",
            "Windows 11 Consumer 26H1 (28000.3501)  $dash  from zerofs.link, with a browser",
            "Windows 10 Business 22H2 (19045.5854)  $dash  from buzzheavier.com, with a browser")
        $lines = Get-ListLines $chooser $Builds
        Check 'each release says where its files are' (($lines -join '|') -eq ($expected -join '|')) ($lines -join "`n")
        Check 'with one question' ((Get-Asked $catalog) -eq $asked + 1 -and (Get-Content $catalog.Log)[-1] -like 'GET /isos.md*') (Get-Content $catalog.Log | Select-Object -Last 2 | Out-String)
        Check 'the heading names them' ((Get-ControlText $chooser $ListHeading) -eq '&Disc images of Windows for ARM64:') (Get-ControlText $chooser $ListHeading)
        Check 'there is nothing to search, compress or choose an edition of' (-not (Test-ControlEnabled $chooser $Search) -and -not (Test-ControlEnabled $chooser $Fast) -and -not (Test-ControlEnabled $chooser $Editions) -and (Get-ControlText $chooser $Find) -eq '&Update list')
        Check 'a file on Microsoft''s server is said to be' ((Get-ControlText $chooser $Note) -like "From Microsoft's own server*") (Get-ControlText $chooser $Note)
        Check 'English is proposed' ((Get-Selected $chooser $Languages) -eq 'English') (Get-Selected $chooser $Languages)

        Select-ListLine $chooser $Builds '26H1' | Out-Null
        Check 'a warning of the list is passed on' ((Get-ControlText $chooser $Note) -like '*The list warns: This release is meant for certain devices only.') (Get-ControlText $chooser $Note)
        Select-ListLine $chooser $Builds 'Windows 10 Business' | Out-Null
        $offered = (Get-ListItems $chooser $Languages) -join '|'
        Check 'the languages are those of the release, without files from elsewhere' ($offered -eq 'Eng Intl|English|German') $offered
        Check 'a file that needs a browser is said to' ((Get-ControlText $chooser $Note) -like 'Kept at buzzheavier.com, which only gives files to a browser*Nothing vouches*') (Get-ControlText $chooser $Note)
        Shot $chooser 'window-fetch-discs'
        Set-Text $chooser $Folder $kept
        Invoke-Button $chooser $FetchIt

        $text = Wait-Text $main $Log 'as soon as it has arrived|error:|The image is ready' 30
        Check 'the page to download from is named' ($text -like 'Fetching Windows 10 Business 22H2 (19045.5854), English*' -and $text -match 'buzzheavier\.com only gives files to a browser' -and $text -match 'https://buzzheavier\.com/standin00001') $text
        Check 'and the file is waited for' ((Wait-Text $main $Status 'Waiting for' 10) -eq "Waiting for $english to arrive$([char]0x2026)") (Get-ControlText $main $Status)
        Check 'the wait can be called off' ((Get-ControlText $main $fetch) -eq 'S&top fetching')
        Shot $main 'window-waiting-for-browser'

        # What a browser does: the file grows under another name, then gets its own.
        $content = [System.IO.File]::ReadAllBytes($image)
        New-Item -ItemType Directory -Force -Path $kept | Out-Null
        New-DiscImage (Join-Path $kept 'unconfirmed.crdownload') $content
        Start-Sleep -Milliseconds 500
        Check 'a download that is not finished is not touched' ((Get-ControlText $main $Status) -like 'Waiting for*')
        Rename-Item (Join-Path $kept 'unconfirmed.crdownload') $english
        $text = Wait-Text $main $Log 'The image is ready|error:|Stopped' 60
        Check 'once it has arrived, the Windows image is taken out of it' ($text -match 'The image is ready: install\.wim') $text
        Check 'its checksum is shown, since nothing vouches for it' ($text -match 'SHA-256: [0-9a-f]{64}' -and $text -match 'Nothing vouches for this file') $text
        Check 'the image is put in the field' ((Get-ControlText $main $imagePath) -eq (Join-Path $made 'install.wim')) (Get-ControlText $main $imagePath)
        Check 'with the editions it holds' ((Get-ListItems $main $images).Count -eq 2) ((Get-ListItems $main $images) -join ' | ')
        Check 'the downloaded file is left where it was' (Test-Path (Join-Path $kept $english))

        # Asked for again, it is there already; another one can be given up waiting for.
        $chooser = Open-Chooser $main $process $fetch
        Start-Sleep -Milliseconds 400
        Check 'opened again, it shows the same source and release' ((Get-Selected $chooser $Source) -like 'A ready-made disc image*' -and (Get-SelectedLine $chooser $Builds) -like 'Windows 10 Business 22H2*')
        Invoke-Button $chooser $FetchIt
        $text = Wait-Text $main $Log 'The image is ready|error:|Stopped' 30
        Check 'an image taken out before is used as it is' ($text -match 'was taken out of this disc image before') $text
        $chooser = Open-Chooser $main $process $fetch
        Start-Sleep -Milliseconds 400
        Select-ListItem $chooser $Languages 'German' | Out-Null
        Invoke-Button $chooser $FetchIt
        Wait-Text $main $Status 'Waiting for' 30 | Out-Null
        Invoke-Button $main $fetch
        $text = Wait-Text $main $Log 'The image is ready|error:|Stopped' 30
        Check 'waiting for a download can be given up' ($text -match 'Stopped\.' -and (Wait-Until { Test-ControlEnabled $main $DryRun })) $text
    }

    # The catalog's answers are kept in a file. Make them look as if they
    # had been given this many days ago.
    $keptAnswers = Join-Path $ownData 'woa-deployer\catalog.json'
    function Set-AnswersAge([int]$Days) {
        $then = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $Days * 86400
        $text = [System.IO.File]::ReadAllText($keptAnswers) -replace '"asked":\d+', "`"asked`":$then"
        [System.IO.File]::WriteAllText($keptAnswers, $text)
    }

    Scenario 'Another run of the program does not ask the catalog what it was told already' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        $fetch = 1005
        Check 'the answers were kept in a file' (Test-Path $keptAnswers)
        $asked = Get-Asked $catalog
        $chooser = Open-Chooser $main $process $fetch
        Check 'the builds, languages and editions are there' (Wait-Until { (Get-ListLines $chooser $Builds).Count -eq 3 -and (Get-ListItems $chooser $Languages).Count -eq 6 -and (Get-Selected $chooser $Editions) -eq 'Windows Pro  (professional)' }) (Get-ControlText $chooser $Note)
        Check 'and nobody was asked for them' ((Get-Asked $catalog) -eq $asked) (Get-Content $catalog.Log | Out-String)
        Check 'a list this fresh is shown without comment' ((Get-ControlText $chooser 303) -eq '&Builds of Windows for ARM64, newest first:') (Get-ControlText $chooser 303)
        Invoke-Button $chooser $Find
        Start-Sleep -Milliseconds 600
        Check 'Search within minutes of the last answer does not ask again either' ((Get-ListLines $chooser $Builds).Count -eq 3 -and (Get-Asked $catalog) -eq $asked)
        Invoke-Button $chooser $Cancel
    }

    Set-AnswersAge 3
    Scenario 'Days later, only the list of builds is asked for again' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        $asked = Get-Asked $catalog
        $chooser = Open-Chooser $main $process 1005
        Check 'everything is listed' (Wait-Until { (Get-ListLines $chooser $Builds).Count -eq 3 -and (Get-ListItems $chooser $Editions).Count -gt 0 }) (Get-ControlText $chooser $Note)
        $questions = @(Get-Content $catalog.Log | Select-Object -Skip $asked)
        Check 'by one question, for the builds' ($questions.Count -eq 1 -and $questions[0] -like 'GET /listid.php*') ($questions -join "`n")
        Check 'which makes the list fresh' ((Get-ControlText $chooser 303) -eq '&Builds of Windows for ARM64, newest first:') (Get-ControlText $chooser 303)
        Invoke-Button $chooser $Cancel
    }

    Set-AnswersAge 3
    $catalog.Process.Kill()
    $catalog.Process.WaitForExit(5000) | Out-Null
    Scenario 'With the catalog out of reach, what it said before is still offered' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        $chooser = Open-Chooser $main $process 1005
        Check 'the builds are listed all the same' (Wait-Until { (Get-ListLines $chooser $Builds).Count -eq 3 } 60) (Get-ControlText $chooser $Note)
        $heading = Get-ControlText $chooser 303
        Check 'with how old the list is, and why' ($heading -eq '&Builds of Windows for ARM64, newest first (listed 3 days ago; the catalog cannot be asked now):') $heading
        Check 'languages and editions are known too' (Wait-Until { (Get-ListItems $chooser $Languages).Count -eq 6 -and (Get-Selected $chooser $Editions) -eq 'Windows Pro  (professional)' }) (Get-ControlText $chooser $Note)
        Shot $chooser 'window-fetch-kept'
        # Fetching needs fresh download links, which only the catalog has.
        Set-Text $chooser $Folder (Join-Path $Work 'Images out of reach')
        # (Of this older build, the languages and the editions in one language were asked about earlier.)
        Select-ListLine $chooser $Builds '19045.7811' | Out-Null
        Wait-Until { (Get-ListItems $chooser $Languages).Count -eq 6 } | Out-Null
        Select-ListItem $chooser $Languages 'English (United Kingdom)' | Out-Null
        Check 'another build asked about before can be chosen' (Wait-Until { Test-ControlEnabled $chooser $FetchIt }) (Get-ControlText $chooser $Note)
        Invoke-Button $chooser $FetchIt
        $text = Wait-Text $main $Log 'error:|The image is ready|Stopped' 120
        Check 'a build not fetched before cannot be fetched now, and the log says why' ($text -match 'error: .*(could not|cannot|refused|reach|connect)') $text
        Check 'the buttons work again' (Wait-Until { Test-ControlEnabled $main $DryRun })
    }
} finally {
    Remove-Item Env:\WOA_DEPLOYER_CATALOG, Env:\WOA_DEPLOYER_ISO_LIST, Env:\WOA_DEPLOYER_NO_BROWSER -ErrorAction SilentlyContinue
    if (-not $catalog.Process.HasExited) { $catalog.Process.Kill() }
}

# --- 7 ----------------------------------------------------------------------------
if ($Online) {
    $feed = Join-Path $Work 'Feed'
    Scenario 'The published device list (needs the network)' @('--feed', (Quote $feed)) {
        param($main, $process)
        Invoke-Button $main $Update
        $status = Wait-Text $main $Status 'up to date|could not' 120
        Check 'the list is downloaded' ($status -like '*up to date*') (Get-ControlText $main $Log)
        # (PowerShell does not tell $devices from $Devices, hence the other name.)
        $offered = Get-ListItems $main $Devices
        Check 'it lists the devices' ($offered.Count -ge 2 -and ($offered -join '|') -like '*Lumia*') ($offered -join ' | ')
        Select-ListItem $main $Devices 'Lumia 950 XL' | Out-Null
        Start-Sleep -Milliseconds 300
        # The Lumia scripts ask for an image (1000), a disk (1010) and a size (1020).
        Set-Text $main 1001 $image
        Send-FocusLost $main 1001
        Select-ListItem $main 1004 'Windows 10 Pro' | Out-Null
        Select-ListItem $main 1011 'Simulated phone' | Out-Null
        Set-CheckBox $main $Offline $true
        Invoke-Button $main $DryRun
        $text = Wait-Text $main $Log 'Dry run finished|error:' 60
        Check 'a published script passes a dry run on a made-up phone' ($text -match 'Dry run finished: \d+ steps') $text
        Shot $main 'window-published-script'
    }
}

# --- 8 ----------------------------------------------------------------------------
if ($RealImage) {
    Scenario 'Fetching a real Windows image (needs the network and about 12 GB)' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
        param($main, $process)
        $imagePath = 1001; $images = 1004; $fetch = 1005; $disks = 1011
        $kept = Join-Path $Work 'Real images'
        $chooser = Open-Chooser $main $process $fetch
        # The real catalog may ask for patience, which the window gives it.
        Check 'the real catalog lists builds of Windows 10' (Wait-Until { (Get-ListLines $chooser $Builds).Count -gt 0 } 300) (Get-ControlText $chooser $Note)
        $newest = Get-SelectedLine $chooser $Builds
        Check 'the newest is a whole build of version 22H2' ($newest -like 'Windows 10, version 22H2 (19045.*') $newest
        Check 'its languages and editions follow' (Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } 400) (Get-ControlText $chooser $Note)
        Select-ListItem $chooser $Languages 'English (United Kingdom)' | Out-Null
        Check 'so do the editions in another language' (Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } 400) (Get-ControlText $chooser $Note)
        Select-ListItem $chooser $Editions 'Windows Pro' | Out-Null
        Set-Text $chooser $Folder $kept
        Set-CheckBox $chooser $Fast $true
        Shot $chooser 'window-fetch-real'
        Invoke-Button $chooser $FetchIt

        # Stop it once the files are arriving, then take it up again.
        $arriving = Wait-Text $main $Status 'Downloading: |error|ready' 400
        Start-Sleep -Seconds 4
        Shot $main 'window-fetching'
        Check 'the button now stops it' ((Get-ControlText $main $fetch) -eq 'S&top fetching') (Get-ControlText $main $fetch)
        Invoke-Button $main $fetch
        $text = Wait-Text $main $Log 'Stopped\.|error:|The image is ready' 120
        Check 'it stops when asked, keeping what it has' ($text -match 'Stopped\. What was downloaded is kept') $text
        # The description of the build and at least the beginnings of some files.
        $partial = @(Get-ChildItem $kept -Recurse -File -ErrorAction SilentlyContinue | Where-Object { $_.Directory.Name -eq 'files' })
        Check 'some files had arrived by then' ($partial.Count -gt 1) "$($partial.Count) files"

        $chooser = Open-Chooser $main $process $fetch
        Start-Sleep -Milliseconds 500
        Invoke-Button $chooser $FetchIt
        $text = Wait-Text $main $Log 'Stopped\.|error:|The image is ready' 3600
        Check 'taken up again, it makes the image' ($text -match 'The image is ready: install\.wim') $text
        Check 'without asking the catalog a second time' ($text -notmatch 'Asking the catalog') $text
        Check 'files that were complete are not fetched twice' ($text -match '\(here already\)' -and $text -match '\(fetched\)') $text
        $listed = (Get-ListItems $main $images) -join ' | '
        Check 'the image is put in the field' ((Get-ControlText $main $imagePath) -like "$kept\*\install.wim" -and $listed -like '1: Windows 10 Pro (ARM64, build 19041, *') $listed
        Shot $main 'window-fetched-real'

        Select-ListItem $main $disks 'Simulated phone' | Out-Null
        Set-CheckBox $main $Offline $true
        Invoke-Button $main $DryRun
        $text = Wait-Text $main $Log 'Dry run finished|error:' 60
        Check 'a dry run takes the fetched image' ($text -match 'Dry run finished: \d+ steps, 0 warnings' -and $text -match '/Index:1 ' -and $text -notmatch 'Note:   image') $text
        $sizes = Get-ChildItem $kept -Recurse -File | Group-Object { $_.Directory.Name } | ForEach-Object { '{0}: {1:N2} GB' -f $_.Name, (($_.Group | Measure-Object Length -Sum).Sum / 1GB) }
        Write-Host "      room taken: $($sizes -join '; ')"
    }
}

# --- 9 ----------------------------------------------------------------------------
if ($RealFiles) {
    $build = '14a71780-0e53-4d34-a7a0-7a5b9eba8d63'
    $kept = Join-Path $Work 'Images from files'
    $made = Join-Path $kept "${build}_en-gb_professional"
    $answers = Join-Path $Work 'catalog with files'
    Write-Host "`nCopying the files of the build and working out their checksums (a minute or two)"
    New-Item -ItemType Directory -Force -Path (Join-Path $made 'files'), $answers | Out-Null
    Copy-Item (Join-Path $PSScriptRoot 'catalog\*.json') $answers
    Copy-Item (Join-Path $RealFiles '*') (Join-Path $made 'files') -Include '*.esd', '*.cab'
    # What the catalog would say about these files. The addresses are never
    # used: every file is already there, which its checksum shows.
    $table = [ordered]@{}
    foreach ($file in Get-ChildItem (Join-Path $made 'files') -File | Sort-Object Name) {
        $table[$file.Name] = [ordered]@{
            sha1   = (Get-FileHash $file.FullName -Algorithm SHA1).Hash.ToLower()
            sha256 = (Get-FileHash $file.FullName -Algorithm SHA256).Hash.ToLower()
            size   = "$($file.Length)"
            url    = "http://tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/$($file.Name)"
            expire = 1999999999
        }
    }
    $response = [ordered]@{ apiVersion = 'stand-in'; updateName = 'Feature update to Windows 10, version 22H2 (19045.7850)'; arch = 'arm64'; build = '19045.7850'; files = $table }
    [System.IO.File]::WriteAllText((Join-Path $answers 'files.json'), ([ordered]@{ response = $response; jsonApiVersion = '0.2.3' } | ConvertTo-Json -Depth 6))

    # Choose the build the files are of, and start fetching it.
    function Start-Fetching([IntPtr]$Main, $Process, [int]$Button) {
        $chooser = Open-Chooser $Main $Process $Button
        Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } | Out-Null
        Select-ListItem $chooser $Languages 'English (United Kingdom)' | Out-Null
        Wait-Until { (Get-ListItems $chooser $Editions).Count -gt 0 } | Out-Null
        Select-ListItem $chooser $Editions 'Windows Pro' | Out-Null
        Set-Text $chooser $Folder $kept
        Set-CheckBox $chooser $Fast $true
        Invoke-Button $chooser $FetchIt
    }

    $catalog = Start-Catalog $answers 'catalog-with-files'
    $env:WOA_DEPLOYER_CATALOG = $catalog.Url
    try {
        Scenario 'Making a real image of files that are already here: stopped, then closed, half way' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
            param($main, $process)
            $imagePath = 1001; $fetch = 1005
            Start-Fetching $main $process $fetch

            # Stop it while the image of Windows is being written, then start it again.
            $writing = Wait-Text $main $Status 'Writing the image of Windows: [1-9]|error|ready' 900
            Check 'the files are recognised and the image is being written' ($writing -match 'Writing the image of Windows') (Get-ControlText $main $Log)
            Check 'the button now stops it' ((Get-ControlText $main $fetch) -eq 'S&top fetching') (Get-ControlText $main $fetch)
            Check 'nothing else can be started meanwhile' (-not (Test-ControlEnabled $main $DryRun) -and -not (Test-ControlEnabled $main $Devices))
            Shot $main 'window-fetching'
            Invoke-Button $main $fetch
            $text = Wait-Text $main $Log 'Stopped\.|error:|The image is ready' 120
            Check 'it stops when asked' ($text -match 'Stopped\. What was downloaded is kept') $text
            Check 'no half-made image is left' (-not (Test-Path (Join-Path $made 'install.wim')) -and -not (Test-Path (Join-Path $made 'install.part')))
            Check 'the image field is still empty' ((Get-ControlText $main $imagePath) -eq '')
            Check 'the buttons work again' (Wait-Until { (Test-ControlEnabled $main $DryRun) -and (Get-ControlText $main $fetch) -like 'Fe&tch image*' })

            # Closing the window while it fetches: it asks, lets the work end tidily, and only then goes.
            $chooser = Open-Chooser $main $process $fetch
            Start-Sleep -Milliseconds 500
            Invoke-Button $chooser $FetchIt
            Wait-Text $main $Status 'Writing the image of Windows: [1-9]|error|ready' 900 | Out-Null
            [Native]::PostMessageW($main, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
            $question = Wait-Window $process.Id '#32770'
            Check 'closing while it fetches asks first' ((Get-DialogText $question.Handle) -like '*Stop fetching and close?*') (Get-DialogText $question.Handle)
            Invoke-DialogButton $question.Handle 7
            Start-Sleep -Milliseconds 500
            Check 'No lets it carry on' ((-not $process.HasExited) -and (Get-ControlText $main $Status) -like 'Writing the image of Windows*') (Get-ControlText $main $Status)
            [Native]::PostMessageW($main, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
            $question = Wait-Window $process.Id '#32770'
            Invoke-DialogButton $question.Handle 6
            Check 'Yes stops it, and the window then closes by itself' ($process.WaitForExit(60000))
            Check 'leaving nothing half made behind' (-not (Test-Path (Join-Path $made 'install.wim')) -and -not (Test-Path (Join-Path $made 'install.part')) -and -not (Test-Path (Join-Path $env:TEMP "uup$($process.Id)")))
        }

        Scenario 'Making a real image of files that are already here: to the end' @('--script', (Quote $phone), '--feed', (Quote $noFeed)) {
            param($main, $process)
            $imagePath = 1001; $images = 1004; $fetch = 1005; $disks = 1011
            Start-Fetching $main $process $fetch
            $text = Wait-Text $main $Log 'Stopped\.|error:|The image is ready' 3600
            Check 'started again, it makes the image' ($text -match 'The image is ready: install\.wim') $text
            Check 'without asking the catalog a second time' ($text -notmatch 'Asking the catalog' -and (@(Get-Content $catalog.Log | Where-Object { $_ -like '*get.php*' }).Count -eq 1)) $text
            $here = @($text -split "`n" | Where-Object { $_ -match '\(here already\)' }).Count
            Check 'every file was recognised and none fetched' ($here -ge 40 -and $text -notmatch '\(fetched\)') "$here files here already"
            $listed = (Get-ListItems $main $images) -join ' | '
            Check 'the image is put in the field' ((Get-ControlText $main $imagePath) -eq (Join-Path $made 'install.wim') -and $listed -like '1: Windows 10 Pro (ARM64, build 19041, *') $listed
            Shot $main 'window-fetched-real'

            Select-ListItem $main $disks 'Simulated phone' | Out-Null
            Set-CheckBox $main $Offline $true
            Invoke-Button $main $DryRun
            $text = Wait-Text $main $Log 'Dry run finished|error:' 60
            Check 'a dry run takes the image' ($text -match 'Dry run finished: \d+ steps, 0 warnings' -and $text -match '/Index:1 ' -and $text -notmatch 'Note:   image') $text
            $sizes = Get-ChildItem $made -Recurse -File | Group-Object { $_.Directory.Name } | ForEach-Object { '{0}: {1:N2} GB' -f $_.Name, (($_.Group | Measure-Object Length -Sum).Sum / 1GB) }
            Write-Host "      room taken: $($sizes -join '; ')"
        }
    } finally {
        Remove-Item Env:\WOA_DEPLOYER_CATALOG -ErrorAction SilentlyContinue
        if (-not $catalog.Process.HasExited) { $catalog.Process.Kill() }
    }
}

if ($script:failures.Count -eq 0) { Write-Host "`nRESULT: all passed" } else { Write-Host "`nRESULT: FAILED: $($script:failures -join '; ')" }
exit $script:failures.Count
