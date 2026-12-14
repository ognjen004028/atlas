//! `atlas update`: the latest GitHub release for this platform, checked against its .sha256 and put in place of the
//! running binary. Uses curl and tar, which Windows 10+, macOS and Linux ship.

use crate::config;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REPO: &str = "ognjen004028/atlas";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub const DAY: i64 = 24 * 3600;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Release {
    pub version: String,
    pub tag: String,
    /// The release's notes (its CHANGELOG section), as markdown.
    pub notes: String,
    pub url: String,
}

/// The archive each release has for this platform; None where none is published.
pub fn asset() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("atlas-x86_64-pc-windows-msvc.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("atlas-x86_64-unknown-linux-gnu.tar.gz")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("atlas-aarch64-unknown-linux-gnu.tar.gz")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("atlas-aarch64-apple-darwin.tar.gz")
    } else {
        None
    }
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

/// Whether `latest` is a higher version than `current`; false when either does not parse.
pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

/// The notes part of a release body: what follows "## Release Notes", up to the install instructions.
pub fn notes_of(body: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let start = body.find("## Release Notes").map_or(0, |i| i + "## Release Notes".len());
    let rest = &body[start..];
    rest[..rest.find("\n## Install").unwrap_or(rest.len())].trim().to_string()
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn curl(args: &[&str], max_secs: u32) -> Result<Vec<u8>> {
    let mut c = Command::new("curl");
    c.args(["--silent", "--show-error", "--fail", "--location", "--user-agent", "atlas-update", "--max-time"])
        .arg(max_secs.to_string())
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.stdin(Stdio::null()).output().context("starting curl, which updating needs")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// The latest published release, from the GitHub API.
pub fn latest() -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = curl(&["-H", "Accept: application/vnd.github+json", &url], 15)?;
    let v: serde_json::Value = serde_json::from_slice(&body).context("GitHub's reply was not JSON")?;
    let tag = v["tag_name"].as_str().ok_or_else(|| anyhow!("no release found"))?.to_string();
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        notes: notes_of(v["body"].as_str().unwrap_or("")),
        url: v["html_url"].as_str().unwrap_or("").to_string(),
        tag,
    })
}

#[derive(Serialize, Deserialize)]
struct Cache {
    checked: i64,
    release: Release,
}

/// The latest release when it is newer than this binary. A check made less than `max_age` seconds ago is reused, so
/// `atlas serve` asks GitHub at most once a day.
pub fn check(max_age: i64) -> Result<Option<Release>> {
    let path = config::home_dir().join(".atlas").join("update-check.json");
    let cached = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Cache>(&b).ok())
        .filter(|c| max_age > 0 && now() - c.checked < max_age);
    let release = match cached {
        Some(c) => c.release,
        None => {
            let release = latest()?;
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&path, serde_json::to_vec(&Cache { checked: now(), release: release.clone() })?);
            release
        }
    };
    Ok(is_newer(&release.version, CURRENT).then_some(release))
}

/// Downloads `rel` for this platform, checks it against its .sha256 and puts it in place of the running binary,
/// which it returns the path of. `progress` hears each step.
pub fn install(rel: &Release, mut progress: impl FnMut(&str)) -> Result<PathBuf> {
    let asset = asset().ok_or_else(|| anyhow!("no prebuilt atlas for this platform: build it from source"))?;
    let exe = std::env::current_exe()?;
    // Replace the file itself where the binary is reached through a link.
    #[cfg(unix)]
    let exe = exe.canonicalize()?;
    let work = std::env::temp_dir().join(format!("atlas-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let result = (|| -> Result<()> {
        let url = format!("https://github.com/{REPO}/releases/download/{}/{asset}", rel.tag);
        progress(&format!("downloading {asset} {}", rel.version));
        let archive = work.join(asset);
        curl(&["--output", &archive.to_string_lossy(), &url], 300)?;
        let sums = curl(&[&format!("{url}.sha256")], 30)?;
        progress("checking its sha256");
        verify(&std::fs::read(&archive)?, &String::from_utf8_lossy(&sums))?;
        progress("unpacking");
        let out = work.join("unpacked");
        std::fs::create_dir_all(&out)?;
        unpack(&archive, &out)?;
        let bin = find_binary(&out).ok_or_else(|| anyhow!("{asset} has no atlas binary"))?;
        progress(&format!("replacing {}", exe.display()));
        replace(&exe, &bin)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result.map(|()| exe)
}

/// Fails unless `data` has the sha256 at the start of `sums` (a `<hex> *<file>` line).
pub fn verify(data: &[u8], sums: &str) -> Result<()> {
    let want =
        sums.split_whitespace().next().ok_or_else(|| anyhow!("the checksum file is empty"))?.to_ascii_lowercase();
    let got: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        bail!("checksum mismatch (expected {want}, got {got}): nothing was replaced");
    }
    Ok(())
}

fn unpack(archive: &Path, dir: &Path) -> Result<()> {
    // Windows' own tar reads zip; a GNU tar earlier on the PATH (Git's) would not.
    let tar = match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => PathBuf::from(root).join("System32").join("tar.exe"),
        _ => PathBuf::from("tar"),
    };
    let out = Command::new(tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .stdin(Stdio::null())
        .output()
        .context("starting tar, which updating needs")?;
    if !out.status.success() {
        bail!("unpacking failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The atlas binary in an unpacked release: at the top on Windows, in a folder on Linux and macOS.
pub fn find_binary(dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "atlas.exe" } else { "atlas" };
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(found) = find_binary(&p) {
                return Some(found);
            }
        } else if e.file_name() == name {
            return Some(p);
        }
    }
    None
}

/// Puts `new` in place of `exe`. The old binary is renamed aside first, since Windows lets a running .exe be renamed
/// but not overwritten; `clean_up` deletes it on a later start, once nothing runs it.
pub fn replace(exe: &Path, new: &Path) -> Result<()> {
    let dir = exe.parent().ok_or_else(|| anyhow!("{} has no folder", exe.display()))?;
    let name = exe.file_name().ok_or_else(|| anyhow!("{} has no file name", exe.display()))?.to_string_lossy();
    let staged = dir.join(format!(".{name}.new"));
    std::fs::copy(new, &staged).with_context(|| format!("writing to {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    }
    let aside = dir.join(format!("{name}.{}.old", now()));
    if let Err(e) = std::fs::rename(exe, &aside) {
        let _ = std::fs::remove_file(&staged);
        return Err(e).with_context(|| format!("moving {} aside", exe.display()));
    }
    if let Err(e) = std::fs::rename(&staged, exe) {
        let _ = std::fs::rename(&aside, exe);
        let _ = std::fs::remove_file(&staged);
        return Err(e).with_context(|| format!("putting the new binary at {}", exe.display()));
    }
    clean_up(exe);
    Ok(())
}

/// Deletes the binaries earlier updates set aside next to `exe` (`atlas.exe.<time>.old`), where nothing still runs
/// them. Called on every start; what is still in use stays for next time.
pub fn clean_up(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else { return };
    let prefix = format!("{}.", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let stamp = file.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".old"));
        if stamp.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
