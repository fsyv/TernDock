param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$UpgradeTo,
    [switch]$InstallerOnly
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
$payload = 'terndock.exe', 'uninstall.exe', 'conpty/OpenConsole.exe', 'conpty/conpty.dll', 'et/win32-x64/et.exe', 'mosh/win32-x64/mosh-client.exe'
foreach ($relativePath in $payload) {
    $entry = Get-Item -LiteralPath (Join-Path $installDir $relativePath)
    if ($entry.PSIsContainer -or !$entry.Length) { throw "Missing installed release resource $relativePath" }
}
if ($registration.DisplayIcon.Trim('"') -ne $installed -or
    $registration.UninstallString.Trim('"') -ne (Join-Path $installDir 'uninstall.exe')) {
    throw 'The shell registration points outside the installed application.'
}
$programs = [Environment]::GetFolderPath('Programs')
$shell = New-Object -ComObject WScript.Shell
$shortcut = Get-ChildItem -LiteralPath $programs -Recurse -File -Filter 'TernDock.lnk' |
    Where-Object { $shell.CreateShortcut($_.FullName).TargetPath -eq $installed } |
    Select-Object -First 1
if (!$shortcut) { throw 'The installed Start Menu shortcut does not point to TernDock.' }
Write-Output "Installed TernDock $Version and verified the Windows registration, Start Menu shortcut and bundled tools."
if ($InstallerOnly) { return }

$env:TERNDOCK_INSTALLED_EXE = $installed
$env:TERNDOCK_INSTALLED_VERSION = $Version
$env:TERNDOCK_UPGRADE_VERSION = $UpgradeTo
node rust/check-windows-release.mjs
if ($LASTEXITCODE) { throw 'The installed Windows application failed acceptance.' }
if ($UpgradeTo -and (Get-ItemProperty -LiteralPath $uninstallKey).DisplayVersion -ne $UpgradeTo) {
    throw 'The installed update did not register the new version.'
}
