<#
.SYNOPSIS
Stages the version record and notices for TernDock's native release files.
.DESCRIPTION
Pass the DLL names listed in the installer. Versions and digests are read from
the staged DLLs. FFmpeg and OpenSSL DLLs must match their local dependency roots.
The script uses the bundled licenses as input and makes no network requests.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$StageDir,
    [Parameter(Mandatory)][string]$FfmpegDir,
    [Parameter(Mandatory)][string]$OpenSslRoot,
    [Parameter(Mandatory)][string[]]$DllNames
)

$ErrorActionPreference = 'Stop'
$stage = (Get-Item -LiteralPath $StageDir).FullName
$ffmpeg = (Get-Item -LiteralPath $FfmpegDir).FullName
$openssl = (Get-Item -LiteralPath $OpenSslRoot).FullName
$project = Split-Path -Parent $PSScriptRoot
$moonlight = Join-Path $project 'crates/stream/native/moonlight-common-c'
$utf8 = [Text.UTF8Encoding]::new($false)

$ffmpegReadme = Get-Content -Raw -LiteralPath (Join-Path $ffmpeg 'README.txt')
$ffmpegBuild = [regex]::Match($ffmpegReadme, '(?m)^Version:[ \t]*(?<build>(?<release>\d+\.\d+\.\d+)-[^\r\n]+)').Groups
$ffmpegSource = [regex]::Match($ffmpegReadme, '(?m)^Source Code:[ \t]*(https://github\.com/FFmpeg/FFmpeg/commit/[\da-fA-F]{7,40})[ \t]*\r?$').Groups[1].Value
$opensslHeader = Get-Content -Raw -LiteralPath (Join-Path $openssl 'include/openssl/opensslv.h')
$opensslVersion = [regex]::Match($opensslHeader, '(?m)^#[ \t]*define[ \t]+OPENSSL_VERSION_STR[ \t]+"([^"]+)"').Groups[1].Value
$moonlightBuild = Get-Content -Raw -LiteralPath (Join-Path $project 'crates/stream/build.rs')
$moonlightRevision = [regex]::Match($moonlightBuild, '(?m)^const REVISION: &str = "([\da-f]{40})";').Groups[1].Value
if (!$ffmpegBuild['build'].Value -or !$ffmpegSource -or !$opensslVersion -or !$moonlightRevision) {
    throw 'Cannot read the FFmpeg distribution, OpenSSL header version, or pinned Moonlight revision from the local inputs.'
}

$ffmpegLicense = Get-Item -LiteralPath (Join-Path $ffmpeg 'LICENSE')
$opensslLicense = Get-Item -LiteralPath (Join-Path $openssl 'share/openssl/copyright')
$moonlightLicensePaths = [ordered]@{
    'Moonlight Common-C' = 'LICENSE.txt'
    'ENet' = 'enet/LICENSE'
    'NanoRS' = 'nanors/LICENSE'
}
$moonlightLicenses = @(foreach ($name in $moonlightLicensePaths.Keys) {
    $source = Get-Item -LiteralPath (Join-Path $moonlight $moonlightLicensePaths[$name])
    [pscustomobject]@{ name = $name; source = $source }
})
foreach ($license in @($ffmpegLicense, $opensslLicense) + @($moonlightLicenses.source)) {
    if ($license.PSIsContainer -or !$license.Length) { throw "Expected a non-empty license file at $($license.FullName)." }
}

$seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$dlls = @(foreach ($name in $DllNames) {
    if ($name -notmatch '\A[A-Za-z][A-Za-z0-9_-]*\.dll\z' -or !$seen.Add($name)) {
        throw "Expected each packaged DLL name once. Invalid or duplicate entry: $name"
    }
    $file = Get-Item -LiteralPath (Join-Path $stage $name)
    if ($file.PSIsContainer -or !$file.Length) { throw "Expected a staged DLL at $($file.FullName)." }

    $dependencyRoot = $null
    $expectedProductVersion = $null
    switch -Regex ($name) {
        '^(avcodec|avutil|swscale|swresample)-\d+\.dll$' {
            $component = 'ffmpeg'
            $dependencyRoot = $ffmpeg
            $expectedProductVersion = $ffmpegBuild['build'].Value
        }
        '^lib(crypto|ssl)-3-x64\.dll$' {
            $component = 'openssl'
            $dependencyRoot = $openssl
            $expectedProductVersion = $opensslVersion
        }
        '^(msvcp140|vcruntime140|vcruntime140_1)\.dll$' {
            $component = 'visual_cpp_redistributable'
        }
        default { throw "No native dependency provenance is defined for staged file $name." }
    }
    $digest = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
    if ($dependencyRoot) {
        $sourceDll = Join-Path $dependencyRoot "bin/$name"
        if ($digest -ne (Get-FileHash -LiteralPath $sourceDll -Algorithm SHA256).Hash) {
            throw "The staged $name differs from its declared local dependency at $sourceDll."
        }
    }
    $version = [Diagnostics.FileVersionInfo]::GetVersionInfo($file.FullName)
    if (!$version.FileVersion -or !$version.ProductVersion -or
        ($expectedProductVersion -and $version.ProductVersion -cne $expectedProductVersion)) {
        throw "The staged $name does not report the expected dependency version."
    }
    [ordered]@{
        name = $file.Name
        component = $component
        file_version = $version.FileVersion
        product_version = $version.ProductVersion
        sha256 = $digest
        bytes = $file.Length
    }
})

$ffmpegLicenseName = 'FFmpeg-LICENSE.txt'
$opensslLicenseName = 'OpenSSL-LICENSE.txt'
$moonlightLicenseName = 'MoonlightCommon-C-LICENSE.txt'
Copy-Item -LiteralPath $ffmpegLicense.FullName -Destination (Join-Path $stage $ffmpegLicenseName) -Force
Copy-Item -LiteralPath $opensslLicense.FullName -Destination (Join-Path $stage $opensslLicenseName) -Force

# Keep the statically linked components' license text together in a single staged file.
$moonlightNotice = [IO.MemoryStream]::new()
try {
    foreach ($license in $moonlightLicenses) {
        $label = $utf8.GetBytes("`r`n--- $($license.name) ---`r`n`r`n")
        $bytes = [IO.File]::ReadAllBytes($license.source.FullName)
        $moonlightNotice.Write($label, 0, $label.Length)
        $moonlightNotice.Write($bytes, 0, $bytes.Length)
    }
    [IO.File]::WriteAllBytes((Join-Path $stage $moonlightLicenseName), $moonlightNotice.ToArray())
} finally {
    $moonlightNotice.Dispose()
}

$distribution = "https://github.com/GyanD/codexffmpeg/releases/tag/$($ffmpegBuild['release'].Value)"
if ($ffmpegBuild['build'].Value -eq '8.1.2-terndock') {
    $distribution = 'https://ffmpeg.org/releases/ffmpeg-8.1.2.tar.xz'
}
$report = [ordered]@{
    schema_version = 1
    ffmpeg = [ordered]@{
        distribution_version = $ffmpegBuild['build'].Value
        distribution_url = $distribution
        source_url = $ffmpegSource
        license_file = $ffmpegLicenseName
        license_sha256 = (Get-FileHash -LiteralPath $ffmpegLicense.FullName -Algorithm SHA256).Hash
    }
    openssl = [ordered]@{
        version = $opensslVersion
        source_url = "https://github.com/openssl/openssl/tree/openssl-$opensslVersion"
        license_file = $opensslLicenseName
        license_sha256 = (Get-FileHash -LiteralPath $opensslLicense.FullName -Algorithm SHA256).Hash
    }
    moonlight_common_c = [ordered]@{
        source_revision = $moonlightRevision
        source_url = "https://github.com/skyhua0224/moonlight-common-c/tree/$moonlightRevision"
        linkage = 'static'
        license_file = $moonlightLicenseName
        license_sha256 = (Get-FileHash -LiteralPath (Join-Path $stage $moonlightLicenseName) -Algorithm SHA256).Hash
        vendored_licenses = @(foreach ($license in $moonlightLicenses) {
            [ordered]@{
                name = $license.name
                source_path = $moonlightLicensePaths[$license.name]
                sha256 = (Get-FileHash -LiteralPath $license.source.FullName -Algorithm SHA256).Hash
            }
        })
    }
    visual_cpp_redistributable = [ordered]@{
        documentation_url = 'https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files'
    }
    dlls = $dlls
}
[IO.File]::WriteAllText((Join-Path $stage 'DependencyVersions.json'), ($report | ConvertTo-Json -Depth 6) + "`n", $utf8)
