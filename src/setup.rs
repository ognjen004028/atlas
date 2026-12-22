//! First-run setup and *Add repository*: what a repository offers (its branches and which of them to start with, links
//! worked out from its remote), and the atlas.toml text that comes out of the choices.

use crate::{config, git, remote, settings};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
/// Releases ticked to start with.
const SUGGESTED: usize = 3;

/// A numbered release branch: what comes before the number, the number, and a `.x` after it.
static NUMBERED_RE: LazyLock<Regex> = LazyLock::new(|| {
    let word = r"(?:releases?|rel|support|stable|maint|version)";
    Regex::new(&format!(r"(?i)^(.*?(?:^|[/_-]){word}[-_/.]?v?|(?:.*?/)?[rv])(\d+(?:\.\d+)*)(\.x)?$")).unwrap()
});
/// A line people keep, by name alone.
static RELEASE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[/_-])(?:releases?|rel|support|stable|maint|prod|production)(?:[/_-]|$)").unwrap()
});
/// Work on its way somewhere, whatever else the name says.
static WORK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|/)(?:feat|features?|bug|bugs|bugfix|fix|fixes|tasks?|topic|users?|dependabot|renovate)/")
        .unwrap()
});

/// A release branch in its family: the branches that differ only in the number.
#[derive(Clone, Debug, PartialEq)]
struct Numbered<'a> {
    stem: &'a str,
    suffix: &'a str,
    version: Vec<u64>,
    /// Which parts of the number have a leading zero, as the second one of `2024.09`.
    padded: Vec<bool>,
}

impl Numbered<'_> {
    fn same_family(&self, other: &Self) -> bool {
        self.stem == other.stem && self.suffix == other.suffix
    }
}

fn numbered(name: &str) -> Option<Numbered<'_>> {
    if WORK_RE.is_match(name) {
        return None;
    }
    let c = NUMBERED_RE.captures(name)?;
    let number = c.get(2)?.as_str();
    Some(Numbered {
        stem: c.get(1)?.as_str(),
        suffix: c.get(3).map_or("", |m| m.as_str()),
        version: number.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?,
        padded: number.split('.').map(|n| n.len() > 1 && n.starts_with('0')).collect(),
    })
}

/// A regex (alternatives, no group around them) for whole numbers from `n` up. With `strict`, a number with more
/// digits does not start with a zero: `0*` in front of the group has taken those.
fn from(n: u64, strict: bool) -> String {
    let digits: Vec<u64> = n.to_string().bytes().map(|b| u64::from(b - b'0')).collect();
    let head = |i: usize| digits[..i].iter().map(u64::to_string).collect::<String>();
    let any = |count: usize| match count {
        0 => String::new(),
        1 => r"\d".to_string(),
        n => format!(r"\d{{{n}}}"),
    };
    let last = digits.len() - 1;
    let mut out = Vec::new();
    for i in (0..=last).rev() {
        // The same digits up to here, then a higher one; the last digit may also be the same.
        let class = match digits[i] + u64::from(i < last) {
            0 => r"\d".to_string(),
            9 => "9".to_string(),
            8 => "[89]".to_string(),
            low @ 1..=7 => format!("[{low}-9]"),
            _ => continue,
        };
        out.push(format!("{}{class}{}", head(i), any(last - i)));
    }
    out.push(match (strict, digits.len()) {
        (false, n) => format!(r"\d{{{},}}", n + 1),
        (true, 1) => r"[1-9]\d+".to_string(),
        (true, n) => format!(r"[1-9]\d{{{n},}}"),
    });
    out.join("|")
}

/// A pattern for a family of release branches, from `version` up. Later versions may have more parts.
fn from_version(family: &Numbered, version: &[u64], parts: bool) -> String {
    let padded = |i: usize| family.padded.get(i) == Some(&true);
    let zeros = |i: usize| if padded(i) { "0*" } else { "" };
    let last = version.len() - 1;
    let number = if parts {
        let alternatives: Vec<String> = (0..=last)
            .map(|i| {
                let same: String = (0..i).map(|i| format!(r"{}{}\.", zeros(i), version[i])).collect();
                let n = version[i] + u64::from(i < last);
                format!(r"{same}{}({})(\.\d+)*", zeros(i), from(n, padded(i)))
            })
            .collect();
        match alternatives.as_slice() {
            [one] => one.clone(),
            many => format!("({})", many.join("|")),
        }
    } else {
        format!("({})", from(version[0], padded(0)))
    };
    let zeros = if parts { "" } else { zeros(0) };
    let (stem, suffix) = (settings::escape_name(family.stem), settings::escape_name(family.suffix));
    format!("^{stem}{zeros}{number}{suffix}$")
}

