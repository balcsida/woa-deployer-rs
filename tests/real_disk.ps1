<#
.SYNOPSIS
Tests the real disk backend against a temporary virtual disk.

.DESCRIPTION
Creates an 8 GB expandable VHDX, attaches it, and runs against it:

  1. the ignored test in tests\real_disk.rs (the storage operations one by one);
  2. tests\scripts\virtual-disk\Main.txt through the command line tool, for
     real, with a tiny image and a throwaway boot store;
  3. the same script once more through the window, pressing its buttons;
  4. an independent look at the result with the Windows storage cmdlets.

The virtual disk is detached and deleted at the end, whatever happens. No
other disk is touched: the disk is identified by the file that backs it, and
both this script and the test refuse anything that is not that virtual disk.

Needs an elevated prompt. Build first, without elevation:

    cargo build
    cargo test --no-run

.PARAMETER Work
Folder for the virtual disk and other temporary files.

.PARAMETER Log
File that receives everything this script and the programs it runs print.
#>
param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$TestExe,
    [string]$Cli,
    [string]$Gui,
    [string]$Work = (Join-Path $env:TEMP 'woa-deployer-vhd-test'),
    [string]$Log
)

$ErrorActionPreference = 'Stop'
if (-not $Cli) { $Cli = Join-Path $Repo 'target\debug\woa-deployer.exe' }
if (-not $Gui) { $Gui = Join-Path $Repo 'target\debug\woa-deployer-gui.exe' }
if (-not $TestExe) {
    # Cargo has kept test programs in different places over time; take the newest.
    $TestExe = Get-ChildItem (Join-Path $Repo 'target\debug') -Recurse -Filter 'real_disk-*.exe' -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
}
New-Item -ItemType Directory -Force -Path $Work | Out-Null
if (-not $Log) { $Log = Join-Path $Work 'log.txt' }
Set-Content -Path $Log -Value "started $(Get-Date -Format o)" -Encoding utf8

function Say([string]$Text) {
    Add-Content -Path $Log -Value $Text -Encoding utf8
    Write-Host $Text
}

# Runs a program with its output captured to the log, and returns its exit code.
function Invoke-Logged([string]$Exe, [string[]]$Arguments) {
    Say "> $(Split-Path -Leaf $Exe) $($Arguments -join ' ')"
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $Exe
    $info.Arguments = $Arguments -join ' '
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.CreateNoWindow = $true
    $process = [System.Diagnostics.Process]::Start($info)
    # Read one stream in the background so neither can fill up and block the program.
    $errors = $process.StandardError.ReadToEndAsync()
    $output = $process.StandardOutput.ReadToEnd()
    $process.WaitForExit()
    foreach ($text in $output, $errors.Result) {
        foreach ($line in ($text -split "[`r`n]+")) {
            if ($line.Trim()) { Say "    $line" }
        }
    }
    Say "    (exit code $($process.ExitCode))"
    return $process.ExitCode
}

