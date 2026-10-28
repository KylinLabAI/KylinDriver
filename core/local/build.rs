//! Build script: generate the C header from the Rust ABI declarations.
//!
//! The header is always generated, never handwritten (tech_design.md §3.1).
//! Output: `<repo>/build/include/kylindriver.h` (gitignored build output).

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=cbindgen.toml");

    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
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
