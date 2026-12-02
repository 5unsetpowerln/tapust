# tapust

A terminal emulator with tmux-style panes and key bindings built in.

## Dependencies

- Rust 1.88 or later
- GTK 4 (4.20 or later)
- libadwaita (1.8 or later)

On Linux:

- fontconfig
- FreeType

For Windows (10 1809 or later, for ConPTY), `cargo windows-installer`
builds the installer, tapust-setup.exe, on Linux with:

- Rust's `x86_64-pc-windows-gnu` target
- mingw-w64 (`x86_64-w64-mingw32-gcc`, which links and builds Oniguruma,
  and `x86_64-w64-mingw32-windres`)
- pkg-config
- MSYS2's UCRT64 GTK 4 and libadwaita packages, which the build downloads

On Windows, tapust uses MSYS2's GTK 4 and libadwaita, which its installer
installs, with MSYS2, when they are missing.

The tests also run `/bin/sh`, `bash`, `fish`, `tmux` (3.6), `timeout`,
`pkill` and `sway` (`TAPUST_TEST_SWAY` names another); on Windows,
`cargo test --no-default-features` leaves them out.
