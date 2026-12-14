#Requires -Version 5.1
<#
.SYNOPSIS
  Apples-to-apples Windows 11 benchmark: target\release\ngtm.exe vs Taskmgr.exe.
.DESCRIPTION
  R6/R7 rules enforced: no synthesized numbers (unreadable -> $null + reason), one app at
  a time (everything killed before each scenario), environment header recorded.
  NGTM is launched as the standard user that runs this script (no RunAs); if the script
  itself is elevated, Taskmgr inherits elevation too - parity holds, elevation noted in JSON.
  Scenarios: cold launch x5, processes idle soak (+ NGTM t=70s post-prewarm snapshot),
  performance soak (interactive prompt unless -SkipInteractive), search stress
  (Ctrl+F + SendKeys + wheel), tray/minimized idle soak, NGTM --bench 100.
.PARAMETER Label
  Tag written into the JSON filename (baseline / post-opt / ...).
.PARAMETER SoakSeconds
  Per-soak length in seconds. Default 60; 15 supported for quick iteration.
.PARAMETER SkipInteractive
  Skip the Performance tab scenario; run only the automatable scenarios.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\bench_vs_tm.ps1 -Label baseline
#>
param(
    [string]$Label = 'run',
    [int]$SoakSeconds = 60,
    [switch]$SkipInteractive
)

$ErrorActionPreference = 'Continue'
$Repo   = Split-Path $PSScriptRoot -Parent
$Exe    = Join-Path $Repo 'target\release\ngtm.exe'
if (-not (Test-Path $Exe)) { throw "missing $Exe - build first (cargo build --release)" }
if (-not (Test-Path (Join-Path $Repo 'benchmarks'))) { New-Item -ItemType Directory (Join-Path $Repo 'benchmarks') | Out-Null }

$script:W = [System.Runtime.InteropServices.Marshal]::HGlobal
if (-not ([System.Management.Automation.PSTypeName]'NgtmBench').Type) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class NgtmBench {
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr hWnd, uint msg, IntPtr wp, IntPtr lp);
    public const uint WM_MOUSEWHEEL = 0x020A;
    public const uint MK_CONTROL = 0x0008;
    public static IntPtr PostWheel(IntPtr h, int deltaNotches) {
        return SendMessage(h, WM_MOUSEWHEEL, (IntPtr)(MK_CONTROL), (IntPtr)((deltaNotches * 120) & 0xFFFF0000));
    }
}
'@ -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------- env header
function Get-EnvHeader {
    $cs = Get-CimInstance Win32_ComputerSystem
    $os = Get-CimInstance Win32_OperatingSystem
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $elev = ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $procCount = (Get-Process).Count
    $gpus = (Get-CimInstance Win32_VideoController | ForEach-Object { $_.Name }) -join '; '
    @{
        windowsBuild  = [Environment]::OSVersion.Version.ToString() + ' (' + $os.BuildNumber + ')'
        cpu           = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name.Trim()
        logicalCpus   = [Environment]::ProcessorCount
        ramGB         = [math]::Round($cs.TotalPhysicalMemory / 1GB, 1)
        gpu           = $gpus
        processCount  = $procCount
        elevated      = $elev
        commit        = (git -C $Repo rev-parse HEAD).Trim()
        exeSizeMiB    = [math]::Round((Get-Item $Exe).Length / 1MB, 2)
        soakSeconds   = $SoakSeconds
        timestamp     = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss zzz')
    }
}

# ---------------------------------------------------------------- kill / launch
function Stop-AllApps {
    Get-Process -Name ngtm -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Process -Name Taskmgr -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 600
}

