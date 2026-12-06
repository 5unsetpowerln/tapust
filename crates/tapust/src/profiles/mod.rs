//! Profiles, the programs a new pane can start: the configuration's
//! `profile` lines or, without them, on Windows the profiles Windows
//! Terminal offers, found as it finds them (terminal.rs).

#[cfg_attr(not(windows), allow(dead_code))]
mod terminal;
mod usage;

pub use usage::chosen;

use std::path::PathBuf;

use crate::config::{self, Config};
use crate::pty::Program;

#[cfg(windows)]
pub use windows::search_path;

/// A program a new pane can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub program: Program,
    /// The WSL distribution the program enters, which takes a Linux
    /// directory to start in.
    pub wsl: Option<String>,
    /// The file of the profile's icon, when it is not its program's.
    pub icon: Option<PathBuf>,
}

impl Profile {
    /// The program as the profile list shows it, without the encoded script
    /// a found PowerShell runs, which says nothing to a reader.
    pub fn command_line(&self) -> String {
        match &self.program {
            Program::LoginShell => "login shell".to_owned(),
            Program::Argv(argv) => {
                argv.iter().take_while(|a| *a != "-EncodedCommand").map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ")
            }
            Program::ShellCommand(line) => line.clone(),
        }
    }

    /// The program, in `dir` when it is a directory of the profile's kind:
    /// a Linux one for WSL, whose wsl.exe takes it with --cd where the
    /// profile has --cd (other profiles start in the pane's directory).
    pub fn program_in(&self, dir: Option<&str>) -> Program {
        match (&self.program, dir.filter(|d| d.starts_with('/'))) {
            (Program::Argv(argv), Some(dir)) if self.wsl.is_some() => {
                let mut argv = argv.clone();
                if let Some(at) = argv.iter().position(|a| a == "--cd") {
                    argv.truncate(at + 1);
                    argv.push(dir.into());
                }
                Program::Argv(argv)
            }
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

/// The profiles in the order the profile list shows them, those chosen
/// most and lately first (usage.rs), the others in their order; with the
/// default's place in that order, and the one selected first: the first
/// when it was ever chosen, else the default.
pub fn by_use(profiles: Vec<Profile>, default: usize) -> (Vec<Profile>, usize, usize) {
    let names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
    let (order, default, selected) = order_by(&usage::scores(&names), default);
    let mut profiles: Vec<Option<Profile>> = profiles.into_iter().map(Some).collect();
    (order.iter().filter_map(|&i| profiles[i].take()).collect(), default, selected)
}

/// The order of profiles of `scores`, the highest first and ties in their
/// order, `default`'s place in it, and the place selected first.
fn order_by(scores: &[f64], default: usize) -> (Vec<usize>, usize, usize) {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    let default = order.iter().position(|&i| i == default).unwrap_or(0);
    let selected = if order.first().is_some_and(|&i| scores[i] > 0.0) { 0 } else { default };
    (order, default, selected)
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

/// A pane with one profile starts it; a new pane, the first one of a new
/// window included, chooses among two or more. A pane a saved layout
/// restores starts the default.
pub fn start(profiles: usize, default: usize, restored: bool) -> Start {
    match profiles {
        0 => Start::Configured,
        1 => Start::Profile(0),
        _ if restored => Start::Profile(default),
        _ => Start::Choice,
    }
}

fn configured(profile: &config::Profile) -> Profile {
    let program = match &profile.command {
        config::Command::Shell(line) => Program::ShellCommand(line.clone()),
        config::Command::Direct(words) => Program::Argv(words.iter().map(Into::into).collect()),
    };
    Profile { name: profile.name.clone(), program, wsl: None, icon: None }
}

/// Without `profile` lines, Unix panes run the configured command or the
/// login shell, as before.
#[cfg(unix)]
fn found() -> (Vec<Profile>, usize) {
    (Vec::new(), 0)
}

/// The shells on this Windows system as last found, and the default
/// among them.
#[cfg(windows)]
static FOUND: std::sync::Mutex<Option<(Vec<Profile>, usize)>> = std::sync::Mutex::new(None);

/// The shells on this Windows system as last found, looked for the first
/// time they are needed.
#[cfg(windows)]
fn found() -> (Vec<Profile>, usize) {
    FOUND.lock().unwrap().get_or_insert_with(windows::find).clone()
}

/// Looks for the system's profiles again on another thread, for the
/// programs installed or removed since (a WSL distribution, PowerShell 7),
/// and runs `changed` on the main thread when they differ from those last
/// found. Configured profiles, and systems where none are found, have
/// nothing to look for.
pub fn refresh(config: &Config, changed: fn()) {
    #[cfg(windows)]
    if config.profiles.is_empty() {
        let _ = std::thread::Builder::new().name("profiles".into()).spawn(move || {
            let fresh = windows::find();
            let mut found = FOUND.lock().unwrap();
            if found.as_ref() != Some(&fresh) {
                *found = Some(fresh);
                drop(found);
                crate::mainloop::call(changed);
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (config, changed);
}

/// A PowerShell 7 found on Windows, which Windows Terminal ranks and names
/// by its major version (0 when unknown), how it was installed and its path
/// (PowershellCoreProfileGenerator.cpp).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pwsh {
    pub major: u32,
    pub flags: u8,
    pub path: std::path::PathBuf,
}

/// Windows Terminal's PowerShellFlags, which also rank: the lower, the
/// better.
#[cfg_attr(not(windows), allow(dead_code))]
pub mod pwsh {
    pub const STORE: u8 = 1 << 0;
    pub const SCOOP: u8 = 1 << 1;
    pub const DOTNET: u8 = 1 << 2;
    pub const TRADITIONAL: u8 = 1 << 3;
    pub const WOW_ARM: u8 = 1 << 4;
    pub const WOW_X86: u8 = 1 << 5;
    pub const PREVIEW: u8 = 1 << 6;
}

impl Pwsh {
    /// The name Windows Terminal gives it.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn name(&self) -> String {
        let flag = |f: u8| self.flags & f != 0;
        let mut name = "PowerShell".to_owned();
        if flag(pwsh::STORE) {
            if flag(pwsh::PREVIEW) {
                name += " Preview";
            }
            name += " (msix)";
        } else if flag(pwsh::DOTNET) {
            name += " (dotnet global)";
        } else if flag(pwsh::SCOOP) {
            name += " (scoop)";
        } else {
            if self.major < 7 {
                name += " Core";
            }
            if self.major != 0 {
                name += &format!(" {}", self.major);
            }
            if flag(pwsh::PREVIEW) {
                name += " Preview";
            }
            if flag(pwsh::WOW_X86) {
                name += " (x86)";
            } else if flag(pwsh::WOW_ARM) {
                name += " (ARM)";
            }
        }
        name
    }
}

/// The PowerShell 7s best first, with their names: a higher major version,
/// then fewer and lesser flags, then the path, as Windows Terminal sorts
/// them; the best one is plainly "PowerShell", which is the default
/// profile when there is one.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn rank_pwsh(mut found: Vec<Pwsh>) -> Vec<(String, std::path::PathBuf)> {
    found.sort_by(|a, b| b.major.cmp(&a.major).then(a.flags.cmp(&b.flags)).then(b.path.cmp(&a.path)));
    let mut ranked: Vec<_> = found.into_iter().map(|p| (p.name(), p.path)).collect();
    if let Some((name, _)) = ranked.first_mut() {
        *name = "PowerShell".to_owned();
    }
    ranked
}

/// The major version and whether it is a preview, from the name of a
/// directory under ...\PowerShell (`7`, `7-preview`); none without a
/// leading number, which Windows Terminal cannot read either.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pwsh_version(dir: &str) -> Option<(u32, bool)> {
    let digits = dir.find(|c: char| !c.is_ascii_digit()).unwrap_or(dir.len());
    let major = dir[..digits].parse().ok()?;
    Some((major, dir.contains("-preview")))
}

/// The WSL distributions under the Lxss key, as Windows Terminal lists
/// them (WslDistroGenerator.cpp): each `{GUID}` subkey's DistributionName,
/// without the ones marked Modern and Docker's and Rancher's utility
/// distributions, which are not for users.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn wsl_distributions<'a>(keys: impl IntoIterator<Item = (&'a str, Option<u32>, Option<&'a str>)>) -> Vec<String> {
    keys.into_iter()
        .filter(|(key, _, _)| key.len() == 38 && key.starts_with('{') && key.ends_with('}'))
        .filter(|(_, modern, _)| *modern != Some(1))
        .filter_map(|(_, _, name)| name)
        .filter(|name| !name.starts_with("docker-desktop") && !name.starts_with("rancher-desktop"))
        .map(str::to_owned)
        .collect()
}

/// Standard base64, with padding, as PowerShell's -EncodedCommand reads it.
#[cfg_attr(not(windows), allow(dead_code))]
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &byte)| n | u32::from(byte) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { char::from(DIGITS[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}

/// tapust's PowerShell integration: the prompt reports the directory
/// (OSC 7, so that a split starts there) and marks itself (OSC 133).
#[cfg(windows)]
pub const POWERSHELL_INTEGRATION: &str = r#"# tapust's PowerShell integration, run by the profiles tapust finds.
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
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey,
        RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    use super::terminal::{self, COMMAND_PROMPT, Candidate, WINDOWS_POWERSHELL};
    use super::{POWERSHELL_INTEGRATION, Profile, Pwsh, pwsh, pwsh_version, rank_pwsh, wsl_distributions};
    use crate::pty::Program;

    /// Windows Terminal's profiles in its order (CascadiaSettingsSerialization):
    /// Windows PowerShell and the Command Prompt (defaults.json); the
    /// generators' profiles, PowerShell 7s, WSL distributions, Visual Studio's
    /// developer shells and SSH hosts (Azure Cloud Shell is a connection of
    /// Windows Terminal's own, not a program); then the JSON fragments other
    /// programs leave, where WSL lists its distributions now. Hidden ones
    /// are left out. The default is the best PowerShell 7, else Windows
    /// PowerShell.
    pub(super) fn find() -> (Vec<Profile>, usize) {
        let powershell = |exe: &Path| Program::Argv(powershell_argv(exe));
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
        let mut candidates = vec![
            Candidate {
                guid: WINDOWS_POWERSHELL,
                profile: Profile {
                    name: "Windows PowerShell".to_owned(),
                    program: powershell(&root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")),
                    wsl: None,
                    icon: None,
                },
                hidden: None,
            },
            Candidate {
                guid: COMMAND_PROMPT,
                profile: Profile {
                    name: "Command Prompt".to_owned(),
                    program: Program::Argv(vec![root.join(r"System32\cmd.exe").into()]),
                    wsl: None,
                    icon: None,
                },
                hidden: None,
            },
        ];
        let ranked = rank_pwsh(pwsh_installs());
        let default = ranked.first().map_or(WINDOWS_POWERSHELL, |(name, _)| terminal::v5(&terminal::PROFILE_NAMESPACE, name));
        candidates.extend(ranked.iter().map(|(name, exe)| Candidate::generated(name.clone(), powershell(exe), None)));
        // wsl.exe from the system directory, so that no other one on PATH
        // stands in for it; --cd takes a Linux directory from build 19041.
        let wsl = system_directory().join("wsl.exe");
        let cd = build_number().is_some_and(|build| build >= 19041);
        for distribution in installed_distributions() {
            let mut argv = vec![wsl.clone().into_os_string(), "-d".into(), distribution.clone().into()];
            if cd {
                argv.extend(["--cd".into(), "~".into()]);
            }
            candidates.push(Candidate::generated(distribution.clone(), Program::Argv(argv), Some(distribution)));
        }
        let instances = terminal::vs_instances(&vswhere());
        candidates.extend(terminal::vs_profiles(&instances, |path| Path::new(path).exists(), on_path("pwsh.exe")));
        if let Some(ssh) = ssh_exe() {
            for config in [r"%ProgramData%\ssh\ssh_config", r"%UserProfile%\.ssh\config"] {
                let text = std::fs::read(expand(config)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                candidates.extend(terminal::ssh_hosts(&text).iter().map(|host| terminal::ssh_profile(&ssh, host)));
            }
        }
        for folder in [env_dir("LOCALAPPDATA"), env_dir("ProgramData")].into_iter().flatten() {
            for (source, files) in fragments(&folder.join(r"Microsoft\Windows Terminal\Fragments")) {
                for text in files {
                    terminal::merge_fragment(&mut candidates, terminal::fragment_profiles(&source, &text), &expand);
                }
            }
        }
        terminal::shown(candidates, default)
    }

    /// The fragment folders under `root` in the order the file system lists
    /// them, each with its `.json` files' text.
    fn fragments(root: &Path) -> Vec<(String, Vec<String>)> {
        let Ok(folders) = std::fs::read_dir(root) else { return Vec::new() };
        folders
            .flatten()
            .filter(|f| f.path().is_dir())
            .map(|folder| {
                let files = std::fs::read_dir(folder.path()).into_iter().flatten().flatten();
                let json = files
                    .filter(|f| f.path().extension().is_some_and(|e| e == "json"))
                    .filter_map(|f| std::fs::read(f.path()).ok())
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .collect();
                (folder.file_name().to_string_lossy().into_owned(), json)
            })
            .collect()
    }

    /// vswhere's JSON of the Visual Studio instances Windows Terminal's
    /// setup query enumerates (every product, previews included), or none.
    fn vswhere() -> String {
        use std::os::windows::process::CommandExt;
        let Some(dir) = env_dir("ProgramFiles(x86)") else { return String::new() };
        let exe = dir.join(r"Microsoft Visual Studio\Installer\vswhere.exe");
        let mut command = std::process::Command::new(exe);
        command.args(["-products", "*", "-prerelease", "-format", "json", "-utf8"]);
        // A console program started from a GUI one opens no console window.
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command.output().map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default()
    }

    /// OpenSSH's ssh.exe where Windows Terminal looks: the optional feature's,
    /// then the MSI's in Program Files and Program Files (x86).
    fn ssh_exe() -> Option<String> {
        [r"%SystemRoot%\System32\OpenSSH\ssh.exe", r"%ProgramFiles%\OpenSSH\ssh.exe", r"%ProgramFiles(x86)%\OpenSSH\ssh.exe"]
            .into_iter()
            .map(expand)
            .find(|path| Path::new(path).exists())
    }

    /// Whether `exe` is found on PATH.
    fn on_path(exe: &str) -> bool {
        search_path(exe).is_some()
    }

    /// The program `name` (".exe" added when it has no extension) where
    /// SearchPathW finds it: the program's directory, the current one, the
    /// system's, then PATH.
    pub fn search_path(name: &str) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut found = [0u16; 260];
        // SAFETY: NUL-terminated name and extension, and a buffer of its length.
        let length = unsafe {
            windows_sys::Win32::Storage::FileSystem::SearchPathW(
                std::ptr::null(),
                wide(name).as_ptr(),
                wide(".exe").as_ptr(),
                found.len() as u32,
                found.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        } as usize;
        (length != 0 && length < found.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&found[..length])))
    }

    /// `text` with its %VARIABLES% expanded.
    fn expand(text: &str) -> String {
        let source = wide(text);
        let mut out = vec![0u16; 1024];
        loop {
            // SAFETY: a NUL-terminated source and a buffer of its length.
            let needed = unsafe {
                windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW(
                    source.as_ptr(),
                    out.as_mut_ptr(),
                    out.len() as u32,
                )
            } as usize;
            if needed == 0 {
                return text.to_owned();
            }
            if needed <= out.len() {
                return String::from_utf16_lossy(&out[..needed - 1]);
            }
            out.resize(needed, 0);
        }
    }

    fn env_dir(name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from)
    }

    /// Where Windows Terminal looks for PowerShell 7: versioned directories
    /// under Program Files (and its x86 and ARM ones), the Store's
    /// execution aliases, dotnet global tools and scoop.
    fn pwsh_installs() -> Vec<Pwsh> {
        let mut found = Vec::new();
        let mut traditional = |root: Option<PathBuf>, flags: u8| {
            let Some(entries) = root.and_then(|root| std::fs::read_dir(root.join("PowerShell")).ok()) else { return };
            for entry in entries.flatten() {
                let path = entry.path().join("pwsh.exe");
                let name = entry.file_name();
                let Some((major, preview)) = name.to_str().and_then(pwsh_version) else { continue };
                if path.is_file() {
                    let preview = if preview { pwsh::PREVIEW } else { 0 };
                    found.push(Pwsh { major, flags: pwsh::TRADITIONAL | flags | preview, path });
                }
            }
        };
        traditional(env_dir("ProgramFiles"), 0);
        if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            traditional(env_dir("ProgramFiles(x86)"), pwsh::WOW_X86);
        }
        if cfg!(target_arch = "aarch64") {
            traditional(env_dir("ProgramFiles(Arm)"), pwsh::WOW_ARM);
        }
        // The Store's packages; their version is the package's, which only
        // the packaging API tells, so they rank as unknown.
        if let Some(aliases) = env_dir("LOCALAPPDATA").map(|d| d.join(r"Microsoft\WindowsApps")) {
            for (family, flags) in [
                ("Microsoft.PowerShellPreview_8wekyb3d8bbwe", pwsh::STORE | pwsh::PREVIEW),
                ("Microsoft.PowerShell_8wekyb3d8bbwe", pwsh::STORE),
            ] {
                let path = aliases.join(family).join("pwsh.exe");
                if path.exists() {
                    found.push(Pwsh { major: 0, flags, path });
                }
            }
        }
        if let Some(home) = env_dir("USERPROFILE") {
            for (dir, flags) in [(r".dotnet\tools", pwsh::DOTNET), (r"scoop\shims", pwsh::SCOOP)] {
                let path = home.join(dir).join("pwsh.exe");
                if path.is_file() {
                    found.push(Pwsh { major: 0, flags, path });
                }
            }
        }
        found
    }

    /// PowerShell running tapust's integration, staying open. The script
    /// goes as a command, base64 of its UTF-16 (-EncodedCommand), not as a
    /// file to dot-source: Windows' default execution policy (Restricted)
    /// runs commands but no script files.
    fn powershell_argv(exe: &Path) -> Vec<std::ffi::OsString> {
        let encoded = super::base64(&POWERSHELL_INTEGRATION.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        vec![exe.into(), "-NoLogo".into(), "-NoExit".into(), "-EncodedCommand".into(), encoded.into()]
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    /// An open registry key, closed when dropped.
    struct Key(HKEY);

    impl Key {
        fn open(parent: HKEY, path: &str) -> Option<Key> {
            let mut key = std::ptr::null_mut();
            // SAFETY: a NUL-terminated path and a place for the key.
            let status = unsafe { RegOpenKeyExW(parent, wide(path).as_ptr(), 0, KEY_READ, &mut key) };
            (status == ERROR_SUCCESS).then_some(Key(key))
        }

        fn subkeys(&self) -> Vec<String> {
            let mut names = Vec::new();
            for index in 0.. {
                let mut name = [0u16; 256];
                let mut length = name.len() as u32;
                // SAFETY: a buffer of `length` units for the name.
                let status = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut length,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if status != ERROR_SUCCESS {
                    break;
                }
                names.push(String::from_utf16_lossy(&name[..length as usize]));
            }
            names
        }

        fn dword(&self, sub: &str, value: &str) -> Option<u32> {
            let mut data = 0u32;
            let mut size = 4u32;
            // SAFETY: a DWORD's place and size.
            let status = unsafe {
                RegGetValueW(
                    self.0,
                    wide(sub).as_ptr(),
                    wide(value).as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut data as *mut u32).cast(),
                    &mut size,
                )
            };
            (status == ERROR_SUCCESS).then_some(data)
        }

        fn string(&self, sub: &str, value: &str) -> Option<String> {
            let mut data = [0u16; 512];
            let mut size = (data.len() * 2) as u32;
            // SAFETY: a buffer of `size` bytes for the string.
            let status = unsafe {
                RegGetValueW(
                    self.0,
                    wide(sub).as_ptr(),
                    wide(value).as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }
            let units = &data[..(size as usize / 2).saturating_sub(1)];
            Some(String::from_utf16_lossy(units))
        }
    }

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: a key this value opened.
            unsafe { RegCloseKey(self.0) };
        }
    }

    /// The distributions WSL has registered for this user.
    fn installed_distributions() -> Vec<String> {
        let Some(lxss) = Key::open(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Lxss") else {
            return Vec::new();
        };
        let keys: Vec<(String, Option<u32>, Option<String>)> = lxss
            .subkeys()
            .into_iter()
            .map(|guid| {
                let modern = lxss.dword(&guid, "Modern");
                let name = lxss.string(&guid, "DistributionName");
                (guid, modern, name)
            })
            .collect();
        wsl_distributions(keys.iter().map(|(guid, modern, name)| (guid.as_str(), *modern, name.as_deref())))
    }

    /// Windows' build number, as the registry keeps it.
    fn build_number() -> Option<u32> {
        let key = Key::open(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")?;
        key.string("", "CurrentBuildNumber")?.parse().ok()
    }

    fn system_directory() -> PathBuf {
        let mut buffer = [0u16; 260];
        // SAFETY: a buffer of its length.
        let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if length == 0 || length > buffer.len() {
            return PathBuf::from(r"C:\Windows\System32");
        }
        PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PowerShell's -EncodedCommand takes standard base64 of UTF-16LE, as
    /// in its help: "dir" is ZABpAHIA.
    #[test]
    fn base64_as_encoded_commands_take_it() {
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        assert_eq!(base64(&utf16("dir")), "ZABpAHIA");
        assert_eq!([base64(b"M"), base64(b"Ma"), base64(b"Man"), base64(b"")], ["TQ==", "TWE=", "TWFu", ""]);
    }
    #[test]
    fn new_panes_choose_among_two_profiles_or_more() {
        assert_eq!(start(0, 0, false), Start::Configured);
        assert_eq!(start(1, 0, false), Start::Profile(0));
        // A restored pane starts the default; any other, the first one of
        // a new window included, chooses.
        assert_eq!(start(3, 2, true), Start::Profile(2));
        assert_eq!(start(3, 2, false), Start::Choice);
    }

    /// Windows Terminal's order: a higher major version first, then fewer
    /// and lesser flags (a native install before x86's and a preview), then
    /// the installs of unknown version; the best is plainly "PowerShell".
    #[test]
    fn powershell_7s_rank_and_are_named_as_windows_terminal_does() {
        let at = |major, flags, path: &str| Pwsh { major, flags, path: path.into() };
        let found = vec![
            at(0, pwsh::SCOOP, "scoop"),
            at(7, pwsh::TRADITIONAL | pwsh::PREVIEW, "pf/7-preview"),
            at(6, pwsh::TRADITIONAL, "pf/6"),
            at(0, pwsh::STORE, "store"),
            at(7, pwsh::TRADITIONAL | pwsh::WOW_X86, "x86/7"),
            at(0, pwsh::DOTNET, "dotnet"),
            at(7, pwsh::TRADITIONAL, "pf/7"),
            at(0, pwsh::STORE | pwsh::PREVIEW, "store-preview"),
        ];
        let ranked: Vec<(String, String)> =
            rank_pwsh(found).into_iter().map(|(name, path)| (name, path.display().to_string())).collect();
        let expected = [
            ("PowerShell", "pf/7"),
            ("PowerShell 7 (x86)", "x86/7"),
            ("PowerShell 7 Preview", "pf/7-preview"),
            ("PowerShell Core 6", "pf/6"),
            ("PowerShell (msix)", "store"),
            ("PowerShell (scoop)", "scoop"),
            ("PowerShell (dotnet global)", "dotnet"),
            ("PowerShell Preview (msix)", "store-preview"),
        ];
        assert_eq!(ranked, expected.map(|(n, p)| (n.to_owned(), p.to_owned())));
        assert_eq!(rank_pwsh(Vec::new()), Vec::new());
    }

    #[test]
    fn powershell_directories_name_their_version() {
        assert_eq!(pwsh_version("7"), Some((7, false)));
        assert_eq!(pwsh_version("7-preview"), Some((7, true)));
        assert_eq!(pwsh_version("7.4"), Some((7, false)));
        assert_eq!(pwsh_version("preview"), None);
    }

    /// The Lxss key's distributions, without the ones not for users.
    #[test]
    fn wsl_lists_the_distributions_for_users() {
        let guid = |n: u8| format!("{{{n:08x}-0000-0000-0000-000000000000}}");
        let (a, b, c, d, e, f) = (guid(1), guid(2), guid(3), guid(4), guid(5), guid(6));
        let keys = [
            (a.as_str(), None, Some("Ubuntu")),
            ("AppxInstallerCache", None, Some("NotADistribution")),
            (b.as_str(), Some(1), Some("Modern")),
            (c.as_str(), Some(0), Some("docker-desktop-data")),
            (d.as_str(), None, Some("rancher-desktop")),
            (e.as_str(), None, None),
            (f.as_str(), Some(0), Some("Debian")),
        ];
        assert_eq!(wsl_distributions(keys), ["Ubuntu", "Debian"]);
    }

    // The list puts the profiles of the highest scores first, the others in
    // their order, and selects the first only when it was ever chosen.
    #[test]
    fn the_list_orders_profiles_by_their_use() {
        // The default (1) moves to where its score puts it.
        assert_eq!(order_by(&[0.0, 0.5, 3.0, 0.0], 1), (vec![2, 1, 0, 3], 1, 0));
        // Nothing chosen yet: the order stays, and the default is selected.
        assert_eq!(order_by(&[0.0, 0.0, 0.0], 2), (vec![0, 1, 2], 2, 2));
        assert_eq!(order_by(&[], 0), (vec![], 0, 0));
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
            icon: None,
        };
        let argv = |program| match program {
            Program::Argv(argv) => argv.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "),
            other => panic!("{other:?}"),
        };
        assert_eq!(argv(ubuntu.program_in(Some("/home/me"))), "wsl.exe -d Ubuntu --cd /home/me");
        // A Windows directory is not one WSL's --cd takes as is.
        assert_eq!(argv(ubuntu.program_in(Some(r"C:\Users\me"))), "wsl.exe -d Ubuntu --cd ~");
        let cmd = Profile { name: "cmd".into(), program: Program::Argv(vec!["cmd.exe".into()]), wsl: None, icon: None };
        assert_eq!(argv(cmd.program_in(Some("/home/me"))), "cmd.exe");
    }
}
