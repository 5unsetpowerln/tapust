//! Builds tapust for Windows and hands it to the installer, which carries
//! it: `cargo build --release -p tapust-setup` on Windows (`cargo
//! windows-installer` on Linux) makes tapust-setup.exe, the one artifact.
//!
//! 1. A cargo of its own builds tapust.exe, in target/windows-inner: the
//!    cargo running this script holds target's lock.
//! 2. The installer's manifest (setup.manifest) runs it as the user who
//!    started it: Windows otherwise asks for an administrator to run a
//!    program named like an installer.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    // Only an installer for Windows carries tapust.
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let target = env::var("TARGET").expect("TARGET");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir.ancestors().nth(2).expect("the workspace").to_path_buf();
    let target_dir = env::var_os("CARGO_TARGET_DIR").map_or_else(|| workspace.join("target"), PathBuf::from);
    let release = env::var("PROFILE").expect("PROFILE") == "release";
    let inner = target_dir.join("windows-inner");
    let mut cargo = Command::new(env::var_os("CARGO").expect("CARGO"));
    cargo.current_dir(&workspace).args(["build", "-p", "tapust", "--target", &target, "--target-dir"]).arg(&inner);
    if release {
        cargo.arg("--release");
    }
    let status = cargo.status().expect("cargo");
    assert!(status.success(), "building tapust for {target} failed");
    let built = inner.join(&target).join(if release { "release" } else { "debug" });
    println!("cargo:rustc-env=TAPUST_EXE={}", built.join("tapust.exe").display());
    for path in ["crates/term", "crates/mux", "crates/font", "crates/render", "crates/tapust", "Cargo.lock", ".cargo"] {
        println!("cargo:rerun-if-changed={}", workspace.join(path).display());
    }
    println!("cargo:rerun-if-changed=setup.rc");
    println!("cargo:rerun-if-changed=setup.manifest");
    embed_resource::compile("setup.rc", embed_resource::NONE).manifest_required().expect("the installer's manifest");
}