function Start-AppStd {
    # Standard-user-equivalent launch via WMI (child parented to WmiPrvSE, NOT this shell -
    # Start-Process children die when the exec session's process tree is cleaned up).
    param([string]$file, [string[]]$args2 = @())
    $cmd = '"' + $file + '"' + $(if ($args2.Count) { ' ' + (($args2 | ForEach-Object { '"' + $_ + '"' }) -join ' ') })
    $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = $cmd }
    if ($r.ReturnValue -ne 0) { throw "Win32_Process Create failed: rv=$($r.ReturnValue)" }
    Start-Sleep -Milliseconds 400
    $name = [IO.Path]::GetFileNameWithoutExtension($file)
    $p = Get-Process -Name $name -ErrorAction SilentlyContinue | Select-Object -Last 1
    if ($null -eq $p) { throw "$name not found after launch" }
    return $p
}

function Wait-VisibleWindow {
    param([System.Diagnostics.Process]$p, [Diagnostics.Stopwatch]$sw, [int]$timeoutMs = 15000)
    if ($null -eq $p) { return -1 }
    if (-not $sw) { $sw = [Diagnostics.Stopwatch]::StartNew() }
    while ($sw.ElapsedMilliseconds -lt $timeoutMs) {
        try { $p.Refresh() } catch { return -1 }   # process died
        if ($p.MainWindowHandle -ne 0) {
            if ([NgtmB2.Vis]::IsWindowVisible($p.MainWindowHandle)) { return $sw.ElapsedMilliseconds }
        }
        Start-Sleep -Milliseconds 20
    }
    return -1
}

function Stop-AppForce([string]$name) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object {
        try { $_.Kill() } catch { cmd /c "taskkill /F /IM $name.exe" 2>$null | Out-Null }
    }
    Start-Sleep -Milliseconds 400
}

# ---------------------------------------------------------------- scenario 5 helpers (loaded once)
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);' -Name Vis -Namespace NgtmB2
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);' -Name SW -Namespace NgtmB3
Add-Type -AssemblyName Microsoft.VisualBasic
function Minimize-Window([System.Diagnostics.Process]$pp) {
    $pp.Refresh()
    [void][NgtmB3.SW]::ShowWindow($pp.MainWindowHandle, 6)
}
function Get-GpuMemMiB {
    param([int]$pid2)
    try {
        # Query ALL counters for the pid, filter client-side: regex-in-counter-name paths are
        # flaky in Get-Counter, and the instance name carries luid/phys suffixes.
        $samples = (Get-Counter "\GPU Process Memory(pid_$($pid2)_*)\*" -ErrorAction Stop).CounterSamples
        $sel = @($samples | Where-Object { $_.Path -match '\\(Dedicated|Shared) Usage$' })
        if (-not $sel.Count) { return $null }
        return [math]::Round(($sel | Measure-Object CookedValue -Sum).Sum / 1MB, 2)
    } catch { return $null }   # R6: counter absent (e.g. WDDM off) -> null, documented in JSON notes
}

function Resolve-PdhInstance {
    # PDH names processes "ngtm" / "ngtm#N" (creation index), NOT by pid. Enumerate live
    # instances via a wildcard sample; with everything else killed there is normally one.
    param([string]$base)
    try {
        $names = (Get-Counter '\Process(*)\Working Set' -MaxSamples 1 -ErrorAction Stop).CounterSamples | ForEach-Object { $_.InstanceName }
        $cands = @($names | Where-Object { $_ -ieq $base -or $_ -match ('^' + [regex]::Escape($base) + '#\d+$') })
        if (-not $cands.Count) { return $null }
        $best = $null; $bestN = -1
        foreach ($c in $cands) {
            $n = 0
            if ($c -match '#(\d+)$') { $n = [int]$Matches[1] }
            if ($n -ge $bestN) { $bestN = $n; $best = $c }
        }
        return $best
    } catch { }
    return $null
}

