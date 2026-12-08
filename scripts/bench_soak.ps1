<#
.SYNOPSIS
    Automated performance baseline & stability soak harness for VIGIL (`target\release\vigil.exe`).

.DESCRIPTION
    Launches `target\release\vigil.exe` and samples every `-SampleIntervalSeconds` (default 30 s)
    for `-DurationMinutes` (default 5 min; pass 60 for 1 h or 4320 for 72 h soak):
      1. WorkingSet64 and \Process(vigil)\Working Set - Private (MB)
      2. \Process(vigil)\% Processor Time normalized by logical processor count (plus raw 1-core %)
      3. HandleCount plus GDI / USER object counts (leak guard)
      4. GPU engine utilization for VIGIL PID and `nvidia-smi` (`--query-compute-apps` + `pmon`)
         to assert `vigil.exe` never wakes or binds the discrete NVIDIA GPU
      5. Summary statistics (min/avg/max RSS, avg CPU, first-to-last RSS drift in MB & %, handle
         stability) with automated pass/fail budget assertions:
           - Single exe size        <= 10 MB
           - Private RSS max        <= 45 MB (Direct2D target <= 20 MB)
           - Normalized CPU average <= 0.3 %
           - RSS growth drift       < 2.0 MB and < 5.0 %
           - Zero `vigil.exe` appearances in `nvidia-smi`

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\bench_soak.ps1 -DurationMinutes 5
    powershell -ExecutionPolicy Bypass -File scripts\bench_soak.ps1 -DurationMinutes 60
    powershell -ExecutionPolicy Bypass -File scripts\bench_soak.ps1 -DurationMinutes 4320
