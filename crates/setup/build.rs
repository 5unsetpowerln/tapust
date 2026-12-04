//! Builds tapust for Windows and hands it to the installer, which carries
//! it: `cargo build --release -p tapust-setup` on Windows (`cargo
//! windows-installer` on Linux) makes tapust-setup.exe, the one artifact.
//!
//! 1. A cargo of its own builds tapust.exe, in target/windows-inner: the
//!    cargo running this script holds target's lock.
//! 2. The installer's manifest (setup.manifest) runs it as the user who
//!    started it: Windows otherwise asks for an administrator to run a
//!    program named like an installer.
//! 3. tapust's icon (tapust's build/ico.rs) is the installer's too.

#[path = "../tapust/build/ico.rs"]
mod ico;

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
    println!("cargo:rerun-if-changed=setup.manifest");
    // The installer shows tapust's icon too.
    let svg = workspace.join("assets/tapust.svg");
    println!("cargo:rerun-if-changed={}", svg.display());
    println!("cargo:rerun-if-changed=../tapust/build/ico.rs");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out.join("tapust.ico");
    ico::write(&svg, &icon);
    // The installer's manifest is RT_MANIFEST (24), the process's (1). The
    // resource compilers take forward slashes, which need no escaping.
    let path = |path: PathBuf| path.display().to_string().replace('\\', "/");
    let text = format!("1 24 \"{}\"\n1 ICON \"{}\"\n", path(manifest_dir.join("setup.manifest")), path(icon));
    let rc = out.join("setup.rc");
    std::fs::write(&rc, text).expect("setup.rc");
    embed_resource::compile(&rc, embed_resource::NONE).manifest_required().expect("the installer's resources");
}
