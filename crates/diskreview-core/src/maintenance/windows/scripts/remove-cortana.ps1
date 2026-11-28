$ErrorActionPreference = 'Stop'
$env:PSModulePath = Join-Path $PSHOME 'Modules'
$sid = '__SID__'
$name = 'Microsoft.549981C3F5F10'
$family = 'Microsoft.549981C3F5F10_8wekyb3d8bbwe'

function Get-Cortana {
    Get-AppxPackage -User $sid -Name $name | Where-Object PackageFamilyName -eq $family
}

try {
    $packages = @(Get-Cortana)
    if ($packages.Count -eq 0) { exit 3 }
    if ($packages.Count -ne 1 -or $packages[0].NonRemovable) { exit 4 }

    Remove-AppxPackage -User $sid -Package $packages[0].PackageFullName -ErrorAction Stop
    if (@(Get-Cortana).Count -ne 0) { exit 13 }
    exit 0
} catch {
    exit 14
}
