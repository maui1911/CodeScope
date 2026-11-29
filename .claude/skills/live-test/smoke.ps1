#Requires -Version 7
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Slot = 'live-smoke'
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'LiveTest.psm1') -Force

$work = Join-Path ([System.IO.Path]::GetTempPath()) "codescope-$Slot"
$project = Join-Path $work 'project'
$marker = Join-Path $work 'tab-opened.txt'
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Force $project | Out-Null

$settings = @{
    defaultAgent = 'marker'
    agents       = @(@{
        id = 'marker'; displayName = 'Marker'; command = 'Set-Content'
        newSessionArgs = @('-Path', $marker, '-Value', 'opened'); isDefault = $true
    })
}

$failures = [System.Collections.Generic.List[string]]::new()
function Assert-Live([bool]$Condition, [string]$What) {
    if ($Condition) { "ok   $What" } else { "FAIL $What"; $failures.Add($What) }
}

$before = [LiveTest.Native]::GetForegroundWindow()
try {
    $window = Start-LiveSlot -Slot $Slot -Exe $Exe -Settings $settings -Projects (New-LiveProjects -Path $project)
    Assert-Live (-not $window.Foreground) 'the slot starts without keeping the foreground'
    Assert-Live ([LiveTest.Native]::GetForegroundWindow() -eq $before) 'the window in front before the start is in front again'

    Open-LiveTab -Slot $Slot
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Test-Path -LiteralPath $marker) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    Assert-Live (Test-Path -LiteralPath $marker) "a posted click on + opens a tab that runs the project's agent"

    $shot = Save-LiveShot -Slot $Slot -Path (Join-Path $work 'after-tab.png')
    Assert-Live ((Find-LiveInk -Path $shot -Region @(0, 0, 200, 60)) -ge 0) "a shot of the window behind others has content ($shot)"
    Assert-Live (-not (Get-LiveWindow -Slot $Slot).Foreground) 'posted input leaves the foreground alone'
} finally {
    Stop-LiveSlot -Slot $Slot
}
$folders = Get-LiveSlotFolders $Slot
Assert-Live (-not (Test-Path $folders.Config) -and -not (Test-Path $folders.State)) "the slot's folders are gone"
Assert-Live (-not (Get-Process codescope -ErrorAction SilentlyContinue | Where-Object MainWindowTitle -eq "CodeScope [dev $Slot]")) 'the slot no longer runs'

if ($failures.Count) { throw "$($failures.Count) check(s) failed" }
Remove-Item -LiteralPath $work -Recurse -Force