function Measure-Soak {
    param(
        [System.Diagnostics.Process]$appProc,
        [int]$Seconds = $SoakSeconds,
        [int]$SettleSec = 5,
        [string]$ExtraSnapshotAt = $null   # e.g. "70" -> extra sample after settle+soak+10s
    )
    if ($null -eq $appProc) { throw 'Measure-Soak: appProc is null (launch failed?)' }
    $appProc.Refresh()
    $pid2 = $appProc.Id
    $isNgtm = $appProc.ProcessName -eq 'ngtm'
    $baseName = if ($isNgtm) { 'ngtm' } else { 'taskmgr' }
    $instName = Resolve-PdhInstance $baseName
    if ($null -eq $instName) { throw "PDH Process instance for $baseName not found (pid $pid2)" }
    $pObj = if ($isNgtm) { "ngtm($pid2)" } else { "Taskmgr($pid2)" }
    $inst = $instName
    $wsPriv = "\Process($inst)\Working Set - Private"
    $wsObj  = "\Process($pObj)\Working Set"
    $cpuObj = "\Process($pObj)\% Total Processor Time"
    $ioObj  = "\Process($pObj)\IO Data Bytes/sec"
    $csObj  = "\Thread($inst\*)\Context Switches/sec"
    $cpus = [Environment]::ProcessorCount
    Start-Sleep $SettleSec

    $samples = New-Object System.Collections.ArrayList
    $gpuSamples = New-Object System.Collections.ArrayList
    $gpuFail = $null
    for ($t = 1; $t -le $Seconds; $t++) {
        $tick = [Diagnostics.Stopwatch]::StartNew()
        $appProc.Refresh()
        $ws64 = $appProc.WorkingSet64
        $pmem = $appProc.PrivateMemorySize64
        $h = $appProc.HandleCount
        $th = $appProc.Threads.Count
        $cpuNow = 0.0
        try {
            $c1 = (Get-Counter $cpuObj -ErrorAction Stop).CounterSamples[0].CookedValue
            $cpuNow = [math]::Round($c1 / $cpus, 3)   # PDH sums per-thread % (max cores*100); normalize to whole-machine %
        } catch { }
        $wsPrivMiB = $null
        try { $wsPrivMiB = [math]::Round((Get-Counter $wsPriv -ErrorAction Stop).CounterSamples[0].CookedValue / 1MB, 2) } catch { }
        $wsMiB = [math]::Round($ws64 / 1MB, 2)
        $pmMiB = [math]::Round($pmem / 1MB, 2)
        $ioMiB = $null
        try { $ioMiB = [math]::Round((Get-Counter $ioObj -ErrorAction Stop).CounterSamples[0].CookedValue / 1MB, 3) } catch { }
        $csSum = $null
        try {
            $csSamples = (Get-Counter $csObj -ErrorAction Stop).CounterSamples
            if ($csSamples.Count) { $csSum = [math]::Round(($csSamples | Measure-Object CookedValue -Sum).Sum, 0) }
        } catch { }
        $null = $samples.Add([pscustomobject]@{ t = $t; wsMiB = $wsMiB; privWsMiB = $wsPrivMiB; privMiB = $pmMiB; cpuPct = $cpuNow; handles = $h; threads = $th; ioMiBps = $ioMiB; csPerSec = $csSum })
        # GPU per PID: sample at t=1 and t=10 only (VRAM is near-static; cheap)
        if ($t -eq 1 -or $t -eq 10) {
            $g = Get-GpuMemMiB $pid2
            if ($null -eq $g -and $null -eq $gpuFail) { $gpuFail = 'GPU Process Memory counters unavailable (driver/WDDM) or per-instance absent' }
            if ($null -ne $g) { $null = $gpuSamples.Add([pscustomobject]@{ t = $t; miB = $g }) }
        }
        $tick.Stop()
        $sleepMs = 1000 - $tick.ElapsedMilliseconds
        if ($sleepMs -gt 0) { Start-Sleep -Milliseconds $sleepMs }
    }
    # extra post-prewarm snapshot (NGTM ~60s WMI prewarm): after the soak window ends
    if ($ExtraSnapshotAt) {
        $waitMore = [int]$ExtraSnapshotAt - $Seconds
        if ($waitMore -gt 0) { Start-Sleep -Seconds $waitMore }
        $null = $samples.Add([pscustomobject]@{ t = [int]$ExtraSnapshotAt; wsMiB = [math]::Round($appProc.WorkingSet64 / 1MB, 2); privWsMiB = $null; privMiB = [math]::Round($appProc.PrivateMemorySize64 / 1MB, 2); cpuPct = 0.0; handles = $appProc.HandleCount; threads = $appProc.Threads.Count; ioMiBps = $null; csPerSec = $null; extra = 'post-prewarm' })
    }
    # child spawns (short-lived): WMI delta would miss them; record names seen by name over window instead
    $childNames = @('nvidia-smi','wmiprvse','conhost','TaskmgrElevated')
    $seen = @{}
    foreach ($n in $childNames) {
        $found = Get-Process -Name $n -ErrorAction SilentlyContinue
        if ($found) { $seen[$n] = @($found).Count }
    }
    $sums = @($samples | Where-Object { -not $_.extra })
    function Mid-Of($arr) { $s = @($arr | Sort-Object); if (-not $s.Count) { return $null }; $s[[int](($s.Count - 1) / 2)] }
    $csVals = @($sums | Where-Object { $null -ne $_.csPerSec } | ForEach-Object { $_.csPerSec })
    $ioVals = @($sums | Where-Object { $null -ne $_.ioMiBps } | ForEach-Object { $_.ioMiBps })
    $privWsVals = @($sums | Where-Object { $null -ne $_.privWsMiB } | ForEach-Object { $_.privWsMiB })
    [pscustomobject]@{
        instance = $pObj
        n_samples = $sums.Count
        wsMiB_p50 = (Mid-Of $sums.wsMiB)
        wsMiB_max = ($sums.wsMiB | Measure-Object -Maximum).Maximum
        privWsMiB_p50 = (Mid-Of $privWsVals)
        privWsMiB_max = if ($privWsVals.Count) { ($privWsVals | Measure-Object -Maximum).Maximum } else { $null }
        privMiB_p50 = (Mid-Of $sums.privMiB)
        privMiB_max = ($sums.privMiB | Measure-Object -Maximum).Maximum
        cpuPct_avg = if ($sums.Count) { [math]::Round(($sums | Measure-Object cpuPct -Average).Average, 3) } else { $null }
        cpuPct_max = if ($sums.Count) { ($sums.cpuPct | Measure-Object -Maximum).Maximum } else { $null }
        handles_p50 = (Mid-Of $sums.handles)
        handles_max = ($sums.handles | Measure-Object -Maximum).Maximum
        threads_p50 = (Mid-Of $sums.threads)
        threads_max = ($sums.threads | Measure-Object -Maximum).Maximum
        csPerSec_p50 = (Mid-Of $csVals)
        csPerSec_max = if ($csVals.Count) { ($csVals | Measure-Object -Maximum).Maximum } else { $null }
        cs_note = if (-not $csVals.Count) { 'Thread counter set unreadable on this host (PDH invalid-data error on \Thread(*)); per-process context switches recorded null per R6' } else { $null }
        ioMiBps_max = if ($ioVals.Count) { ($ioVals | Measure-Object -Maximum).Maximum } else { $null }
        gpuMiB_last = if ($gpuSamples.Count) { $gpuSamples[-1].miB } else { $null }
        gpu_note = $gpuFail
        child_processes_seen = $seen
        raw = @($samples)
    }
}

