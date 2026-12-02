$ErrorActionPreference = 'Stop'
$fixture = Join-Path ([IO.Path]::GetTempPath()) ("diskreview-rollback " + [guid]::NewGuid())
try {
    $folder = Join-Path $fixture 'Installed App'
    $stage = Join-Path $fixture 'Staging'
    New-Item -ItemType Directory -Path $fixture | Out-Null
    New-Item -ItemType Directory -Path $folder, $stage | Out-Null
    $exe = Join-Path $folder 'DiskReview.exe'
    $payload = Join-Path $stage 'payload.exe'
    [IO.File]::WriteAllText($exe, 'old executable')
    [IO.File]::WriteAllText($payload, 'fixture installer')
    $settings = Join-Path $folder 'user settings.txt'
    [IO.File]::WriteAllText($settings, 'preserve me')
    $observed = @{ installerStarted = $false; restarted = $false }

    function Start-Process {
        param([string]$FilePath, [string]$WorkingDirectory, [string]$ArgumentList, [switch]$Wait, [switch]$PassThru)
        if ($FilePath -eq $payload) {
            $observed.installerStarted = $true
            [IO.File]::WriteAllText($exe, 'partially installed')
            [IO.File]::Delete($settings)
            [IO.File]::WriteAllText((Join-Path $folder 'new-only.txt'), 'preserve failed output')
            return [pscustomobject]@{ ExitCode = 7 }
        }
        if ($FilePath -eq $exe -and (Get-Content -LiteralPath $exe -Raw) -eq 'old executable') {
            $observed.restarted = $true
        } else {
            throw "Unexpected restart: $FilePath"
        }
    }
    $env:DISKREVIEW_UPDATE_EXE = $exe
    $env:DISKREVIEW_UPDATE_PACKAGE = $payload
    $env:DISKREVIEW_UPDATE_HASH = (Get-FileHash -LiteralPath $payload).Hash
    $env:DISKREVIEW_UPDATE_ORIGINAL = (Get-FileHash -LiteralPath $exe).Hash
    $env:DISKREVIEW_UPDATE_PID = '2147483647'
    $env:DISKREVIEW_UPDATE_RESTART = '0'
    $env:DISKREVIEW_UPDATE_KIND = 'setup'
    & "$PSScriptRoot/../crates/diskreview-desktop/src/update/apply.ps1"

    if (!$observed.installerStarted -or !$observed.restarted) { throw 'The old version was not restarted after a failed silent setup' }
    if ((Get-Content -LiteralPath $settings -Raw) -ne 'preserve me') { throw 'User file was not restored' }
    if (Test-Path -LiteralPath (Join-Path $folder 'new-only.txt')) { throw 'Mixed installation remained active' }
    if ((Get-Content -LiteralPath (Join-Path $folder '.diskreview-update-result') -Raw) -ne 'restored') { throw 'Missing rollback result' }
    $failed = @(Get-ChildItem -LiteralPath $fixture -Directory -Filter '*.failed')
    if ($failed.Count -ne 1 -or !(Test-Path -LiteralPath (Join-Path $failed[0].FullName 'new-only.txt'))) {
        throw 'The partial installer output was lost'
    }
} finally {
    if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture -Recurse -Force }
}
