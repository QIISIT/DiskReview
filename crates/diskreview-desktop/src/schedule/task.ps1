$ErrorActionPreference = 'Stop'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = "DiskReview scan ($user)"
$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$folder = $scheduler.GetFolder('\')
if ($env:DISKREVIEW_ENABLED -ne '1') {
    if ($null -ne ($folder.GetTasks(1) | Where-Object Name -eq $name)) {
        $folder.DeleteTask($name, 0)
    }
    return
}

$task = $scheduler.NewTask(0)
$task.RegistrationInfo.Description = 'DiskReview read-only file check'
$task.Principal.UserId = $user
$task.Principal.LogonType = 3
$task.Principal.RunLevel = 0
$task.Settings.MultipleInstances = 2
$task.Settings.StartWhenAvailable = $false
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$task.Settings.ExecutionTimeLimit = 'PT10M'
if ($env:DISKREVIEW_WEEKLY -eq '1') {
    $trigger = $task.Triggers.Create(3)
    $trigger.DaysOfWeek = 2
    $trigger.WeeksInterval = 1
} else {
    $trigger = $task.Triggers.Create(2)
    $trigger.DaysInterval = 1
}
$trigger.StartBoundary = (Get-Date -Format 'yyyy-MM-dd') + 'T' + $env:DISKREVIEW_TIME + ':00'
$action = $task.Actions.Create(0)
$action.Path = $env:DISKREVIEW_EXE
$action.Arguments = '--scheduled-scan'
$null = $folder.RegisterTaskDefinition($name, $task, 6, $user, $null, 3, $null)