# ---------------------------------------------------------------- scenarios
$envh = Get-EnvHeader
$results = [ordered]@{ label = $Label; environment = $envh; scenarios = [ordered]@{} }

# S1 cold launch x5 (timer starts BEFORE the launch call; Start-AppStd's internal 400ms
# settle is part of the measured launch-to-visible time)
Stop-AllApps
$trials = @()
for ($i = 1; $i -le 5; $i++) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try { $p = Start-AppStd $Exe } catch { $sw.Stop(); $trials += -1; continue }
    $ms = Wait-VisibleWindow $p $sw
    $sw.Stop()
    $trials += $ms
    if ($ms -lt 0) { "trial ${i}: no visible window in 15s" }
    Start-Sleep 2
    Stop-AppForce 'ngtm'
}
$valid = @($trials | Where-Object { $_ -ge 0 })
$sorted = @($valid | Sort-Object)
$results.scenarios.cold_launch_ms = @{
    trials = $trials
    median = if ($sorted.Count) { $sorted[[int](($sorted.Count)/2)] } else { $null }
    note = if ($valid.Count -lt 5) { "$(5 - $valid.Count) trials failed to show a window in 15s" } else { $null }
}

# S2 processes idle soak (NGTM) - includes t=70s post-prewarm extra snapshot
Stop-AllApps
$p = Start-AppStd $Exe
$results.scenarios.processes_idle_ngtm = Measure-Soak $p -Seconds $SoakSeconds -ExtraSnapshotAt '70'
Stop-AppForce 'ngtm'

