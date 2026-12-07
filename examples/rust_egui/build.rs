//! Build script: locate the app-owned KylinDriver core (`libkylindriver` +
//! `kylindriver.h`) and emit the link directives.
//!
//! Lookup order (first match wins):
//!
//! 1. `vendor/kylindriver` — the git-ignored dev link created by
//!    `kyart link`, whose core slice carries `lib/<os>-<arch>/` + `include/`.
//! 2. `build/<platform>/<config>/` — the local app-owned bundle produced by
//!    `scripts/build.py`; its `lib/` directory is the dev slice.
//!
//! The single contract at `ci/module-contract.json` declares these paths. No
//! environment variable is read to locate the module, and no build-tree binary
//! is used by the strict external-consumer E2E lane.

use std::path::{Path, PathBuf};

const HEADER: &str = "kylindriver.h";
const VENDOR_DIR: &str = "../../vendor/kylindriver";
const BUILD_DIR: &str = "../../build";

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"));
    let contract = manifest_dir.join("../../ci/module-contract.json");
    if !contract.is_file() {
        fail(&format!("module contract is missing: {}", contract.display()));
    }

    let roots = vec![manifest_dir.join(VENDOR_DIR), manifest_dir.join(BUILD_DIR)];
    for root in &roots {
        if let Some((lib_dir, include_dir)) = locate(root) {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
            println!("cargo:rustc-link-lib=dylib=kylindriver");
            println!(
                "cargo:rustc-env=KYLINDRIVER_INCLUDE_DIR={}",
                include_dir.display()
            );
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
            println!("cargo:rerun-if-changed={}", contract.display());
            println!("cargo:rerun-if-changed={}", root.join(HEADER).display());
            println!("cargo:rerun-if-changed={}", lib_dir.display());
            return;
        }
    }

    fail(&format!(
        "no usable app-owned KylinDriver core found. Looked in:\n{}",
        roots
            .iter()
            .map(|p| format!("  - {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    ));
}

/// Find the include dir + the directory that holds the linkable library,
/// searching `root` and up to three directory levels below it.
fn locate(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let include_dir = find_dir_with(root, HEADER)?;
    let lib_dir = find_lib_dir(root)?;
    Some((lib_dir, include_dir))
}

fn find_dir_with(root: &Path, file: &str) -> Option<PathBuf> {
    walk(root, 3)
        .into_iter()
        .find(|dir| dir.join(file).is_file())
}

fn find_lib_dir(root: &Path) -> Option<PathBuf> {
    walk(root, 3).into_iter().find(|dir| {
        std::fs::read_dir(dir).ok().is_some_and(|entries| {
            entries.flatten().any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                (name.starts_with("libkylindriver") && !name.ends_with(".h"))
                    || name == "kylindriver.dll.lib"
                    || name == "kylindriver.lib"
            })
        })
    })
}

/// `root` itself first, then its direct children, then grandchildren
/// (depth-capped to keep the scan deterministic and cheap).
fn walk(root: &Path, depth: u8) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    if depth == 0 {
        return out;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && !path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == "target")
            {
                out.push(path.clone());
                for sub in walk(&path, depth - 1).into_iter().skip(1) {
                    out.push(sub);
                }
            }
        }
    }
    out
}

fn fail(message: &str) -> ! {
    panic!(
        "examples/rust_egui: {message}\n\
         Dev mode: run `python scripts/build.py build`, then link the published \
         slice with `kyart link --product kylindriver --into vendor/kylindriver`."
    )
}
