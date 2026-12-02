//! MSYS2 packages and everything they depend on, extracted under a root
//! as pacman would install them under /: what linking against GTK for
//! Windows needs, on Linux. The repository's database names each
//! package's file, checksum, runtime dependencies and what it provides;
//! the closure is downloaded into a cache, which later builds reuse.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

const REPO: &str = "https://repo.msys2.org/mingw/ucrt64";
/// A plain client name: the repository asks nothing of its clients.
const USER_AGENT: &str = "tapust-build";

struct Package {
    file: String,
    sha256: String,
    depends: Vec<String>,
}

/// Puts `wanted` and its dependencies under `root`, unless an earlier
/// build put exactly these there.
pub fn install(cache: &Path, root: &Path, wanted: &[&str]) -> io::Result<()> {
    let request = wanted.join("\n");
    let marker = root.join(".tapust-request");
    if fs::read_to_string(&marker).is_ok_and(|done| done == request) {
        return Ok(());
    }
    fs::create_dir_all(cache)?;
    // Extracted afresh: hard links do not overwrite what an earlier set left.
    if root.exists() {
        fs::remove_dir_all(root)?;
    }
    fs::create_dir_all(root)?;
    let (packages, provides) = read_database(&unzstd(&fetch(&format!("{REPO}/ucrt64.db"))?)?)?;
    for name in closure(wanted, &packages, &provides)? {
        let package = &packages[&name];
        let path = cache.join(&package.file);
        let data = match fs::read(&path) {
            Ok(data) if sha256(&data) == package.sha256 => data,
            _ => {
                let data = fetch(&format!("{REPO}/{}", package.file))?;
                if sha256(&data) != package.sha256 {
                    return Err(io::Error::other(format!("{} does not match its checksum", package.file)));
                }
                fs::write(&path, &data)?;
                data
            }
        };
        extract(&data, root)?;
    }
    fs::write(marker, request)
}

fn fetch(url: &str) -> io::Result<Vec<u8>> {
    let response = ureq::get(url).header("User-Agent", USER_AGENT).call().map_err(io::Error::other)?;
    let mut data = Vec::new();
    response.into_body().into_reader().read_to_end(&mut data)?;
    Ok(data)
}

fn unzstd(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    ruzstd::decoding::StreamingDecoder::new(data).map_err(io::Error::other)?.read_to_end(&mut out)?;
    Ok(out)
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The packages by name, and which package provides each other name.
fn read_database(tar: &[u8]) -> io::Result<(HashMap<String, Package>, HashMap<String, String>)> {
    let mut packages = HashMap::new();
    let mut provides = HashMap::new();
    for entry in tar::Archive::new(tar).entries()? {
        let mut entry = entry?;
        if !entry.path()?.ends_with("desc") {
            continue;
        }
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        let fields = parse_desc(&text);
        let first = |field: &str| fields.get(field).and_then(|values| values.first()).map(|v| (*v).to_owned());
        let (Some(name), Some(file), Some(sha256)) = (first("NAME"), first("FILENAME"), first("SHA256SUM")) else {
            return Err(io::Error::other("a package's desc lacks its name, file or checksum"));
        };
        let list = |field: &str| fields.get(field).map(|values| values.iter().map(|v| bare(v).to_owned()).collect());
        for provided in list("PROVIDES").unwrap_or_else(Vec::new) {
            provides.entry(provided).or_insert_with(|| name.clone());
        }
        packages.insert(name, Package { file, sha256, depends: list("DEPENDS").unwrap_or_default() });
    }
    Ok((packages, provides))
}

/// A desc file's %FIELD% sections, each the list of its lines.
fn parse_desc(text: &str) -> HashMap<&str, Vec<&str>> {
    let mut fields: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current = None;
    for line in text.lines() {
        if let Some(field) = line.strip_prefix('%').and_then(|rest| rest.strip_suffix('%')) {
            current = Some(field);
            fields.entry(field).or_default();
        } else if let (Some(field), false) = (current, line.is_empty()) {
            fields.entry(field).or_default().push(line);
        }
    }
    fields
}

/// A dependency's package name, without its version constraint.
fn bare(dependency: &str) -> &str {
    dependency.split(['<', '>', '=']).next().unwrap_or(dependency)
}

/// The packages `wanted` needs, itself included.
fn closure(wanted: &[&str], packages: &HashMap<String, Package>, provides: &HashMap<String, String>) -> io::Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut pending: Vec<String> = wanted.iter().map(|name| (*name).to_owned()).collect();
    while let Some(name) = pending.pop() {
        let real = if packages.contains_key(&name) { name } else {
            provides.get(&name).cloned().ok_or_else(|| io::Error::other(format!("no package provides {name}")))?
        };
        if seen.insert(real.clone()) {
            pending.extend(packages[&real].depends.iter().cloned());
        }
    }
    Ok(seen.into_iter().collect())
}

/// Extracts a .pkg.tar.zst under `root`, leaving out pacman's own files
/// (.PKGINFO, .MTREE and the like).
fn extract(data: &[u8], root: &Path) -> io::Result<()> {
    let decoder = ruzstd::decoding::StreamingDecoder::new(data).map_err(io::Error::other)?;
    for entry in tar::Archive::new(decoder).entries()? {
        let mut entry = entry?;
        if entry.path()?.to_string_lossy().starts_with('.') {
            continue;
        }
        entry.unpack_in(root)?;
    }
    Ok(())
}
