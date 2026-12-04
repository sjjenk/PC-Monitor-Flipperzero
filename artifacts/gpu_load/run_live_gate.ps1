# M2 Phase 7/8 live run (throwaway orchestration, not shipped).
#   - pcmon `run` owns COM4 (the ONLY process on that port) and sends real host telemetry;
#   - m2_device_test.py `live` reads COM3 only (log stream), so what it sees is what the
#     firmware parsed and drew;
#   - a D3D11 load runs mid-window (per-exe GpuPreference, removed afterwards).
param([string]$Out = "artifacts/m2/final_20261204/live", [int]$Seconds = 60)
$ErrorActionPreference = "Stop"
$repo = Resolve-Path (Join-Path $PSScriptRoot "..\..")
Set-Location $repo
New-Item -ItemType Directory -Force $Out | Out-Null
$exe = (Resolve-Path "artifacts\gpu_load\gpuload.exe").Path
$reg = "HKCU:\Software\Microsoft\DirectX\UserGpuPreferences"
$before = (Get-ItemProperty $reg | Select-Object * -ExcludeProperty PS*) | ConvertTo-Json -Compress

$pcmon = Start-Process -FilePath ".\pcmon\target\debug\pcmon.exe" -ArgumentList @(
    "run", "--com", "COM4", "--duration", (($Seconds + 40) * 1000),
    "--wire-log", "$Out\companion_wire.jsonl", "--json-out", "$Out\companion_summary.json") `
    -RedirectStandardOutput "$Out\companion_stdout.txt" -NoNewWindow -PassThru
Start-Sleep -Seconds 4
$obs = Start-Process -FilePath python -ArgumentList @(
    "tools/m2_device_test.py", "live", "--cli", "COM3", "--wire-log", "$Out\companion_wire.jsonl",
    "--seconds", "$Seconds", "--expect-gpu-swing", "--json-out", "$Out\device_live.json") `
    -RedirectStandardOutput "$Out\device_live_stdout.txt" -NoNewWindow -PassThru
try {
    Start-Sleep -Seconds 18
    Set-ItemProperty -Path $reg -Name $exe -Value "GpuPreference=2;"
    $gl = Start-Process -FilePath $exe -ArgumentList @("14", "4") -RedirectStandardOutput "$Out\gpuload_stdout.txt" -NoNewWindow -PassThru
    "load started $([DateTime]::UtcNow.ToString('o')) pid $($gl.Id)" | Out-File "$Out\load_marker.txt"
    $gl.WaitForExit(30000) | Out-Null
    "load ended   $([DateTime]::UtcNow.ToString('o'))" | Out-File "$Out\load_marker.txt" -Append
}
finally {
    Remove-ItemProperty -Path $reg -Name $exe -ErrorAction SilentlyContinue
    if ($gl -and -not $gl.HasExited) { $gl.Kill() }
}
$obs.WaitForExit(($Seconds + 90) * 1000) | Out-Null
$pcmon.WaitForExit(60000) | Out-Null
if (-not $pcmon.HasExited) { $pcmon.Kill() }
$after = (Get-ItemProperty $reg | Select-Object * -ExcludeProperty PS*) | ConvertTo-Json -Compress
"registry restored: $($before -eq $after)"
"observer exit: $($obs.ExitCode)  companion exit: $($pcmon.ExitCode)"
