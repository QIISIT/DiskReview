$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot '../crates/diskreview-core/src/maintenance/windows/scripts'
. (Join-Path $source 'restore-point.ps1')
. (Join-Path $source 'delivery-cleanup.ps1')

function Checkpoint-Computer {
    param($Description, $RestorePointType, $ErrorAction, $WarningAction)
    if ($RestorePointType -ne 'MODIFY_SETTINGS') { throw 'Wrong restore point type' }
    $script:requested = $Description
    if ($script:checkpointFails) { throw 'System Protection is disabled' }
}

function Get-ComputerRestorePoint {
    param($ErrorAction)
    if (!$script:unverified) { [pscustomobject]@{ Description = $script:requested } }
}

function Request-DiskReviewWithoutRestorePoint {
    $script:asked++
    return $script:confirm
}

$script:asked = 0
$script:checkpointFails = $false
$script:unverified = $false
$script:confirm = $false
if (!(Confirm-DiskReviewRestorePoint) -or $script:asked -ne 0) {
    throw 'A confirmed restore point should permit the operation without a second prompt'
}
$script:unverified = $true
if ((Confirm-DiskReviewRestorePoint) -or $script:asked -ne 1) {
    throw 'An unverified restore point must ask and respect refusal'
}
$script:checkpointFails = $true
$script:confirm = $true
if (!(Confirm-DiskReviewRestorePoint) -or $script:asked -ne 2) {
    throw 'A failed checkpoint must ask before allowing the operation'
}

function New-Category($name, $values) {
    $category = [pscustomobject]@{ PSChildName = $name; Values = $values }
    $category | Add-Member ScriptMethod GetValueNames { return $this.Values.Keys }
    $category | Add-Member ScriptMethod GetValue { param($flag) return $this.Values[$flag] }
    return $category
}

$name = 'Delivery Optimization Files'
$delivery = New-Category $name @{}
$downloads = New-Category 'DownloadsFolder' @{ StateFlags3456 = 2 }
$categories = @($delivery, $downloads)
$slot = Find-DiskReviewDeliveryProfile $categories @(3456, 7891)
if ($slot -ne 7891) { throw 'Another tool already owns the first profile' }
$delivery.Values['StateFlags7891'] = 2
Assert-DiskReviewDeliveryOnly $categories $name 'StateFlags7891'
$refused = $false
try { Assert-DiskReviewDeliveryOnly @($downloads) $name 'StateFlags7891' } catch { $refused = $true }
if (!$refused) { throw 'The temporary profile must contain the Delivery Optimization category' }
$downloads.Values['StateFlags7891'] = 2
$refused = $false
try { Assert-DiskReviewDeliveryOnly $categories $name 'StateFlags7891' } catch { $refused = $true }
if (!$refused) { throw 'The temporary profile must refuse a second category' }
