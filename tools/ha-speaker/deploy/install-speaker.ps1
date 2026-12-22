# Copy the speaker component's runtime files into Home Assistant's config share.
# Backs up what is there first. Changes nothing in Home Assistant itself: the new
# code is only picked up by the restart that follows (README, "Going live").
#   powershell -File install-speaker.ps1 -WhatIf     # show what would be copied
#   powershell -File install-speaker.ps1             # back up, copy, verify
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$Dest = 'H:\custom_components\helm_speaker',
    [string]$BackupRoot = 'H:\'
)
$ErrorActionPreference = 'Stop'
$src = Split-Path -Parent $PSScriptRoot          # tools\ha-speaker
$runtime = @(
    '__init__.py', 'agent_core.py', 'config_flow.py', 'const.py', 'conversation.py',
    'error_lines.json', 'errorlines.py', 'errors.py', 'ha_backend.py', 'homecontrol.py',
    'hubapi.py', 'manifest.json', 'profiles.py', 'replay.py', 'route.py', 'services.yaml',
    'stages.py', 'strings.json', 'stt.py', 'timings.py')
$missing = $runtime | Where-Object { -not (Test-Path (Join-Path $src $_)) }
if ($missing) { throw "missing in the source folder: $($missing -join ', ')" }

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backup = Join-Path $BackupRoot "custom_components_backup_helm_speaker_$stamp"
if ($PSCmdlet.ShouldProcess($Dest, "back up to $backup and copy $($runtime.Count) files + translations")) {
    Copy-Item -Recurse -Force $Dest $backup
    foreach ($f in $runtime) { Copy-Item -Force (Join-Path $src $f) (Join-Path $Dest $f) }
    Copy-Item -Recurse -Force (Join-Path $src 'translations') $Dest
    $bad = $runtime | Where-Object {
        (Get-FileHash (Join-Path $src $_)).Hash -ne (Get-FileHash (Join-Path $Dest $_)).Hash }
    if ($bad) { throw "copy differs for: $($bad -join ', ')" }
    Write-Host "copied and verified. Backup: $backup"
    Write-Host 'Next: check the NAS load, then restart Home Assistant (new Python is only read at start).'
}
