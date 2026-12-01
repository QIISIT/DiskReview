$ErrorActionPreference = 'Stop'

$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User
$identity = $user.Value

function Editable($task, $definition) {
    if ($task.Path.StartsWith('\Microsoft\', [StringComparison]::OrdinalIgnoreCase) -or
        $definition.Principal.LogonType -ne 3) { return $false }
    $startup = $false
    foreach ($trigger in $definition.Triggers) {
        if ($trigger.Type -in 8,9) { $startup = $true; break }
    }
    if (!$startup) { return $false }
    try {
        $principal = [string]$definition.Principal.UserId
        if ($principal -match '^S-[0-9]-') {
            return $principal -eq $identity
        }
        return ([Security.Principal.NTAccount]::new($principal).Translate(
            [Security.Principal.SecurityIdentifier])).Value -eq $identity
    } catch {
        return $false
    }
}

function Describe($task, $definition) {
    $writable = Editable $task $definition
    $delay = $null
    if ($writable -and $definition.Triggers.Count -eq 1 -and $definition.Triggers.Item(1).Type -eq 9) {
        $delay = [string]$definition.Triggers.Item(1).Delay
    }
    $path = $task.Path.Substring(0, $task.Path.Length - $task.Name.Length)
    return @{path=$path; name=$task.Name; enabled=[bool]$task.Enabled; editable=$writable; delay=$delay}
}

function ScanFolder($folder, $depth, $items) {
    if ($depth -gt 6 -or $items.Count -ge 400) { return }
    foreach ($task in $folder.GetTasks(1)) {
        if ($items.Count -ge 400) { break }
        try {
            $definition = $task.Definition
            foreach ($trigger in $definition.Triggers) {
                if ($trigger.Type -in 8,9) {
                    $items.Add((Describe $task $definition))
                    break
                }
            }
        } catch { continue }
    }
    foreach ($child in $folder.GetFolders(0)) {
        if ($items.Count -ge 400) { break }
        try { ScanFolder $child ($depth + 1) $items } catch { continue }
    }
}

function Fingerprint($text) {
    $xml = [Xml]$text
    $nodes = $xml.SelectNodes("/*[local-name()='Task']/*[local-name()='Settings']/*[local-name()='Enabled'] | /*[local-name()='Task']/*[local-name()='Triggers']/*[local-name()='LogonTrigger']/*[local-name()='Delay']")
    foreach ($node in $nodes) { $null = $node.ParentNode.RemoveChild($node) }
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        return [Convert]::ToBase64String($algorithm.ComputeHash([Text.Encoding]::UTF8.GetBytes($xml.OuterXml)))
    } finally { $algorithm.Dispose() }
}

if ($request.mode -eq 'scan') {
    $items = [Collections.Generic.List[object]]::new()
    ScanFolder ($scheduler.GetFolder('\')) 0 $items
    ConvertTo-Json -InputObject @($items.ToArray()) -Depth 5 -Compress
    return
}
if ($request.mode -notin 'snapshot','change') { throw 'Unsupported operation.' }

$folder = $scheduler.GetFolder([string]$request.task.path)
$task = $folder.GetTask([string]$request.task.name)
$definition = $task.Definition
$current = Describe $task $definition
if (!$current.editable -or $current.path -cne $request.task.path -or $current.name -cne $request.task.name) {
    throw 'This task is outside the current user startup settings.'
}
$xml = $definition.XmlText
if ($xml.Length -gt 200000) { throw 'Task definition is too large.' }
$fingerprint = Fingerprint $xml
if ($request.mode -eq 'snapshot') {
    ConvertTo-Json -InputObject @{task=$current; fingerprint=$fingerprint; xml=$xml} -Depth 5 -Compress
    return
}

if ($fingerprint -cne $request.fingerprint -or $current.enabled -ne $request.task.enabled -or
    $current.delay -cne $request.task.delay) { throw 'Task changed. No changes were applied.' }
if ($current.delay -cne $request.delay) {
    if ($null -eq $current.delay -or $null -eq $request.delay -or
        ($request.delay -ne '' -and $request.delay -notmatch '^P([0-9]+D)?(T([0-9]+H)?([0-9]+M)?([0-9]+(\.[0-9]+)?S)?)?$')) {
        throw 'Delay is not supported by this trigger.'
    }
    $definition.Triggers.Item(1).Delay = [string]$request.delay
    $definition.Settings.Enabled = [bool]$request.enabled
    # TASK_UPDATE | TASK_IGNORE_REGISTRATION_TRIGGERS: changing settings must not run the task.
    $null = $folder.RegisterTaskDefinition($current.name, $definition, 36, $identity, $null, 3, $null)
} else {
    $task.Enabled = [bool]$request.enabled
}
$after = Describe ($folder.GetTask($current.name)) (($folder.GetTask($current.name)).Definition)
if ($after.enabled -ne $request.enabled -or $after.delay -cne $request.delay) {
    throw 'Windows returned a different configuration. The backup is retained.'
}
'true'
