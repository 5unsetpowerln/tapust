//! tapust for Windows as a DLL, which tapust.exe loads once it has added
//! the folder of MSYS2's GTK to the DLL directories (crates/tapust/src/main.rs).

/// Runs tapust: 0 when it ends well, 1 after printing why not, as a Rust
/// `main` returning an error does.
#[unsafe(no_mangle)]
pub extern "C" fn tapust_run() -> i32 {
    match tapust::run() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Error: {err:?}");
            1
        }
    }
}
