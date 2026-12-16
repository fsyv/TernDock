[CmdletBinding()]
param([string]$OpenSslRoot = $env:DESKFERRY_OPENSSL_ROOT)

$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
if (-not $OpenSslRoot) { $OpenSslRoot = $env:OPENSSL_ROOT_DIR }
if (-not $OpenSslRoot -and $env:VCPKG_ROOT) { $OpenSslRoot = Join-Path $env:VCPKG_ROOT 'installed\x64-windows' }
if (-not $OpenSslRoot) { throw 'Specify -OpenSslRoot for the prepared x64 OpenSSL toolchain.' }
$sdk = $env:DESKFERRY_FFMPEG_DIR
if (-not $sdk) { $sdk = Join-Path $project '.deps\ffmpeg-8.1.2-full_build-shared' }
$ffmpeg = Join-Path $sdk 'bin\ffmpeg.exe'
$fixtures = Join-Path $project 'target\video-color-fixtures-generated'
New-Item -ItemType Directory -Path $fixtures -Force | Out-Null
$env:DESKFERRY_OPENSSL_ROOT = $OpenSslRoot
$runtime = $env:TERNDOCK_FFMPEG_RUNTIME
if (!$runtime) { $runtime = $sdk }
$env:PATH = (Join-Path $runtime 'bin') + ';' + (Join-Path $OpenSslRoot 'bin') + ';' + $env:PATH

function Write-VideoFixture(
    [string]$Variable,
    [string]$Name,
    [string]$Source,
    [int]$Frames,
    [string[]]$EncoderOptions
) {
    $output = Join-Path $fixtures $Name
    & $ffmpeg -hide_banner -loglevel error -y -f lavfi -i $Source -frames:v $Frames -an @EncoderOptions $output
    if ($LASTEXITCODE -ne 0) { throw "Failed to generate $Name (FFmpeg exit code $LASTEXITCODE)." }
    [Environment]::SetEnvironmentVariable($Variable, $output, 'Process')
}

$sdr = 'testsrc2=size=320x240:rate=30'
$x264 = @('-c:v', 'libx264', '-preset', 'ultrafast', '-tune', 'zerolatency',
          '-x264-params', 'aud=1:bframes=0:repeat-headers=1')
$x265 = @('-c:v', 'libx265', '-preset', 'ultrafast',
          '-x265-params', 'aud=1:bframes=0:repeat-headers=1:pools=2:frame-threads=2:log-level=none')
$av1 = @('-c:v', 'libaom-av1', '-cpu-used', '8', '-threads', '2', '-lag-in-frames', '0')
Write-VideoFixture 'TERNDOCK_BLACK_FIXTURE' 'black.h264' 'color=black:size=320x240:rate=30' 10 ($x264 + @('-pix_fmt','yuv420p','-f','h264'))
Write-VideoFixture 'DESKFERRY_H264_FIXTURE' 'baseline.h264' $sdr 10 ($x264 + @('-pix_fmt','yuv420p','-f','h264'))
Write-VideoFixture 'DESKFERRY_HEVC_FIXTURE' 'baseline.hevc' $sdr 10 ($x265 + @('-pix_fmt','yuv420p','-f','hevc'))
Write-VideoFixture 'DESKFERRY_AV1_FIXTURE' 'baseline.ivf' $sdr 10 ($av1 + @('-pix_fmt','yuv420p','-f','ivf'))
Write-VideoFixture 'DESKFERRY_H264_444_FIXTURE' 'full-chroma.h264' $sdr 10 ($x264 + @('-pix_fmt','yuv444p','-f','h264'))
Write-VideoFixture 'DESKFERRY_HEVC_444_FIXTURE' 'full-chroma.hevc' $sdr 10 ($x265 + @('-pix_fmt','yuv444p','-f','hevc'))
Write-VideoFixture 'DESKFERRY_AV1_444_FIXTURE' 'full-chroma.ivf' $sdr 10 ($av1 + @('-pix_fmt','yuv444p','-f','ivf'))

$hdr = @('-c:v','libx265','-preset','ultrafast','-pix_fmt','yuv420p10le',
         '-color_range','tv','-colorspace','bt2020nc','-color_primaries','bt2020','-color_trc','smpte2084',
         '-x265-params','aud=1:bframes=0:repeat-headers=1:hdr10=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:pools=2:log-level=none',
         '-f','hevc')
Write-VideoFixture 'DESKFERRY_HEVC_HDR10_FIXTURE' 'hdr10.hevc' $sdr 10 $hdr
Write-VideoFixture 'DESKFERRY_HEVC_4K_FIXTURE' '4k-144.hevc' 'testsrc2=size=3840x2160:rate=144' 72 ($x265 + @('-pix_fmt','yuv420p','-f','hevc'))

Push-Location -LiteralPath $project
try {
    & cargo test --locked --release --target x86_64-pc-windows-msvc --bin terndock-stream 'video::tests' -- --include-ignored --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "Video tests failed with Cargo exit code $LASTEXITCODE." }
} finally {
    Pop-Location
}