#>
[CmdletBinding()]
param(
    [ValidateRange(0.5, 10080)]
    [double]$DurationMinutes = 5,

    [ValidateRange(2, 300)]
    [int]$SampleIntervalSeconds = 30,

    [string]$ExePath = "",

    [string]$ConfigPath = "",

    [double]$MaxExeMB = 10.0,

    [double]$MaxRssMB = 45.0,

    [double]$Direct2DTargetRssMB = 20.0,

    [double]$MaxAvgCpuPct = 0.3,

    [double]$MaxDriftMB = 2.0,

    [double]$MaxDriftPct = 5.0,

    [switch]$StopExisting,

    [string]$OutputJson = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Win32 helpers for exact GDI/USER object counts and graceful WM_CLOSE shutdown.
if (-not ("VigilSoakNative" -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class VigilSoakNative {
    public const uint GR_GDIOBJECTS  = 0;
    public const uint GR_USEROBJECTS = 1;
    public const uint WM_CLOSE       = 0x0010;

    [DllImport("user32.dll", SetLastError = true)]
    public static extern uint GetGuiResources(IntPtr hProcess, uint uiFlags);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr FindWindowW(string lpClassName, string lpWindowName);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool PostMessageW(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
}
"@
}

function Get-Stats {
    param([double[]]$Values)
    if (-not $Values -or $Values.Count -eq 0) {
        return [PSCustomObject]@{ Count = 0; Min = 0.0; Avg = 0.0; Max = 0.0; First = 0.0; Last = 0.0 }
    }
    $min = $Values[0]
    $max = $Values[0]
    $sum = 0.0
    foreach ($v in $Values) {
        if ($v -lt $min) { $min = $v }
        if ($v -gt $max) { $max = $v }
        $sum += $v
    }
    return [PSCustomObject]@{
        Count = $Values.Count
        Min   = $min
        Avg   = $sum / $Values.Count
        Max   = $max
        First = $Values[0]
        Last  = $Values[$Values.Count - 1]
    }
}

function Resolve-PerfInstanceName {
    param([int]$TargetPid, [string]$BaseName = "vigil")
    try {
        $idSamples = (Get-Counter "\Process($BaseName*)\ID Process" -ErrorAction Stop).CounterSamples
        foreach ($s in $idSamples) {
            if ([int]$s.CookedValue -eq $TargetPid) {
                if ($s.Path -match '\\process\(([^)]+)\)\\') {
                    return $Matches[1]
                }
            }
        }
    }
    catch {
        # Fall back to base process name when only one instance exists.
    }
    return $BaseName
}

function Get-VigilGpuUtilPct {
    param([int]$TargetPid)
    try {
        $samples = (Get-Counter "\GPU Engine(pid_${TargetPid}_*)\Utilization Percentage" -ErrorAction Stop).CounterSamples
        $maxUtil = 0.0
        foreach ($s in $samples) {
            $v = [double]$s.CookedValue
            if (-not [double]::IsNaN($v) -and $v -gt $maxUtil) {
                $maxUtil = $v
            }
        }
        return $maxUtil
    }
    catch {
        return $null
    }
}

function Test-NvidiaSmiClean {
    param([string]$NvidiaSmiPath, [int]$TargetPid)

    $hits = New-Object System.Collections.Generic.List[string]

    try {
        $computeOut = & $NvidiaSmiPath --query-compute-apps=process_name --format=csv,noheader 2>$null
        foreach ($line in @($computeOut)) {
            $trimmed = "$line".Trim()
            if ($trimmed -match '(?i)(^|[\\/])vigil(\.exe)?$') {
                $hits.Add("compute-apps: $trimmed")
            }
        }
    }
    catch {
        # Ignore transient nvidia-smi stderr; pmon check still runs below.
    }

    try {
        $pmonOut = & $NvidiaSmiPath pmon -c 1 2>$null
        foreach ($line in @($pmonOut)) {
            $trimmed = "$line".Trim()
            if ([string]::IsNullOrWhiteSpace($trimmed) -or $trimmed.StartsWith("#")) {
                continue
            }
            $cols = $trimmed -split '\s+'
            if ($cols.Length -ge 2) {
                $pidCol = $cols[1]
                $cmdCol = if ($cols.Length -ge 10) { ($cols[9..($cols.Length - 1)] -join " ") } else { $trimmed }
                if ($pidCol -eq "$TargetPid" -or $cmdCol -match '(?i)\bvigil(\.exe)?\b') {
                    $hits.Add("pmon: $trimmed")
                }
            }
        }
    }
    catch {
        # Ignore transient nvidia-smi pmon failure if driver does not support pmon.
    }

    return [PSCustomObject]@{
        Clean = ($hits.Count -eq 0)
        Hits  = $hits.ToArray()
    }
}

function Get-LatestVigilReadyMs {
    param([int]$BeforeLineCount, [string]$LogFilePath)
    if ([string]::IsNullOrWhiteSpace($LogFilePath) -or -not (Test-Path -LiteralPath $LogFilePath)) {
        return $null
    }
    try {
        $lines = Get-Content -LiteralPath $LogFilePath -Encoding UTF8 -ErrorAction Stop
        if ($lines.Count -le $BeforeLineCount) {
            return $null
        }
        for ($i = $lines.Count - 1; $i -ge $BeforeLineCount; $i--) {
            if ($lines[$i] -match 'VIGIL ready in ([0-9.]+) ms') {
                return [double]$Matches[1]
            }
        }
    }
    catch {
        return $null
    }
    return $null
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ExePath)) {
    $ExePath = Join-Path $repoRoot "target\release\vigil.exe"
}

if (-not (Test-Path -LiteralPath $ExePath)) {
    Write-Error "Release binary not found at: $ExePath`nRun 'cargo build --release' first."
    exit 1
}

$exeItem = Get-Item -LiteralPath $ExePath
$exeBytes = $exeItem.Length
$exeMB = $exeBytes / 1MB
$exePass = $exeMB -le $MaxExeMB

# Check pre-existing vigil instances (single-instance mutex would exit a second launch immediately).
$existing = @(Get-Process -Name "vigil" -ErrorAction SilentlyContinue)
if ($existing.Count -gt 0) {
    if ($StopExisting) {
        Write-Host "[soak] Stopping $($existing.Count) pre-existing vigil.exe instance(s)..."
        $existingHwnd = [VigilSoakNative]::FindWindowW("VigilMainStripWindow", $null)
        if ($existingHwnd -ne [IntPtr]::Zero) {
            [void][VigilSoakNative]::PostMessageW($existingHwnd, [VigilSoakNative]::WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero)
            Start-Sleep -Milliseconds 1200
        }
        $stillRunning = @(Get-Process -Name "vigil" -ErrorAction SilentlyContinue)
        if ($stillRunning.Count -gt 0) {
            $stillRunning | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 600
        }
    }
    else {
        $pids = ($existing | ForEach-Object { $_.Id }) -join ", "
        Write-Error "An existing vigil.exe process is already running (PID: $pids). Stop it first or pass -StopExisting."
        exit 1
    }
}

$logicalCores = [Environment]::ProcessorCount
$nvidiaCmd = Get-Command "nvidia-smi" -ErrorAction SilentlyContinue
$hasNvidiaSmi = ($null -ne $nvidiaCmd)
$nvidiaSmiPath = if ($hasNvidiaSmi) { $nvidiaCmd.Source } else { "" }

$totalSamples = [int][Math]::Ceiling(($DurationMinutes * 60.0) / $SampleIntervalSeconds)
if ($totalSamples -lt 2) { $totalSamples = 2 }

Write-Host "=== VIGIL Performance & Soak Benchmark ==="
Write-Host ("  Binary          : {0} ({1:F2} MB / {2:N0} bytes)" -f $exeItem.FullName, $exeMB, $exeBytes)
Write-Host ("  Duration        : {0} min ({1} samples x {2} s)" -f $DurationMinutes, $totalSamples, $SampleIntervalSeconds)
Write-Host ("  Logical Cores   : {0}" -f $logicalCores)
Write-Host ("  nvidia-smi      : {0}" -f $(if ($hasNvidiaSmi) { $nvidiaSmiPath } else { "not installed (skipped)" }))
Write-Host ("  Budgets         : exe <= {0:F1} MB | RSS max <= {1:F1} MB (D2D <= {2:F1} MB) | CPU avg <= {3:F2}% | drift < {4:F1} MB & < {5:F1}%" -f `
    $MaxExeMB, $MaxRssMB, $Direct2DTargetRssMB, $MaxAvgCpuPct, $MaxDriftMB, $MaxDriftPct)
Write-Host ""

# Snapshot today's log line count so we can read exact cold-start latency logged by VIGIL.
$todayLog = Join-Path $env:LOCALAPPDATA ("Vigil\logs\vigil-{0}.log" -f (Get-Date -Format "yyyy-MM-dd"))
$logLinesBefore = if (Test-Path -LiteralPath $todayLog) {
    @(Get-Content -LiteralPath $todayLog -Encoding UTF8 -ErrorAction SilentlyContinue).Count
} else {
    0
}

$argList = @()
if (-not [string]::IsNullOrWhiteSpace($ConfigPath)) {
    $argList += "--config"
    $argList += $ConfigPath
}

$proc = $null
$wsList = New-Object System.Collections.Generic.List[double]
$privWsList = New-Object System.Collections.Generic.List[double]
$cpuNormList = New-Object System.Collections.Generic.List[double]
$cpuCoreList = New-Object System.Collections.Generic.List[double]
$cpuDeltaNormList = New-Object System.Collections.Generic.List[double]
$handleList = New-Object System.Collections.Generic.List[int]
$gdiList = New-Object System.Collections.Generic.List[int]
$userList = New-Object System.Collections.Generic.List[int]
$gpuUtilList = New-Object System.Collections.Generic.List[double]
$nvidiaHitsAll = New-Object System.Collections.Generic.List[string]
$coldStartMs = $null
$perfInstance = "vigil"

try {
    if ($argList.Count -gt 0) {
        $proc = Start-Process -FilePath $exeItem.FullName -ArgumentList $argList -WorkingDirectory $exeItem.DirectoryName -PassThru
    }
    else {
        $proc = Start-Process -FilePath $exeItem.FullName -WorkingDirectory $exeItem.DirectoryName -PassThru
    }

    # Wait up to 4 seconds for VIGIL to finish cold start and log "VIGIL ready in ... ms".
    for ($w = 0; $w -lt 20; $w++) {
        Start-Sleep -Milliseconds 200
        $proc.Refresh()
        if ($proc.HasExited) {
            throw "vigil.exe exited prematurely during startup with exit code $($proc.ExitCode)."
        }
        if ($null -eq $coldStartMs) {
            $coldStartMs = Get-LatestVigilReadyMs -BeforeLineCount $logLinesBefore -LogFilePath $todayLog
        }
        if ($null -ne $coldStartMs) {
            break
        }
    }

    if ($null -ne $coldStartMs) {
        Write-Host ("  Cold Start      : {0:F1} ms (PID {1})" -f $coldStartMs, $proc.Id)
    }
    else {
        Write-Host ("  Cold Start      : started (PID {0}, ready log line not yet flushed)" -f $proc.Id)
    }
    Write-Host ""
    Write-Host ("{0,-6} {1,-10} {2,10} {3,11} {4,10} {5,10} {6,8} {7,6} {8,6} {9,8} {10,10}" -f `
        "Sample", "Time", "WS(MB)", "PrivWS(MB)", "CPU_All%", "CPU_1C%", "Handles", "GDI", "USER", "GPU%", "NV_dGPU")
    Write-Host ("-" * 105)

    $perfInstance = Resolve-PerfInstanceName -TargetPid $proc.Id -BaseName "vigil"
    $proc.Refresh()
    $prevCpuSec = $proc.TotalProcessorTime.TotalSeconds
    $prevStamp = [System.Diagnostics.Stopwatch]::StartNew()

    for ($i = 1; $i -le $totalSamples; $i++) {
        Start-Sleep -Seconds $SampleIntervalSeconds

        $proc.Refresh()
        if ($proc.HasExited) {
            throw "vigil.exe crashed or exited unexpectedly at sample $i/$totalSamples (exit code $($proc.ExitCode))."
        }

        if ($null -eq $coldStartMs) {
            $coldStartMs = Get-LatestVigilReadyMs -BeforeLineCount $logLinesBefore -LogFilePath $todayLog
        }

        $elapsedSec = $prevStamp.Elapsed.TotalSeconds
        $curCpuSec = $proc.TotalProcessorTime.TotalSeconds
        $deltaCpuNorm = if ($elapsedSec -gt 0.0) {
            (($curCpuSec - $prevCpuSec) / ($elapsedSec * $logicalCores)) * 100.0
        } else {
            0.0
        }
        if ($deltaCpuNorm -lt 0.0) { $deltaCpuNorm = 0.0 }
        $prevCpuSec = $curCpuSec
        $prevStamp.Restart()

        $wsMB = $proc.WorkingSet64 / 1MB
        $handles = [int]$proc.HandleCount
        $gdiObjs = [int][VigilSoakNative]::GetGuiResources($proc.Handle, [VigilSoakNative]::GR_GDIOBJECTS)
        $userObjs = [int][VigilSoakNative]::GetGuiResources($proc.Handle, [VigilSoakNative]::GR_USEROBJECTS)

        # Query PerfMon Working Set - Private & % Processor Time
        $privWsMB = $proc.PrivateMemorySize64 / 1MB
        $rawProcTimePct = $deltaCpuNorm * $logicalCores
        try {
            $perfPaths = @(
                "\Process($perfInstance)\Working Set - Private",
                "\Process($perfInstance)\% Processor Time"
            )
            $perfData = (Get-Counter -Counter $perfPaths -MaxSamples 1 -ErrorAction Stop).CounterSamples
            foreach ($s in $perfData) {
                $lp = $s.Path.ToLowerInvariant()
                if ($lp -like '*\working set - private') {
                    $privWsMB = [double]$s.CookedValue / 1MB
                }
                elseif ($lp -like '*\% processor time') {
                    $rawProcTimePct = [double]$s.CookedValue
                }
            }
        }
        catch {
            # Re-resolve instance name once on transient PerfMon error; fallback values already set.
            $perfInstance = Resolve-PerfInstanceName -TargetPid $proc.Id -BaseName "vigil"
        }

        $cpuNormPct = $rawProcTimePct / $logicalCores
        if ($cpuNormPct -lt 0.0) { $cpuNormPct = 0.0 }

        $gpuUtil = Get-VigilGpuUtilPct -TargetPid $proc.Id
        $gpuStr = if ($null -ne $gpuUtil) { "{0:F1}%" -f $gpuUtil } else { "0.0%*" }
        if ($null -ne $gpuUtil) {
            $gpuUtilList.Add($gpuUtil)
        }

        $nvStatus = "SKIP"
        if ($hasNvidiaSmi) {
            $nvRes = Test-NvidiaSmiClean -NvidiaSmiPath $nvidiaSmiPath -TargetPid $proc.Id
            if ($nvRes.Clean) {
                $nvStatus = "CLEAN"
            }
            else {
                $nvStatus = "DETECTED!"
                foreach ($h in $nvRes.Hits) {
                    $nvidiaHitsAll.Add("sample ${i}: $h")
                }
            }
        }

        $wsList.Add($wsMB)
        $privWsList.Add($privWsMB)
        $cpuNormList.Add($cpuNormPct)
        $cpuCoreList.Add($rawProcTimePct)
        $cpuDeltaNormList.Add($deltaCpuNorm)
        $handleList.Add($handles)
        $gdiList.Add($gdiObjs)
        $userList.Add($userObjs)

        $ts = Get-Date -Format "HH:mm:ss"
        Write-Host ("{0,-6} {1,-10} {2,10:F2} {3,11:F2} {4,9:F3}% {5,9:F3}% {6,8} {7,6} {8,6} {9,8} {10,10}" -f `
            "$i/$totalSamples", $ts, $wsMB, $privWsMB, $cpuNormPct, $rawProcTimePct, $handles, $gdiObjs, $userObjs, $gpuStr, $nvStatus)
    }
}
finally {
    if ($null -ne $proc) {
        try {
            $proc.Refresh()
            if (-not $proc.HasExited) {
                # Send graceful WM_CLOSE to VigilMainStripWindow so AppBar & tray unregister cleanly.
                $hwnd = [VigilSoakNative]::FindWindowW("VigilMainStripWindow", $null)
                if ($hwnd -ne [IntPtr]::Zero) {
                    [void][VigilSoakNative]::PostMessageW($hwnd, [VigilSoakNative]::WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero)
                    [void]$proc.WaitForExit(3000)
                }
                if (-not $proc.HasExited) {
                    $proc.Kill()
                    [void]$proc.WaitForExit(2000)
                }
            }
        }
        catch {
            try { if (-not $proc.HasExited) { $proc.Kill() } } catch {}
        }
        $proc.Dispose()
    }
}

$wsStats = Get-Stats -Values ($wsList.ToArray())
$privStats = Get-Stats -Values ($privWsList.ToArray())
$cpuNormStats = Get-Stats -Values ($cpuNormList.ToArray())
$cpuCoreStats = Get-Stats -Values ($cpuCoreList.ToArray())
$cpuDeltaStats = Get-Stats -Values ($cpuDeltaNormList.ToArray())
$gpuStats = Get-Stats -Values ($gpuUtilList.ToArray())

$handleFirst = $handleList[0]
$handleLast = $handleList[$handleList.Count - 1]
$handleMax = ($handleList | Measure-Object -Maximum).Maximum
$handleDrift = $handleLast - $handleFirst

$gdiFirst = $gdiList[0]
$gdiLast = $gdiList[$gdiList.Count - 1]
$gdiMax = ($gdiList | Measure-Object -Maximum).Maximum
$gdiDrift = $gdiLast - $gdiFirst

$userFirst = $userList[0]
$userLast = $userList[$userList.Count - 1]
$userMax = ($userList | Measure-Object -Maximum).Maximum
$userDrift = $userLast - $userFirst

# RSS drift (Private WS first -> last; positive values indicate growth/potential leak).
$rssDriftMB = $privStats.Last - $privStats.First
$rssDriftPct = if ($privStats.First -gt 0.0) { ($rssDriftMB / $privStats.First) * 100.0 } else { 0.0 }

$wsDriftMB = $wsStats.Last - $wsStats.First
$wsDriftPct = if ($wsStats.First -gt 0.0) { ($wsDriftMB / $wsStats.First) * 100.0 } else { 0.0 }

# Assertions against T17 / PRODUCT_PLAN.md budgets:
$rssPass = ($privStats.Max -le $MaxRssMB)
$d2dTargetMet = ($privStats.Max -le $Direct2DTargetRssMB)
$cpuPass = ($cpuNormStats.Avg -le $MaxAvgCpuPct)
$driftPass = ($rssDriftMB -lt $MaxDriftMB) -and ($rssDriftPct -lt $MaxDriftPct)
$handlePass = ($gdiDrift -le 10) -and ($userDrift -le 10) -and ($handleDrift -le 50)
$nvidiaPass = ($nvidiaHitsAll.Count -eq 0)

function Format-Tag {
    param([bool]$Ok)
    if ($Ok) { return "PASS" } else { return "FAIL" }
}

Write-Host ""
Write-Host "=== VIGIL Soak Summary ==="
Write-Host ("  Single EXE Size       : {0:F2} MB ({1:N0} bytes) <= {2:F1} MB   [{3}]" -f $exeMB, $exeBytes, $MaxExeMB, (Format-Tag $exePass))
if ($null -ne $coldStartMs) {
    Write-Host ("  Cold Start Ready      : {0:F1} ms" -f $coldStartMs)
}
Write-Host ("  Working Set (Private) : min={0:F2} | avg={1:F2} | max={2:F2} MB <= {3:F1} MB (D2D <= {4:F1} MB: {5})   [{6}]" -f `
    $privStats.Min, $privStats.Avg, $privStats.Max, $MaxRssMB, $Direct2DTargetRssMB, $(if ($d2dTargetMet) { "YES" } else { "NO" }), (Format-Tag $rssPass))
Write-Host ("  WorkingSet64 (Total)  : min={0:F2} | avg={1:F2} | max={2:F2} MB (drift: {3:+0.00;-0.00;0.00} MB / {4:+0.00;-0.00;0.00}%)" -f `
    $wsStats.Min, $wsStats.Avg, $wsStats.Max, $wsDriftMB, $wsDriftPct)
Write-Host ("  Private RSS Drift     : {0:+0.00;-0.00;0.00} MB ({1:+0.00;-0.00;0.00}%) < +{2:F1} MB & < +{3:F1}%   [{4}]" -f `
    $rssDriftMB, $rssDriftPct, $MaxDriftMB, $MaxDriftPct, (Format-Tag $driftPass))
Write-Host ("  CPU % (Normalized)    : avg={0:F3}% | max={1:F3}% <= {2:F2}% (1-core avg={3:F3}%, 30s-delta avg={4:F3}%)   [{5}]" -f `
    $cpuNormStats.Avg, $cpuNormStats.Max, $MaxAvgCpuPct, $cpuCoreStats.Avg, $cpuDeltaStats.Avg, (Format-Tag $cpuPass))
Write-Host ("  Handles / GDI / USER  : Handles {0}->{1} (max {2}, d={3:+0;-0;0}) | GDI {4}->{5} (max {6}, d={7:+0;-0;0}) | USER {8}->{9} (max {10}, d={11:+0;-0;0})   [{12}]" -f `
    $handleFirst, $handleLast, $handleMax, $handleDrift, $gdiFirst, $gdiLast, $gdiMax, $gdiDrift, $userFirst, $userLast, $userMax, $userDrift, (Format-Tag $handlePass))
if ($gpuStats.Count -gt 0) {
    Write-Host ("  GPU Engine Util (PID) : avg={0:F2}% | max={1:F2}% ({2} samples)" -f $gpuStats.Avg, $gpuStats.Max, $gpuStats.Count)
}
else {
    Write-Host "  GPU Engine Util (PID) : 0.00% (no active GPU engine instances for VIGIL PID)"
}
if ($hasNvidiaSmi) {
    Write-Host ("  NVIDIA dGPU Isolation : {0} detections across {1} checks   [{2}]" -f $nvidiaHitsAll.Count, $totalSamples, (Format-Tag $nvidiaPass))
    if (-not $nvidiaPass) {
        foreach ($h in $nvidiaHitsAll) {
            Write-Host "    -> $h"
        }
    }
}
else {
    Write-Host "  NVIDIA dGPU Isolation : skipped (nvidia-smi not present)   [PASS]"
}

if (-not [string]::IsNullOrWhiteSpace($OutputJson)) {
    $summaryObj = [PSCustomObject]@{
        timestamp_utc        = (Get-Date).ToUniversalTime().ToString("o")
        exe_path             = $exeItem.FullName
        exe_bytes            = $exeBytes
        exe_mb               = [Math]::Round($exeMB, 3)
        cold_start_ms        = if ($null -ne $coldStartMs) { [Math]::Round($coldStartMs, 2) } else { $null }
        duration_minutes     = $DurationMinutes
        sample_interval_secs = $SampleIntervalSeconds
        samples              = $totalSamples
        logical_cores        = $logicalCores
        priv_ws_mb           = [PSCustomObject]@{ min = [Math]::Round($privStats.Min, 3); avg = [Math]::Round($privStats.Avg, 3); max = [Math]::Round($privStats.Max, 3); first = [Math]::Round($privStats.First, 3); last = [Math]::Round($privStats.Last, 3); drift_mb = [Math]::Round($rssDriftMB, 3); drift_pct = [Math]::Round($rssDriftPct, 3) }
        ws64_mb              = [PSCustomObject]@{ min = [Math]::Round($wsStats.Min, 3); avg = [Math]::Round($wsStats.Avg, 3); max = [Math]::Round($wsStats.Max, 3); first = [Math]::Round($wsStats.First, 3); last = [Math]::Round($wsStats.Last, 3); drift_mb = [Math]::Round($wsDriftMB, 3); drift_pct = [Math]::Round($wsDriftPct, 3) }
        cpu_norm_pct         = [PSCustomObject]@{ avg = [Math]::Round($cpuNormStats.Avg, 4); max = [Math]::Round($cpuNormStats.Max, 4) }
        cpu_1core_pct        = [PSCustomObject]@{ avg = [Math]::Round($cpuCoreStats.Avg, 4); max = [Math]::Round($cpuCoreStats.Max, 4) }
        cpu_delta_norm_pct   = [PSCustomObject]@{ avg = [Math]::Round($cpuDeltaStats.Avg, 4); max = [Math]::Round($cpuDeltaStats.Max, 4) }
        handles              = [PSCustomObject]@{ first = $handleFirst; last = $handleLast; max = $handleMax; drift = $handleDrift }
        gdi_objects          = [PSCustomObject]@{ first = $gdiFirst; last = $gdiLast; max = $gdiMax; drift = $gdiDrift }
        user_objects         = [PSCustomObject]@{ first = $userFirst; last = $userLast; max = $userMax; drift = $userDrift }
        gpu_util_pct         = [PSCustomObject]@{ avg = [Math]::Round($gpuStats.Avg, 3); max = [Math]::Round($gpuStats.Max, 3); samples = $gpuStats.Count }
        nvidia_smi_checked   = $hasNvidiaSmi
        nvidia_detections    = $nvidiaHitsAll.Count
        all_passed           = ($exePass -and $rssPass -and $cpuPass -and $driftPass -and $handlePass -and $nvidiaPass)
    }
    $summaryObj | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $OutputJson -Encoding UTF8
    Write-Host "  Saved JSON summary    : $OutputJson"
}

if ($exePass -and $rssPass -and $cpuPass -and $driftPass -and $handlePass -and $nvidiaPass) {
    Write-Host ""
    Write-Host "RESULT: SOAK BENCHMARK PASSED."
    exit 0
}
else {
    Write-Host ""
    Write-Error "RESULT: SOAK BENCHMARK FAILED (one or more budgets exceeded)."
    exit 1
}
