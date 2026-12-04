//! Windows Terminal's way of finding profiles (TerminalSettingsModel):
//! their GUIDs, the Visual Studio and SSH generators' profiles, and the JSON
//! fragments other programs leave, the WSL distributions among them. This
//! part reads only text; the Windows module reads the system for it.

use std::path::PathBuf;

use serde_json::Value;

use super::Profile;
use crate::pty::Program;

pub type Guid = [u8; 16];

/// {2bde4a90-d05f-401c-9492-e40884ead1d8}: the namespace of the profiles
/// Windows Terminal makes (DynamicProfileUtils.h).
pub const PROFILE_NAMESPACE: Guid = guid(0x2bde4a90, 0xd05f, 0x401c, [0x94, 0x92, 0xe4, 0x08, 0x84, 0xea, 0xd1, 0xd8]);
/// {f65ddb7e-706b-4499-8a50-40313caf510a}: the namespace of the profiles
/// that name no GUID (Profile.h).
pub const RUNTIME_NAMESPACE: Guid = guid(0xf65ddb7e, 0x706b, 0x4499, [0x8a, 0x50, 0x40, 0x31, 0x3c, 0xaf, 0x51, 0x0a]);
/// The built-in Windows PowerShell and Command Prompt (defaults.json).
pub const WINDOWS_POWERSHELL: Guid = guid(0x61c54bbd, 0xc2c6, 0x5271, [0x96, 0xe7, 0x00, 0x9a, 0x87, 0xff, 0x44, 0xbf]);
pub const COMMAND_PROMPT: Guid = guid(0x0caa0dad, 0x35be, 0x5f56, [0xa8, 0xff, 0xaf, 0xce, 0xee, 0xaa, 0x61, 0x01]);

/// A GUID's bytes in the order its text shows them.
const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let (a, b, c) = (a.to_be_bytes(), b.to_be_bytes(), c.to_be_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

/// A candidate for the profile list: a profile, its GUID, and whether it is
/// hidden (unset is shown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub guid: Guid,
    pub profile: Profile,
    pub hidden: Option<bool>,
}

impl Candidate {
    /// A profile Windows Terminal generates, whose GUID comes from its name.
    pub fn generated(name: String, program: Program, wsl: Option<String>) -> Candidate {
        Candidate { guid: v5(&PROFILE_NAMESPACE, &name), profile: Profile { name, program, wsl, icon: None }, hidden: None }
    }
}