/// Branch patterns that match exactly the `chosen` ones of `refs`. With `follow`, release branches made later match as
/// well: each family of numbered releases with a chosen member gets a pattern that starts at the oldest of its newest
/// releases that are all chosen, or after the newest one when that is not chosen.
pub fn patterns(refs: &[String], chosen: &[String], follow: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut families: Vec<Numbered> = Vec::new();
    let mut covered: Vec<&str> = Vec::new();
    for name in chosen {
        let family = numbered(name).filter(|n| follow && !families.iter().any(|f| f.same_family(n)));
        if let Some(family) = family {
            let mut members: Vec<(&str, Numbered)> = refs
                .iter()
                .filter_map(|r| Some((r.as_str(), numbered(r)?)))
                .filter(|(_, n)| n.same_family(&family))
                .collect();
            members.sort_by(|(_, a), (_, b)| b.version.cmp(&a.version));
            let run = members.iter().take_while(|(r, _)| chosen.iter().any(|c| c == r)).count();
            let start = match run {
                0 => {
                    let mut next = members[0].1.version.clone();
                    *next.last_mut().unwrap() += 1;
                    next
                }
                n => members[n - 1].1.version.clone(),
            };
            let parts = members.iter().any(|(_, n)| n.version.len() > 1);
            let part = |i: usize| members.iter().any(|(_, n)| n.padded.get(i) == Some(&true));
            let any = Numbered { padded: (0..start.len()).map(part).collect(), ..family.clone() };
            out.push(from_version(&any, &start, parts));
            covered.extend(members[..run].iter().map(|(r, _)| *r));
            families.push(family);
        }
        if !covered.contains(&name.as_str()) {
            out.push(format!("^{}$", settings::escape_name(name)));
        }
    }
    out
}

