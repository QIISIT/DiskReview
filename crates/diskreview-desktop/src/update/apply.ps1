$ErrorActionPreference = 'Stop'
$exe = $env:DISKREVIEW_UPDATE_EXE
$payload = $env:DISKREVIEW_UPDATE_PACKAGE
$folder = [IO.Path]::GetDirectoryName($exe)
$stage = [IO.Path]::GetDirectoryName($payload)
$outcome = 'failed'
$mutex = [Threading.Mutex]::new($false, 'Local\DiskReviewUpdate')
$ownsMutex = $false
$incoming = $null
$backup = $null

$setupBackup = $null
$failedSetup = $null

function Copy-Installation($source, $copy) {
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($source)
    while ($pending.Count -gt 0) {
        $directory = $pending.Pop()
        $item = Get-Item -LiteralPath $directory -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "A reparse point prevents a safe installation backup: $directory"
        }
        foreach ($entry in Get-ChildItem -LiteralPath $directory -Force) {
            if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "A reparse point prevents a safe installation backup: $($entry.FullName)"
            }
            if ($entry.PSIsContainer) { $pending.Push($entry.FullName) }
        }
    }
    Copy-Item -LiteralPath $source -Destination $copy -Recurse -Force
}

try {
    $parent = Get-Process -Id ([int]$env:DISKREVIEW_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($null -ne $parent) { Wait-Process -InputObject $parent -Timeout 60 }
    try {
        $ownsMutex = $mutex.WaitOne(0)
    } catch [Threading.AbandonedMutexException] {
        $ownsMutex = $true
    }
    if (!$ownsMutex) { throw 'Another DiskReview update is in progress' }
    if ((Get-FileHash -LiteralPath $payload -Algorithm SHA256).Hash -ne $env:DISKREVIEW_UPDATE_HASH) {
        throw 'Invalid update checksum'
    }
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $env:DISKREVIEW_UPDATE_ORIGINAL) {
        throw 'The active installation has changed'
    }
    if ($env:DISKREVIEW_UPDATE_KIND -eq 'setup') {
        $parentFolder = [IO.Path]::GetDirectoryName($folder)
        $token = [guid]::NewGuid().ToString('N')
        $setupBackup = Join-Path $parentFolder ".diskreview-update-$token.previous"
        $failedSetup = Join-Path $parentFolder ".diskreview-update-$token.failed"
        Copy-Installation $folder $setupBackup
        $oldExe = Join-Path $setupBackup ([IO.Path]::GetFileName($exe))
        if ((Get-FileHash -LiteralPath $oldExe -Algorithm SHA256).Hash -ne $env:DISKREVIEW_UPDATE_ORIGINAL) {
            throw 'The installation changed while taking its backup'
        }
        try {
            # NSIS reads /D as the unquoted final argument, including spaces.
            $process = Start-Process -FilePath $payload -WorkingDirectory $stage -ArgumentList ("/S /D=" + $folder) -PassThru -Wait
            if ($process.ExitCode -ne 0 -or ![IO.File]::Exists($exe)) {
                throw "DiskReview Setup returned $($process.ExitCode)"
            }
        } catch {
            $setupError = $_
            if ([IO.Directory]::Exists($folder)) {
                [IO.Directory]::Move($folder, $failedSetup)
            }
            # Same-volume renames preserve both trees if recovery is interrupted.
            [IO.Directory]::Move($setupBackup, $folder)
            if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $env:DISKREVIEW_UPDATE_ORIGINAL) {
                throw 'The restored executable did not pass verification'
            }
            $outcome = 'restored'
            throw $setupError
        }
    } else {
        $incoming = Join-Path $folder ('.diskreview-' + [guid]::NewGuid().ToString('N') + '.exe')
        $backup = "$incoming.previous"
        [IO.File]::Copy($payload, $incoming)
        try {
            [IO.File]::Replace($incoming, $exe, $backup)
        } catch {
            if ([IO.File]::Exists($backup)) {
                if (![IO.File]::Exists($exe)) { [IO.File]::Move($backup, $exe) }
                throw
            }
            # Use same-volume renames when a portable filesystem cannot replace files.
            [IO.File]::Move($exe, $backup)
            try {
                [IO.File]::Move($incoming, $exe)
            } catch {
                [IO.File]::Move($backup, $exe)
                throw
            }
        }
    }
    $outcome = 'ok'
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
} finally {
    if ($ownsMutex) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
    if ($null -ne $incoming) { Remove-Item -LiteralPath $incoming -Force -ErrorAction SilentlyContinue }
    if ($outcome -eq 'ok' -and $null -ne $setupBackup) {
        Remove-Item -LiteralPath $setupBackup -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($outcome -eq 'ok' -and $null -ne $backup) {
        Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $payload -Force -ErrorAction SilentlyContinue
    try { [IO.Directory]::Delete($stage) } catch { }
}
try {
    $notice = Join-Path $folder '.diskreview-update-result'
    [IO.File]::Delete($notice)
    [IO.File]::WriteAllText($notice, $outcome)
} catch {
    Write-Error -ErrorRecord $_ -ErrorAction Continue
}
$requestedRestart = $env:DISKREVIEW_UPDATE_RESTART -eq '1'
if ($outcome -eq 'restored' -or ($requestedRestart -and ($outcome -eq 'ok' -or
        ([IO.File]::Exists($exe) -and (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -eq $env:DISKREVIEW_UPDATE_ORIGINAL)))) {
    Start-Process -FilePath $exe -WorkingDirectory $folder
}
