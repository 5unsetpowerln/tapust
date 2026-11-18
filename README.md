# tapust

A terminal emulator with tmux-style panes and key bindings built in.

## Dependencies

- Rust 1.88 or later
- GTK 4 (4.20 or later)
- libadwaita (1.8 or later)

On Linux:

- fontconfig
- FreeType

On Windows (10 1809 or later, for ConPTY), from MSYS2's UCRT64 environment:

- `mingw-w64-ucrt-x86_64-gtk4`
- `mingw-w64-ucrt-x86_64-libadwaita`
- `mingw-w64-ucrt-x86_64-pkgconf`
- `mingw-w64-ucrt-x86_64-gcc`, which links and builds Oniguruma
- Rust's `x86_64-pc-windows-gnu` target

The tests also run `/bin/sh`, `bash`, `fish`, `tmux` (3.6), `timeout`,
`pkill` and `sway` (`TAPUST_TEST_SWAY` names another); on Windows,
`cargo test --no-default-features` leaves them out.
