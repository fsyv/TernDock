$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$project = Split-Path -Parent $PSScriptRoot
$dependencyDir = Join-Path $project '.deps'
$version = 'ffmpeg-8.1.2-full_build-shared'
$sdk = Join-Path $dependencyDir $version
if (Test-Path -LiteralPath (Join-Path $sdk 'include\libavcodec\avcodec.h')) {
    return
}

New-Item -ItemType Directory -Path $dependencyDir -Force | Out-Null
$name = $version + '.zip'
$archive = Join-Path $dependencyDir $name
if (-not (Test-Path -LiteralPath $archive)) {
    $partial = $archive + '.part'
    $releaseUri = "https://github.com/GyanD/codexffmpeg/releases/download/8.1.2/$name"
    & curl.exe -fL --retry 2 --output $partial $releaseUri
    if ($LASTEXITCODE -ne 0) {
        throw "FFmpeg download failed with curl code $LASTEXITCODE"
    }
    Move-Item -LiteralPath $partial -Destination $archive -Force
}

$expected = '274923C68904A9B76C73B908F57923DAFBA81155856CD742138515DED570D066'
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) {
    throw "FFmpeg download did not match the pinned SHA-256. Remove $archive before retrying."
}
Expand-Archive -LiteralPath $archive -DestinationPath $dependencyDir -Force
if (-not (Test-Path -LiteralPath (Join-Path $sdk 'include\libavcodec\avcodec.h'))) {
    throw 'FFmpeg SDK was incomplete after extraction.'
}
