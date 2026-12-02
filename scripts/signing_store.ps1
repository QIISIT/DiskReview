$ErrorActionPreference = 'Stop'
$storeName = $env:DISKREVIEW_SIGNING_STORE
if ($storeName -cnotmatch '^DiskReviewSigning[0-9a-f]{32}$') {
    throw 'Invalid temporary signing store.'
}
$location = "Cert:\CurrentUser\$storeName"
if ($env:DISKREVIEW_SIGNING_STORE_CLEANUP -eq '1') {
    if (Test-Path $location) {
        Get-ChildItem $location | ForEach-Object {
            if ($_.HasPrivateKey) {
                Remove-Item -LiteralPath "$location\$($_.Thumbprint)" -DeleteKey
            } else {
                Remove-Item -LiteralPath "$location\$($_.Thumbprint)"
            }
        }
        Remove-Item -LiteralPath $location
    }
    exit
}

# Python supplies the password and certificate on the redirected stdin pipe.
$request = [Console]::In.ReadToEnd() | ConvertFrom-Json
$collection = [Security.Cryptography.X509Certificates.X509Certificate2Collection]::new()
$flags = [Security.Cryptography.X509Certificates.X509KeyStorageFlags]::UserKeySet -bor
         [Security.Cryptography.X509Certificates.X509KeyStorageFlags]::PersistKeySet
$collection.Import([Convert]::FromBase64String($request.pfx), $request.password, $flags)
$private = @($collection | Where-Object HasPrivateKey)
$store = [Security.Cryptography.X509Certificates.X509Store]::new($storeName, 'CurrentUser')
try {
    $store.Open('ReadWrite')
    $store.AddRange($collection)
    if ($private.Count -ne 1) {
        throw 'The PFX must contain exactly one private signing key.'
    }
    $sha256 = [Security.Cryptography.SHA256]::Create()
    try {
        $digest = [BitConverter]::ToString($sha256.ComputeHash($private[0].RawData)).Replace('-', '')
        @{ thumbprint = $private[0].Thumbprint; sha256 = $digest } | ConvertTo-Json -Compress
    } finally {
        $sha256.Dispose()
    }
} finally {
    $store.Dispose()
}
