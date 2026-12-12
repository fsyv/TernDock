fn main() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-env-changed=DESKFERRY_FFMPEG_DIR");
    println!("cargo:rerun-if-changed=native/video.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let sdk = std::env::var_os("DESKFERRY_FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".deps/ffmpeg-8.1.2-full_build-shared")
        });
    assert!(
        sdk.join("include/libavcodec/avcodec.h").is_file(),
        "FFmpeg 8.1.2 shared SDK is required. Run scripts/prepare-native.ps1."
    );

    cc::Build::new()
        .cpp(true)
        .file("native/video.cpp")
        .include(sdk.join("include"))
        .flag_if_supported("/std:c++17")
        .compile("deskferry_video");

    println!(
        "cargo:rustc-link-search=native={}",
        sdk.join("lib").display()
    );
    for library in [
        "avcodec", "avutil", "swscale", "d3d11", "dxgi", "dxguid", "user32",
    ] {
        println!("cargo:rustc-link-lib={library}");
    }
}
