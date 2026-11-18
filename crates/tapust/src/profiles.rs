//! Profiles, the programs a new pane can start: the configuration's
//! `profile` lines or, without them, on Windows the shells found there
//! (PowerShell, the command interpreter and each WSL distribution), as
//! Windows Terminal offers them.

use crate::config::{self, Config};
use crate::pty::Program;

/// A program a new pane can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub program: Program,
    /// The WSL distribution the program enters, which takes a Linux
    /// directory to start in.
    pub wsl: Option<String>,
}

impl Profile {
    /// The program as the profile list shows it.
    pub fn command_line(&self) -> String {
        match &self.program {
            Program::LoginShell => "login shell".to_owned(),
            Program::Argv(argv) => argv.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "),
            Program::ShellCommand(line) => line.clone(),
        }
    }

    /// The program, in `dir` when it is a directory of the profile's kind:
    /// a Linux one for WSL (other profiles start in the pane's directory).
    pub fn program_in(&self, dir: Option<&str>) -> Program {
        match (&self.wsl, dir.filter(|d| d.starts_with('/'))) {
            (Some(distribution), Some(dir)) => Program::Argv(
                ["wsl.exe", "-d", distribution.as_str(), "--cd", dir].into_iter().map(Into::into).collect(),
            ),
            _ => self.program.clone(),
        }
    }
}

/// The profiles and which of them is the default: the configuration's
/// `default-profile`, else the first (on Windows, PowerShell 7 or else
/// Windows PowerShell when the profiles are the ones found).
pub fn profiles(config: &Config) -> (Vec<Profile>, usize) {
    let (profiles, preferred) = if config.profiles.is_empty() {
        found()
    } else {
        (config.profiles.iter().map(configured).collect(), 0)
    };
    let named = config.default_profile.as_deref().and_then(|name| profiles.iter().position(|p| p.name == name));
    (profiles, named.unwrap_or(preferred))
}

/// What a new pane starts with.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    /// The configured command, or the login shell: there are no profiles.
    Configured,
    /// This profile's program.
    Profile(usize),
    /// The profile chosen from the list.
    Choice,
}

/// The first pane at start and a pane with one profile start the default
/// profile; a pane made later chooses among two or more.
pub fn start(profiles: usize, default: usize, first: bool) -> Start {
    match profiles {
        0 => Start::Configured,
        1 => Start::Profile(0),
        _ if first => Start::Profile(default),
        _ => Start::Choice,
    }
}

fn configured(profile: &config::Profile) -> Profile {
    let program = match &profile.command {
        config::Command::Shell(line) => Program::ShellCommand(line.clone()),
        config::Command::Direct(words) => Program::Argv(words.iter().map(Into::into).collect()),
    };
    Profile { name: profile.name.clone(), program, wsl: None }
}

/// Without `profile` lines, Unix panes run the configured command or the
/// login shell, as before.
#[cfg(unix)]
fn found() -> (Vec<Profile>, usize) {
    (Vec::new(), 0)
}

/// The shells on this Windows system, looked for once.
#[cfg(windows)]
fn found() -> (Vec<Profile>, usize) {
    static FOUND: std::sync::OnceLock<(Vec<Profile>, usize)> = std::sync::OnceLock::new();
    FOUND.get_or_init(windows::find).clone()
}

