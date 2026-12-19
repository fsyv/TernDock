[CmdletBinding()]
param(
    [string]$OpenSslRoot = $env:DESKFERRY_OPENSSL_ROOT,
    [string]$VisualCppRuntimeDir
)

$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
if (!$OpenSslRoot) {
    $vcpkg = if ($env:VCPKG_ROOT) { $env:VCPKG_ROOT } else { $env:VCPKG_INSTALLATION_ROOT }
    if (!$vcpkg) { throw 'Install openssl:x64-windows with vcpkg and set VCPKG_ROOT.' }
    $OpenSslRoot = Join-Path $vcpkg 'installed\x64-windows'
}
$crypto = Join-Path $OpenSslRoot 'bin\libcrypto-3-x64.dll'
if (-not (Test-Path -LiteralPath $crypto)) {
    throw 'Set DESKFERRY_OPENSSL_ROOT to the OpenSSL x64 installation used for the stream build.'
}
if ([string]::IsNullOrWhiteSpace($VisualCppRuntimeDir)) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $visualStudio = & $vswhere -latest -requires Microsoft.VisualStudio.Component.VC.Redist.14.Latest -property installationPath | Select-Object -First 1
    if ($visualStudio) {
        $redist = Join-Path $visualStudio 'VC\Redist\MSVC'
        $VisualCppRuntimeDir = Get-ChildItem -LiteralPath $redist -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object {
                $runtimeDir = Join-Path $_.FullName 'x64'
                if (Test-Path -LiteralPath $runtimeDir) {
                    Get-ChildItem -LiteralPath $runtimeDir -Directory -Filter 'Microsoft.VC*.CRT'
                }
            } | Select-Object -First 1 -ExpandProperty FullName
    }
}
$runtimeDlls = 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll'
foreach ($name in $runtimeDlls) {
    if (!$VisualCppRuntimeDir -or !(Test-Path -LiteralPath (Join-Path $VisualCppRuntimeDir $name))) {
        throw "Provide -VisualCppRuntimeDir with the x64 Microsoft C++ redist containing $name."
    }
}

$ffmpegDir = $env:TERNDOCK_FFMPEG_DIR
if (!$ffmpegDir) { $ffmpegDir = $env:DESKFERRY_FFMPEG_DIR }
if (!$ffmpegDir) {
    & (Join-Path $PSScriptRoot 'prepare-native.ps1')
    $ffmpegDir = Join-Path $project '.deps\ffmpeg-8.1.2-full_build-shared'
}
$env:CARGO_TARGET_DIR = Join-Path $project 'target'
$env:DESKFERRY_FFMPEG_DIR = $ffmpegDir
$env:DESKFERRY_OPENSSL_ROOT = $OpenSslRoot
$runtime = $env:TERNDOCK_FFMPEG_RUNTIME
if (!$runtime) { $runtime = $ffmpegDir }

Push-Location -LiteralPath $project
$stage = $null
try {
    & cargo build --locked --release --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed with code $LASTEXITCODE" }
    # Tauri includes the entire bundle directory. Validate this build in isolation first.
    $targetDir = Get-Item -LiteralPath $env:CARGO_TARGET_DIR
    if ($targetDir.LinkType) { throw "Expected a local target directory under $project." }
    $target = $targetDir.FullName
    $bundle = Join-Path $target 'bundle'
    $stage = (New-Item -ItemType Directory -Path (Join-Path $target "stage-$([guid]::NewGuid())")).FullName
    $ffmpegDlls = 'avcodec-62.dll', 'avutil-60.dll', 'swscale-9.dll', 'swresample-6.dll'
    Copy-Item -LiteralPath (Join-Path $project 'target\x86_64-pc-windows-msvc\release\terndock-stream.exe') -Destination $stage -Force
    foreach ($name in $ffmpegDlls) {
        Copy-Item -LiteralPath (Join-Path $runtime "bin\$name") -Destination $stage -Force
    }
    foreach ($name in $runtimeDlls) {
        Copy-Item -LiteralPath (Join-Path $VisualCppRuntimeDir $name) -Destination $stage -Force
    }
    Copy-Item -LiteralPath $crypto,(Join-Path $project 'THIRD_PARTY_NOTICES.md') -Destination $stage -Force
    $dllNames = $ffmpegDlls + 'libcrypto-3-x64.dll' + $runtimeDlls
    & (Join-Path $PSScriptRoot 'stage-native-notices.ps1') -StageDir $stage -FfmpegDir $runtime `
        -OpenSslRoot $OpenSslRoot -DllNames $dllNames

    & (Join-Path $PSScriptRoot 'verify-player.ps1') -StageDir $stage

    if (!(Test-Path -LiteralPath $bundle)) {
        New-Item -ItemType Directory -Path $bundle | Out-Null
    }
    $destination = Get-Item -LiteralPath $bundle -Force
    if ($destination.Parent.FullName -ne $target -or $destination.LinkType) {
        throw "Expected a local bundle directory under $target."
    }
    $files = Get-ChildItem -LiteralPath $stage -Force
    $extras = Get-ChildItem -LiteralPath $bundle -Force | Where-Object {
        $_.PSIsContainer -or $_.LinkType -or $_.Name -notin $files.Name
    }
    if ($extras) {
        # Keep unrecognized files outside the installer, including any locally supplied DLLs.
        $saved = (New-Item -ItemType Directory -Path (Join-Path $target "bundle-previous-$([guid]::NewGuid())")).FullName
        Write-Warning "Preserving previous bundle extras in $saved."
        foreach ($item in $extras) {
            Move-Item -LiteralPath $item.FullName -Destination $saved
        }
    }
    foreach ($file in $files) {
        Move-Item -LiteralPath $file.FullName -Destination $bundle -Force
    }
} finally {
    if ($stage -and (Split-Path -Parent (Resolve-Path -LiteralPath $stage).Path) -eq $target) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
    Pop-Location
}
