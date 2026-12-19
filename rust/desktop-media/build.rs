#[cfg(not(feature = "video"))]
fn main() {}

#[cfg(feature = "video")]
fn main() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-env-changed=TERNDOCK_FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=DESKFERRY_FFMPEG_DIR");
    println!("cargo:rerun-if-changed=native/video.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let sdk = std::env::var_os("TERNDOCK_FFMPEG_DIR")
        .or_else(|| std::env::var_os("DESKFERRY_FFMPEG_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../sunshine-player/.deps/ffmpeg-8.1.2-full_build-shared")
        });
    assert!(
        sdk.join("include/libavcodec/avcodec.h").is_file(),
        "FFmpeg 8.1.2 shared SDK is required. Set TERNDOCK_FFMPEG_DIR to its root."
    );

    cc::Build::new()
        .cpp(true)
        .file("native/video.cpp")
        .include(sdk.join("include"))
        .flag_if_supported("/std:c++17")
        .compile("deskferry_video");

    // An unrelated vcpkg dependency (e.g. OpenSSL) can put a different
    // avcodec.lib earlier on the final linker's search path. Use private
    // import-library names so headers, ABI and shipped DLLs always agree.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo:rustc-link-search=native={}", out.display());
    for library in ["avcodec", "avutil", "swscale"] {
        let source = sdk.join("lib").join(format!("{library}.lib"));
        println!("cargo:rerun-if-changed={}", source.display());
        let private = format!("td_media_{library}");
        std::fs::copy(&source, out.join(format!("{private}.lib")))
            .unwrap_or_else(|error| panic!("Failed to stage {}: {error}", source.display()));
        println!("cargo:rustc-link-lib=dylib={private}");
    }
    for library in ["d3d11", "dxgi", "dxguid", "user32"] {
        println!("cargo:rustc-link-lib={library}");
    }
}
