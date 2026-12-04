#Requires -Version 5.1
<#
.SYNOPSIS
 Sign a built release's NSIS installer for the in-app updater, then finalize.
.DESCRIPTION
 Runs only after the build, so the signing key is never in the environment while
 tests, npm packages or Rust build scripts run. Signs the NSIS installer with the
 Tauri signer (binding the app version into the signature, as `tauri build`
 does), copies the installer and its .sig into local-distribution under their
 release names, writes latest.json for the updater, and calls
 finalize-local-distribution.ps1 -Signed (MSI copy, archive, SHA256SUMS.txt).
 The key comes from TAURI_SIGNING_PRIVATE_KEY or -PrivateKeyPath; the password
 from TAURI_SIGNING_PRIVATE_KEY_PASSWORD (empty when unset). The password is
 passed through the environment, never on the command line.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Distribution,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Nsis,
    [Parameter(Mandatory)][string]$Msi,
    [string]$PrivateKeyPath,
    [string]$Repository = 'j5bak928-a11y/orbit-game-launcher'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($Version -notmatch '^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$') { throw "Invalid release version: $Version" }
$dist = (Resolve-Path -LiteralPath $Distribution).Path
$installer = (Resolve-Path -LiteralPath $Nsis).Path
$keyFromEnv = -not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY)
if (-not $keyFromEnv -and ([string]::IsNullOrWhiteSpace($PrivateKeyPath) -or -not (Test-Path -LiteralPath $PrivateKeyPath -PathType Leaf))) {
    throw 'No updater signing key: set TAURI_SIGNING_PRIVATE_KEY or pass -PrivateKeyPath.'
}
$passwordBefore = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
if ($null -eq $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD) { $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = '' }

$signature = "$installer.sig"
Remove-Item -LiteralPath $signature -Force -ErrorAction SilentlyContinue
$signArgs = @('tauri', 'signer', 'sign', '--app-version', $Version)
if (-not $keyFromEnv) { $signArgs += @('--private-key-path', (Resolve-Path -LiteralPath $PrivateKeyPath).Path) }
try {
    & npx.cmd @signArgs $installer
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $signature)) { throw "Updater signing failed for $installer" }
} finally {
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $passwordBefore
}

$distSetup = Join-Path $dist "Orbit-Launcher-Setup-$Version.exe"
$distSig = "$distSetup.sig"
Copy-Item -LiteralPath $installer -Destination $distSetup -Force
Copy-Item -LiteralPath $signature -Destination $distSig -Force
$signatureText = (Get-Content -LiteralPath $distSig -Raw).Trim()
if ([string]::IsNullOrWhiteSpace($signatureText)) { throw "Updater signature file is empty: $distSig" }

$latest = [ordered]@{
    version = $Version
    notes = "Orbit Launcher v$Version"
    pub_date = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = [ordered]@{
        'windows-x86_64' = [ordered]@{
            signature = $signatureText
            url = "https://github.com/$Repository/releases/download/v$Version/Orbit-Launcher-Setup-$Version.exe"
        }
    }
}
[IO.File]::WriteAllText((Join-Path $dist 'latest.json'), ($latest | ConvertTo-Json -Depth 6), [Text.UTF8Encoding]::new($false))

& (Join-Path $PSScriptRoot 'finalize-local-distribution.ps1') -Distribution $dist -Version $Version -Msi $Msi -Signed
