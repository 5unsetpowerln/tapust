//! Moving panes between the processes that hold them, for working on a
//! pane from elsewhere, as over ssh in tmux: `tapust panes` lists the panes
//! of this user's tapust processes.

use std::path::Path;

use crate::control::client;

/// Prints the panes of this user's processes that hold panes, one a line.
pub fn list() -> Result<(), String> {
    for line in lines_in(&client::dir()?) {
        println!("{line}");
    }
    Ok(())
}

/// The lines `tapust panes` prints for the sockets in `dir`: each pane's
/// program pid, size, foreground program and title, in the order of the
/// pids. A process that does not answer is told on stderr.
fn lines_in(dir: &Path) -> Vec<String> {
    let mut panes = Vec::new();
    for socket in client::sockets_in(dir) {
        match client::panes(&socket) {
            Ok(found) => panes.extend(found),
            Err(err) => eprintln!("tapust: {err}"),
        }
    }
    panes.sort_by_key(|pane| pane.pid);
    let line = |pane: &crate::control::PaneInfo| {
        let size = format!("{}x{}", pane.cols, pane.rows);
        format!("{:<8} {size:<9} {:<15} {}", pane.pid, pane.name, pane.title).trim_end().to_owned()
    };
    panes.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::control::{Host, PaneInfo};
    use crate::pty::Handoff;

    /// Panes to list, which it does not give.
    struct Fixed(Vec<PaneInfo>);

    impl Host for Fixed {
        fn save_layout(&self, _: &Path) -> Result<(), String> {
            Err("no layout here".to_owned())
        }

        fn panes(&self) -> Vec<PaneInfo> {
            self.0.clone()
        }

        fn give(&self, _: u32) -> Result<Handoff, String> {
            Err("not here".to_owned())
        }

        fn settle(&self, _: u32, _: bool) {}
    }

    fn pane(pid: u32, name: &str, title: &str) -> PaneInfo {
        PaneInfo { pid, cols: 80, rows: 24, name: name.to_owned(), title: title.to_owned() }
    }

    /// The panes of every socket come in the order of their pids, and a
    /// socket nobody listens at is passed over.
    #[test]
    fn panes_are_listed() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-handoff/list");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::control::bind(&dir.join("1.sock"), Fixed(vec![pane(300, "vim", "notes.md"), pane(7, "fish", "")])).unwrap();
        crate::control::bind(&dir.join("2.sock"), Fixed(vec![pane(42, "htop", "a % b")])).unwrap();
        drop(std::os::unix::net::UnixListener::bind(dir.join("3.sock")).unwrap());
        std::fs::write(dir.join("notes.txt"), "not a socket").unwrap();
        assert_eq!(
            lines_in(&dir),
            [
                "7        80x24     fish",
                "42       80x24     htop            a % b",
                "300      80x24     vim             notes.md",
            ]
        );
    }
}