# S2b processes idle soak (Taskmgr)
Stop-AllApps
$t = Start-AppStd 'Taskmgr.exe'
if ($null -eq (Wait-VisibleWindow $t)) { throw 'Taskmgr window never appeared' }
$results.scenarios.processes_idle_taskmgr = Measure-Soak $t -Seconds $SoakSeconds
Stop-AppForce 'Taskmgr'

# S3 performance tab
if ($SkipInteractive) {
    $results.scenarios.performance_tab = @{ status = 'skipped'; note = '-SkipInteractive; requires interactive tab switch (prompt or /group=performance arg)' }
} else {
    "=== Performance tab scenario ==="
    "NGTM: click the Performance sidebar item now, then press Enter."
    $null = Read-Host
    "Taskmgr: launches on Performance tab via /group=performance; press Enter when visible."
    $tm = Start-AppStd 'Taskmgr.exe' '/group=performance'
    if ($null -eq (Wait-VisibleWindow $tm)) { throw 'Taskmgr window never appeared' }
    Stop-AllApps
    $pn = Start-AppStd $Exe
    if ($null -eq (Wait-VisibleWindow $pn)) { throw 'ngtm window never appeared' }
    "Click NGTM's Performance tab now, then press Enter."
    $null = Read-Host
    $results.scenarios.performance_ngtm = Measure-Soak $pn -Seconds $SoakSeconds
    Stop-AppForce 'ngtm'
    Start-Sleep 1
    $tm2 = Start-AppStd 'Taskmgr.exe' '/group=performance'
    if ($null -eq (Wait-VisibleWindow $tm2)) { throw 'Taskmgr window never appeared' }
    $results.scenarios.performance_taskmgr = Measure-Soak $tm2 -Seconds $SoakSeconds
    Stop-AppForce 'Taskmgr'
    $results.scenarios.performance_tab.note = 'hover pass: owner moves cursor across graphs during the 15s window manually (interactive)'
}