/// A repository someone picked or pasted the path of: its branches, the ones worth keeping first, and which to start
/// with.
pub fn inspect(input: &str) -> Result<Value> {
    // Explorer's "Copy as path" adds quotes.
    let typed = input.trim().trim_matches(['"', '\'']).trim();
    if typed.is_empty() {
        bail!("which folder?");
    }
    let path = config::expand(typed);
    if !path.is_dir() {
        bail!("there is no folder {}", path.display());
    }
    let top = match git::toplevel(&path) {
        Ok(top) => top,
        Err(e) if format!("{e:#}").contains("not a git repository") => {
            bail!("{} is not in a git repository", path.display())
        }
        Err(e) => return Err(e),
    };
    let remotes = git::remotes(&top);
    let refs = git::list_refs_dated(&top)?;
    if refs.is_empty() {
        bail!("{} has no commits yet", top.display());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let url = remote::preferred(&remotes).map(|(_, url)| url.as_str());
    // A remote that was never fetched has no branches to suggest.
    let fetched: Vec<(String, String)> = remotes
        .iter()
        .filter(|(name, _)| refs.iter().any(|(r, _)| r.strip_prefix(name.as_str()).is_some_and(|r| r.starts_with('/'))))
        .cloned()
        .collect();
    let main = main_branch(&top, remote::preferred(&fetched).map(|(name, _)| name.as_str()), &refs);
    let (refs, chosen) = suggest(refs, &fetched, main.as_deref(), now);
    let name = top.file_name().map_or_else(|| "repo".into(), |n| n.to_string_lossy().into_owned());
    Ok(json!({
        "name": name.strip_suffix(".git").unwrap_or(&name),
        "path": top.to_string_lossy(),
        "host": url.and_then(remote::host),
        "links": url.and_then(remote::links).is_some(),
        "refs": refs.iter().map(|(name, time)| json!({
            "name": name, "time": time, "release": numbered(name).is_some(),
        })).collect::<Vec<_>>(),
        "chosen": chosen,
    }))
}

/// The branch everything lands on: what the remote says, else a usual name.
fn main_branch(repo: &Path, remote: Option<&str>, refs: &[(String, i64)]) -> Option<String> {
    let there = |name: &String| refs.iter().any(|(r, _)| r == name);
    remote.and_then(|r| git::remote_head(repo, r)).filter(there).or_else(|| {
        let prefix = remote.map_or(String::new(), |r| format!("{r}/"));
        ["main", "master", "trunk", "develop", "dev"].iter().map(|n| format!("{prefix}{n}")).find(there)
    })
}

/// `refs` (newest first) with the likely ones in front, and the ones to start with: main and the newest releases.
pub(crate) fn suggest(
    refs: Vec<(String, i64)>,
    remotes: &[(String, String)],
    main: Option<&str>,
    now: i64,
) -> (Vec<(String, i64)>, Vec<String>) {
    let of = |name: &str, remote: &str| name.strip_prefix(remote).is_some_and(|r| r.starts_with('/'));
    let preferred = remote::preferred(remotes).map(|(name, _)| name.as_str());
    // Local branches are often stale copies of the remote ones; without a remote they are all there is.
    let ours = |name: &str| preferred.is_none_or(|r| of(name, r));
    let local = |name: &str| preferred.is_some() && !remotes.iter().any(|(r, _)| of(name, r));

    let mut families: Vec<(Numbered, usize, i64)> = Vec::new();
    for (name, time) in refs.iter().filter(|(name, _)| ours(name)) {
        let Some(n) = numbered(name) else { continue };
        match families.iter_mut().find(|(f, ..)| f.same_family(&n)) {
            Some((_, count, newest)) => {
                *count += 1;
                *newest = (*newest).max(*time);
            }
            None => families.push((n, 1, *time)),
        }
    }
    let family = families
        .into_iter()
        .max_by_key(|(_, count, newest)| (*count, *newest))
        .map(|(f, ..)| (f.stem.to_string(), f.suffix.to_string()));
    let version = |name: &str| {
        numbered(name).filter(|n| family.as_ref().is_some_and(|(s, x)| n.stem == s && n.suffix == x)).map(|n| n.version)
    };

    let mut chosen: Vec<String> = main.map(str::to_string).into_iter().collect();
    if family.is_some() {
        let mut releases: Vec<(&String, i64, Vec<u64>)> =
            refs.iter().filter_map(|(name, time)| Some((name, *time, version(name)?))).collect();
        releases.sort_by(|a, b| b.2.cmp(&a.2));
        let recent = releases.iter().take(SUGGESTED).filter(|(_, time, _)| now - time < 730 * DAY);
        chosen.extend(recent.map(|(name, ..)| (*name).clone()));
    } else {
        let kept = refs.iter().filter(|(name, time)| {
            ours(name)
                && Some(name.as_str()) != main
                && !WORK_RE.is_match(name)
                && RELEASE_RE.is_match(name)
                && now - time < 365 * DAY
        });
        chosen.extend(kept.take(SUGGESTED).map(|(name, _)| name.clone()));
    }

    let mut ranked: Vec<(u8, Vec<u64>, (String, i64))> = refs
        .into_iter()
        .map(|(name, time)| {
            let (rank, v) = if Some(name.as_str()) == main {
                (0, vec![])
            } else if let Some(v) = version(&name) {
                (1, v)
            } else if local(&name) {
                (4, vec![])
            } else if !WORK_RE.is_match(&name) && (numbered(&name).is_some() || RELEASE_RE.is_match(&name)) {
                (2, vec![])
            } else {
                (3, vec![])
            };
            (rank, v, (name, time))
        })
        .collect();
    // Stable: within a rank without versions, the newest stay first.
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    (ranked.into_iter().map(|(.., r)| r).collect(), chosen)
}

/// What someone chose for one repository.
#[derive(Deserialize)]
pub struct Choice {
    pub name: String,
    pub path: String,
    pub branches: Vec<String>,
    /// Track release branches made later as well.
    pub follow: bool,
}

/// `text` with a `[[repo]]` for every choice, and `since` when given. An empty text starts a new file.
pub fn draft(text: &str, choices: &[Choice], since: Option<&str>) -> Result<String> {
    let mut text = settings::or_new(text);
    if let Some(since) = since {
        text = settings::set_key(&text, "since", since)?;
    }
    for c in choices {
        let path = PathBuf::from(&c.path);
        if c.branches.is_empty() {
            bail!("choose at least one branch of {}", c.name);
        }
        let refs: Vec<String> = git::list_refs_dated(&path)?.into_iter().map(|(name, _)| name).collect();
        let links = remote::preferred(&git::remotes(&path)).and_then(|(_, url)| remote::links(url));
        let patterns = patterns(&refs, &c.branches, c.follow);
        text = settings::add_repo(&text, &c.name, &c.path, &patterns, links.as_ref())?;
    }
    Ok(text)
}

/// The arguments that make `atlas mcp` with this config available to Claude Code in every project of this user.
pub(crate) fn claude_args(exe: &Path, config: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["mcp", "add", "--scope", "user", "atlas", "--"].map(Into::into).to_vec();
    args.extend([exe.into(), "mcp".into(), "--config".into(), config.into()]);
    args
}

/// Adds Atlas to Claude Code. False when it already has a server of that name, which is left as it is.
pub fn connect_claude(claude: &Path, exe: &Path, config: &Path) -> Result<bool> {
    let mut c = Command::new(claude);
    c.args(claude_args(exe, &std::path::absolute(config)?));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child =
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting Claude Code")?;
    let end = Instant::now() + Duration::from_secs(60);
    while child.try_wait()?.is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            bail!("Claude Code did not answer within a minute");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output()?;
    if out.status.success() {
        return Ok(true);
    }
    let said = format!("{}\n{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    if said.contains("already exists") {
        return Ok(false);
    }
    bail!("Claude Code said: {}", said.trim())
}
