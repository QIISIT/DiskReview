$ErrorActionPreference = 'Stop'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = "DiskReview background ($user)"
$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$folder = $scheduler.GetFolder('')
if ($env:DISKREVIEW_ENABLED -ne '1') {
    if ($null -ne ($folder.GetTasks(1) | Where-Object Name -eq $name)) {
        $folder.DeleteTask($name, 0)
    }
    return
}
$task = $scheduler.NewTask(0)
$task.RegistrationInfo.Description = 'Start DiskReview in the notification area'
$task.Principal.UserId = $user
$task.Principal.LogonType = 3
$task.Principal.RunLevel = 0
$task.Settings.MultipleInstances = 2
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$task.Settings.ExecutionTimeLimit = 'PT0S'
$trigger = $task.Triggers.Create(9)
$trigger.UserId = $user
$action = $task.Actions.Create(0)
$action.Path = $env:DISKREVIEW_EXE
$action.Arguments = '--start-minimized'
$null = $folder.RegisterTaskDefinition($name, $task, 6, $user, $null, 3, $null)
