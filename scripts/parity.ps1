<#
.SYNOPSIS
    Synchronized parity verification between VIGIL's `dump_json` sampler and native Windows
    `Get-Counter` for CPU % Processor Time, Physical Memory Used %, and PhysicalDisk % Disk Time.

.DESCRIPTION
    Runs `dump_json --parity` concurrently alongside `Get-Counter -SampleInterval 1` for `-Samples`
    rounds (default 30; supports 100). Each `Get-Counter` tick immediately triggers a single
    sampler round so both measurements share the same ~1-second window. Computes mean/P95/max
    absolute error (%) and fast/slow/overall per-round sampling latency (ms), returning a non-zero
    exit code if any metric deviation exceeds `-MaxMeanErrorPct` (default 1.0%) or if overall P95
    latency exceeds `-MaxP95ElapsedMs` (default 20.0 ms hard budget; target < 5.0 ms is reported).

.EXAMPLE
    powershell -File scripts\parity.ps1 -Samples 30
    powershell -File scripts\parity.ps1 -Samples 100 -VerboseSamples
#>
[CmdletBinding()]
param(
    [ValidateRange(1, 1000)]
    [int]$Samples = 30,

    [double]$MaxMeanErrorPct = 1.0,

    [double]$TargetP95ElapsedMs = 5.0,

    [double]$MaxP95ElapsedMs = 20.0,

    [switch]$EnforceLatencyGate,

    [string]$DumpJsonExe = "",

    [switch]$VerboseSamples
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Get-MetricStats {
    param([double[]]$Values)

    if (-not $Values -or $Values.Count -eq 0) {
        return [PSCustomObject]@{
            Count = 0
            Min   = 0.0
            Mean  = 0.0
            P95   = 0.0
            Max   = 0.0
        }
    }

    $sorted = [double[]]@($Values | Sort-Object)
    $n = $sorted.Count
    $sum = 0.0
    foreach ($v in $sorted) {
        $sum += $v
    }

    $p95Idx = [int][Math]::Ceiling(0.95 * $n) - 1
    if ($p95Idx -lt 0) { $p95Idx = 0 }
    if ($p95Idx -ge $n) { $p95Idx = $n - 1 }

    return [PSCustomObject]@{
        Count = $n
        Min   = $sorted[0]
        Mean  = $sum / $n
        P95   = $sorted[$p95Idx]
        Max   = $sorted[$n - 1]
    }
}

function Clamp-Pct {
    param([double]$Value)
    if ([double]::IsNaN($Value) -or [double]::IsInfinity($Value)) {
        return 0.0
    }
    if ($Value -lt 0.0) { return 0.0 }
    if ($Value -gt 100.0) { return 100.0 }
    return $Value
}

$repoRoot = Split-Path -Parent $PSScriptRoot

if ([string]::IsNullOrWhiteSpace($DumpJsonExe)) {
    $DumpJsonExe = Join-Path $repoRoot "target\release\examples\dump_json.exe"
    if (-not (Test-Path -LiteralPath $DumpJsonExe)) {
        Write-Host "[parity] Building release example dump_json..."
        Push-Location $repoRoot
        try {
            & cargo build --release --example dump_json
            if ($LASTEXITCODE -ne 0) {
                Write-Error "cargo build --release --example dump_json failed with exit code $LASTEXITCODE"
                exit 1
            }
        }
        finally {
            Pop-Location
        }
    }
}

if (-not (Test-Path -LiteralPath $DumpJsonExe)) {
    Write-Error "dump_json executable not found at: $DumpJsonExe"
    exit 1
}

$osInfo = Get-CimInstance -ClassName Win32_OperatingSystem
$totalPhysBytes = [double]$osInfo.TotalVisibleMemorySize * 1024.0
if ($totalPhysBytes -le 0.0) {
    Write-Error "Failed to query valid TotalVisibleMemorySize from Win32_OperatingSystem."
    exit 1
}

Write-Host "=== VIGIL Parity Benchmark ==="
Write-Host ("  Binary          : {0}" -f $DumpJsonExe)
Write-Host ("  Samples         : {0} (1 Hz synchronized with Get-Counter)" -f $Samples)
Write-Host ("  Error Threshold : mean abs err < {0:F2} %" -f $MaxMeanErrorPct)
Write-Host ("  Latency Target  : P95 < {0:F2} ms (hard budget < {1:F2} ms)" -f $TargetP95ElapsedMs, $MaxP95ElapsedMs)
Write-Host ""

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $DumpJsonExe
$psi.Arguments = "--parity"
$psi.WorkingDirectory = $repoRoot
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.CreateNoWindow = $true
$psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8

$proc = New-Object System.Diagnostics.Process
$proc.StartInfo = $psi

$cpuErrs = New-Object System.Collections.Generic.List[double]
$memErrs = New-Object System.Collections.Generic.List[double]
$diskErrs = New-Object System.Collections.Generic.List[double]
$elapsedAll = New-Object System.Collections.Generic.List[double]
$elapsedFast = New-Object System.Collections.Generic.List[double]
$elapsedSlow = New-Object System.Collections.Generic.List[double]

$counters = @(
    '\Processor Information(_Total)\% Processor Time',
    '\Memory\Available Bytes',
    '\PhysicalDisk(_Total)\% Disk Time'
)

try {
    if (-not $proc.Start()) {
        throw "Failed to start $DumpJsonExe --parity"
    }

    $readyLine = $proc.StandardOutput.ReadLine()
    if ($readyLine -ne "READY") {
        $errText = $proc.StandardError.ReadToEnd()
        throw "Unexpected handshake from dump_json (--parity): '$readyLine'. Stderr: $errText"
    }

    $tickIndex = 0
    $totalTicks = $Samples + 1

    Get-Counter -Counter $counters -SampleInterval 1 -MaxSamples $totalTicks | ForEach-Object {
        $counterSample = $_

        if ($tickIndex -eq 0) {
            # Anchor VIGIL's baseline to the exact timestamp of Get-Counter's first tick.
            $proc.StandardInput.WriteLine("PRIME")
            $proc.StandardInput.Flush()
            $ack = $proc.StandardOutput.ReadLine()
            if ($ack -ne "PRIMED") {
                throw "Expected PRIMED from dump_json, got: '$ack'"
            }
            $tickIndex++
            return
        }

        # Immediately trigger VIGIL's sample round on the same 1 s window boundary.
        $proc.StandardInput.WriteLine("SAMPLE")
        $proc.StandardInput.Flush()
        $jsonLine = $proc.StandardOutput.ReadLine()
        if ([string]::IsNullOrWhiteSpace($jsonLine)) {
            throw "Unexpected EOF from dump_json at sample $tickIndex"
        }

        $payload = $jsonLine | ConvertFrom-Json
        if ($null -ne $payload.PSObject.Properties["error"]) {
            throw "dump_json returned error at sample ${tickIndex}: $($payload.error)"
        }

        $psCpu = $null
        $psAvailBytes = $null
        $psDisk = $null
        foreach ($cs in $counterSample.CounterSamples) {
            $p = $cs.Path.ToLowerInvariant()
            if ($p -like '*\% processor time') {
                $psCpu = Clamp-Pct ([double]$cs.CookedValue)
            }
            elseif ($p -like '*\available bytes') {
                $psAvailBytes = [double]$cs.CookedValue
            }
            elseif ($p -like '*\% disk time') {
                $psDisk = Clamp-Pct ([double]$cs.CookedValue)
            }
        }

        if ($null -eq $psCpu -or $null -eq $psAvailBytes -or $null -eq $psDisk) {
            throw "Missing expected counter sample from Get-Counter at sample $tickIndex"
        }

        $psMem = Clamp-Pct ((($totalPhysBytes - $psAvailBytes) / $totalPhysBytes) * 100.0)

        $snap = $payload.snap
        $vjCpu = Clamp-Pct ([double]$snap.cpu.total_pct)
        $vjMemTotal = [double]$snap.mem.phys_total
        $vjMem = if ($vjMemTotal -gt 0.0) {
            Clamp-Pct (([double]$snap.mem.phys_used / $vjMemTotal) * 100.0)
        } else {
            0.0
        }
        $vjDisk = Clamp-Pct ([double]$snap.disk.busy_pct)
        $elapsedMs = [double]$payload.elapsed_ms
        $isSlow = [bool]$payload.slow_tick

        $eCpu = [Math]::Abs($vjCpu - $psCpu)
        $eMem = [Math]::Abs($vjMem - $psMem)
        $eDisk = [Math]::Abs($vjDisk - $psDisk)

        $cpuErrs.Add($eCpu)
        $memErrs.Add($eMem)
        $diskErrs.Add($eDisk)
        $elapsedAll.Add($elapsedMs)
        if ($isSlow) {
            $elapsedSlow.Add($elapsedMs)
        }
        else {
            $elapsedFast.Add($elapsedMs)
        }

        if ($VerboseSamples) {
            $kind = if ($isSlow) { "SLOW" } else { "FAST" }
            Write-Host ("[{0,3}/{1} {2}] CPU: {3,5:F2}% vs {4,5:F2}% (d={5:F2}%) | MEM: {6,5:F2}% vs {7,5:F2}% (d={8:F2}%) | DISK: {9,5:F2}% vs {10,5:F2}% (d={11:F2}%) | {12:F2} ms" -f `
                $tickIndex, $Samples, $kind, $vjCpu, $psCpu, $eCpu, $vjMem, $psMem, $eMem, $vjDisk, $psDisk, $eDisk, $elapsedMs)
        }

        $tickIndex++
    }

    try {
        $proc.StandardInput.WriteLine("QUIT")
        $proc.StandardInput.Flush()
    }
    catch {
        # Process may already be closing.
    }
    [void]$proc.WaitForExit(2000)
}
finally {
    if ($null -ne $proc) {
        if (-not $proc.HasExited) {
            try { $proc.Kill() } catch {}
        }
        $proc.Dispose()
    }
}

if ($cpuErrs.Count -ne $Samples) {
    Write-Error ("Collected {0} samples, expected {1}." -f $cpuErrs.Count, $Samples)
    exit 1
}

$cpuStats = Get-MetricStats -Values ($cpuErrs.ToArray())
$memStats = Get-MetricStats -Values ($memErrs.ToArray())
$diskStats = Get-MetricStats -Values ($diskErrs.ToArray())
$latAllStats = Get-MetricStats -Values ($elapsedAll.ToArray())
$latFastStats = Get-MetricStats -Values ($elapsedFast.ToArray())
$latSlowStats = Get-MetricStats -Values ($elapsedSlow.ToArray())

$cpuPass = $cpuStats.Mean -lt $MaxMeanErrorPct
$memPass = $memStats.Mean -lt $MaxMeanErrorPct
$diskPass = $diskStats.Mean -lt $MaxMeanErrorPct
$latPass = (-not $EnforceLatencyGate) -or ($latAllStats.P95 -lt $MaxP95ElapsedMs)

function Format-Status {
    param([bool]$Ok)
    if ($Ok) { return "PASS" } else { return "FAIL" }
}

function Format-LatencyTag {
    param([double]$P95)
    if ($P95 -lt $TargetP95ElapsedMs) { return "OK < ${TargetP95ElapsedMs} ms" }
    elseif ($P95 -lt $MaxP95ElapsedMs) { return "WARN >= ${TargetP95ElapsedMs} ms, < ${MaxP95ElapsedMs} ms" }
    else { return "WARN >= ${MaxP95ElapsedMs} ms" }
}

Write-Host "=== Parity Summary ($Samples samples) ==="
Write-Host ("  CPU  (% Processor Time) : mean_err={0:F3}% | p95_err={1:F3}% | max_err={2:F3}%  [{3}]" -f `
    $cpuStats.Mean, $cpuStats.P95, $cpuStats.Max, (Format-Status $cpuPass))
Write-Host ("  MEM  (Physical Used %)  : mean_err={0:F3}% | p95_err={1:F3}% | max_err={2:F3}%  [{3}]" -f `
    $memStats.Mean, $memStats.P95, $memStats.Max, (Format-Status $memPass))
Write-Host ("  DISK (% Disk Time)      : mean_err={0:F3}% | p95_err={1:F3}% | max_err={2:F3}%  [{3}]" -f `
    $diskStats.Mean, $diskStats.P95, $diskStats.Max, (Format-Status $diskPass))
Write-Host ("  Latency All  (n={0,3})    : min={1:F2} | avg={2:F2} | p95={3:F2} | max={4:F2} ms  [{5}]" -f `
    $latAllStats.Count, $latAllStats.Min, $latAllStats.Mean, $latAllStats.P95, $latAllStats.Max, (Format-LatencyTag $latAllStats.P95))
if ($latFastStats.Count -gt 0) {
    Write-Host ("  Latency Fast (n={0,3})    : min={1:F2} | avg={2:F2} | p95={3:F2} | max={4:F2} ms  [{5}]" -f `
        $latFastStats.Count, $latFastStats.Min, $latFastStats.Mean, $latFastStats.P95, $latFastStats.Max, (Format-LatencyTag $latFastStats.P95))
}
if ($latSlowStats.Count -gt 0) {
    Write-Host ("  Latency Slow (n={0,3})    : min={1:F2} | avg={2:F2} | p95={3:F2} | max={4:F2} ms  [{5}]" -f `
        $latSlowStats.Count, $latSlowStats.Min, $latSlowStats.Mean, $latSlowStats.P95, $latSlowStats.Max, (Format-LatencyTag $latSlowStats.P95))
}

if ($cpuPass -and $memPass -and $diskPass -and $latPass) {
    Write-Host ""
    Write-Host "RESULT: PARITY CHECK PASSED."
    exit 0
}
else {
    Write-Host ""
    Write-Error "RESULT: PARITY CHECK FAILED (one or more thresholds exceeded)."
    exit 1
}