/// A UUID v5 of `name` as UTF-16LE in `namespace`, as Windows Terminal's
/// CreateV5Uuid makes them.
pub fn v5(namespace: &Guid, name: &str) -> Guid {
    let mut data = namespace.to_vec();
    data.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
    let hash = sha1(&data);
    let mut id = [0u8; 16];
    id.copy_from_slice(&hash[..16]);
    id[6] = (id[6] & 0x0f) | 0x50;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

/// A GUID written as `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`, braces optional.
pub fn parse_guid(text: &str) -> Option<Guid> {
    let text = text.trim();
    let text = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')).unwrap_or(text);
    let groups: Vec<&str> = text.split('-').collect();
    if groups.iter().map(|g| g.len()).collect::<Vec<_>>() != [8, 4, 4, 4, 12] {
        return None;
    }
    let hex: String = groups.concat();
    let mut id = [0u8; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(id)
}

/// SHA-1, which UUID v5 hashes with.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend((data.len() as u64 * 8).to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5A827999),
                20..40 => (b ^ c ^ d, 0x6ED9EBA1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (chunk, x) in out.chunks_mut(4).zip(h) {
        chunk.copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The hosts of an OpenSSH config file as Windows Terminal's SSH generator
/// reads them: each Host that a HostName follows (SshHostGenerator.cpp).
pub fn ssh_hosts(config: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut last: Option<String> = None;
    for line in config.lines() {
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = key_value(line) else { continue };
        if key.eq_ignore_ascii_case("Host") {
            last = Some(value);
        } else if key.eq_ignore_ascii_case("HostName")
            && let Some(host) = last.take()
        {
            hosts.push(host);
        }
    }
    hosts
}

/// The generator's `^\s*(\w+)\s+([^\s]+.*[^\s])\s*$`: a word, blanks, and a
/// value of two characters or more that starts and ends with no blank.
fn key_value(line: &str) -> Option<(&str, String)> {
    let line = line.trim_start();
    let end = line.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    if key.is_empty() || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let value = rest.trim();
    (value.chars().count() >= 2).then(|| (key, value.to_owned()))
}

/// An SSH host's profile: `"<ssh.exe>" <host>`.
pub fn ssh_profile(ssh: &str, host: &str) -> Candidate {
    Candidate::generated(format!("SSH - {host}"), Program::ShellCommand(format!("\"{ssh}\" {host}")), None)
}

/// A Visual Studio instance as vswhere describes it, from the same setup
/// API Windows Terminal asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VsInstance {
    pub id: String,
    pub path: String,
    pub version: String,
    pub install_date: String,
    pub product_line: String,
    pub nickname: String,
    pub channel_id: String,
}

/// vswhere's JSON as instances, the latest version first, then the latest
/// installed, as Windows Terminal sorts them (VsSetupConfiguration.cpp).
pub fn vs_instances(json: &str) -> Vec<VsInstance> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let text = |v: &Value, path: &[&str]| -> String {
        path.iter().try_fold(v, |v, key| v.get(key)).and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let mut instances: Vec<VsInstance> = list
        .iter()
        .map(|v| VsInstance {
            id: text(v, &["instanceId"]),
            path: text(v, &["installationPath"]),
            version: text(v, &["installationVersion"]),
            install_date: text(v, &["installDate"]),
            product_line: text(v, &["catalog", "productLineVersion"]),
            nickname: text(v, &["properties", "nickname"]),
            channel_id: text(v, &["channelId"]),
        })
        .filter(|i| !i.id.is_empty() && !i.path.is_empty())
        .collect();
    instances.sort_by(|a, b| version(&b.version).cmp(&version(&a.version)).then(b.install_date.cmp(&a.install_date)));
    instances
}

fn version(text: &str) -> Vec<u64> {
    text.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// Whether `instance` is at `min` or later.
fn at_least(instance: &VsInstance, min: &[u64]) -> bool {
    version(&instance.version).as_slice() >= min
}

/// The Visual Studio generator's profiles: for each instance, a Developer
/// Command Prompt where it has VsDevCmd.bat and, from 16.2, a Developer
/// PowerShell where it has the DevShell module; all but the latest
/// instance's are hidden. `exists` tells the files there are, and
/// `pwsh_on_path` whether pwsh.exe is found on PATH.
pub fn vs_profiles(instances: &[VsInstance], exists: impl Fn(&str) -> bool, pwsh_on_path: bool) -> Vec<Candidate> {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let mut out = Vec::new();
    for (i, instance) in instances.iter().enumerate() {
        let hidden = Some(i > 0);
        let suffix = name_suffix(instance);
        let resolve = |relative: &str| format!("{}\\{relative}", instance.path);
        // An older Visual Studio has no arm64 host tools.
        let host = if arch == "arm64" && !at_least(instance, &[17, 4]) { "x64" } else { arch };
        // Windows Terminal shows Visual Studio's own icon.
        let devenv = resolve(r"Common7\IDE\devenv.exe");
        let script = resolve(r"Common7\Tools\VsDevCmd.bat");
        if exists(&script) {
            let line = format!("cmd.exe /k \"{script}\" -startdir=none -arch={arch} -host_arch={host}");
            out.push(Candidate {
                guid: v5(&PROFILE_NAMESPACE, &format!("VsDevCmd{}", instance.id)),
                profile: Profile {
                    name: format!("Developer Command Prompt for VS {suffix}"),
                    program: Program::ShellCommand(line),
                    wsl: None,
                    icon: Some(PathBuf::from(&devenv)),
                },
                hidden,
            });
        }
        // The module moved in 16.3.
        let module = resolve(if at_least(instance, &[16, 3]) {
            r"Common7\Tools\Microsoft.VisualStudio.DevShell.dll"
        } else {
            r"Common7\Tools\vsdevshell\Microsoft.VisualStudio.DevShell.dll"
        });
        if at_least(instance, &[16, 2]) && exists(&module) {
            let shell = if pwsh_on_path { "pwsh.exe" } else { "powershell.exe" };
            let line = format!(
                "{shell} -NoExit -Command \"&{{Import-Module \"\"\"{module}\"\"\"; Enter-VsDevShell {} \
                 -SkipAutomaticLocation -DevCmdArguments \"\"\"-arch={arch} -host_arch={host}\"\"\"}}\"",
                instance.id
            );
            out.push(Candidate {
                guid: v5(&PROFILE_NAMESPACE, &format!("VsDevShell{}", instance.id)),
                profile: Profile {
                    name: format!("Developer PowerShell for VS {suffix}"),
                    program: Program::ShellCommand(line),
                    wsl: None,
                    icon: Some(PathBuf::from(&devenv)),
                },
                hidden,
            });
        }
    }
    out
}

/// The product line ("2022"), then the nickname in parentheses or else a
/// channel other than Release in brackets.
fn name_suffix(instance: &VsInstance) -> String {
    let mut suffix = instance.product_line.clone();
    if !instance.nickname.is_empty() {
        suffix += &format!(" ({})", instance.nickname);
    } else if let Some((_, channel)) = instance.channel_id.rsplit_once('.')
        && channel != "Release"
    {
        suffix += &format!(" [{channel}]");
    }
    suffix
}

/// A profile of a fragment: a new one (with a GUID, its own or one from
/// its name and the fragment's source) or an update of an existing one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FragmentProfile {
    pub guid: Option<Guid>,
    pub updates: Option<Guid>,
    pub name: Option<String>,
    pub commandline: Option<String>,
    pub hidden: Option<bool>,
    /// `icon`: a file, or what is not one (Windows Terminal's own pictures,
    /// an emoji).
    pub icon: Option<String>,
}

/// The profiles of a fragment file of `source` (the folder it is in): the
/// `profiles` array, or its `list`. JSON with comments, as Windows Terminal
/// reads it; a profile with neither a GUID nor a name nor `updates` is left
/// out.
pub fn fragment_profiles(source: &str, text: &str) -> Vec<FragmentProfile> {
    let Ok(root) = serde_json::from_str::<Value>(&crate::scheme::jsonc_to_json(text)) else { return Vec::new() };
    let profiles = match root.get("profiles") {
        Some(Value::Array(list)) => list.clone(),
        Some(object) => object.get("list").and_then(Value::as_array).cloned().unwrap_or_default(),
        None => Vec::new(),
    };
    let namespace = if source.is_empty() { RUNTIME_NAMESPACE } else { v5(&RUNTIME_NAMESPACE, source) };
    profiles
        .iter()
        .filter_map(|p| {
            let string = |key: &str| p.get(key).and_then(Value::as_str).map(str::to_owned);
            let name = string("name");
            let guid = string("guid").and_then(|g| parse_guid(&g)).or_else(|| name.as_ref().map(|n| v5(&namespace, n)));
            let updates = string("updates").and_then(|g| parse_guid(&g));
            (guid.is_some() || updates.is_some()).then(|| FragmentProfile {
                guid,
                updates,
                name,
                commandline: string("commandline"),
                hidden: p.get("hidden").and_then(Value::as_bool),
                icon: string("icon"),
            })
        })
        .collect()
}

/// Layers a fragment's profiles over the candidates as Windows Terminal
/// does: an update overrides what it sets of the profile with its GUID; a
/// new profile with a GUID that is there only fills what that one leaves
/// unset, and any other is added last. `expand` expands a command line's
/// environment variables.
pub fn merge_fragment(candidates: &mut Vec<Candidate>, fragment: Vec<FragmentProfile>, expand: &dyn Fn(&str) -> String) {
    for p in fragment {
        if let Some(target) = p.updates {
            if let Some(c) = candidates.iter_mut().find(|c| c.guid == target) {
                if let Some(name) = p.name {
                    c.profile.name = name;
                }
                if let Some(line) = &p.commandline {
                    c.profile.program = Program::ShellCommand(expand(line));
                    c.profile.wsl = None;
                }
                if p.hidden.is_some() {
                    c.hidden = p.hidden;
                }
                if let Some(icon) = &p.icon {
                    c.profile.icon = icon_file(icon, expand);
                }
            }
        } else if let Some(guid) = p.guid {
            match candidates.iter_mut().find(|c| c.guid == guid) {
                Some(c) => c.hidden = c.hidden.or(p.hidden),
                None => {
                    // A profile's command line is cmd.exe unless it names one.
                    let line = p.commandline.as_deref().unwrap_or(r"%SystemRoot%\System32\cmd.exe");
                    candidates.push(Candidate {
                        guid,
                        profile: Profile {
                            name: p.name.unwrap_or_default(),
                            program: Program::ShellCommand(expand(line)),
                            wsl: None,
                            icon: p.icon.as_deref().and_then(|icon| icon_file(icon, expand)),
                        },
                        hidden: p.hidden,
                    });
                }
            }
        }
    }
}

/// A fragment's icon as a file: an absolute path once its environment
/// variables are expanded; Windows Terminal's own pictures (ms-appx:) and
/// emoji are not files tapust can show.
fn icon_file(icon: &str, expand: &dyn Fn(&str) -> String) -> Option<PathBuf> {
    let path = PathBuf::from(expand(icon));
    path.is_absolute().then_some(path)
}

/// The candidates not hidden, and which of them is the default: the one
/// with `default`'s GUID, else the first (CascadiaSettings's
/// _resolveDefaultProfile).
pub fn shown(candidates: Vec<Candidate>, default: Guid) -> (Vec<Profile>, usize) {
    let shown: Vec<Candidate> = candidates.into_iter().filter(|c| c.hidden != Some(true)).collect();
    let at = shown.iter().position(|c| c.guid == default).unwrap_or(0);
    (shown.into_iter().map(|c| c.profile).collect(), at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: &Guid) -> String {
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
    }

    // The built-in profiles' fixed GUIDs are the v5 of their names (cmd's
    // of its old name), so the computation is Windows Terminal's.
    #[test]
    fn guids_are_windows_terminals() {
        assert_eq!(v5(&PROFILE_NAMESPACE, "Windows PowerShell"), WINDOWS_POWERSHELL);
        assert_eq!(v5(&PROFILE_NAMESPACE, "cmd"), COMMAND_PROMPT);
        assert_eq!(text(&v5(&PROFILE_NAMESPACE, "SSH - box")), "9d0b1731-4b28-52fc-bf68-224c3af5e6e7");
        assert_eq!(parse_guid("{61C54BBD-C2C6-5271-96E7-009A87FF44BF}"), Some(WINDOWS_POWERSHELL));
        assert_eq!(parse_guid("61c54bbd-c2c6-5271-96e7-009a87ff44bf"), Some(WINDOWS_POWERSHELL));
        assert_eq!(parse_guid("{61c54bbd-c2c6-5271-96e7}"), None);
    }

    // A Host counts once a HostName follows it; comments and values of one
    // character are not read.
    #[test]
    fn ssh_hosts_are_hosts_with_a_hostname() {
        let config = "# comment\r\nHost box\r\n  HostName 10.0.0.1\r\nHost nohostname\r\nHost x\r\n\
                      Host other\r\n\thostname other.example\r\n  # Host skipped\r\nHost late\n";
        assert_eq!(ssh_hosts(config), ["box", "other"]);
        let p = ssh_profile(r"C:\Windows\System32\OpenSSH\ssh.exe", "box");
        assert_eq!(p.profile.name, "SSH - box");
        assert_eq!(p.profile.program, Program::ShellCommand(r#""C:\Windows\System32\OpenSSH\ssh.exe" box"#.into()));
    }

    fn instance(id: &str, version: &str, date: &str) -> VsInstance {
        VsInstance {
            id: id.into(),
            path: format!(r"C:\VS\{id}"),
            version: version.into(),
            install_date: date.into(),
            product_line: "2022".into(),
            nickname: String::new(),
            channel_id: "VisualStudio.17.Release".into(),
        }
    }

    // The latest instance first; each has its Developer Command Prompt and
    // PowerShell, the older ones hidden.
    #[test]
    fn visual_studio_profiles_follow_windows_terminal() {
        let json = r#"[
            {"instanceId": "old", "installationPath": "C:\\VS\\old", "installationVersion": "17.2.1.0",
             "installDate": "2023-01-01T00:00:00Z", "channelId": "VisualStudio.17.Preview",
             "catalog": {"productLineVersion": "2022"}},
            {"instanceId": "new", "installationPath": "C:\\VS\\new", "installationVersion": "17.10.3.0",
             "installDate": "2024-01-01T00:00:00Z", "channelId": "VisualStudio.17.Release",
             "catalog": {"productLineVersion": "2022"}, "properties": {"nickname": "work"}}
        ]"#;
        let instances = vs_instances(json);
        assert_eq!(instances.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["new", "old"]);
        let profiles = vs_profiles(&instances, |_| true, false);
        let names: Vec<(&str, Option<bool>)> = profiles.iter().map(|c| (c.profile.name.as_str(), c.hidden)).collect();
        assert_eq!(
            names,
            [
                ("Developer Command Prompt for VS 2022 (work)", Some(false)),
                ("Developer PowerShell for VS 2022 (work)", Some(false)),
                ("Developer Command Prompt for VS 2022 [Preview]", Some(true)),
                ("Developer PowerShell for VS 2022 [Preview]", Some(true)),
            ]
        );
        assert_eq!(
            profiles[0].profile.program,
            Program::ShellCommand(r#"cmd.exe /k "C:\VS\new\Common7\Tools\VsDevCmd.bat" -startdir=none -arch=x64 -host_arch=x64"#.into())
        );
        assert_eq!(
            profiles[1].profile.program,
            Program::ShellCommand(
                r#"powershell.exe -NoExit -Command "&{Import-Module """C:\VS\new\Common7\Tools\Microsoft.VisualStudio.DevShell.dll"""; Enter-VsDevShell new -SkipAutomaticLocation -DevCmdArguments """-arch=x64 -host_arch=x64"""}""#.into()
            )
        );
        assert_eq!(text(&profiles[0].guid), text(&v5(&PROFILE_NAMESPACE, "VsDevCmdnew")));
        // Both show Visual Studio's icon.
        let devenv = Some(PathBuf::from(r"C:\VS\new\Common7\IDE\devenv.exe"));
        assert_eq!((&profiles[0].profile.icon, &profiles[1].profile.icon), (&devenv, &devenv));
        // Before 16.2 there is no Developer PowerShell; before 16.3 the
        // module is in vsdevshell; a missing script leaves its profile out.
        let old = [instance("a", "16.1.0.0", "")];
        assert_eq!(vs_profiles(&old, |_| true, true).len(), 1);
        let mid = [instance("b", "16.2.5.0", "")];
        let shell = vs_profiles(&mid, |path| !path.ends_with(".bat"), true);
        assert_eq!(shell.len(), 1);
        let Program::ShellCommand(line) = &shell[0].profile.program else { panic!() };
        assert!(line.starts_with("pwsh.exe ") && line.contains(r"\vsdevshell\Microsoft.VisualStudio.DevShell.dll"), "{line}");
        assert_eq!(text(&v5(&PROFILE_NAMESPACE, "VsDevCmdabcd1234")), "951b860b-bc0b-5144-9a11-0b25abf59a26");
    }

    // A fragment's icon is a file once its variables are expanded, in a new
    // profile or an update; Windows Terminal's own pictures and emoji are
    // not files.
    #[test]
    fn fragment_icons_are_files() {
        let root = if cfg!(windows) { r"C:\icons" } else { "/icons" };
        let fragment = r#"{"profiles": [
            {"name": "A", "icon": "%ICONS%/a.png"},
            {"name": "B", "icon": "ms-appx:///ProfileIcons/b.png"},
            {"name": "C", "icon": "\ud83d\udc27"},
            {"updates": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "icon": "%ICONS%/cmd.ico"}
        ]}"#;
        let expand = |line: &str| line.replace("%ICONS%", root);
        let cmd = Profile { name: "Command Prompt".into(), program: Program::LoginShell, wsl: None, icon: None };
        let mut candidates = vec![Candidate { guid: COMMAND_PROMPT, profile: cmd, hidden: None }];
        merge_fragment(&mut candidates, fragment_profiles("x", fragment), &expand);
        let icons: Vec<Option<PathBuf>> = candidates.into_iter().map(|c| c.profile.icon).collect();
        let file = |name: &str| Some(PathBuf::from(format!("{root}/{name}")));
        assert_eq!(icons, [file("cmd.ico"), file("a.png"), None, None]);
    }

    // A fragment adds profiles (with a GUID from the name and its source
    // when it names none), updates others, and hides them.
    #[test]
    fn fragments_add_and_update_profiles() {
        let wsl = r#"{
            // WSL's fragment for a distribution
            "profiles": [
                {"name": "Ubuntu", "commandline": "%SystemRoot%\\system32\\wsl.exe -d Ubuntu", "startingDirectory": "~"},
                {"updates": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "hidden": true},
                {"commandline": "nameless.exe"},
            ]
        }"#;
        let profiles = fragment_profiles("Microsoft.WSL", wsl);
        assert_eq!(profiles.len(), 2);
        assert_eq!(text(&profiles[0].guid.unwrap()), "9d804f89-05ff-5c5d-872f-298339e35073");
        let expand = |line: &str| line.replace("%SystemRoot%", r"C:\Windows");
        let mut candidates = vec![
            Candidate {
                guid: WINDOWS_POWERSHELL,
                profile: Profile { name: "Windows PowerShell".into(), program: Program::LoginShell, wsl: None, icon: None },
                hidden: None,
            },
            Candidate {
                guid: COMMAND_PROMPT,
                profile: Profile { name: "Command Prompt".into(), program: Program::LoginShell, wsl: None, icon: None },
                hidden: None,
            },
        ];
        merge_fragment(&mut candidates, profiles, &expand);
        let (shown, default) = shown(candidates, WINDOWS_POWERSHELL);
        let names: Vec<&str> = shown.iter().map(|p| p.name.as_str()).collect();
        assert_eq!((names, default), (vec!["Windows PowerShell", "Ubuntu"], 0));
        assert_eq!(shown[1].program, Program::ShellCommand(r"C:\Windows\system32\wsl.exe -d Ubuntu".into()));
        // The list form, and a new profile that is already there.
        let list = r#"{"profiles": {"list": [{"guid": "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}", "name": "Other", "hidden": true}]}}"#;
        let mut candidates = vec![Candidate {
            guid: WINDOWS_POWERSHELL,
            profile: Profile { name: "Windows PowerShell".into(), program: Program::LoginShell, wsl: None, icon: None },
            hidden: Some(false),
        }];
        merge_fragment(&mut candidates, fragment_profiles("x", list), &expand);
        assert_eq!((candidates.len(), candidates[0].hidden, candidates[0].profile.name.as_str()), (1, Some(false), "Windows PowerShell"));
    }
}
