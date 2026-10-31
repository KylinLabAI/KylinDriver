//! Build script: locate the prebuilt KylinDriver core (`libkylindriver` +
//! `kylindriver.h`) and emit the link directives.
//!
//! Lookup order (first match wins):
//!
//! 1. `KYLINDRIVER_LIB_DIR` — explicit directory override (CI / custom layout).
//!    The directory must contain `include/kylindriver.h` and the library file
//!    (directly, or inside a single `lib*`/platform subdirectory).
//! 2. `vendor/kylindriver` — the git-ignored dev link created by
//!    `kyart link` (Local SDK Co-Dev Loop,
//!    `KylinAgents/agents/full-stack-software-engineer/workflows/local-sdk-couple-dev-loop.md`).
//!    The link target is the store version directory whose core slice carries
//!    `lib/<os>-<arch>/` + `include/` (or the files at the version root).
//! 3. Release mode — resolve the published `kylinartifacts.json` manifest
//!    (env `KYLINDRIVER_MANIFEST`). Wired at the co-dev loop exit gate
//!    (TODO-002); until that lands this mode reports the same clear failure.
//!
//! The build **never** links a build-tree binary from `build/`
//! (`scripts/build.py e2e`: "never trusts a build-tree binary").

use std::path::{Path, PathBuf};

const ENV_LIB_DIR: &str = "KYLINDRIVER_LIB_DIR";
const ENV_MANIFEST: &str = "KYLINDRIVER_MANIFEST";
/// The dev link lives at the REPO ROOT (git-ignored), two levels above this
/// crate (`examples/rust_egui/`).
const VENDOR_DIR: &str = "../../vendor/kylindriver";
const HEADER: &str = "kylindriver.h";

fn main() {
    let manifest_dir =
        PathBuf::from(env("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"));

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = env(ENV_LIB_DIR) {
        let dir = PathBuf::from(dir);
        if dir.is_dir() {
            roots.push(dir);
        } else {
            fail(&format!(
                "{ENV_LIB_DIR} is set but is not a directory: {}",
                dir.display()
            ));
        }
    }
    roots.push(manifest_dir.join(VENDOR_DIR));

    if env(ENV_MANIFEST).is_ok() {
        // Release mode is wired at the co-dev loop exit gate (TODO-002).
        fail(&format!(
            "{ENV_MANIFEST} is set but manifest consumption is not wired yet \
             (TODO-002, co-dev loop exit gate); use {ENV_LIB_DIR} or the \
             vendor/kylindriver dev link for now"
        ));
    }

    for root in &roots {
        if let Some((lib_dir, include_dir)) = locate(root) {
            println!("cargo:rustc-link-search=native={}", lib_dir.display());
            println!("cargo:rustc-link-lib=dylib=kylindriver");
            println!(
                "cargo:rustc-env=KYLINDRIVER_INCLUDE_DIR={}",
                include_dir.display()
            );
            // Watch the link source AND the resolved library directory so a
            // re-stage of the dev bytes (same header content, fresh dylib)
            // triggers a relink.
            println!("cargo:rerun-if-changed={}", root.join(HEADER).display());
            println!("cargo:rerun-if-changed={}", lib_dir.display());
            println!("cargo:rerun-if-env-changed={ENV_LIB_DIR}");
            println!("cargo:rerun-if-env-changed={ENV_MANIFEST}");
            return;
        }
    }

    fail(&format!(
        "no usable KylinDriver core found. Looked in:\n{}",
        roots
            .iter()
            .map(|p| format!("  - {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    ));
}

/// Find the include dir + the directory that holds the linkable library,
/// searching `root` and up to three directory levels below it (covers both a
/// flat slice and the store layout `lib/<os>/<arch>/` + `include/`).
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

fn env(key: &str) -> Result<String, std::env::VarError> {
    std::env::var(key)
}

fn fail(message: &str) -> ! {
    panic!(
        "examples/rust_egui: {message}\n\
         Dev mode: run the Local SDK Co-Dev Loop producer lane, then\n  \
           kyart link --product kylindriver --into vendor/kylindriver\n\
         Or set {ENV_LIB_DIR} to a directory holding include/{HEADER} and the library."
    )
}
