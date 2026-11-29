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
        # NSIS reads /D as the unquoted final argument, including spaces.
        $process = Start-Process -FilePath $payload -WorkingDirectory $stage -ArgumentList ("/S /D=" + $folder) -PassThru -Wait
        if ($process.ExitCode -ne 0) { throw "DiskReview Setup returned $($process.ExitCode)" }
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
if ($env:DISKREVIEW_UPDATE_RESTART -eq '1') {
    Start-Process -FilePath $exe -WorkingDirectory $folder
}
