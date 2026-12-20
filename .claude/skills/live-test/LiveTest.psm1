#Requires -Version 7
Set-StrictMode -Version 3.0

if (-not ('LiveTest.Native' -as [type])) {
    Add-Type -AssemblyName System.Drawing
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace LiveTest {
    public static class Native {
        [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
        [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
        [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
        [DllImport("user32.dll")] public static extern IntPtr GetThreadDpiAwarenessContext();
        [DllImport("user32.dll")] public static extern int GetAwarenessFromDpiAwarenessContext(IntPtr value);
        [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
        [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
        [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
        [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
        [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
        [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
        [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);
        [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref POINT point);
        [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);
        [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    }
}
'@
}

$PerMonitorAwareV2 = [IntPtr]-4
[void][LiveTest.Native]::SetProcessDpiAwarenessContext($PerMonitorAwareV2)
if ([LiveTest.Native]::GetAwarenessFromDpiAwarenessContext([LiveTest.Native]::GetThreadDpiAwarenessContext()) -eq 0) {
    throw 'live-test: this PowerShell process is not DPI aware, so window sizes and click points would be scaled. Import the module in a fresh pwsh process.'
}

$WM_MOUSEMOVE = 0x0200
$WM_LBUTTONDOWN = 0x0201
$WM_LBUTTONUP = 0x0202
$WM_RBUTTONDOWN = 0x0204
$WM_RBUTTONUP = 0x0205
$WM_MOUSEWHEEL = 0x020A
$WM_KEYDOWN = 0x0100
$WM_KEYUP = 0x0101
$WM_CHAR = 0x0102
$PW_RENDERFULLCONTENT = 2
$VK_MENU = 0x12
$VK_SPACE = 0x20
$KEYEVENTF_KEYUP = 0x2
$MaxAltTaps = 3
$script:AltTaps = 0
$CaptionControlsWidth = 184
$ReservedSlots = @('0', '1', 'dogfood')

function Get-LiveSlotFolders {
    <#
    .SYNOPSIS
    The slot's config folder (settings.json, projects.json) and state folder (layout.json, window.json, boot.log, stderr.log).
    #>
    param([Parameter(Mandatory)][string]$Slot)
    if ($Slot -cnotmatch '^[A-Za-z0-9_-]{1,32}$') {
        throw "slot '$Slot': use 1 to 32 ASCII letters, digits, '-' or '_'"
    }
    if ($Slot -in $ReservedSlots) {
        throw "slot '$Slot' belongs to the user's own builds; name your own, such as w<issue number>"
    }
    [pscustomobject]@{
        Config = Join-Path $env:APPDATA "CodeScope.Dev.$Slot"
        State  = Join-Path $env:LOCALAPPDATA "CodeScope.Dev.$Slot"
    }
}

function Write-LiveJson([string]$Path, [object]$Value) {
    $text = if ($Value -is [string]) { $Value } else { ConvertTo-Json -InputObject $Value -Depth 32 }
    [System.IO.File]::WriteAllText($Path, $text, [System.Text.UTF8Encoding]::new($false))
}

function Get-LiveRecordPath([string]$Slot) {
    Join-Path (Get-LiveSlotFolders $Slot).State 'live-test.json'
}

function Remove-LiveSlotFolders([pscustomobject]$Folders) {
    foreach ($dir in @($Folders.Config, $Folders.State)) {
        for ($attempt = 1; Test-Path -LiteralPath $dir; $attempt++) {
            try {
                Remove-Item -LiteralPath $dir -Recurse -Force -Confirm:$false -ErrorAction Stop
            } catch {
                if ($attempt -ge 20) { throw "could not remove ${dir}: $_" }
                Start-Sleep -Milliseconds 250
            }
        }
    }
}

function Read-LiveRecord([string]$Slot) {
    $recordPath = Get-LiveRecordPath $Slot
    if (-not (Test-Path -LiteralPath $recordPath)) { throw "slot $Slot was not started with Start-LiveSlot" }
    Get-Content -LiteralPath $recordPath -Raw | ConvertFrom-Json
}

function Restore-Foreground([IntPtr]$Previous, [int]$OwnerId) {
    if ($Previous -eq [IntPtr]::Zero) { return $false }
    $now = [LiveTest.Native]::GetForegroundWindow()
    if ($now -eq $Previous) { return $true }
    [uint32]$owner = 0
    [void][LiveTest.Native]::GetWindowThreadProcessId($now, [ref]$owner)
    if ($owner -ne $OwnerId) { return $false }
    Write-Verbose 'the slot took the foreground; handing it back'
    [void][LiveTest.Native]::SetForegroundWindow($Previous)
    if ([LiveTest.Native]::GetForegroundWindow() -eq $Previous) { return $true }
    if ($script:AltTaps -ge $MaxAltTaps) { return $false }
    $script:AltTaps++
    Write-Verbose 'Windows refused the foreground; tapping Alt first, as GPUI does to take it'
    [LiveTest.Native]::keybd_event($VK_MENU, 0, 0, [UIntPtr]::Zero)
    [LiveTest.Native]::keybd_event($VK_MENU, 0, $KEYEVENTF_KEYUP, [UIntPtr]::Zero)
    [void][LiveTest.Native]::SetForegroundWindow($Previous)
    [LiveTest.Native]::GetForegroundWindow() -eq $Previous
}

function Restore-LiveForeground {
    <#
    .SYNOPSIS
    Hands the foreground back to the window that was in front when the slot started, but only while the slot's own window holds it.
    #>
    param([Parameter(Mandatory)][string]$Slot)
    $record = Read-LiveRecord $Slot
    $script:AltTaps = 0
    Restore-Foreground ([IntPtr][int64]$record.previousForeground) $record.pid
}

function Find-LiveSlotProcess([string]$Slot) {
    $title = "CodeScope [dev $Slot]"
    Get-Process codescope -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq $title }
}

function New-LiveProjects {
    <#
    .SYNOPSIS
    A projects.json value with one local project per path, each with its primary worktree.
    #>
    param(
        [Parameter(Mandatory)][string[]]$Path,
        [string]$DefaultAgentId
    )
    $projects = foreach ($dir in $Path) {
        $full = (Resolve-Path -LiteralPath $dir).ProviderPath
        [ordered]@{
            id             = [guid]::NewGuid().ToString('N')
            name           = Split-Path -Leaf $full
            path           = $full
            kind           = 'local'
            command        = $null
            remoteAgentId  = $null
            defaultBranch  = 'main'
            worktreeRoot   = $null
            defaultAgentId = if ($DefaultAgentId) { $DefaultAgentId } else { $null }
            sessions       = @()
            groupId        = $null
            worktrees      = @([ordered]@{ id = 'primary'; path = $full; branch = $null; isPrimary = $true })
        }
    }
    [ordered]@{ version = 1; agents = @(); projectGroups = @(); projects = @($projects) }
}

function Start-LiveSlot {
    <#
    .SYNOPSIS
    Seeds a fresh slot, starts the exe in it and hands the foreground back while the window opens.
    .PARAMETER Bounds
    Window x, y, width and height in logical pixels, written to window.json; the default keeps coordinates the same from run to run.
    .PARAMETER Reuse
    Keeps the slot's folders from an earlier run instead of starting from empty ones.
    .PARAMETER HandBackSeconds
    How long after the window shows the foreground keeps being handed back.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Slot,
        [Parameter(Mandatory)][string]$Exe,
        [object]$Settings,
        [object]$Projects,
        [int[]]$Bounds = @(40, 40, 1280, 800),
        [switch]$Reuse,
        [int]$HandBackSeconds = 5
    )
    $folders = Get-LiveSlotFolders $Slot
    $exePath = (Resolve-Path -LiteralPath $Exe).ProviderPath
    $title = "CodeScope [dev $Slot]"
    if (Find-LiveSlotProcess $Slot) { throw "slot $Slot already runs; stop it first with Stop-LiveSlot" }

    if (-not $Reuse) { Remove-LiveSlotFolders $folders }
    New-Item -ItemType Directory -Force -Path $folders.Config, $folders.State | Out-Null
    if ($PSBoundParameters.ContainsKey('Settings')) { Write-LiveJson (Join-Path $folders.Config 'settings.json') $Settings }
    if ($PSBoundParameters.ContainsKey('Projects')) { Write-LiveJson (Join-Path $folders.Config 'projects.json') $Projects }
    $windowFile = Join-Path $folders.State 'window.json'
    if (-not $Reuse -or -not (Test-Path -LiteralPath $windowFile)) {
        Write-LiveJson $windowFile ([ordered]@{
            x = $Bounds[0]; y = $Bounds[1]; width = $Bounds[2]; height = $Bounds[3]; maximised = $false
        })
    }

    $stderr = Join-Path $folders.State 'stderr.log'
    $previous = [LiveTest.Native]::GetForegroundWindow()
    $saved = $env:CODESCOPE_DEV
    $env:CODESCOPE_DEV = $Slot
    try {
        $process = Start-Process -FilePath $exePath -WorkingDirectory $folders.State -PassThru -NoNewWindow `
            -RedirectStandardOutput (Join-Path $folders.State 'stdout.log') -RedirectStandardError $stderr
    } finally {
        $env:CODESCOPE_DEV = $saved
    }
    Write-LiveJson (Get-LiveRecordPath $Slot) ([ordered]@{
        pid = $process.Id; exe = $exePath; title = $title; previousForeground = [int64]$previous
    })

    $deadline = (Get-Date).AddSeconds(90)
    $shownAt = $null
    $script:AltTaps = 0
    while ($true) {
        [void](Restore-Foreground $previous $process.Id)
        $process.Refresh()
        if ($process.HasExited) { throw "CodeScope in slot $Slot exited at start; see $stderr" }
        if (-not $shownAt -and $process.MainWindowTitle -eq $title) { $shownAt = Get-Date }
        if ($shownAt -and ((Get-Date) - $shownAt).TotalSeconds -ge $HandBackSeconds) { break }
        if (-not $shownAt -and (Get-Date) -gt $deadline) { throw "no window titled '$title' after 90 s; see $stderr" }
        Start-Sleep -Milliseconds 25
    }

    $window = Get-LiveWindow -Slot $Slot
    if ($window.Foreground) {
        Write-Warning "slot $Slot's window holds the foreground and Windows refused to hand it back; keys the user types now reach it"
    }
    $window
}

function Get-LiveWindow {
    <#
    .SYNOPSIS
    The slot's window after checking its title and exe path; sizes and offsets are in physical pixels.
    #>
    param([Parameter(Mandatory)][string]$Slot)
    $record = Read-LiveRecord $Slot
    $process = Get-Process -Id $record.pid -ErrorAction SilentlyContinue
    if (-not $process) { throw "slot $Slot no longer runs (pid $($record.pid))" }
    if ($process.Path -ne $record.exe) { throw "pid $($record.pid) runs $($process.Path), not $($record.exe)" }
    if ($process.MainWindowTitle -ne $record.title) {
        throw "pid $($record.pid) shows '$($process.MainWindowTitle)', not '$($record.title)'"
    }
    $handle = $process.MainWindowHandle
    $rect = [LiveTest.Native+RECT]::new()
    [void][LiveTest.Native]::GetWindowRect($handle, [ref]$rect)
    $client = [LiveTest.Native+RECT]::new()
    [void][LiveTest.Native]::GetClientRect($handle, [ref]$client)
    $origin = [LiveTest.Native+POINT]::new()
    [void][LiveTest.Native]::ClientToScreen($handle, [ref]$origin)
    [pscustomobject]@{
        Slot         = $Slot
        Process      = $process
        Handle       = $handle
        Left         = $rect.Left
        Top          = $rect.Top
        Width        = $rect.Right - $rect.Left
        Height       = $rect.Bottom - $rect.Top
        ClientX      = $origin.X - $rect.Left
        ClientY      = $origin.Y - $rect.Top
        ClientWidth  = $client.Right
        ClientHeight = $client.Bottom
        Scale        = [LiveTest.Native]::GetDpiForWindow($handle) / 96.0
        Foreground   = [LiveTest.Native]::GetForegroundWindow() -eq $handle
    }
}

function ConvertTo-LiveLParam([int]$X, [int]$Y) {
    [IntPtr]([int64]($Y -band 0xffff) * 65536 + ($X -band 0xffff))
}

function Send-LiveClick {
    <#
    .SYNOPSIS
    Posts a click at a point of the window (a pixel of Save-LiveShot's image) without focusing it.
    #>
    param(
        [Parameter(Mandatory)][string]$Slot,
        [Parameter(Mandatory)][int]$X,
        [Parameter(Mandatory)][int]$Y,
        [ValidateSet('Left', 'Right')][string]$Button = 'Left',
        [switch]$Double,
        [int]$SettleMilliseconds = 400
    )
    $window = Get-LiveWindow $Slot
    $point = ConvertTo-LiveLParam ($X - $window.ClientX) ($Y - $window.ClientY)
    $down, $up, $held = if ($Button -eq 'Left') { $WM_LBUTTONDOWN, $WM_LBUTTONUP, 1 } else { $WM_RBUTTONDOWN, $WM_RBUTTONUP, 2 }
    [void][LiveTest.Native]::PostMessage($window.Handle, $WM_MOUSEMOVE, [IntPtr]0, $point)
    Start-Sleep -Milliseconds 60
    foreach ($click in 1..($Double ? 2 : 1)) {
        [void][LiveTest.Native]::PostMessage($window.Handle, $down, [IntPtr]$held, $point)
        Start-Sleep -Milliseconds 40
        [void][LiveTest.Native]::PostMessage($window.Handle, $up, [IntPtr]0, $point)
        Start-Sleep -Milliseconds 40
    }
    Start-Sleep -Milliseconds $SettleMilliseconds
}

function Send-LiveWheel {
    <#
    .SYNOPSIS
    Posts wheel notches over a point of the window; negative notches scroll down.
    #>
    param(
        [Parameter(Mandatory)][string]$Slot,
        [Parameter(Mandatory)][int]$X,
        [Parameter(Mandatory)][int]$Y,
        [Parameter(Mandatory)][int]$Notches,
        [int]$SettleMilliseconds = 300
    )
    $window = Get-LiveWindow $Slot
    $screen = ConvertTo-LiveLParam ($window.Left + $X) ($window.Top + $Y)
    $notch = [IntPtr]([int64]([Math]::Sign($Notches) * 120) * 65536)
    foreach ($i in 1..[Math]::Abs($Notches)) {
        [void][LiveTest.Native]::PostMessage($window.Handle, $WM_MOUSEWHEEL, $notch, $screen)
        Start-Sleep -Milliseconds 40
    }
    Start-Sleep -Milliseconds $SettleMilliseconds
}

function Send-LiveText {
    <#
    .SYNOPSIS
    Types text into the slot's focused text field without focusing the window: one WM_CHAR per
    UTF-16 unit, which the field's input handler takes as a key press (#596). A space is the
    space bar going down and up, as GPUI gives that key a name and no character, which a field
    can miss. Click the field first. A terminal tab takes no posted text.
    #>
    param(
        [Parameter(Mandatory)][string]$Slot,
        [Parameter(Mandatory)][string]$Text,
        [int]$SettleMilliseconds = 300
    )
    $window = Get-LiveWindow $Slot
    foreach ($unit in $Text.ToCharArray()) {
        if ($unit -eq ' ') {
            [void][LiveTest.Native]::PostMessage($window.Handle, $WM_KEYDOWN, [IntPtr]$VK_SPACE, [IntPtr]0x00390001)
            [void][LiveTest.Native]::PostMessage($window.Handle, $WM_KEYUP, [IntPtr]$VK_SPACE, [IntPtr]0xC0390001L)
        } else {
            [void][LiveTest.Native]::PostMessage($window.Handle, $WM_CHAR, [IntPtr][int]$unit, [IntPtr]1)
        }
        Start-Sleep -Milliseconds 10
    }
    Start-Sleep -Milliseconds $SettleMilliseconds
}

function Save-LiveShot {
    <#
    .SYNOPSIS
    Captures the window, also when other windows cover it, as a PNG; Region (x, y, width, height) crops it.
    .OUTPUTS
    The PNG's full path.
    #>
    param(
        [Parameter(Mandatory)][string]$Slot,
        [Parameter(Mandatory)][string]$Path,
        [int[]]$Region
    )
    $window = Get-LiveWindow $Slot
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $bitmap = [System.Drawing.Bitmap]::new($window.Width, $window.Height)
    try {
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $hdc = $graphics.GetHdc()
        try {
            $printed = [LiveTest.Native]::PrintWindow($window.Handle, $hdc, $PW_RENDERFULLCONTENT)
        } finally {
            $graphics.ReleaseHdc($hdc)
            $graphics.Dispose()
        }
        if (-not $printed) { throw "PrintWindow failed for slot $Slot" }
        if ($Region) {
            $area = [System.Drawing.Rectangle]::Intersect(
                [System.Drawing.Rectangle]::new(0, 0, $bitmap.Width, $bitmap.Height),
                [System.Drawing.Rectangle]::new($Region[0], $Region[1], $Region[2], $Region[3]))
            if ($area.IsEmpty) { throw "region $($Region -join ',') lies outside the $($bitmap.Width)x$($bitmap.Height) window" }
            $crop = $bitmap.Clone($area, $bitmap.PixelFormat)
            try { $crop.Save($full, [System.Drawing.Imaging.ImageFormat]::Png) } finally { $crop.Dispose() }
        } else {
            $bitmap.Save($full, [System.Drawing.Imaging.ImageFormat]::Png)
        }
    } finally {
        $bitmap.Dispose()
    }
    $full
}

function Find-LiveInk {
    <#
    .SYNOPSIS
    The x of the first column in Region (x, y, width, height) of a Save-LiveShot image that holds a pixel brighter than Brightness (0-255), or -1.
    #>
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][int[]]$Region,
        [switch]$FromRight,
        [int]$Brightness = 90
    )
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $bitmap = [System.Drawing.Bitmap]::FromFile($full)
    try {
        $x0, $y0, $width, $height = $Region
        $columns = if ($FromRight) { ($x0 + $width - 1)..$x0 } else { $x0..($x0 + $width - 1) }
        foreach ($x in $columns) {
            for ($y = $y0; $y -lt $y0 + $height; $y++) {
                $pixel = $bitmap.GetPixel($x, $y)
                if (($pixel.R + $pixel.G + $pixel.B) / 3 -gt $Brightness) { return $x }
            }
        }
        -1
    } finally {
        $bitmap.Dispose()
    }
}

function Open-LiveTab {
    <#
    .SYNOPSIS
    Finds the rightmost tab strip's + by its pixels and clicks it.
    #>
    param([Parameter(Mandatory)][string]$Slot)
    $window = Get-LiveWindow $Slot
    $scale = $window.Scale
    $shot = Save-LiveShot -Slot $Slot -Path (Join-Path (Get-LiveSlotFolders $Slot).State 'tab-strip.png')
    $top = $window.ClientY + [int](14 * $scale)
    $bottom = $window.ClientY + [int](26 * $scale)
    $left = $window.ClientX
    $right = $window.ClientX + $window.ClientWidth - [int]($CaptionControlsWidth * $scale) - 4
    $edge = Find-LiveInk -Path $shot -Region @($left, $top, ($right - $left), ($bottom - $top)) -FromRight
    if ($edge -lt 0) { throw "no + found in slot $Slot's tab strip; see $shot" }
    Send-LiveClick -Slot $Slot -X ($edge - [int](5 * $scale)) -Y ($window.ClientY + [int](20 * $scale))
}

function Stop-LiveSlot {
    <#
    .SYNOPSIS
    Closes the slot's window after checking its title and exe path, waits for the exit, then removes the slot's folders.
    #>
    param(
        [Parameter(Mandatory)][string]$Slot,
        [switch]$KeepFolders,
        [int]$TimeoutSeconds = 30
    )
    $folders = Get-LiveSlotFolders $Slot
    $running = $null
    if (Test-Path -LiteralPath (Get-LiveRecordPath $Slot)) {
        $record = Read-LiveRecord $Slot
        $running = Get-Process -Id $record.pid -ErrorAction SilentlyContinue | Where-Object Path -eq $record.exe
    }
    if ($running) {
        $window = Get-LiveWindow $Slot
        $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($window.Process.Id)")
        [void]$window.Process.CloseMainWindow()
        if (-not $window.Process.WaitForExit($TimeoutSeconds * 1000)) {
            throw "slot $Slot did not exit within $TimeoutSeconds s and is left running; take a shot to look for a dialog"
        }
        $left = @($children | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue })
        foreach ($child in $left) { Write-Warning "still running after the slot closed: $($child.ProcessId) $($child.Name)" }
    } elseif (Find-LiveSlotProcess $Slot) {
        throw "slot $Slot runs but was not started with Start-LiveSlot; close it by hand"
    }
    if (-not $KeepFolders) { Remove-LiveSlotFolders $folders }
}

Export-ModuleMember -Function Get-LiveSlotFolders, New-LiveProjects, Start-LiveSlot, Get-LiveWindow,
    Restore-LiveForeground, Send-LiveClick, Send-LiveWheel, Send-LiveText, Save-LiveShot, Find-LiveInk,
    Open-LiveTab, Stop-LiveSlot
