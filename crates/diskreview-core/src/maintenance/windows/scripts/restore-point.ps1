function Request-DiskReviewWithoutRestorePoint {
    if ($diskReviewEnglish) {
        $prompt = 'Windows did not confirm a system restore point. Continue with the selected system change?'
    } else {
        $prompt = 'Windows не подтвердила создание точки восстановления. Продолжить выбранное системное изменение?'
    }
    Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
    return [Windows.Forms.MessageBox]::Show($prompt, 'DiskReview',
        [Windows.Forms.MessageBoxButtons]::YesNo, [Windows.Forms.MessageBoxIcon]::Warning,
        [Windows.Forms.MessageBoxDefaultButton]::Button2) -eq [Windows.Forms.DialogResult]::Yes
}

function Confirm-DiskReviewRestorePoint {
    try {
        $description = 'DiskReview before system changes ' + [guid]::NewGuid().ToString('N')
        Checkpoint-Computer -Description $description -RestorePointType MODIFY_SETTINGS -ErrorAction Stop -WarningAction Stop | Out-Null
        $created = Get-ComputerRestorePoint -ErrorAction Stop | Where-Object { $_.Description -ceq $description } | Select-Object -First 1
        if ($null -eq $created) { throw 'Windows did not confirm a new restore point.' }
        return $true
    } catch {
        return (Request-DiskReviewWithoutRestorePoint)
    }
}
