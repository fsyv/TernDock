param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$UpgradeTo
)
$ErrorActionPreference = 'Stop'

$setup = (Resolve-Path -LiteralPath "release/windows-x64/TernDock_$($Version)_x64-setup.exe").Path
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\TernDock'
$installed = Join-Path $installDir 'terndock.exe'
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\TernDock'
if (Get-Process -Name terndock -ErrorAction SilentlyContinue) { throw 'Exit TernDock before testing the installer.' }
$installer = Start-Process -FilePath $setup -ArgumentList '/S',"/D=$installDir" -PassThru -WindowStyle Hidden
if (!$installer.WaitForExit(90000) -or $installer.ExitCode) { throw 'Windows NSIS installation failed.' }
$registration = Get-ItemProperty -LiteralPath $uninstallKey
$file = Get-Item -LiteralPath $installed
if ($registration.DisplayName -ne 'TernDock' -or $registration.DisplayVersion -ne $Version -or
    $file.VersionInfo.ProductName -ne 'TernDock' -or $file.VersionInfo.ProductVersion -ne $Version) {
    throw 'Installed product or version does not match the release.'
}
$env:TERNDOCK_INSTALLED_EXE = $installed
$env:TERNDOCK_INSTALLED_VERSION = $Version
$env:TERNDOCK_UPGRADE_VERSION = $UpgradeTo
node rust/check-windows-release.mjs
if ($LASTEXITCODE) { throw 'The installed Windows application failed acceptance.' }
if ($UpgradeTo -and (Get-ItemProperty -LiteralPath $uninstallKey).DisplayVersion -ne $UpgradeTo) {
    throw 'The installed update did not register the new version.'
}
