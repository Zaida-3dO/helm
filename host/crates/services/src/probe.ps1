# One look at the listed services. The list arrives as JSON in HELM_SERVICES and is only ever data.
# No double quotes in this file: it is passed to powershell.exe as one argument.
$ErrorActionPreference = 'SilentlyContinue'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
# Windows PowerShell pipes a JSON array on as one object: assigning it first unrolls it.
$parsed = ConvertFrom-Json -InputObject $env:HELM_SERVICES
$list = @($parsed)

$procs = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name)
$listen = @(Get-NetTCPConnection -State Listen)
$perf = @{}
Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Property IDProcess, PercentProcessorTime, WorkingSetPrivate |
  ForEach-Object { $perf[[int]$_.IDProcess] = $_ }
$gpu = @{}
Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory |
  ForEach-Object { if ($_.Name -match '^pid_(\d+)_') { $gpu[[int]$Matches[1]] += [long]$_.DedicatedUsage } }
$cores = [Environment]::ProcessorCount

$out = foreach ($s in $list) {
  $row = @{ name = $s.name }
  $port = $s.port
  if ($s.health) {
    if (-not $port) { $port = ([Uri]$s.health).Port }
    $up = $false
    try {
      $req = [Net.HttpWebRequest]::Create([string]$s.health)
      $req.Proxy = $null
      $req.AllowAutoRedirect = $false
      $req.Timeout = 2000
      $res = $req.GetResponse()
      $code = [int]$res.StatusCode
      $res.Close()
      $up = $code -ge 200 -and $code -lt 300
      if (-not $up) { $row.detail = 'health answered ' + $code }
    } catch {
      $failed = $_.Exception.InnerException
      if ($failed.Response) { $row.detail = 'health answered ' + [int]$failed.Response.StatusCode }
      else { $row.detail = 'health did not answer' }
    }
    $row.up = $up
  }
  $roots = @()
  if ($port) { $roots = @($listen | Where-Object { $_.LocalPort -eq $port } | ForEach-Object { [int]$_.OwningProcess } | Select-Object -Unique) }
  if (-not $roots -and $s.process) {
    $want = $s.process -replace '\.exe$', ''
    $roots = @($procs | Where-Object { ($_.Name -replace '\.exe$', '') -eq $want } | ForEach-Object { [int]$_.ProcessId })
  }
  if ($roots) {
    # A supervisor's helpers count as part of it.
    $tree = New-Object 'System.Collections.Generic.HashSet[int]'
    $queue = New-Object 'System.Collections.Generic.Queue[int]'
    foreach ($r in $roots) { $queue.Enqueue($r) }
    while ($queue.Count -gt 0) {
      $id = $queue.Dequeue()
      if ($id -gt 4 -and $tree.Add($id)) {
        foreach ($c in $procs) { if ($c.ParentProcessId -eq $id) { $queue.Enqueue([int]$c.ProcessId) } }
      }
    }
    $ram = 0; $cpu = 0; $vram = 0
    foreach ($id in $tree) {
      $ram += [long]$perf[$id].WorkingSetPrivate
      $cpu += [double]$perf[$id].PercentProcessorTime
      $vram += [long]$gpu[$id]
    }
    $row.pid = $roots[0]
    $row.ramBytes = $ram
    $row.cpuPercent = [Math]::Round($cpu / $cores, 1)
    if ($vram -gt 0) { $row.gpuBytes = $vram }
  }
  if (-not $s.health -and ($s.port -or $s.process)) { $row.up = [bool]$roots }
  if ($s.task) {
    $task = Get-ScheduledTask -TaskName $s.task | Select-Object -First 1
    if ($task) {
      $info = $task | Get-ScheduledTaskInfo
      $job = @{ state = [string]$task.State; lastResult = [long]$info.LastTaskResult }
      if ($info.LastRunTime -and $info.LastRunTime.Year -gt 2000) { $job.lastRunMs = [long]([DateTimeOffset]$info.LastRunTime).ToUnixTimeMilliseconds() }
      $row.task = $job
    } else { $row.detail = 'no scheduled task of that name' }
  }
  $row
}
ConvertTo-Json -Compress -Depth 4 -InputObject @($out)
