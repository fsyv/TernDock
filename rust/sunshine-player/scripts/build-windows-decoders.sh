#!/usr/bin/env bash
# Linux -> Windows x64. Keep the full SDK for fixture generation and MSVC import libraries.
set -euo pipefail
out=$(realpath -m "${1:?Pass the output directory}")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
jobs=${JOBS:-$(nproc)}
# Ubuntu may have both MinGW thread models installed. The POSIX compiler
# introduces a libwinpthread DLL import even with FFmpeg's w32threads.
ln -s "$(command -v x86_64-w64-mingw32-gcc-win32)" "$work/x86_64-w64-mingw32-gcc"
export PATH="$work:$PATH"

fetch() {
    local url=$1 file=${1##*/} sha=$2
    if [[ -n ${SOURCE_CACHE:-} && -f "$SOURCE_CACHE/$file" ]]; then
        cp "$SOURCE_CACHE/$file" .
    else
        curl --fail --location --retry 3 --output "$file" "$url"
    fi
    echo "$sha  $file" | sha256sum --check
    tar -xf "$file"
}
fetch https://ffmpeg.org/releases/ffmpeg-8.1.2.tar.xz 464beb5e7bf0c311e68b45ae2f04e9cc2af88851abb4082231742a74d97b524c
fetch https://download.videolan.org/pub/videolan/dav1d/1.5.3/dav1d-1.5.3.tar.xz 732010aa5ef461fa93355ed2c6c5fedb48ddc4b74e697eaabe8907eaeb943011

# The native AV1 decoder handles D3D11VA only. dav1d is required for CPU fallback and 4:4:4.
meson setup dav-build dav1d-1.5.3 --prefix="$work/deps" --libdir=lib \
    --cross-file dav1d-1.5.3/package/crossfiles/x86_64-w64-mingw32.meson \
    --buildtype=release --default-library=static -Denable_tests=false -Denable_tools=false
meson compile -j "$jobs" -C dav-build
meson install -C dav-build

cd ffmpeg-8.1.2
export PKG_CONFIG_LIBDIR="$work/deps/lib/pkgconfig"
./configure --target-os=mingw32 --arch=x86_64 --cross-prefix=x86_64-w64-mingw32- \
    --pkg-config=pkg-config --extra-version=terndock --extra-ldflags=-static-libgcc \
    --disable-autodetect --disable-debug --disable-static --enable-shared \
    --disable-programs --disable-doc --disable-avdevice --disable-avformat --disable-avfilter \
    --disable-everything --enable-w32threads --enable-d3d11va --enable-libdav1d \
    --enable-decoder=h264,hevc,av1,libdav1d --enable-parser=h264,hevc,av1 \
    --enable-hwaccel=h264_d3d11va,hevc_d3d11va,av1_d3d11va,h264_d3d11va2,hevc_d3d11va2,av1_d3d11va2
for codec in H264 HEVC AV1; do
    grep -qx "#define CONFIG_${codec}_D3D11VA2_HWACCEL 1" config_components.h
    grep -qx "#define CONFIG_${codec}_DECODER 1" config_components.h
done
grep -qx '#define CONFIG_LIBDAV1D_DECODER 1' config_components.h
make -j "$jobs"
mkdir -p "$out/bin"
for library in avcodec-62 avutil-60 swscale-9 swresample-6; do
    dll="lib${library%-*}/$library.dll"
    x86_64-w64-mingw32-strip -o "$out/bin/$library.dll" "$dll"
    x86_64-w64-mingw32-objdump -p "$dll" | awk '/DLL Name:/ {print $3}' > imports
    if grep -Ei 'lib(winpthread|gcc|stdc\+\+|dav1d)' imports; then
        echo "Unexpected external runtime in $dll" >&2
        exit 1
    fi
done
cp COPYING.LGPLv2.1 "$out/LICENSE"
printf '\n\ndav1d 1.5.3 (statically linked into avcodec)\n' >> "$out/LICENSE"
cat ../dav1d-1.5.3/COPYING >> "$out/LICENSE"
cat > "$out/README.txt" <<'EOF'
Version: 8.1.2-terndock
Source Code: https://github.com/FFmpeg/FFmpeg/commit/38b88335f9
EOF
