# M2 Phase 5 - ADLX GPU load gate runner (throwaway tooling, not shipped).
#
# Timeline (one second per iteration, the PDH read paces the loop):
#   0..IdleSec-1            idle  (pcmon already sampling ADLX at 1 Hz)
#   IdleSec..+LoadSec-1     load  (gpuload.exe, GpuPreference=2 set for it)
#   then RecoverySec        recovery
# Every second this script also records PDH "GPU Engine" utilisation: the sum per adapter
# LUID (all processes) and the gpuload pid per LUID - the independent proof of WHICH adapter
# the workload ran on. The registry value is removed afterwards and the five pre-existing
# entries are verified untouched.
param(
    [string]$Out = "artifacts/m2/final_20261204/gpu_load",
    [int]$IdleSec = 15, [int]$LoadSec = 20, [int]$RecoverySec = 20,
    [int]$Batch = 4
)
$ErrorActionPreference = "Stop"
$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..")
Set-Location $repo
New-Item -ItemType Directory -Force $Out | Out-Null

$regPath = "HKCU:\Software\Microsoft\DirectX\UserGpuPreferences"
$exe = (Resolve-Path "artifacts\gpu_load\gpuload.exe").Path
$before = (Get-ItemProperty $regPath | Select-Object * -ExcludeProperty PS*) | ConvertTo-Json -Compress
$total = $IdleSec + $LoadSec + $RecoverySec
$pcmon = Join-Path $repo "pcmon\target\debug\pcmon.exe"

$wire = Join-Path $Out "adlx_wire.jsonl"
$pcmonLog = Join-Path $Out "pcmon_stdout.txt"
$p = Start-Process -FilePath $pcmon -ArgumentList @("sample", "--duration", (($total + 4) * 1000),
    "--wire-log", $wire, "--json-out", (Join-Path $Out "adlx_summary.json")) `
    -RedirectStandardOutput $pcmonLog -NoNewWindow -PassThru
Start-Sleep -Seconds 2

$rows = @(); $gl = $null; $glPid = $null; $loadStart = $null; $loadEnd = $null
try {
    for ($i = 0; $i -lt $total; $i++) {
        if ($i -eq $IdleSec) {
            Set-ItemProperty -Path $regPath -Name $exe -Value "GpuPreference=2;"
            $gl = Start-Process -FilePath $exe -ArgumentList @("$LoadSec", "$Batch") `
                -RedirectStandardOutput (Join-Path $Out "gpuload_stdout.txt") -NoNewWindow -PassThru
            $glPid = $gl.Id
            $loadStart = [DateTime]::UtcNow
        }
        $t = [DateTime]::UtcNow
        $s = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
        $perLuid = @{}; $procLuid = @{}
        foreach ($c in $s) {
            if ($c.InstanceName -match 'pid_(\d+)_luid_(0x[0-9a-fA-F]+_0x[0-9a-fA-F]+)_phys_\d+_eng_\d+_engtype_(\w+)') {
                $pidn = [int]$matches[1]; $luid = $matches[2].ToLower(); $et = $matches[3]
                $perLuid[$luid] = [double]$perLuid[$luid] + $c.CookedValue
                if ($glPid -and $pidn -eq $glPid) {
                    $k = "$luid/$et"; $procLuid[$k] = [double]$procLuid[$k] + $c.CookedValue
                }
            }
        }
        $phase = if ($i -lt $IdleSec) { "idle" } elseif ($i -lt $IdleSec + $LoadSec) { "load" } else { "recovery" }
        $rows += [pscustomobject]@{ i = $i; t_utc = $t.ToString("o"); phase = $phase; pdh_luid_sum = $perLuid; gpuload_pid = $glPid; gpuload_by_luid_engtype = $procLuid }
        $left = 1000 - ([DateTime]::UtcNow - $t).TotalMilliseconds
        if ($left -gt 0) { Start-Sleep -Milliseconds $left }
    }
}
finally {
    if ($gl -and -not $gl.HasExited) { $gl.Kill() }
    if ($gl) { $loadEnd = [DateTime]::UtcNow }
    Remove-ItemProperty -Path $regPath -Name $exe -ErrorAction SilentlyContinue
    if (-not $p.HasExited) { $p.WaitForExit(15000) | Out-Null; if (-not $p.HasExited) { $p.Kill() } }
}
$after = (Get-ItemProperty $regPath | Select-Object * -ExcludeProperty PS*) | ConvertTo-Json -Compress
@{
    plan = @{ idle_s = $IdleSec; load_s = $LoadSec; recovery_s = $RecoverySec; batch = $Batch }
    gpuload_exe = $exe; gpuload_pid = $glPid
    load_start_utc = if ($loadStart) { $loadStart.ToString("o") } else { $null }
    registry_before = $before; registry_after = $after; registry_restored = ($before -eq $after)
    pdh = $rows
} | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $Out "pdh_timeline.json") -Encoding UTF8
"registry restored: $($before -eq $after)"
"rows: $($rows.Count)  gpuload pid: $glPid"
