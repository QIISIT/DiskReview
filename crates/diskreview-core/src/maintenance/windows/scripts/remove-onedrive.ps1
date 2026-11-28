$ErrorActionPreference = 'Stop'
$env:PSModulePath = Join-Path $PSHOME 'Modules'
$sid = '__SID__'
$uninstall = 'Software\Microsoft\Windows\CurrentVersion\Uninstall'
$userPath = "Registry::HKEY_USERS\$sid\$uninstall"
$machinePaths = @(
    "HKLM:\$uninstall",
    'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
)

function Get-OneDriveRegistration([string[]] $paths) {
    foreach ($path in $paths) {
        if (Test-Path -LiteralPath $path) {
            Get-ChildItem -LiteralPath $path | ForEach-Object {
                $item = Get-ItemProperty -LiteralPath $_.PSPath
                if ($item.DisplayName -eq 'Microsoft OneDrive') { $item }
            }
        }
    }
}

function Get-RegisteredSetup($registration, [string[]] $roots) {
    foreach ($item in $registration) {
        $match = [regex]::Match(
            [string]$item.UninstallString,
            '(?i)^\s*(?:"(?<path>[^"]+)"|(?<path>[^"]+?\.exe))\s+/uninstall(?:\s+/allusers)?\s*$'
        )
        if (!$match.Success) { continue }
        $path = [Environment]::ExpandEnvironmentVariables($match.Groups['path'].Value)
        if ($path -notmatch '^[A-Za-z]:[\\/]') { continue }
        $path = [IO.Path]::GetFullPath($path)
        foreach ($root in $roots) {
            $prefix = $root.TrimEnd('\') + '\'
            if ($path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
                $path.Substring($prefix.Length) -match '^(?:\d+(?:\.\d+){2,3}\\)?OneDriveSetup\.exe$') {
                $path
                break
            }
        }
    }
}

function Test-MicrosoftSetup([string] $path) {
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid') { return $false }
    if ($signature.SignerCertificate.Subject -notmatch '(?i)(?:^|,\s*)CN=Microsoft (?:Corporation|Windows)(?:,|$)') {
        return $false
    }
    $version = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
    if ($version.OriginalFilename -ine 'OneDriveSetup.exe' -or $version.ProductName -ne 'Microsoft OneDrive') {
        return $false
    }

    # Validate the publisher against a Microsoft root using machine trust.
    # Per-user certificate stores are writable before the UAC prompt.
    $chain = [Security.Cryptography.X509Certificates.X509Chain]::new($true)
    try {
        $chain.ChainPolicy.RevocationMode = 'NoCheck'
        $chain.ChainPolicy.VerificationFlags = 'IgnoreNotTimeValid'
        if (!$chain.Build($signature.SignerCertificate)) { return $false }
        $root = $chain.ChainElements[$chain.ChainElements.Count - 1].Certificate
        return $root.Thumbprint -in @(
            '3B1EFD3A66EA28B16697394703A72CA340A05BD5',
            '8F43288AD272F3103B6FB1428485EA3014C0BCFE'
        )
    } finally {
        $chain.Dispose()
    }
}

$staging = $null
try {
    if (!(Test-Path -LiteralPath "Registry::HKEY_USERS\$sid")) { exit 10 }
    $machine = @(Get-OneDriveRegistration $machinePaths)
    $user = @(Get-OneDriveRegistration $userPath)
    if ($machine.Count -eq 0 -and $user.Count -eq 0) { exit 3 }
    $allUsers = $machine.Count -gt 0
    if (!$allUsers -and [Security.Principal.WindowsIdentity]::GetCurrent().User.Value -ne $sid) {
        exit 10
    }

    $programFiles = [Environment]::GetFolderPath('ProgramFiles')
    $programFilesX86 = [Environment]::GetFolderPath('ProgramFilesX86')
    $system = [Environment]::SystemDirectory
    $windows = Split-Path -Parent $system
    $roots = @((Join-Path $programFiles 'Microsoft OneDrive'))
    if ($programFilesX86) { $roots += Join-Path $programFilesX86 'Microsoft OneDrive' }
    if ($allUsers) {
        $candidates = @(Get-RegisteredSetup $machine $roots)
    } else {
        $local = [Environment]::GetFolderPath('LocalApplicationData')
        $candidates = @(Get-RegisteredSetup $user @((Join-Path $local 'Microsoft\OneDrive')))
    }
    $candidates += @(
        (Join-Path $system 'OneDriveSetup.exe'),
        (Join-Path $windows 'SysWOW64\OneDriveSetup.exe')
    )

    # Execute only a verified copy in an administrator-writable directory.
    $staging = Join-Path $programFiles ('DiskReview-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $staging | Out-Null
    $setup = Join-Path $staging 'OneDriveSetup.exe'
    $found = $false
    foreach ($candidate in ($candidates | Select-Object -Unique)) {
        if (!(Test-Path -LiteralPath $candidate -PathType Leaf)) { continue }
        try {
            Copy-Item -LiteralPath $candidate -Destination $setup -Force
            if (Test-MicrosoftSetup $setup) { $found = $true; break }
        } catch {
            continue
        }
    }
    if (!$found) { exit 11 }

    $arguments = @('/uninstall')
    if ($allUsers) { $arguments += '/allusers' }
    $process = Start-Process -FilePath $setup -ArgumentList $arguments -WorkingDirectory $staging -Wait -PassThru
    if ($process.ExitCode -ne 0) { exit 12 }
    if (@(Get-OneDriveRegistration ($machinePaths + $userPath)).Count -ne 0) { exit 13 }
    exit 0
} catch {
    exit 14
} finally {
    if ($staging) {
        Remove-Item -LiteralPath (Join-Path $staging 'OneDriveSetup.exe') -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $staging -ErrorAction SilentlyContinue
    }
}
