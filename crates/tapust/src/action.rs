//! What the window's menus and the command palette run besides the key
//! bindings and tmux's keys: ghostty's actions of the surface, the window
//! and the application.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Paste,
    /// ghostty's surface.notify-on-next-command-finish, a toggle.
    NotifyOnNextCommandFinish,
    Clear,
    Reset,
    PromptSurfaceTitle,
    PromptTabTitle,
    PromptWindowTitle,
    SplitUp,
    SplitDown,
    SplitLeft,
    SplitRight,
    CloseSplit,
    NewTab,
    CloseTab,
    NewWindow,
    CloseWindow,
    ToggleFullscreen,
    ToggleTabOverview,
    OpenConfig { new_window: bool },
    ReloadConfig,
    About,
    Quit,
}
