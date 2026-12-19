[CmdletBinding()]
param([Parameter(Mandatory)][string]$StageDir)
$ErrorActionPreference = 'Stop'

# Exercise the actual staged dependencies without vcpkg or a developer FFmpeg on PATH.
$start = [System.Diagnostics.ProcessStartInfo]::new()
$start.FileName = Join-Path $StageDir 'terndock-stream.exe'
$start.WorkingDirectory = $StageDir
$start.Arguments = '--check-runtime'
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardInput = $true
$start.Environment['PATH'] = [Environment]::SystemDirectory
$child = [System.Diagnostics.Process]::Start($start)
try {
    $child.StandardInput.Close()
    if (!$child.WaitForExit(15000)) {
        $child.Kill()
        throw 'Timed out loading the staged TernDock player and its DLLs.'
    }
    if ($child.ExitCode -ne 0) {
        throw ('Staged player could not load. Exit 0x{0:X8}. Check DLL versions.' -f $child.ExitCode)
    }
    $reply = $child.StandardOutput.ReadToEnd() | ConvertFrom-Json
    if ($reply.type -ne 'runtimeReady') { throw 'Player did not acknowledge runtime check.' }
    Write-Host 'Staged TernDock player loaded with system PATH only.'
} finally {
    $child.Dispose()
}
