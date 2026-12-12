param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+(\.\d+)?$')][string]$Version,
    [string]$UpgradeTo,
    [switch]$InstallerOnly
)
$ErrorActionPreference = 'Stop'

$source = if ($env:TERNDOCK_CANDIDATE_DIR) { $env:TERNDOCK_CANDIDATE_DIR } else { 'release/windows-x64' }
$setup = (Resolve-Path -LiteralPath (Join-Path $source "TernDock_$($Version)_x64-setup.exe")).Path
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
if ([version]::Parse($Version).Revision -ge 0) {
    foreach ($binary in @($file, (Get-Item -LiteralPath $setup))) {
        $info = $binary.VersionInfo
        if ($info.FileVersion -ne $Version -or $info.ProductVersion -ne $Version -or
            $info.ProductVersionRaw -ne [version]$Version -or $info.FileVersionRaw -ne [version]$Version) {
            throw "Expected Windows version $Version on $($binary.FullName)"
        }
    }
}
$payload = 'terndock.exe', 'uninstall.exe', 'conpty/OpenConsole.exe', 'conpty/conpty.dll', 'et/win32-x64/et.exe', 'mosh/win32-x64/mosh-client.exe'
$payload += 'sunshine/terndock-stream.exe', 'sunshine/THIRD_PARTY_NOTICES.md', 'sunshine/DependencyVersions.json'
$dependencies = Get-Content -Raw -LiteralPath (Join-Path $installDir 'sunshine/DependencyVersions.json') | ConvertFrom-Json
foreach ($dll in $dependencies.dlls) {
    $actual = Get-FileHash -LiteralPath (Join-Path $installDir "sunshine/$($dll.name)") -Algorithm SHA256
    if ($actual.Hash -ne $dll.sha256) { throw "Invalid Sunshine dependency $($dll.name)" }
}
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
