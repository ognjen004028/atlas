//! Finds the git repositories on this machine, for the setup screen. Only folder listings are read, only while that
//! screen is open, and nothing found leaves the machine.

use crate::{config, remote};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Debug, Serialize)]
pub struct Found {
    pub name: String,
    pub path: PathBuf,
    /// Who hosts its remote; None without one.
    pub host: Option<String>,
    /// Unix seconds of the last commit, checkout or pull in it.
    pub used: i64,
}

pub struct Limits {
    /// Folders below a root. Repositories deeper than that take a pasted path.
    pub depth: usize,
    pub time: Duration,
    pub found: usize,
}

pub const LIMITS: Limits = Limits { depth: 5, time: Duration::from_secs(4), found: 200 };

/// Folders that never hold someone's repositories, or only copies made by tools. Hidden ones are skipped as well.
const SKIP: [&str; 18] = [
    "node_modules",
    "target",
    "bin",
    "obj",
    "vendor",
    "appdata",
    "application data",
    "local settings",
    "windows",
    "windows.old",
    "program files",
    "program files (x86)",
    "programdata",
    "system volume information",
    "recovery",
    "perflogs",
    "library",
    "applications",
];

fn skipped(name: &str) -> bool {
    name.starts_with(['.', '$']) || SKIP.contains(&name.to_lowercase().as_str())
}

/// The home folder and, on Windows, every fixed drive: network and USB drives can be slow to list.
pub fn roots() -> Vec<PathBuf> {
    let mut roots = vec![config::home_dir()];
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        const DRIVE_FIXED: u32 = 3;
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            // SAFETY: `wide` ends with a zero and outlives the call, which only reads it.
            if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED {
                roots.push(root.into());
            }
        }
    }
    roots
}

/// Every repository below the roots, most recently used first, nearest folders searched first. Stops at the limits, and
/// then says so with `true`.
pub fn search(roots: &[PathBuf], limits: &Limits) -> (Vec<Found>, bool) {
    let end = Instant::now() + limits.time;
    let (mut repos, mut cut) = (Vec::new(), false);
    std::thread::scope(|s| {
        let jobs: Vec<_> = roots.iter().map(|root| s.spawn(move || walk(root, roots, limits, end))).collect();
        for (found, stopped) in jobs.into_iter().filter_map(|j| j.join().ok()) {
            repos.extend(found);
            cut |= stopped;
        }
    });
    // A drive letter can stand for a folder of another drive.
    let mut seen = HashSet::new();
    repos.retain(|p: &PathBuf| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
    let mut repos: Vec<Found> = repos.into_iter().map(describe).collect();
    repos.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.path.cmp(&b.path)));
    cut |= repos.len() > limits.found;
    repos.truncate(limits.found);
    (repos, cut)
}

/// The folders below `root` with a `.git` folder of their own. What is inside a repository is not looked at: that is
/// submodules and test data. A `.git` file marks another checkout of a repository that is somewhere else.
fn walk(root: &Path, roots: &[PathBuf], limits: &Limits, end: Instant) -> (Vec<PathBuf>, bool) {
    let mut found = Vec::new();
    let mut queue = VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        if Instant::now() > end {
            return (found, true);
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut below = Vec::new();
        let mut git = None;
        for entry in entries.flatten() {
            // Links are not followed: `file_type` tells them apart from folders.
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name();
            if name == ".git" {
                git = Some(kind.is_dir());
            } else if kind.is_dir() && !skipped(&name.to_string_lossy()) {
                below.push(entry.path());
            }
        }
        // A home folder kept in git still has other repositories in it.
        match git {
            Some(own) if depth > 0 => {
                if own {
                    found.push(dir);
                }
            }
            _ if depth < limits.depth => {
                queue.extend(below.into_iter().filter(|p| !roots.contains(p)).map(|p| (p, depth + 1)));
            }
            _ => {}
        }
    }
    (found, false)
}

fn describe(path: PathBuf) -> Found {
    let git = path.join(".git");
    // The reflog is written by whatever moves HEAD, unlike FETCH_HEAD, which editors touch in the background.
    let used = [git.join("logs").join("HEAD"), git.join("HEAD")]
        .iter()
        .find_map(|p| p.metadata().and_then(|m| m.modified()).ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    let config = std::fs::read_to_string(git.join("config")).unwrap_or_default();
    Found {
        name: path.file_name().map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy()).into_owned(),
        host: remote::preferred(&remotes(&config)).and_then(|(_, url)| remote::host(url)),
        used,
        path,
    }
}

/// The remotes in a `.git/config`, read without starting git once per repository.
fn remotes(config: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut section = None;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.strip_prefix("[remote \"").and_then(|l| l.split('"').next()).map(str::to_string);
        } else if let Some(name) = &section
            && let Some((key, url)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            out.push((name.clone(), url.trim().trim_matches('"').to_string()));
        }
    }
    out
}
