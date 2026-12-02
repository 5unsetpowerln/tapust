//! Builds tapust for Windows and hands it to the installer, which carries
//! it: `cargo build --release --target x86_64-pc-windows-gnu -p
//! tapust-setup` makes tapust-setup.exe, the one artifact.
//!
//! 1. Linking against GTK and libadwaita needs their import libraries and
//!    pkg-config files: MSYS2's packages (build/msys2.rs), under
//!    target/windows-sysroot.
//! 2. A cargo of its own builds tapust.exe and tapust_gui.dll, in
//!    target/windows-inner: the cargo running this script holds target's
//!    lock.
//! 3. tapust.exe must import none of MSYS2's DLLs: it is the launcher that
//!    finds them.
//! 4. The installer's manifest (setup.manifest) runs it as the user who
//!    started it: Windows otherwise asks for an administrator to run a
//!    program named like an installer.

#[path = "build/msys2.rs"]
mod msys2;

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const PACKAGES: [&str; 2] = ["mingw-w64-ucrt-x86_64-gtk4", "mingw-w64-ucrt-x86_64-libadwaita"];

fn main() {
    // Only an installer for Windows carries tapust.
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let target = env::var("TARGET").expect("TARGET");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir.ancestors().nth(2).expect("the workspace").to_path_buf();
    let target_dir = env::var_os("CARGO_TARGET_DIR").map_or_else(|| workspace.join("target"), PathBuf::from);
    let sysroot = target_dir.join("windows-sysroot");
    msys2::install(&target_dir.join("windows-cache"), &sysroot, &PACKAGES).expect("MSYS2's GTK packages");

    let ucrt64 = sysroot.join("ucrt64");
    let release = env::var("PROFILE").expect("PROFILE") == "release";
    let inner = target_dir.join("windows-inner");
    let mut cargo = Command::new(env::var_os("CARGO").expect("CARGO"));
    cargo
        .current_dir(&workspace)
        .args(["build", "-p", "tapust", "-p", "tapust-gui", "--target", &target, "--target-dir"])
        .arg(&inner)
        .env("PKG_CONFIG_SYSROOT_DIR", &sysroot)
        .env("PKG_CONFIG_LIBDIR", env::join_paths([ucrt64.join("lib/pkgconfig"), ucrt64.join("share/pkgconfig")]).expect("paths"))
        .env("PKG_CONFIG_ALLOW_CROSS", "1");
    if release {
        cargo.arg("--release");
    }
    let status = cargo.status().expect("cargo");
    assert!(status.success(), "building tapust for {target} failed");

    let built = inner.join(&target).join(if release { "release" } else { "debug" });
    let exe = built.join("tapust.exe");
    let imported = msys2_imports(&exe, &ucrt64.join("bin"));
    assert!(imported.is_empty(), "{} imports MSYS2's {imported:?}, which only tapust_gui.dll may", exe.display());
    println!("cargo:rustc-env=TAPUST_EXE={}", exe.display());
    println!("cargo:rustc-env=TAPUST_GUI_DLL={}", built.join("tapust_gui.dll").display());
    for path in ["crates/term", "crates/mux", "crates/tapust", "crates/tapust-gui", "Cargo.lock", ".cargo"] {
        println!("cargo:rerun-if-changed={}", workspace.join(path).display());
    }
    println!("cargo:rerun-if-changed=setup.rc");
    println!("cargo:rerun-if-changed=setup.manifest");
    embed_resource::compile("setup.rc", embed_resource::NONE).manifest_required().expect("the installer's manifest");
}

/// The DLLs `exe` imports that are MSYS2's, in `bin`.
fn msys2_imports(exe: &Path, bin: &Path) -> Vec<String> {
    use object::Object;
    let data = std::fs::read(exe).expect("tapust.exe");
    let file = object::File::parse(&*data).expect("tapust.exe's headers");
    let imports = file.imports().expect("tapust.exe's imports");
    let mut found: Vec<String> = imports
        .map(|import| String::from_utf8_lossy(import.expect("an import").library()).into_owned())
        .filter(|library| bin.join(library).exists())
        .collect();
    found.dedup();
    found
}
