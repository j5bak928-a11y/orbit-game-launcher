#Requires -Version 5.1
<#
.SYNOPSIS
 Finish a local-distribution folder so it holds exactly one release's upload set.
.DESCRIPTION
 Copies the MSI under its release name, moves files from older versions into
 archive/, and writes SHA256SUMS.txt for the release assets. Every path is
 resolved to an absolute path first: .NET file APIs resolve relative paths
 against the process directory, not the PowerShell location, which is how the
 v0.6.1 checksums were once computed for the wrong files.
 Nothing is deleted; older files are only moved.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Distribution,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Msi,
    [switch]$Signed
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($Version -notmatch '^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$') {
    throw "Invalid release version: $Version"
}
$dist = (Resolve-Path -LiteralPath $Distribution).Path
$msiSource = (Resolve-Path -LiteralPath $Msi).Path

Copy-Item -LiteralPath $msiSource -Destination (Join-Path $dist "Orbit-Launcher-$Version.msi") -Force

# Release asset names in upload order. Unsigned builds have no updater files.
$assets = if ($Signed) {
    @("Orbit-Launcher-Setup-$Version.exe", "Orbit-Launcher-Setup-$Version.exe.sig",
      "Orbit-Launcher-$Version.msi", "Orbit-Launcher-Portable-$Version.zip", 'latest.json')
} else {
    @("Orbit-Launcher-$Version.msi", "Orbit-Launcher-Portable-$Version.zip")
}
foreach ($name in $assets) {
    if (-not (Test-Path -LiteralPath (Join-Path $dist $name) -PathType Leaf)) {
        throw "Missing release asset: $(Join-Path $dist $name)"
    }
}

# Keep only this release's installers at the top level so a wildcard upload
# can never pick up an older build. Unsigned builds leave latest.json alone.
$keep = @($assets) + @('SHA256SUMS.txt', 'manifest.json', 'latest.json')
$archive = Join-Path $dist 'archive'
$older = @(Get-ChildItem -LiteralPath $dist -File |
    Where-Object { $_.Name -like 'Orbit-*' -and $keep -notcontains $_.Name })
if ($older.Count -gt 0) {
    New-Item -ItemType Directory -Force -Path $archive | Out-Null
    foreach ($file in $older) {
        Move-Item -LiteralPath $file.FullName -Destination (Join-Path $archive $file.Name) -Force
    }
}

# .NET hashing, not Get-FileHash: Windows PowerShell started from PowerShell 7
# inherits its module path and then cannot auto-load Microsoft.PowerShell.Utility.
function Get-Sha256Hex([string]$path) {
    $digest = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($path)
    try { [BitConverter]::ToString($digest.ComputeHash($stream)).Replace('-', '').ToLowerInvariant() }
    finally { $stream.Dispose(); $digest.Dispose() }
}
$lines = foreach ($name in $assets) {
    '{0}  {1}' -f (Get-Sha256Hex (Join-Path $dist $name)), $name
}
$sums = Join-Path $dist 'SHA256SUMS.txt'
[IO.File]::WriteAllText($sums, (($lines -join "`n") + "`n"), [Text.UTF8Encoding]::new($false))

Write-Output "Release assets for ${Version} (SHA256SUMS.txt written, $($older.Count) older file(s) moved to archive):"
foreach ($name in @($assets) + 'SHA256SUMS.txt') { Write-Output "  $(Join-Path $dist $name)" }
