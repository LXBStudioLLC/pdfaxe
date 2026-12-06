# Writes the three winget manifest files for a PDFAxe release, from the
# signed MSI that was published with it.
#
#   .\ci\winget-manifest.ps1 -MsiPath .\pdfaxe-app-0.3.0-x86_64.msi
#
# The version, the product code and the SHA-256 are read from the MSI itself,
# so the manifest cannot disagree with the installer. Nothing is submitted:
# the script only writes files and tells you how to check them.
#
# Submitting is a person's decision (it needs a GitHub account and agreeing to
# Microsoft's contributor terms):
#   1. winget validate --manifest <OutDir>
#   2. winget install --manifest <OutDir>     (try it on a clean machine)
#   3. copy <OutDir> into a fork of microsoft/winget-pkgs as
#      manifests/l/LXBStudio/PDFAxe/<version>/ and open a pull request.
#
# ASCII only: Windows PowerShell 5.1 reads BOM-less scripts as ANSI.
param(
    [Parameter(Mandatory = $true)][string]$MsiPath,
    [string]$OutDir,
    # Release date as yyyy-MM-dd; today when omitted.
    [string]$ReleaseDate
)
$ErrorActionPreference = "Stop"

$msi = Get-Item -LiteralPath $MsiPath
if ($msi.Extension -ne ".msi") { throw "$MsiPath is not an MSI" }

function Get-MsiProperty([string]$Path, [string]$Name) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    # 0 = open read-only. Nothing in the package is run.
    $db = $installer.GetType().InvokeMember("OpenDatabase", "InvokeMethod", $null, $installer, @($Path, 0))
    $query = "SELECT ``Value`` FROM ``Property`` WHERE ``Property`` = '$Name'"
    $view = $db.GetType().InvokeMember("OpenView", "InvokeMethod", $null, $db, @($query))
    [void]$view.GetType().InvokeMember("Execute", "InvokeMethod", $null, $view, $null)
    $record = $view.GetType().InvokeMember("Fetch", "InvokeMethod", $null, $view, $null)
    $value = if ($record) { $record.GetType().InvokeMember("StringData", "GetProperty", $null, $record, 1) } else { $null }
    [void]$view.GetType().InvokeMember("Close", "InvokeMethod", $null, $view, $null)
    foreach ($o in $record, $view, $db, $installer) {
        if ($o) { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($o) }
    }
    return $value
}

$version = Get-MsiProperty $msi.FullName "ProductVersion"
$productCode = Get-MsiProperty $msi.FullName "ProductCode"
$upgradeCode = Get-MsiProperty $msi.FullName "UpgradeCode"
$productName = Get-MsiProperty $msi.FullName "ProductName"
$manufacturer = Get-MsiProperty $msi.FullName "Manufacturer"
if (-not $version -or -not $productCode) { throw "could not read the version and product code from $($msi.Name)" }
if ($productName -ne "PDFAxe") { throw "$($msi.Name) is not a PDFAxe installer (it says '$productName')" }

# A manifest for an installer that is not validly signed must never exist.
$signature = Get-AuthenticodeSignature -LiteralPath $msi.FullName
if ($signature.Status -ne "Valid") {
    throw "$($msi.Name) is not validly signed (status: $($signature.Status)). Use the MSI from the releases page."
}

$sha = (Get-FileHash -LiteralPath $msi.FullName -Algorithm SHA256).Hash.ToUpper()
if (-not $ReleaseDate) { $ReleaseDate = Get-Date -Format "yyyy-MM-dd" }
if (-not $OutDir) { $OutDir = Join-Path (Get-Location) "winget\$version" }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$id = "LXBStudio.PDFAxe"
$schema = "1.10.0"
$url = "https://github.com/LXBStudioLLC/pdfaxe/releases/download/v$version/$($msi.Name)"

$versionFile = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.version.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $version
DefaultLocale: en-US
ManifestType: version
ManifestVersion: $schema
"@

$installerFile = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.installer.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $version
MinimumOSVersion: 10.0.17763.0
InstallerType: wix
Scope: user
InstallModes:
- interactive
- silent
- silentWithProgress
UpgradeBehavior: install
Commands:
- pdfaxe
FileExtensions:
- pdf
ReleaseDate: $ReleaseDate
AppsAndFeaturesEntries:
- DisplayName: PDFAxe
  Publisher: $manufacturer
  ProductCode: '$productCode'
  UpgradeCode: '$upgradeCode'
Installers:
- Architecture: x64
  InstallerUrl: $url
  InstallerSha256: $sha
  ProductCode: '$productCode'
ManifestType: installer
ManifestVersion: $schema
"@

$localeFile = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.defaultLocale.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $version
PackageLocale: en-US
Publisher: $manufacturer
PublisherUrl: https://lxb-studio.com
PublisherSupportUrl: https://github.com/LXBStudioLLC/pdfaxe/issues
PackageName: PDFAxe
PackageUrl: https://pdfaxe.app
License: AGPL-3.0-or-later
LicenseUrl: https://github.com/LXBStudioLLC/pdfaxe/blob/main/LICENSE
Copyright: Copyright (c) 2026 LXB Studio LLC
ShortDescription: A PDF editor that never uploads your files - edit text, fill forms, sign, redact, merge.
Description: |-
  PDFAxe is a native Windows PDF editor written entirely in Rust. It contains no network code: files cannot leave the machine, and there is no account, licence key or telemetry.
  It edits text in place (same font, same position), fills and flattens forms, adds text, drawn signatures and pictures, redacts by destroying the covered content, merges, extracts, reorders and rotates pages, adds watermarks and page numbers, and strips metadata. The same engine is available as a command-line program, pdfaxe.
Moniker: pdfaxe
Tags:
- pdf
- pdf-editor
- redaction
- pdf-forms
- merge
- offline
- privacy
- open-source
- rust
ReleaseNotesUrl: https://github.com/LXBStudioLLC/pdfaxe/releases/tag/v$version
ManifestType: defaultLocale
ManifestVersion: $schema
"@

# winget wants UTF-8 without a byte-order mark.
$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText((Join-Path $OutDir "$id.yaml"), ($versionFile -replace "`r`n", "`n") + "`n", $utf8)
[IO.File]::WriteAllText((Join-Path $OutDir "$id.installer.yaml"), ($installerFile -replace "`r`n", "`n") + "`n", $utf8)
[IO.File]::WriteAllText((Join-Path $OutDir "$id.locale.en-US.yaml"), ($localeFile -replace "`r`n", "`n") + "`n", $utf8)

Write-Host "PDFAxe $version"
Write-Host "  product code  $productCode"
Write-Host "  sha256        $sha"
Write-Host "  signed by     $($signature.SignerCertificate.Subject)"
Write-Host "  manifests in  $OutDir"
Write-Host ""
Write-Host "Check them:  winget validate --manifest `"$OutDir`""
Write-Host "Try them:    winget install --manifest `"$OutDir`""
