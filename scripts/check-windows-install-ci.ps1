# Exercise both install paths and removal only in a fresh GitHub-hosted VM.
param(
    [Parameter(Mandatory)][ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$')][string]$Version
)
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:GITHUB_REPOSITORY -cne 'fsyv/TernDock' -or $env:TERNDOCK_CANDIDATE_DIR -or
    (Get-Location).Path -ne $env:GITHUB_WORKSPACE) {
    throw 'This check requires a fresh GitHub-hosted Windows runner.'
}
$event = Get-Content -Raw -LiteralPath $env:GITHUB_EVENT_PATH | ConvertFrom-Json
$testPush = $env:GITHUB_EVENT_NAME -ceq 'push' -and $env:GITHUB_REF -ceq 'refs/heads/codex/windows' -and
    $env:GITHUB_WORKFLOW_REF -ceq 'fsyv/TernDock/.github/workflows/check-windows-install.yml@refs/heads/codex/windows' -and
    $event.head_commit.message.Contains("[windows-install v$Version]")
$release = $env:GITHUB_WORKFLOW_REF -ceq "fsyv/TernDock/.github/workflows/release-windows.yml@$env:GITHUB_REF" -and (
    ($env:GITHUB_EVENT_NAME -ceq 'push' -and $env:GITHUB_REF -ceq "refs/tags/v$Version") -or
    ($env:GITHUB_EVENT_NAME -ceq 'workflow_dispatch' -and $env:GITHUB_REF -ceq 'refs/heads/main' -and
        $event.inputs.release_tag -ceq "v$Version")
)
if (!$testPush -and !$release) { throw 'Unexpected workflow, source ref or installer version.' }

$directory = Join-Path $env:LOCALAPPDATA 'Programs\TernDock'
$executable = Join-Path $directory 'terndock.exe'
$uninstaller = Join-Path $directory 'uninstall.exe'
$key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\TernDock'
$programs = [Environment]::GetFolderPath('Programs')
$desktop = [Environment]::GetFolderPath('DesktopDirectory')

function Test-TernDockFootprint {
    if ((Test-Path -LiteralPath $directory) -or (Test-Path -LiteralPath "HKCU:\$key") -or
        (Test-Path -LiteralPath "HKLM:\$key") -or
        (Get-Process -Name terndock,terndock-stream -ErrorAction SilentlyContinue)) {
        return $true
    }
    if ($desktop -and (Test-Path -LiteralPath (Join-Path $desktop 'TernDock.lnk'))) { return $true }
    return [bool](Get-ChildItem -LiteralPath $programs -Recurse -File -Force -Filter 'TernDock.lnk')
}

function Test-InstalledTernDock {
    & "$PSScriptRoot/check-windows-install.ps1" -Version $Version -InstallerOnly
    if (Test-Path -LiteralPath (Join-Path $directory 'copilot')) {
        throw 'The Windows installer must not bundle GitHub Copilot CLI.'
    }
    $metadata = Get-Content -Raw -LiteralPath (Join-Path $directory 'sunshine/DependencyVersions.json') | ConvertFrom-Json
    $decoders = @($metadata.dlls | Where-Object component -eq 'ffmpeg')
    $size = ($decoders | Measure-Object -Property bytes -Sum).Sum
    if ($metadata.ffmpeg.distribution_version -ne '8.1.2-terndock' -or $decoders.Count -ne 4 -or $size -gt 16MB) {
        throw "Unexpected Windows playback runtime: $($metadata.ffmpeg.distribution_version), $size bytes."
    }
    node rust/check-desktop-stdio.mjs $executable
    if ($LASTEXITCODE) { throw 'Installed desktop MCP stdio test failed.' }
}

# The uninstaller retains app data and the preferred install location by
# default. Their presence at the start would still invalidate a fresh install.
if ((Test-TernDockFootprint) -or (Test-Path -LiteralPath 'HKCU:\Software\TernDock\TernDock') -or
    (Test-Path -LiteralPath (Join-Path $env:APPDATA 'app.terndock.desktop')) -or
    (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'app.terndock.desktop'))) {
    throw 'Expected a clean VM. Refusing to touch an existing installation.'
}
Test-InstalledTernDock

# A silent no-op can return success on the second invocation. Make the
# timestamp of one installed resource stale and require NSIS to refresh it.
$notice = Join-Path $directory 'sunshine\THIRD_PARTY_NOTICES.md'
$hash = (Get-FileHash -LiteralPath $notice).Hash
$stale = [datetime]::new(2001, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
[IO.File]::SetLastWriteTimeUtc($notice, $stale)
Test-InstalledTernDock
if ([IO.File]::GetLastWriteTimeUtc($notice) -le $stale -or (Get-FileHash -LiteralPath $notice).Hash -ne $hash) {
    throw 'The same-version installer failed to restore the bundled resource.'
}
Write-Output 'Verified same-version overwrite and installed MCP.'

# NSIS can delegate removal to a temporary copy. Wait for the footprint as
# well as the parent process. Do not delete leftovers to make a test pass.
$process = Start-Process -FilePath $uninstaller -ArgumentList '/S' -PassThru -WindowStyle Hidden
if (!$process.WaitForExit(90000) -or $process.ExitCode) { throw 'Silent uninstall failed.' }
$deadline = [datetime]::UtcNow.AddSeconds(45)
while (Test-TernDockFootprint) {
    if ([datetime]::UtcNow -ge $deadline) {
        throw 'Uninstall left program files, a process, uninstall registration or shortcuts behind.'
    }
    Start-Sleep -Milliseconds 500
}
Write-Output 'Verified removal of program files, uninstall registration and shortcuts.'
