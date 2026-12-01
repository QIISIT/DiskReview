$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$tray = New-Object Windows.Forms.NotifyIcon
$timer = New-Object Windows.Forms.Timer
$script:openReview = $false
$tray.Icon = [Drawing.SystemIcons]::Information
$tray.Text = 'DiskReview'
$tray.BalloonTipTitle = 'DiskReview'
$tray.BalloonTipText = $env:DISKREVIEW_MESSAGE
$tray.BalloonTipIcon = [Windows.Forms.ToolTipIcon]::Info
$open = {
    $script:openReview = $true
    [Windows.Forms.Application]::ExitThread()
}
$tray.add_BalloonTipClicked($open)
$tray.add_DoubleClick($open)
$timer.Interval = 120000
$timer.add_Tick({ [Windows.Forms.Application]::ExitThread() })
try {
    $tray.Visible = $true
    $tray.ShowBalloonTip(12000)
    $timer.Start()
    [Windows.Forms.Application]::Run()
} finally {
    $timer.Dispose()
    $tray.Visible = $false
    $tray.Dispose()
}
if ($script:openReview) { exit 2 }
