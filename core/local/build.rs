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
    // The SDK selector and the target triple use different names for iOS.
    let (sdk, triple_os, deployment) = if target_os == "ios" {
        ("iphoneos", "ios", "14.0")
    } else {
        ("macosx", "macosx", "11.0")
    };
    // macOS 11 matches the packaged MIN_SDK; it also keeps the older, still
    // supported CloudKit callback APIs warning-free.
    let target = format!("{arch}-apple-{triple_os}{deployment}");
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
    for path in swift_search_paths(&swiftc, sdk) {
        println!("cargo:rustc-link-search=native={}", path.display());
    }
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rustc-link-lib=dylib=swiftCore");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    for framework in ["CloudKit", "Foundation", "Security", "CryptoKit"] {
        println!("cargo:rustc-link-arg=-Wl,-framework,{framework}");
    }
}

/// Directories the Swift linker needs: the toolchain's own runtime dir (holds the
/// compatibility archives) and the SDK's Swift modules.
fn swift_search_paths(swiftc: &str, platform: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let compiler = command_output("xcrun", &["--find", "swiftc"])
        .or_else(|| Some(swiftc.to_string()).filter(|path| Path::new(path).is_absolute()));
    if let Some(compiler) = compiler {
        // <toolchain>/usr/bin/swiftc -> <toolchain>/usr/lib/swift/<platform>
        if let Some(toolchain_usr) = Path::new(&compiler).parent().and_then(Path::parent) {
            paths.push(toolchain_usr.join("lib").join("swift").join(platform));
        }
    }
    if let Some(sdk) = command_output("xcrun", &["--show-sdk-path"]) {
        paths.push(Path::new(&sdk).join("usr").join("lib").join("swift"));
    }
    paths
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}
