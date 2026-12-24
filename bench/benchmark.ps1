<#
.SYNOPSIS
  Compares the speed of the old (Python) and new (Rust) pst2mbox on this computer.
.DESCRIPTION
  Easiest: double-click benchmark.bat. Or drop a .pst file onto it.
  The PST is only read. Output goes to a temporary folder, which is deleted afterwards.
.PARAMETER Pst
  PST/OST file to convert. If omitted, the script asks; pressing Enter downloads a 358 MB public sample.
.PARAMETER WorkDir
  Where to write the output. Default: next to the PST. Needs about as much free space as the PST is large.
.PARAMETER OldLimitMinutes
  Stop the old version after this time and estimate the rest. 0 = let it finish (may take hours).
.PARAMETER Threads
  Number of threads for the new version. 0 = one per CPU core.
.PARAMETER KeepOutput
  Do not delete the .mbox files.
#>
param(
    [string]$Pst = '',
    [string]$WorkDir = '',
    [double]$OldLimitMinutes = 1,
    [int]$Threads = 0,
    [switch]$KeepOutput,
    [string]$NewExe = '',
    [string]$OldExe = ''
)
# Must stay compatible with Windows PowerShell 5.1, and plain ASCII.
$ErrorActionPreference = 'Stop'
$SampleUrl = 'https://huggingface.co/datasets/intellekthq/enron-ferc-pst/resolve/main/data/zl_lay-k_000.pst'
$inv = [Globalization.CultureInfo]::InvariantCulture
if (-not $NewExe) { $NewExe = Join-Path $PSScriptRoot 'pst2mbox-windows-x64.exe' }
if (-not $OldExe) { $OldExe = Join-Path $PSScriptRoot 'pst2mbox-old-python-v2.0.2.exe' }

$script:Report = @()
function Say([string]$Text) { Write-Host $Text; $script:Report += $Text }
function Num([double]$Value, [string]$Format = '0.0') { $Value.ToString($Format, $inv) }
function Span([double]$Seconds) {
    if ($Seconds -lt 120) { return (Num $Seconds) + ' s' }
    if ($Seconds -lt 7200) { return (Num ($Seconds / 60)) + ' min' }
    return (Num ($Seconds / 3600)) + ' h'
}
function Memory([double]$MB) { if ($MB -gt 0) { Num $MB '0' } else { '-' } }
function FileSize([string]$Path) {
    if (Test-Path -LiteralPath $Path) { return (New-Object IO.FileInfo $Path).Length }
    return 0
}

# The old version is a self-extracting program whose real work happens in a child process.
function ProcessTree([int]$Id) {
    $ids = @($Id)
    try { $ids += @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$Id" | ForEach-Object { $_.ProcessId }) } catch { }
    return $ids
}
function StopTree($Process) {
    $ErrorActionPreference = 'Continue' # PowerShell 5.1 treats any stderr output of a program as an error
    if ($env:OS -eq 'Windows_NT') { & taskkill.exe /PID $Process.Id /T /F 2>&1 | Out-Null } else { $Process.Kill() }
    $Process.WaitForExit()
}

function Measure-Tool([string]$Name, [string]$Exe, [string]$Options, [string]$CountLabel, [double]$LimitSeconds) {
    $out = Join-Path $script:Dir ($Name + '.mbox')
    $log = Join-Path $script:Dir ($Name + '.log')
    $arguments = '{0} "{1}" "{2}"' -f $Options, $script:PstPath, $out
    Write-Host "Running $Name ..."
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $Exe -ArgumentList $arguments -PassThru -NoNewWindow `
        -RedirectStandardOutput $log -RedirectStandardError ($log + '.err')
    $null = $p.Handle # without this, Windows PowerShell loses the exit code
    $peak = 0; $stopped = $false; $nextSample = 0
    while (-not $p.WaitForExit(100)) {
        $t = $watch.Elapsed.TotalSeconds
        if ($t -ge $nextSample) {
            $sum = 0
            foreach ($id in (ProcessTree $p.Id)) {
                try { $sum += (Get-Process -Id $id).PrivateMemorySize64 } catch { }
            }
            if ($sum -gt $peak) { $peak = $sum }
            $nextSample = $t + 2
        }
        if ($LimitSeconds -gt 0 -and $t -ge $LimitSeconds) {
            StopTree $p
            $stopped = $true
            break
        }
    }
    $seconds = $watch.Elapsed.TotalSeconds
    if (-not $stopped) { $p.WaitForExit() }
    $text = ''
    foreach ($f in $log, ($log + '.err')) {
        if (Test-Path -LiteralPath $f) { $text += [IO.File]::ReadAllText($f) + "`n" }
    }
    $messages = $null
    if ($text -match ($CountLabel + '\s*(\d+)')) { $messages = [long]$Matches[1] }
    $failed = 0
    if ($text -match 'Failed emails:\s*(\d+)') { $failed = [long]$Matches[1] }
    if ($text -match '(\d+) message\(s\) could not be read') { $failed = [long]$Matches[1] }
    $result = New-Object PSObject -Property @{
        Name = $Name; Seconds = $seconds; Stopped = $stopped; Bytes = (FileSize $out); Messages = $messages
        Failed = $failed; PeakMB = $peak / 1MB; Exit = $(if ($stopped) { $null } else { $p.ExitCode }); Log = $text
    }
    if (-not $KeepOutput -and (Test-Path -LiteralPath $out)) { Remove-Item -LiteralPath $out }
    return $result
}

