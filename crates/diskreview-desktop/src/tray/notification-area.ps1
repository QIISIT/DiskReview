$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$parent = [Diagnostics.Process]::GetProcessById([int]$env:DISKREVIEW_PARENT_PID)
$tray = New-Object Windows.Forms.NotifyIcon
$menu = New-Object Windows.Forms.ContextMenuStrip
$timer = New-Object Windows.Forms.Timer
$tray.Icon = [Drawing.SystemIcons]::Application
$tray.Text = 'DiskReview'
$tray.ContextMenuStrip = $menu
$open = { [Console]::WriteLine('open') }
$scan = { [Console]::WriteLine('scan') }
$quit = { [Console]::WriteLine('quit') }
$tray.add_DoubleClick($open)
[void]$menu.Items.Add($env:DISKREVIEW_TRAY_OPEN, $null, $open)
[void]$menu.Items.Add($env:DISKREVIEW_TRAY_SCAN, $null, $scan)
[void]$menu.Items.Add($env:DISKREVIEW_TRAY_QUIT, $null, $quit)
$timer.Interval = 500
$timer.add_Tick({ if ($parent.HasExited) { [Windows.Forms.Application]::ExitThread() } })
try {
    $tray.Visible = $true
    $timer.Start()
    [Console]::WriteLine('ready')
    [Windows.Forms.Application]::Run()
} finally {
    $tray.Visible = $false
    $timer.Dispose()
    $menu.Dispose()
    $tray.Dispose()
    $parent.Dispose()
}
