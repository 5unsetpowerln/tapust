//! Command lines and environments for Windows children, built the way
//! CommandLineToArgvW and CreateProcessW read them. Plain string work, so
//! it is tested on every platform.

use std::ffi::OsString;

/// `argv` as one command line that CommandLineToArgvW (and the C runtime)
/// split back into `argv`.
pub fn command_line(argv: &[impl AsRef<str>]) -> String {
    let mut line = String::new();
    for (i, arg) in argv.iter().enumerate() {
        if i > 0 {
            line.push(' ');
        }
        quote(arg.as_ref(), &mut line);
    }
    line
}

/// Backslashes are literal unless a quote follows them: before a quote they
/// are doubled and the quote escaped, and before the closing quote doubled.
fn quote(arg: &str, line: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        line.push_str(arg);
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            c => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                line.push(c);
                backslashes = 0;
            }
        }
    }
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

/// The program a command line runs, as a pane's name: its file name
/// without the directory or `.exe`.
pub fn program_name(line: &str) -> String {
    let line = line.trim_start();
    let first = match line.strip_prefix('"') {
        Some(rest) => &rest[..rest.find('"').unwrap_or(rest.len())],
        None => &line[..line.find([' ', '\t']).unwrap_or(line.len())],
    };
    let file = first.rsplit(['\\', '/']).next().unwrap_or(first);
    match file.len().checked_sub(4).filter(|&i| file.is_char_boundary(i)) {
        Some(i) if file[i..].eq_ignore_ascii_case(".exe") => file[..i].to_owned(),
        _ => file.to_owned(),
    }
}

/// Environment variable names compare without case on Windows.
fn same_name(a: &OsString, b: &str) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(b)
}

pub fn set_var(vars: &mut Vec<(OsString, OsString)>, name: &str, value: impl Into<OsString>) {
    remove_var(vars, name);
    vars.push((name.into(), value.into()));
}

pub fn remove_var(vars: &mut Vec<(OsString, OsString)>, name: &str) {
    vars.retain(|(n, _)| !same_name(n, name));
}

/// Adds `names` to WSLENV, the variables Windows passes into WSL, keeping
/// the ones there.
pub fn share_with_wsl(vars: &mut Vec<(OsString, OsString)>, names: &[&str]) {
    let old = vars.iter().find(|(n, _)| same_name(n, "WSLENV")).map(|(_, v)| v.to_string_lossy().into_owned());
    let mut shared: Vec<String> = old.iter().flat_map(|v| v.split(':')).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    for name in names {
        let listed = shared.iter().any(|s| s.split('/').next().is_some_and(|n| n.eq_ignore_ascii_case(name)));
        if !listed {
            shared.push((*name).to_owned());
        }
    }
    set_var(vars, "WSLENV", shared.join(":"));
}

/// The variables in the order CreateProcessW wants a block's: sorted by
/// name without regard to case.
pub fn sort(vars: &mut [(OsString, OsString)]) {
    vars.sort_by_key(|(name, _)| name.to_string_lossy().to_uppercase());
}
