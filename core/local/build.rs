//! Build script: link the Swift iCloud bridge (Apple targets) and generate the
//! C header from the Rust ABI declarations.
//!
//! The header is always generated, never handwritten (tech_design.md §3.1).
//! Output: `<repo>/build/include/kylindriver.h` (gitignored build output).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=cbindgen.toml");

    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    link_icloud_bridge(&crate_dir);
    link_ohos_huks();

    let out_dir = crate_dir
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("build").join("include"))
        .expect("crate must live under <repo>/core/local");

    if let Err(err) = fs::create_dir_all(&out_dir) {
        println!("cargo:warning=cannot create header output dir: {err}");
        return;
    }

    let config = cbindgen::Config::from_file(crate_dir.join("cbindgen.toml"))
        .unwrap_or_else(|_| cbindgen::Config::default());

    match cbindgen::Builder::new()
        .with_crate(&crate_dir)
        .with_config(config)
        .generate()
    {
        Ok(bindings) => {
            bindings.write_to_file(out_dir.join("kylindriver.h"));
        }
        Err(err) => {
            // A missing header is a release blocker, but must not hide compile errors
            // behind a build-script panic with an opaque message.
            println!("cargo:warning=cbindgen failed: {err}");
        }
    }
}

/// Compile `core/native/icloud/KDICloudBridge.swift` into a static archive and
/// link it into this crate, so the CloudKit bridge ships inside Apple binaries only
/// (tech_design.md §3.6). The feature is off by default: non-Apple targets and the
/// default test gate never need the Swift toolchain.
fn link_icloud_bridge(crate_dir: &Path) {
    if env::var_os("CARGO_FEATURE_ICLOUD_BRIDGE").is_none() {
        return;
    }
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        Ok(other) => panic!("the icloud-bridge feature has no Swift target for arch {other}"),
        Err(_) => panic!("CARGO_CFG_TARGET_ARCH is unset; cannot target the Swift bridge"),
    };
    if target_os != "macos" && target_os != "ios" {
        panic!("the icloud-bridge feature only links into Apple binaries, not {target_os}");
    }

    let source = crate_dir
        .join("..")
        .join("native")
        .join("icloud")
        .join("KDICloudBridge.swift");
    // Watch the folder, not the single file, so adding or removing a bridge
    // source also re-runs this script.
    println!(
        "cargo:rerun-if-changed={}",
        source.parent().expect("bridge folder").display()
    );

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let archive = out_dir.join("libkdicloud.a");
    let swiftc = env::var("SWIFTC").unwrap_or_else(|_| "swiftc".to_string());
    println!("cargo:rerun-if-env-changed=SWIFTC");
    // The SDK selector and the target triple use different names for iOS. The
    // simulator is a separate SDK AND a separate triple suffix, but rustc reports
    // it as `target_os=ios` with `target_env=sim` — the device SDK would otherwise
    // produce an archive the simulator link rejects.
    let simulator = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("sim");
    let (sdk, triple_os, deployment) = if target_os == "ios" {
        if simulator {
            ("iphonesimulator", "ios", "14.0")
        } else {
            ("iphoneos", "ios", "14.0")
        }
    } else {
        ("macosx", "macosx", "11.0")
    };
    // macOS 11 matches the packaged MIN_SDK; it also keeps the older, still
    // supported CloudKit callback APIs warning-free.
    let target = if simulator {
        format!("{arch}-apple-{triple_os}{deployment}-simulator")
    } else {
        format!("{arch}-apple-{triple_os}{deployment}")
    };
    // Without an explicit --sdk, an iOS target would compile against the macOS
    // SDK that `xcrun --show-sdk-path` returns by default.
    let sdk_path = command_output("xcrun", &["--sdk", sdk, "--show-sdk-path"])
        .unwrap_or_else(|| panic!("xcrun could not locate the {sdk} SDK for the iCloud bridge"));
    let frameworks = ["CloudKit", "Foundation", "Security", "CryptoKit"];
    let mut command = Command::new(&swiftc);
    command
        .arg("-O")
        .args(["-emit-library", "-static"])
        .args(["-target", &target])
        .args(["-sdk", &sdk_path])
        .arg("-o")
        .arg(&archive)
        .arg(&source);
    for framework in frameworks {
        command.args(["-framework", framework]);
    }
    let status = command.status().unwrap_or_else(|err| {
        panic!("could not run {swiftc} for the iCloud bridge (install Xcode): {err}")
    });
    if !status.success() {
        panic!(
            "swiftc failed to build the iCloud bridge from {}",
            source.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=kdicloud");
    // swiftc auto-links its compatibility archives (`libswiftCompatibility56.a`
    // and friends), which live next to the compiler rather than in the SDK, and
    // the Swift runtime modules live in the SDK. Without both search paths the
    // link fails with `undefined __swift_FORCE_LOAD_$_swiftCompatibility*`.
    for path in swift_search_paths(&swiftc, sdk, &sdk_path) {
        println!("cargo:rustc-link-search=native={}", path.display());
    }
    if target_os == "macos" {
        // The host Swift runtime lives outside the SDK on macOS only. An iOS
        // binary must resolve `libswiftCore` from the iOS SDK, never from here.
        println!("cargo:rustc-link-search=native=/usr/lib/swift");
    }
    println!("cargo:rustc-link-lib=dylib=swiftCore");
    if target_os == "macos" {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    // Rust links with `-nodefaultlibs`, so clang never adds its own compiler-rt,
    // and the Swift code's stack probes (`___chkstk_darwin`) stay undefined.
    if let Some(runtime) = compiler_rt_archive(sdk) {
        println!("cargo:rustc-link-arg={}", runtime.display());
    }
    for framework in ["CloudKit", "Foundation", "Security", "CryptoKit"] {
        println!("cargo:rustc-link-arg=-Wl,-framework,{framework}");
    }
}

/// Link the OHOS keystore NDK (`libhuks_ndk.z.so`), which `cred::huks` calls
/// through `OH_Huks_*`. Only OHOS builds need it, so no other target requires
/// the OHOS SDK to compile this crate.
fn link_ohos_huks() {
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos") {
        return;
    }
    println!("cargo:rerun-if-env-changed=OHOS_NDK");
    println!("cargo:rerun-if-env-changed=DEVECO_SDK_HOME");
    if let Some(dir) = ohos_lib_dir() {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    // The linker appends `.so` to the name, so `huks_ndk.z` resolves
    // `libhuks_ndk.z.so`; OHOS keeps that `.z` suffix on system libraries.
    println!("cargo:rustc-link-lib=dylib=huks_ndk.z");
}

/// `<ndk>/sysroot/usr/lib/<arch>` for the current target arch, when the OHOS
/// NDK is discoverable from the environment.
fn ohos_lib_dir() -> Option<PathBuf> {
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "aarch64-linux-ohos",
        Ok("arm") => "arm-linux-ohos",
        Ok("x86_64") => "x86_64-linux-ohos",
        _ => return None,
    };
    let native = match env::var_os("OHOS_NDK") {
        Some(ndk) => PathBuf::from(ndk),
        None => {
            let home = PathBuf::from(env::var_os("DEVECO_SDK_HOME")?);
            let modern = home.join("default").join("openharmony").join("native");
            if modern.is_dir() {
                modern
            } else {
                home.join("native")
            }
        }
    };
    let dir = native.join("sysroot").join("usr").join("lib").join(arch);
    dir.is_dir().then_some(dir)
}

/// Directories the Swift linker needs: the toolchain's own runtime dir (holds the
/// compatibility archives) and the TARGET platform SDK's Swift modules. Both must
/// follow the target — an iOS build that searched the host SDK picked up the
/// macOS `libswiftCore.tbd` and failed with "building for 'iOS', but linking in
/// dylib ... built for 'macOS'".
fn swift_search_paths(swiftc: &str, platform: &str, sdk_path: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let compiler = command_output("xcrun", &["--find", "swiftc"])
        .or_else(|| Some(swiftc.to_string()).filter(|path| Path::new(path).is_absolute()));
    if let Some(compiler) = compiler {
        // <toolchain>/usr/bin/swiftc -> <toolchain>/usr/lib/swift/<platform>
        if let Some(toolchain_usr) = Path::new(&compiler).parent().and_then(Path::parent) {
            paths.push(toolchain_usr.join("lib").join("swift").join(platform));
        }
    }
    paths.push(Path::new(sdk_path).join("usr").join("lib").join("swift"));
    paths
}

/// The compiler-rt archive the Swift object needs for its arm64 stack probes.
/// `xcrun` resolves the toolchain's resource dir, which is versioned, so never
/// hardcode that path.
fn compiler_rt_archive(sdk: &str) -> Option<PathBuf> {
    let resource_dir = command_output("xcrun", &["--sdk", sdk, "clang", "-print-resource-dir"])?;
    let name = match sdk {
        "iphoneos" => "libclang_rt.ios.a",
        "iphonesimulator" => "libclang_rt.iossim.a",
        _ => "libclang_rt.osx.a",
    };
    let archive = Path::new(&resource_dir)
        .join("lib")
        .join("darwin")
        .join(name);
    archive.is_file().then_some(archive)
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}
