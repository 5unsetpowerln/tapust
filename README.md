# tapust

A terminal emulator with tmux-style panes and key bindings built in.

## Dependencies

- Rust 1.90 or later
- A C compiler, which builds the Oniguruma the `onig` crate bundles

At run time, on Linux:

- A Wayland compositor; tapust loads libwayland-client and libxkbcommon
- A Vulkan driver, or else an OpenGL (EGL) one
- `xdg-open`, which opens links and the configuration file
- A notification server on the session's D-Bus, for desktop notifications

At run time, on Windows, `tapust take` needs WSL with `tmux` in its
default distribution.

The tests also run `/bin/sh`, `bash`, `fish`, `tmux` (3.6), `timeout`,
`pkill` and `sway` (`TAPUST_TEST_SWAY` names another); on Windows,
`cmd.exe`, `powershell.exe`, and WSL with `tmux` (3.5). On Windows, the
tests that open windows need the desktop of a signed-in user: in a session
without one, as over ssh, their windows cannot be drawn.
