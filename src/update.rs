//! `atlas update`, and the updates a running Atlas installs by itself: the latest GitHub release for this platform,
//! checked against its .sha256 and put in place of the running binary, and of the other program that comes with it.
//! Then how a running process moves on to it. Uses curl and tar, which Windows 10+, macOS and Linux ship.

use crate::config;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::SystemTime;

const REPO: &str = "ognjen004028/atlas";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub const DAY: i64 = 24 * 3600;
/// The two programs of a release: the command line with the MCP server, and the desktop app, which is Windows only.
pub const CLI: &str = "atlas";
pub const APP: &str = "atlas-app";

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

/// This process's binary as it was when the process started: where it is, and the size and time that tell whether
/// another one has taken its place since.
static STARTED: OnceLock<(PathBuf, Option<Stamp>)> = OnceLock::new();
type Stamp = (u64, SystemTime);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Call first thing: once an update has moved the binary aside, Linux gives that new name for the running process.
pub fn remember_exe() -> Result<&'static Path> {
    if STARTED.get().is_none() {
        let exe = std::env::current_exe()?;
        let stamp = stamp(&exe);
        let _ = STARTED.set((exe, stamp));
    }
    Ok(&STARTED.get().expect("just set").0)
}

/// The file a program of a release has on this platform.
pub fn file_name(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

/// Where the other program of this installation is, or would be: next to the running one.
pub fn sibling(program: &str) -> Result<PathBuf> {
    Ok(remember_exe()?.with_file_name(file_name(program)))
}

/// Whether another binary has taken the place of the one this process runs. Not while an update is swapping them.
pub fn replaced() -> bool {
    STARTED.get().is_some_and(|(exe, then)| then.is_some() && stamp(exe).is_some_and(|now| Some(now) != *then))
}

/// Whether `exe` sits in a cargo target folder, which cargo tags as a cache. Updates leave those builds alone.
pub fn is_cargo_build(exe: &Path) -> bool {
    exe.ancestors().skip(1).any(|d| d.join("CACHEDIR.TAG").exists())
}

/// Whether the background check installs a newer release it found: only when updates are on, there is a build for this
/// platform, that release is not in place already, and the binary is not somebody's own build.
pub fn should_install(version: &str, check_updates: bool, installed: Option<&str>, exe: &Path) -> bool {
    check_updates && asset().is_some() && installed != Some(version) && !is_cargo_build(exe)
}

/// Keeps Windows from opening a console window for a command-line program.
pub fn no_window(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// The version an atlas binary says it is.
pub fn version_of(exe: &Path) -> Result<String> {
    let out = no_window(Command::new(exe).arg("--version"))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("starting {}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.trim().strip_prefix("atlas ") {
        Some(v) if out.status.success() => Ok(v.to_string()),
        _ => bail!("{} does not run as atlas", exe.display()),
    }
}

/// Fails unless the binary at `exe` runs here and is the version it should be.
pub fn check_version(exe: &Path, want: &str) -> Result<()> {
    let got = version_of(exe)?;
    if got != want {
        bail!("the download is atlas {got}, not {want}: nothing was replaced");
    }
    Ok(())
}

/// Runs the binary now in place with `args` instead of this process, in the same terminal. Returns only on failure.
pub fn start_over(args: &[String]) -> Result<()> {
    let mut c = Command::new(remember_exe()?);
    c.args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(c.exec()).context("starting the new version")
    }
    #[cfg(not(unix))]
    {
        // Windows cannot swap the program of a process: wait for the new one, which has the same console.
        let status = c.status().context("starting the new version")?;
        std::process::exit(status.code().unwrap_or(1))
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
    let out = no_window(&mut c).stdin(Stdio::null()).output().context("starting curl, which updating needs")?;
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

/// Downloads `rel` for this platform, checks it against its .sha256, checks that it runs, and puts it in place of the
/// running binary, which it returns the path of. The other program that comes with it goes next to that, whether it
/// was there or not. `progress` hears each step.
pub fn install(rel: &Release, mut progress: impl FnMut(&str)) -> Result<PathBuf> {
    let exe = remember_exe()?.to_path_buf();
    // Replace the file itself where the binary is reached through a link.
    #[cfg(unix)]
    let exe = exe.canonicalize()?;
    download(rel, &mut progress, |unpacked, progress| {
        let new = programs(unpacked);
        if !new.iter().any(|(name, _)| exe.file_name().is_some_and(|f| f == name.as_str())) {
            bail!("the download has no {}", exe.display());
        }
        // All of them are checked before the first is replaced.
        for (_, bin) in &new {
            check_version(bin, &rel.version)?;
        }
        for (name, bin) in &new {
            let to = exe.with_file_name(name);
            progress(&format!("{} {}", if to.exists() { "replacing" } else { "adding" }, to.display()));
            replace(&to, bin)?;
        }
        Ok(())
    })?;
    Ok(exe)
}

/// Puts the desktop app of this same version next to the running binary.
pub fn add_app(mut progress: impl FnMut(&str)) -> Result<()> {
    let to = sibling(APP)?;
    let this =
        Release { version: CURRENT.to_string(), tag: format!("v{CURRENT}"), notes: String::new(), url: String::new() };
    download(&this, &mut progress, |unpacked, progress| {
        let bin = find_binary(unpacked, &file_name(APP)).ok_or_else(|| anyhow!("atlas {CURRENT} has no app"))?;
        check_version(&bin, CURRENT)?;
        progress(&format!("adding {}", to.display()));
        replace(&to, &bin)
    })
}

/// Downloads and unpacks `rel` into a temporary folder, which `then` gets and which is gone afterwards.
fn download<P: FnMut(&str)>(
    rel: &Release,
    progress: &mut P,
    then: impl FnOnce(&Path, &mut P) -> Result<()>,
) -> Result<()> {
    let asset = asset().ok_or_else(|| anyhow!("no prebuilt atlas for this platform: build it from source"))?;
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
        then(&out, progress)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The programs in an unpacked release, by file name. The app comes first: if replacing one fails, `atlas` is still
/// the old one, and `atlas update` tries both again.
pub fn programs(unpacked: &Path) -> Vec<(String, PathBuf)> {
    [APP, CLI]
        .iter()
        .map(|p| file_name(p))
        .filter_map(|name| find_binary(unpacked, &name).map(|bin| (name, bin)))
        .collect()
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
    let out = no_window(&mut Command::new(tar))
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

/// A program in an unpacked release: at the top on Windows, in a folder on Linux and macOS.
pub fn find_binary(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(found) = find_binary(&p, name) {
                return Some(found);
            }
        } else if e.file_name() == name {
            return Some(p);
        }
    }
    None
}

/// Puts `new` in place of `exe`, or there for the first time. The old binary is renamed aside first, since Windows lets a running .exe be renamed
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
    if exe.exists()
        && let Err(e) = std::fs::rename(exe, &aside)
    {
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

/// Deletes the binaries earlier updates set aside next to `exe` (`atlas.exe.<time>.old`), its own and the other
/// program's, where nothing still runs them. Called on every start; what is still in use stays for next time.
pub fn clean_up(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else { return };
    let programs = [name.to_string_lossy().into_owned(), file_name(CLI), file_name(APP)];
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let rest = programs.iter().find_map(|p| file.strip_prefix(p.as_str())?.strip_prefix('.'));
        let stamp = rest.and_then(|r| r.strip_suffix(".old"));
        if stamp.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}