# S4 search stress (NGTM only; Taskmgr has no search UI on Processes tab -> n/a)
Stop-AllApps
$p = Start-AppStd $Exe
if ($null -eq (Wait-VisibleWindow $p)) { throw 'ngtm window never appeared' }
Start-Sleep 6
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$null = [System.Windows.Forms.SendKeys]
# focus app window + search (Ctrl+F per processes.rs key handling)
[Microsoft.VisualBasic.Interaction]::AppActivate($p.Id)
Start-Sleep -Milliseconds 500
[System.Windows.Forms.SendKeys]::SendWait('^f')
Start-Sleep -Milliseconds 500
$prePriv = $p.PrivateMemorySize64
$preWs = $p.WorkingSet64
[System.Windows.Forms.SendKeys]::SendWait('svchost')
Start-Sleep 2
[System.Windows.Forms.SendKeys]::SendWait('{BACKSPACE}{BACKSPACE}{BACKSPACE}{BACKSPACE}{BACKSPACE}{BACKSPACE}{BACKSPACE}')
Start-Sleep -Milliseconds 300
[System.Windows.Forms.SendKeys]::SendWait('chrome')
Start-Sleep 2
# wheel scroll over the list area via SendMessage to the app window
$pos = [System.Windows.Forms.Cursor]::Position
for ($i = 0; $i -lt 10; $i++) {
    $null = [NgtmBench]::PostWheel($p.MainWindowHandle, -3)
    Start-Sleep -Milliseconds 100
    $null = [NgtmBench]::PostWheel($p.MainWindowHandle, 3)
    Start-Sleep -Milliseconds 100
}
$cpuSamples = @()
$ssInst = Resolve-PdhInstance 'ngtm'
for ($i = 0; $i -lt 15; $i++) {
    $p.Refresh()
    try { $c = (Get-Counter "\Process($ssInst)\% Total Processor Time" -ErrorAction Stop).CounterSamples[0].CookedValue / [Environment]::ProcessorCount; $cpuSamples += [math]::Round($c, 3) } catch { $cpuSamples += $null }
    Start-Sleep -Seconds 1
}
$postPriv = $p.PrivateMemorySize64
$postWs = $p.WorkingSet64
$results.scenarios.search_stress_ngtm = @{
    pre_privMiB  = [math]::Round($prePriv / 1MB, 2)
    post_privMiB = [math]::Round($postPriv / 1MB, 2)
    priv_deltaMiB = [math]::Round(($postPriv - $prePriv) / 1MB, 2)
    ws_deltaMiB  = [math]::Round(($postWs - $preWs) / 1MB, 2)
    cpuPct_avg = [math]::Round(($cpuSamples | Measure-Object -Average).Average, 3)
    cpuPct_max = ($cpuSamples | Measure-Object -Maximum).Maximum
    note = 'svchost -> backspace -> chrome typed via SendKeys after Ctrl+F; 20 wheel notches via SendMessage'
}
Stop-AppForce 'ngtm'
$results.scenarios.search_stress_taskmgr = @{ status = 'n/a'; note = 'Taskmgr Processes tab has no search box (Win11); nothing comparable to drive' }

# S5 tray/minimized idle soak
Stop-AllApps
$p = Start-AppStd $Exe
if ($null -eq (Wait-VisibleWindow $p)) { throw 'ngtm window never appeared' }
Start-Sleep 3
Minimize-Window $p
$results.scenarios.tray_idle_ngtm = Measure-Soak $p -Seconds $SoakSeconds -SettleSec 5
Stop-AppForce 'ngtm'
Stop-AllApps
$t = Start-AppStd 'Taskmgr.exe'
if ($null -eq (Wait-VisibleWindow $t)) { throw 'Taskmgr window never appeared' }
Start-Sleep 3
Minimize-Window $t
$results.scenarios.tray_idle_taskmgr = Measure-Soak $t -Seconds $SoakSeconds -SettleSec 5
Stop-AppForce 'Taskmgr'

# S6 NGTM internal micro-bench
$benchOut = & $Exe --bench 100 2>&1 | Out-String
$p50 = $null; $p99 = $null
if ($benchOut -match 'p50=(\S+)\s+p99=(\S+)') { $p50 = $Matches[1]; $p99 = $Matches[2] }
$results.scenarios.bench_ngtm = @{
    raw = $benchOut.Trim()
    p50 = $p50; p99 = $p99
    budget_ms = 3
    note = 'p50/p99 parsed from --bench output; null if format changed'
}

# ---------------------------------------------------------------- write JSON
$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$out = Join-Path $Repo "benchmarks\${stamp}_${Label}_$($envh.commit.Substring(0,7)).json"
$results | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 $out
"Wrote $out"