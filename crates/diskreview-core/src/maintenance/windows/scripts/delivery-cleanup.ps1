function Find-DiskReviewDeliveryProfile($categories, [int[]]$candidates) {
    foreach ($profile in $candidates) {
        $flag = 'StateFlags{0:D4}' -f $profile
        if (@($categories | Where-Object { $_.GetValueNames() -contains $flag }).Count -eq 0) {
            return $profile
        }
    }
    throw 'No unused Windows Disk Cleanup profile is available.'
}

function Assert-DiskReviewDeliveryOnly($categories, $name, $flag) {
    $selected = 0
    foreach ($category in $categories) {
        $value = $category.GetValue($flag)
        if ($category.PSChildName -ceq $name) {
            if ($value -ne 2) { throw 'Delivery Optimization is not selected.' }
            $selected++
        } elseif ($null -ne $value) {
            throw 'Another Disk Cleanup category is present in the temporary profile.'
        }
    }
    if ($selected -ne 1) { throw 'The profile must contain one Delivery Optimization category.' }
}

function Invoke-DiskReviewDeliveryCleanup {
    $root = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VolumeCaches'
    $name = 'Delivery Optimization Files'
    $categories = @(Get-ChildItem -LiteralPath $root -ErrorAction Stop)
    $delivery = @($categories | Where-Object { $_.PSChildName -ceq $name })
    if ($delivery.Count -ne 1) { throw 'Delivery Optimization cleanup is unavailable.' }
    $numbers = @(Get-Random -InputObject @(1000..9999) -Count 64)
    $profile = Find-DiskReviewDeliveryProfile $categories $numbers
    $flag = 'StateFlags{0:D4}' -f $profile
    $keyPath = $delivery[0].PSPath
    New-ItemProperty -LiteralPath $keyPath -Name $flag -PropertyType DWord -Value 2 -ErrorAction Stop | Out-Null
    try {
        Assert-DiskReviewDeliveryOnly @(Get-ChildItem -LiteralPath $root -ErrorAction Stop) $name $flag
        $result = Start-Process -FilePath (Join-Path ([Environment]::SystemDirectory) 'cleanmgr.exe') -ArgumentList "/sagerun:$profile" -PassThru -Wait
        return $result.ExitCode
    } finally {
        $current = Get-Item -LiteralPath $keyPath -ErrorAction Stop
        if ($current.GetValue($flag) -eq 2) {
            Remove-ItemProperty -LiteralPath $keyPath -Name $flag -ErrorAction Stop
        }
    }
}