$vhd = Join-Path $Work 'woa-deployer-test.vhdx'
$failures = @()
$attached = $false
try {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'This script needs an elevated prompt.'
    }
    foreach ($needed in $TestExe, $Cli, $Gui) {
        if (-not $needed -or -not (Test-Path $needed)) { throw "Not built yet: $needed. Run 'cargo build' and 'cargo test --no-run' first." }
    }

    # --- the virtual disk -----------------------------------------------------
    if (Test-Path $vhd) {
        Dismount-DiskImage -ImagePath $vhd -ErrorAction SilentlyContinue | Out-Null
        Remove-Item $vhd -Force
    }
    $create = Join-Path $Work 'create.diskpart'
    Set-Content -Path $create -Encoding ascii -Value "create vdisk file=`"$vhd`" maximum=8192 type=expandable"
    if ((Invoke-Logged "$env:SystemRoot\System32\diskpart.exe" @('/s', "`"$create`"")) -ne 0) { throw 'Could not create the virtual disk.' }
    Mount-DiskImage -ImagePath $vhd -NoDriveLetter | Out-Null
    $attached = $true
    $disk = Get-DiskImage -ImagePath $vhd | Get-Disk
    Say "virtual disk: number $($disk.Number), '$($disk.FriendlyName)', $($disk.Size) bytes, at $($disk.Location)"

    # Everything below erases this disk, so be certain it is the one just made.
    if ($disk.Number -eq 0 -or $disk.IsSystem -or $disk.IsBoot) { throw "Disk $($disk.Number) is a system disk." }
    if ($disk.FriendlyName -notlike '*Virtual Disk*') { throw "Disk $($disk.Number) is not a virtual disk." }
    if ($disk.Size -ne 8GB) { throw "Disk $($disk.Number) is not the 8 GB test disk." }
    if ($disk.Location -ne $vhd) { throw "Disk $($disk.Number) is not backed by $vhd." }
    if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
    if ($disk.IsReadOnly) { Set-Disk -Number $disk.Number -IsReadOnly $false }
    $number = $disk.Number

    # --- 1. the storage operations, one by one ------------------------------------
    Say "`n===== 1. storage operations ====="
    $env:WOA_DEPLOYER_TEST_DISK = "$number"
    $env:WOA_DEPLOYER_TRACE = '1'
    $env:WOA_DEPLOYER_TEST_DISK_SIZE = "$($disk.Size)"
    if ((Invoke-Logged $TestExe @('--ignored', '--test-threads=1', '--nocapture')) -ne 0) { $failures += 'storage operations' }

    # --- 2. a script, for real -------------------------------------------------------
    Say "`n===== 2. a script through the command line tool ====="
    $source = Join-Path $Work 'image'
    Remove-Item $source -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path (Join-Path $source 'Windows\System32') | Out-Null
    Set-Content -Path (Join-Path $source 'marker.txt') -Value 'applied by DISM'
    Set-Content -Path (Join-Path $source 'Windows\System32\placeholder.txt') -Value 'not a real Windows'
    $wim = Join-Path $Work 'test.wim'
    $store = Join-Path $Work 'BCD'
    Remove-Item $wim, $store -Force -ErrorAction SilentlyContinue
    $dism = "$env:SystemRoot\System32\dism.exe"
    if ((Invoke-Logged $dism @('/Capture-Image', "/ImageFile:`"$wim`"", "/CaptureDir:`"$source`"", '/Name:test', '/English')) -ne 0) {
        throw 'Could not make the test image.'
    }
    if ((Invoke-Logged "$env:SystemRoot\System32\bcdedit.exe" @('/createstore', "`"$store`"")) -ne 0) { throw 'Could not make the test boot store.' }
    $script = Join-Path $Repo 'tests\scripts\virtual-disk\Main.txt'
    $arguments = @('run', "`"$script`"", '--execute', '--yes', '--set', "Disk=$number", '--set', "`"WimFile=$wim`"", '--set', "`"Store=$store`"")
    if ((Invoke-Logged $Cli $arguments) -ne 0) { $failures += 'script run' }

    # --- 3. the same script, through the window ---------------------------------------
    # The window is started the way it restarts itself to deploy, and is then
    # worked like a user would: read the confirmation, press Deploy, wait.
    Say "`n===== 3. the same script through the window ====="
    . (Join-Path $PSScriptRoot 'window-driver.ps1')
    Remove-Item "$store*" -Force -ErrorAction SilentlyContinue
    if ((Invoke-Logged "$env:SystemRoot\System32\bcdedit.exe" @('/createstore', "`"$store`"")) -ne 0) { throw 'Could not make the test boot store.' }
    $window = Start-Process -FilePath $Gui -PassThru -ArgumentList "--script `"$script`" --set Disk=$number --set `"WimFile=$wim`" --set `"Store=$store`" --deploy"
    try {
        $main = (Wait-Window $window.Id 'WoaDeployerMain').Handle
        $question = Wait-Window $window.Id '#32770' 60
        $asked = Get-DialogText $question.Handle
        Say "    it asks: $($asked -replace '\s*\r?\n\s*', ' | ')"
        # Only ever agree to the virtual disk.
        if ($asked -notlike "*Deploy to disk $number`?*" -or $asked -notlike '*Virtual Disk*') { throw 'The window asked about something other than the virtual disk.' }
        Invoke-DialogButton $question.Handle 100
        $shown = Wait-Text $main 108 '(?m)^(Finished: |Cancelled|error: )' 600
        foreach ($line in ($shown -split "`r?`n")) { if ($line.Trim()) { Say "    $line" } }
        if ($shown -notmatch '(?m)^Finished: \d+ steps, 1 warning\.') { $failures += 'script run through the window' }
        $announced = Wait-Window $window.Id '#32770' 15
        Invoke-DialogButton $announced.Handle 1
    }
    finally { Stop-Program $window }

    # --- 4. what Windows itself says about the result -----------------------------------
    Say "`n===== 4. independent check ====="
    Say (Get-Partition -DiskNumber $number | Format-Table PartitionNumber, Offset, Size, Type, GptType, DriveLetter -AutoSize | Out-String -Width 200)
    Say (Get-Partition -DiskNumber $number | Get-Volume | Format-Table FileSystemLabel, FileSystem, Size, DriveLetter -AutoSize | Out-String -Width 200)
    $partitions = @(Get-Partition -DiskNumber $number)
    $system = $partitions | Where-Object { $_.GptType -eq '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}' }
    $windows = $partitions | Where-Object { $_.GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' }
    $checks = [ordered]@{
        'one EFI system partition'            = (@($system).Count -eq 1)
        'one basic data partition'            = (@($windows).Count -eq 1)
        'system partition is about 100 MB'    = ($system -and [math]::Abs($system.Size - 100MB) -lt 8MB)
        'windows partition is NTFS "Windows"' = ($windows -and (($windows | Get-Volume).FileSystem -eq 'NTFS') -and (($windows | Get-Volume).FileSystemLabel -eq 'Windows'))
        'windows partition was unmounted'     = ($windows -and -not $windows.DriveLetter)
    }
    # Read the files back through a letter of our own choosing.
    if ($windows) {
        $windows | Add-PartitionAccessPath -AssignDriveLetter
        $letter = (Get-Partition -DiskNumber $number -PartitionNumber $windows.PartitionNumber).DriveLetter
        $checks['image was applied'] = ((Get-Content "$($letter):\marker.txt" -ErrorAction SilentlyContinue) -eq 'applied by DISM')
        $checks['image folders were applied'] = (Test-Path "$($letter):\Windows\System32\placeholder.txt")
    }
    # Windows gives an EFI system partition no drive letter, and the storage
    # cmdlets will not mount one, so borrow a letter through diskpart.
    $checks['system partition gave up its letter on becoming an EFI system partition'] = ($system -and -not $system.DriveLetter)
    if ($system) {
        # A drive with no media in it still owns its letter, so ask which letters exist.
        $used = [Environment]::GetLogicalDrives() | ForEach-Object { $_[0] }
        $free = [char[]](70..90) | Where-Object { $used -notcontains $_ } | Select-Object -First 1
        $assign = Join-Path $Work 'assign.diskpart'
        Set-Content -Path $assign -Encoding ascii -Value @("select disk $number", "select partition $($system.PartitionNumber)", "assign letter=$free")
        Invoke-Logged "$env:SystemRoot\System32\diskpart.exe" @('/s', "`"$assign`"") | Out-Null
        # Get-Volume does not report EFI system partitions; DriveInfo asks the volume itself.
        $volume = New-Object System.IO.DriveInfo("$($free):")
        $checks['system partition is FAT32 "SYSTEM"'] = ($volume.IsReady -and $volume.DriveFormat -eq 'FAT32' -and $volume.VolumeLabel -eq 'SYSTEM')
        $checks['file was copied to the system partition'] = ((Get-Content "$($free):\EFI\Boot\marker.txt" -ErrorAction SilentlyContinue) -eq 'applied by DISM')
    }
    $bcd = (& "$env:SystemRoot\System32\bcdedit.exe" /store $store /enum all | Out-String)
    Say $bcd
    $checks['boot entry exists'] = ($bcd -match '7619dcca-fafe-11d9-b411-000476eba25f')
    $checks['boot entry kept its first description'] = ($bcd -match 'Test entry' -and $bcd -notmatch 'Created twice')
    $checks['boot entry has its path'] = ($bcd -match 'BootShim\.efi')
    foreach ($name in $checks.Keys) {
        Say ("  {0,-45} {1}" -f $name, $(if ($checks[$name]) { 'ok' } else { 'FAILED' }))
        if (-not $checks[$name]) { $failures += $name }
    }
}
catch {
    Say "ERROR: $($_.Exception.Message)"
    Say $_.ScriptStackTrace
    $failures += 'the test script itself'
}
finally {
    if ($attached) {
        try { Dismount-DiskImage -ImagePath $vhd | Out-Null; Say 'virtual disk detached' }
        catch { Say "could not detach ${vhd}: $($_.Exception.Message)" }
    }
    Remove-Item $vhd -Force -ErrorAction SilentlyContinue
    if (Test-Path $vhd) { Say "could not delete $vhd" }
}

if ($failures.Count -eq 0) { Say "`nRESULT: all passed" } else { Say "`nRESULT: FAILED: $($failures -join '; ')" }
exit $failures.Count