/// The distributions `wsl.exe -l -q` lists, in its UTF-16 output.
#[cfg(any(windows, test))]
pub fn wsl_distributions(output: &[u8]) -> Vec<String> {
    let units: Vec<u16> = output.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    String::from_utf16_lossy(&units)
        .lines()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// tapust's PowerShell integration: the prompt reports the directory
/// (OSC 7, so that a split starts there) and marks itself (OSC 133).
#[cfg(windows)]
pub const POWERSHELL_INTEGRATION: &str = r#"# tapust's PowerShell integration, loaded by the profiles tapust finds.
$global:__tapust_prompt = $function:prompt
function global:prompt {
    $esc = [char]27
    $location = $executionContext.SessionState.Path.CurrentLocation
    $report = ""
    if ($location.Provider.Name -eq "FileSystem") {
        $path = $location.ProviderPath -replace "\\", "/" -replace "%", "%25" -replace " ", "%20"
        $report = "$esc]7;file://$env:COMPUTERNAME/$path$esc\"
    }
    $prompt = & $global:__tapust_prompt
    "$report$esc]133;A$esc\$prompt$esc]133;B$esc\"
}
"#;

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};

    use super::{POWERSHELL_INTEGRATION, Profile, wsl_distributions};
    use crate::pty::Program;

    pub(super) fn find() -> (Vec<Profile>, usize) {
        let integration = powershell_integration();
        let powershell = |name: &str, exe: PathBuf| Profile {
            name: name.to_owned(),
            program: Program::Argv(powershell_argv(&exe, integration.as_deref())),
            wsl: None,
        };
        let mut profiles = Vec::new();
        let mut preferred = None;
        if let Some(pwsh) = pwsh() {
            preferred = Some(profiles.len());
            profiles.push(powershell("PowerShell", pwsh));
        }
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let windows_powershell = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if windows_powershell.is_file() {
            preferred = preferred.or(Some(profiles.len()));
            profiles.push(powershell("Windows PowerShell", windows_powershell));
        }
        let cmd = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        profiles.push(Profile { name: "Command Prompt".into(), program: Program::Argv(vec![cmd]), wsl: None });
        for distribution in wsl() {
            let argv = ["wsl.exe", "-d", distribution.as_str(), "--cd", "~"].into_iter().map(Into::into).collect();
            profiles.push(Profile { name: distribution.clone(), program: Program::Argv(argv), wsl: Some(distribution) });
        }
        (profiles, preferred.unwrap_or(0))
    }

    /// PowerShell 7: pwsh.exe on PATH, else where its installer puts it.
    fn pwsh() -> Option<PathBuf> {
        let on_path = std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join("pwsh.exe")).find(|exe| exe.is_file()));
        on_path.or_else(|| {
            let files = std::env::var_os("ProgramFiles")?;
            Some(Path::new(&files).join(r"PowerShell\7\pwsh.exe")).filter(|exe| exe.is_file())
        })
    }

    /// PowerShell with the integration script dot-sourced, staying open.
    fn powershell_argv(exe: &Path, integration: Option<&Path>) -> Vec<std::ffi::OsString> {
        let mut argv = vec![exe.as_os_str().to_owned(), "-NoLogo".into()];
        if let Some(script) = integration {
            let quoted = script.to_string_lossy().replace('\'', "''");
            argv.extend(["-NoExit".into(), "-Command".into(), format!(". '{quoted}'").into()]);
        }
        argv
    }

    /// The integration script under %LOCALAPPDATA%, written when it differs.
    fn powershell_integration() -> Option<PathBuf> {
        let dir = Path::new(&std::env::var_os("LOCALAPPDATA")?).join(r"tapust\shell-integration");
        let path = dir.join("tapust.ps1");
        if std::fs::read_to_string(&path).ok().as_deref() != Some(POWERSHELL_INTEGRATION) {
            let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, POWERSHELL_INTEGRATION));
            if let Err(err) = written {
                eprintln!("tapust: cannot write {}: {err}", path.display());
                return None;
            }
        }
        Some(path)
    }

    /// The WSL distributions, without a console window for wsl.exe.
    fn wsl() -> Vec<String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = std::process::Command::new("wsl.exe").args(["-l", "-q"]).creation_flags(CREATE_NO_WINDOW).output();
        match output {
            Ok(output) if output.status.success() => wsl_distributions(&output.stdout),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn panes_made_later_choose_among_two_profiles_or_more() {
        assert_eq!(start(0, 0, false), Start::Configured);
        assert_eq!(start(1, 0, false), Start::Profile(0));
        assert_eq!(start(3, 2, true), Start::Profile(2));
        assert_eq!(start(3, 2, false), Start::Choice);
    }

    #[test]
    fn wsl_lists_its_distributions_in_utf16() {
        let output = utf16("\u{feff}Ubuntu\r\nDebian\r\n\r\n");
        assert_eq!(wsl_distributions(&output), ["Ubuntu", "Debian"]);
        assert_eq!(wsl_distributions(&[]), Vec::<String>::new());
    }

    #[test]
    fn configured_profiles_keep_their_order_and_the_named_default() {
        let config = |text: &str| {
            let mut c = Config::default();
            for line in text.lines() {
                let (key, value) = line.split_once(" = ").unwrap();
                match key {
                    "profile" => {
                        let (name, line) = value.split_once(" = ").unwrap();
                        c.profiles.push(config::Profile { name: name.into(), command: config::Command::Shell(line.into()) });
                    }
                    _ => c.default_profile = Some(value.into()),
                }
            }
            c
        };
        let (list, default) = profiles(&config("profile = a = x\nprofile = b = y"));
        let names: Vec<_> = list.iter().map(|p| p.name.as_str()).collect();
        assert_eq!((names, default), (vec!["a", "b"], 0));
        assert_eq!(list[1].program, Program::ShellCommand("y".into()));
        assert_eq!(profiles(&config("profile = a = x\nprofile = b = y\ndefault-profile = b")).1, 1);
        // An unknown default falls back to the first.
        assert_eq!(profiles(&config("profile = a = x\ndefault-profile = z")).1, 0);
    }

    #[test]
    fn wsl_profiles_start_in_the_reported_linux_directory() {
        let ubuntu = Profile {
            name: "Ubuntu".into(),
            program: Program::Argv(vec!["wsl.exe".into(), "-d".into(), "Ubuntu".into(), "--cd".into(), "~".into()]),
            wsl: Some("Ubuntu".into()),
        };
        let argv = |program| match program {
            Program::Argv(argv) => argv.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "),
            other => panic!("{other:?}"),
        };
        assert_eq!(argv(ubuntu.program_in(Some("/home/me"))), "wsl.exe -d Ubuntu --cd /home/me");
        // A Windows directory is not one WSL's --cd takes as is.
        assert_eq!(argv(ubuntu.program_in(Some(r"C:\Users\me"))), "wsl.exe -d Ubuntu --cd ~");
        let cmd = Profile { name: "cmd".into(), program: Program::Argv(vec!["cmd.exe".into()]), wsl: None };
        assert_eq!(argv(cmd.program_in(Some("/home/me"))), "cmd.exe");
    }
}