function Require-Finished($r) {
    # Exit code 1 with a message count means "finished, but some mail was unreadable"
    if (-not $r.Stopped -and $null -eq $r.Messages) {
        Write-Host $r.Log
        throw "$($r.Name) failed (exit code $($r.Exit)), see the messages above."
    }
}

foreach ($exe in $NewExe, $OldExe) {
    if (-not (Test-Path -LiteralPath $exe)) { throw "Program not found: $exe" }
}

# --- Input file
if (-not $Pst) {
    Write-Host 'Which PST file should be converted? (Drag it into this window.)'
    $Pst = (Read-Host 'Path, or just Enter to download a 358 MB public sample').Trim().Trim('"')
}
$sample = $null
if (-not $Pst) {
    if (-not $WorkDir) { $WorkDir = [IO.Path]::GetTempPath() }
    $sample = Join-Path $WorkDir 'pst2mbox-benchmark-sample.pst'
    if ((FileSize $sample) -ne 357581824) {
        Write-Host 'Downloading sample ...'
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072 # TLS 1.2
        (New-Object Net.WebClient).DownloadFile($SampleUrl, $sample)
    }
    $Pst = $sample
}
$script:PstPath = (Resolve-Path -LiteralPath $Pst).ProviderPath
$pstBytes = FileSize $script:PstPath
if (-not $WorkDir) { $WorkDir = Split-Path -Parent $script:PstPath }
$script:Dir = Join-Path $WorkDir ('pst2mbox-benchmark-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $script:Dir | Out-Null

try {
    # FAT32 cannot hold files over 4 GB, and running out of space would waste a long run
    $drive = $null
    try { $drive = New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($script:Dir)) } catch { }
    if ($drive) {
        if ($drive.AvailableFreeSpace -lt $pstBytes * 1.1) {
            throw ("Not enough free space on {0}: about {1} GB needed. Choose another folder with -WorkDir." -f `
                $drive.Name, (Num ($pstBytes * 1.1 / 1GB)))
        }
        if ($drive.DriveFormat -eq 'FAT32' -and $pstBytes -gt 3GB) {
            throw "$($drive.Name) is formatted with FAT32, which cannot store files over 4 GB. Use -WorkDir."
        }
    }

    Say '=== pst2mbox benchmark ==='
    Say ("Date:     " + (Get-Date -Format 'yyyy-MM-dd HH:mm'))
    try {
        $cpu = @(Get-CimInstance Win32_Processor)[0]
        $os = Get-CimInstance Win32_OperatingSystem
        Say ("System:   {0}, {1} cores / {2} threads, {3} GB RAM" -f $cpu.Name.Trim(), $cpu.NumberOfCores,
            $cpu.NumberOfLogicalProcessors, (Num ($os.TotalVisibleMemorySize / 1MB) '0'))
        Say ("Windows:  {0} ({1})" -f $os.Caption, $os.Version)
    } catch { }
    if ($IsMacOS) {
        Say ("System:   {0}, {1} cores, {2} GB RAM, macOS {3}" -f (sysctl -n machdep.cpu.brand_string),
            (sysctl -n hw.ncpu), (Num ([double](sysctl -n hw.memsize) / 1GB) '0'), (sw_vers -productVersion))
    }
    foreach ($pair in @(@('PST on', $script:PstPath), @('Output on', $script:Dir))) {
        try {
            $letter = [IO.Path]::GetPathRoot($pair[1]).Substring(0, 1)
            $number = (Get-Partition -DriveLetter $letter).DiskNumber
            $disk = @(Get-PhysicalDisk | Where-Object { $_.DeviceId -eq $number })[0]
            Say ("{0,-9} {1}: {2} ({3}, {4})" -f ($pair[0] + ':'), $letter, $disk.FriendlyName, $disk.MediaType, $disk.BusType)
        } catch { }
    }
    try {
        if ((Get-MpComputerStatus).RealTimeProtectionEnabled) { Say 'Defender: real-time protection is on (it slows down both versions)' }
    } catch { }
    Say ("PST:      {0} ({1} GB)" -f (Split-Path -Leaf $script:PstPath), (Num ($pstBytes / 1GB) '0.00'))
    Say ''

    # Run from the local disk: starting a program from a USB stick would distort the times
    $suffix = [IO.Path]::GetExtension($NewExe)
    $newLocal = Join-Path $script:Dir ('new' + $suffix)
    $oldLocal = Join-Path $script:Dir ('old' + [IO.Path]::GetExtension($OldExe))
    Copy-Item -LiteralPath $NewExe -Destination $newLocal
    Copy-Item -LiteralPath $OldExe -Destination $oldLocal

    # The new version goes first, when Windows has not cached the file yet. That favours the old version.
    $newOptions = '-y'
    if ($Threads -gt 0) { $newOptions += " -j $Threads" }
    $new = Measure-Tool 'new' $newLocal $newOptions 'Messages converted:' 0
    Require-Finished $new
    $old = Measure-Tool 'old' $oldLocal '-y' 'Emails converted:' ($OldLimitMinutes * 60)
    Require-Finished $old
    $warm = $null
    if ($new.Seconds -lt 30) {
        $warm = Measure-Tool 'new-again' $newLocal $newOptions 'Messages converted:' 0
        Require-Finished $warm
    }

    # --- Results
    $oldSeconds = $old.Seconds
    $about = ''
    if ($old.Stopped) {
        $about = 'about '
        # Output written so far, compared with the complete output of the new version
        if ($old.Bytes -gt 0) { $oldSeconds = $old.Seconds * [Math]::Max([double]1, [double]$new.Bytes / $old.Bytes) } else { $oldSeconds = $null }
    }
    $row = '{0,-26}{1,14}{2,12}{3,12}{4,12}{5,12}'
    Say ''
    Say ($row -f '', 'Time', 'MB/s', 'Messages', 'Unreadable', 'Memory MB')
    $rows = @(, @('New (Rust)', $new))
    if ($warm) { $rows += , @('New, file cached in RAM', $warm) }
    foreach ($r in $rows) {
        Say ($row -f $r[0], (Span $r[1].Seconds), (Num ($pstBytes / 1MB / $r[1].Seconds) '0'), $r[1].Messages, $r[1].Failed, (Memory $r[1].PeakMB))
    }
    if ($null -eq $oldSeconds) {
        Say "Old (Python): wrote nothing within $(Span $old.Seconds), so its total time cannot be estimated."
    } else {
        $counts = @($old.Messages, $old.Failed)
        if ($old.Stopped) { $counts = @('-', '-') }
        Say ($row -f 'Old (Python)', ($about + (Span $oldSeconds)), (Num ($pstBytes / 1MB / $oldSeconds) '0'), $counts[0], $counts[1], (Memory $old.PeakMB))
        Say ''
        Say ("The new version is {0}{1} times as fast." -f $about, (Num ($oldSeconds / $new.Seconds)))
        if ($warm) { Say ("With the file cached in RAM: {0}{1} times." -f $about, (Num ($oldSeconds / $warm.Seconds))) }
    }
    if ($old.Stopped) {
        Say ''
        Say ("The old version was stopped after {0}; its total time is an estimate from the output written until then." -f (Span $old.Seconds))
        Say 'For an exact time, run: benchmark.bat -Pst "file.pst" -OldLimitMinutes 0'
    }
    $warnings = @($new.Log -split "`r?`n" | Where-Object { $_ -match '^(WARNING|ERROR|The output is INCOMPLETE)' })
    if ($warnings.Count -gt 0) {
        Say ''
        Say 'Messages from the new version:'
        $warnings | Select-Object -First 20 | ForEach-Object { Say ('  ' + $_) }
    }

    $name = 'results-{0}-{1}.txt' -f [Environment]::MachineName, (Get-Date -Format 'yyyyMMdd-HHmmss')
    foreach ($folder in $PSScriptRoot, $WorkDir) {
        try {
            $file = Join-Path $folder $name
            [IO.File]::WriteAllLines($file, [string[]]$script:Report)
            Write-Host "`nSaved to $file"
            break
        } catch { }
    }
} finally {
    if ($KeepOutput) {
        Write-Host "Output kept in $script:Dir"
    } else {
        # Only this run's own folder, named above
        Remove-Item -LiteralPath $script:Dir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
