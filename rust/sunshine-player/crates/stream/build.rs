use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const REVISION: &str = "56ab00679b59d8dd82853c8226a1e36372da79b7";
const REMOTE: &str = "https://github.com/skyhua0224/moonlight-common-c.git";
const NATIVE_PATCHES: [&str; 2] = ["moonlight-common.patch", "control-disconnect.patch"];

fn main() {
    for name in [
        "DESKFERRY_OPENSSL_ROOT_ARM64",
        "DESKFERRY_OPENSSL_ROOT_X86_64",
        "DESKFERRY_OPENSSL_ROOT",
        "OPENSSL_ROOT_DIR",
        "VCPKG_ROOT",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    for path in ["bridge.c", "macos.m", "macos_meter.m", "CMakeLists.txt"]
        .into_iter()
        .chain(NATIVE_PATCHES)
    {
        println!("cargo:rerun-if-changed=native/{path}");
    }

    let root = PathBuf::from(required("CARGO_MANIFEST_DIR"));
    let output = PathBuf::from(required("OUT_DIR"));
    let native = root.join("native");
    prepare_source(&native);

    let host = required("HOST");
    let target = required("TARGET");
    let mac = target.ends_with("apple-darwin");
    assert!(
        host == target || (mac && host.ends_with("apple-darwin")),
        "the native stream currently requires a native build host"
    );
    let windows = target.ends_with("windows-msvc");
    let output = output.join("native");
    let install = output.join("install");

    let mut configure = Command::new("cmake");
    configure
        .arg("-S")
        .arg(&native)
        .arg("-B")
        .arg(output.join("build"))
        .arg(define_path("CMAKE_INSTALL_PREFIX", &install))
        .arg("-DCMAKE_BUILD_TYPE=Release");

    let openssl = env::var_os("DESKFERRY_OPENSSL_ROOT")
        .or_else(|| env::var_os("OPENSSL_ROOT_DIR"))
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("VCPKG_ROOT")
                .map(|base| PathBuf::from(base).join("installed").join("x64-windows"))
        });

    if windows {
        assert!(
            target.starts_with("x86_64-"),
            "TernDock supports only x64 targets on Windows"
        );
        // Let CMake discover the installed Visual Studio version on a fresh
        // runner and keep the existing generator in an incremental build.
        configure.args(["-A", "x64"]);
        let openssl = openssl.as_ref().expect(
            "set DESKFERRY_OPENSSL_ROOT to x64 OpenSSL, or install openssl:x64-windows into VCPKG_ROOT",
        );
        let crypto = openssl.join("lib/libcrypto.lib");
        assert!(
            crypto.is_file(),
            "OpenSSL library not found at {}",
            crypto.display()
        );
        configure
            .arg(define_path("OPENSSL_ROOT_DIR", openssl))
            .arg(define_path("OPENSSL_INCLUDE_DIR", &openssl.join("include")))
            .arg(define_path("OPENSSL_CRYPTO_LIBRARY", &crypto));

        println!(
            "cargo:rustc-link-search=native={}",
            openssl.join("lib").display()
        );
        println!("cargo:rustc-link-lib=libcrypto");
        for lib in ["ws2_32", "winmm", "bcrypt", "crypt32", "advapi32", "user32"] {
            println!("cargo:rustc-link-lib={lib}");
        }

        let runtime = openssl.join("bin/libcrypto-3-x64.dll");
        if runtime.is_file() {
            let lib_dir = install.join("lib");
            fs::create_dir_all(&lib_dir).expect("create native runtime directory");
            fs::copy(&runtime, lib_dir.join("libcrypto-3-x64.dll")).expect("stage OpenSSL runtime");
            println!("cargo:rerun-if-changed={}", runtime.display());
        }
    } else if mac {
        let arch = if target.starts_with("aarch64-") {
            "arm64"
        } else {
            "x86_64"
        };
        let variable = format!("DESKFERRY_OPENSSL_ROOT_{}", arch.to_ascii_uppercase());
        let openssl = env::var_os(&variable)
            .map(PathBuf::from)
            .or(openssl)
            .unwrap_or_else(|| root.join("../../../app/target/openssl").join(format!("openssl-3.5.9-{arch}")));
        let crypto = openssl.join("lib/libcrypto.a");
        assert!(
            crypto.is_file(),
            "Set {variable} to a static macOS OpenSSL installation for {arch}"
        );
        configure
            .arg(format!("-DCMAKE_OSX_ARCHITECTURES={arch}"))
            .arg("-DCMAKE_OSX_DEPLOYMENT_TARGET=13.0")
            .arg("-DOPENSSL_USE_STATIC_LIBS=TRUE")
            .arg(define_path("OPENSSL_ROOT_DIR", &openssl))
            .arg(define_path("OPENSSL_INCLUDE_DIR", &openssl.join("include")))
            .arg(define_path("OPENSSL_CRYPTO_LIBRARY", &crypto));
        println!("cargo:rerun-if-changed={}", crypto.display());
        println!(
            "cargo:rustc-link-search=native={}",
            openssl.join("lib").display()
        );
        for framework in [
            "AppKit",
            "CoreMedia",
            "VideoToolbox",
            "AVFoundation",
            "AudioToolbox",
            "QuartzCore",
            "CoreVideo",
            "CoreImage",
            "CoreGraphics",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    } else {
        if let Some(openssl) = openssl {
            configure.arg(define_path("OPENSSL_ROOT_DIR", &openssl));
            println!(
                "cargo:rustc-link-search=native={}",
                openssl.join("lib").display()
            );
        }
        println!("cargo:rustc-link-lib=crypto");
    }

    run(&mut configure);
    run(Command::new("cmake")
        .arg("--build")
        .arg(output.join("build"))
        .args([
            "--config",
            "Release",
            "--target",
            "install",
            "--parallel",
            "4",
        ]));
    println!(
        "cargo:rustc-link-search=native={}",
        install.join("lib").display()
    );
    for lib in ["deskferry_bridge", "moonlight-common-c", "enet"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    if mac {
        println!("cargo:rustc-link-lib=static=crypto");
    }
}

fn define_path(key: &str, path: &Path) -> String {
    format!("-D{key}={}", path.display().to_string().replace('\\', "/"))
}

fn prepare_source(native: &Path) {
    let source = native.join("moonlight-common-c");

    if !source.join(".git").exists() {
        run(Command::new("git")
            .args([
                "clone",
                "--config",
                "core.autocrlf=false",
                "--no-checkout",
                REMOTE,
            ])
            .arg(&source));
        run(git(&source).args(["checkout", "--detach", REVISION]));
    }

    let head = git(&source)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("read native Git revision");
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        REVISION,
        "unexpected revision in {}",
        source.display(),
    );

    if !source.join("enet/CMakeLists.txt").exists() || !source.join("nanors/rs.c").exists() {
        run(git(&source).args(["submodule", "update", "--init", "--recursive"]));
    }

    let patches = NATIVE_PATCHES.map(|name| native.join(name));
    // Later patches may change the context of earlier ones. Find the newest patch already
    // applied so a previously prepared checkout can advance without resetting its sources.
    let applied = patches
        .iter()
        .rposition(|patch| {
            git(&source)
                .args(["apply", "--reverse", "--check"])
                .arg(patch)
                .stderr(Stdio::null())
                .status()
                .expect("check native patch")
                .success()
        })
        .map_or(0, |index| index + 1);
    for patch in &patches[applied..] {
        run(git(&source).args(["apply", "--check"]).arg(patch));
        run(git(&source).arg("apply").arg(patch));
    }
}

fn git(path: &Path) -> Command {
    let mut git = Command::new("git");
    git.args(["-c", "core.autocrlf=false", "-C"]).arg(path);
    git
}

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("Cargo did not set {name}"))
}

fn run(command: &mut Command) {
    let status = command
        .status()
        .unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(status.success(), "{command:?} exited with {status}");
}
