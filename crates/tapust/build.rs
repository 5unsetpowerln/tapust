//! On Windows, gives tapust.exe its icon: the ICO drawn from
//! assets/tapust.svg (build/ico.rs), linked as icon resource 1, which
//! Explorer, the Start menu's shortcut, the taskbar and the window show.

#[path = "build/ico.rs"]
mod ico;

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build/ico.rs");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let svg = manifest_dir.join("../../assets/tapust.svg");
    println!("cargo:rerun-if-changed={}", svg.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out.join("tapust.ico");
    ico::write(&svg, &icon);
    // The resource compilers take forward slashes, which need no escaping.
    let rc = out.join("tapust.rc");
    let text = format!("1 ICON \"{}\"\n", icon.display().to_string().replace('\\', "/"));
    std::fs::write(&rc, text).expect("tapust.rc");
    // Required: without a resource compiler the build fails rather than
    // making a tapust.exe without its icon.
    embed_resource::compile(&rc, embed_resource::NONE).manifest_required().expect("tapust's icon resource");
}
