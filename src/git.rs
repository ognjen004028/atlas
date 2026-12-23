use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git(repo: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo);
    c.env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn run(mut c: Command) -> Result<String> {
    let out = c.stderr(Stdio::piped()).stdout(Stdio::piped()).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => anyhow!("git was not found: install it, and make sure it is on the PATH"),
        _ => anyhow::Error::from(e).context("running git"),
    })?;
    if !out.status.success() {
        bail!("git failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs git with `input` on stdin, returning stdout. Stdin is written from a thread so large
/// inputs and outputs cannot deadlock.
fn run_stdin(mut c: Command, input: String) -> Result<String> {
    let mut child =
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("spawning git")?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out)?;
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err)?;
    let status = child.wait()?;
    let _ = writer.join();
    if !status.success() {
        bail!("git failed: {}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub fn fetch(repo: &Path) -> Result<()> {
    let mut c = git(repo);
    c.args(["fetch", "--all", "--prune", "--quiet"]);
    run(c).map(|_| ())
}

/// (short ref name, sha) for local and remote-tracking branches.
pub fn list_refs(repo: &Path) -> Result<Vec<(String, String)>> {
    let mut c = git(repo);
    c.args(["for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads", "refs/remotes"]);
    Ok(run(c)?
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(name, _)| !name.ends_with("/HEAD"))
        .map(|(n, s)| (n.to_string(), s.to_string()))
        .collect())
}

/// (short ref name, committer time) for local and remote-tracking branches, newest first. Symbolic refs such as
/// origin/HEAD are left out.
pub fn list_refs_dated(repo: &Path) -> Result<Vec<(String, i64)>> {
    let mut c = git(repo);
    c.args([
        "for-each-ref",
        "--sort=-committerdate",
        "--format=%(refname:short)%09%(committerdate:unix)%09%(symref)",
        "refs/heads",
        "refs/remotes",
    ]);
    Ok(run(c)?
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, time, symref) = (f.next()?, f.next()?, f.next().unwrap_or(""));
            (symref.is_empty() && !name.ends_with("/HEAD")).then(|| (name.to_string(), time.parse().unwrap_or(0)))
        })
        .collect())
}

/// The folder of the repository `path` is in. A bare repository is its own.
pub fn toplevel(path: &Path) -> Result<PathBuf> {
    let ask = |what: &str| {
        let mut c = git(path);
        c.args(["rev-parse", what]);
        // Git answers with forward slashes everywhere; collecting the parts gives this system's own.
        run(c).map(|s| Path::new(s.trim_end_matches(['\r', '\n'])).components().collect::<PathBuf>())
    };
    ask("--show-toplevel").or_else(|e| if path.join("HEAD").is_file() { ask("--absolute-git-dir") } else { Err(e) })
}

/// (name, URL) of every remote, in the order of the config.
pub fn remotes(repo: &Path) -> Vec<(String, String)> {
    let mut c = git(repo);
    c.args(["config", "--get-regexp", r"^remote\..*\.url$"]);
    // No remote at all is an error to git.
    let out = run(c).unwrap_or_default();
    out.lines()
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(key, url)| {
            Some((key.strip_prefix("remote.")?.strip_suffix(".url")?.to_string(), url.to_string()))
        })
        .collect()
}

/// The branch a remote calls its main one, as `origin/main`, when a clone or `git remote set-head` recorded it.
pub fn remote_head(repo: &Path, remote: &str) -> Option<String> {
    let mut c = git(repo);
    c.args(["symbolic-ref", "--quiet", "--short", &format!("refs/remotes/{remote}/HEAD")]);
    run(c).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Commits only on `a` and only on `b`.
pub fn left_right_count(repo: &Path, a: &str, b: &str) -> Result<(usize, usize)> {
    let mut c = git(repo);
    c.args(["rev-list", "--left-right", "--count", &format!("{a}...{b}"), "--"]);
    let out = run(c)?;
    let mut n = out.split_whitespace().map(|x| x.parse().unwrap_or(0));
    Ok((n.next().unwrap_or(0), n.next().unwrap_or(0)))
}

/// The non-merge commits on one side only, as (side, subject): side is '<' for `a`, '>' for `b`, and '=' for a
/// commit with an identical patch on the other side.
pub fn one_sided(repo: &Path, a: &str, b: &str) -> Result<Vec<(char, String)>> {
    let mut c = git(repo);
    c.args(["log", "--left-right", "--cherry-mark", "--no-merges", "--format=%m%x09%s", &format!("{a}...{b}"), "--"]);
    Ok(run(c)?
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter_map(|(m, s)| Some((m.chars().next()?, s.to_string())))
        .collect())
}

/// Whether two revisions hold the same files.
pub fn same_tree(repo: &Path, a: &str, b: &str) -> Result<bool> {
    let mut c = git(repo);
    c.args(["rev-parse", &format!("{a}^{{tree}}"), &format!("{b}^{{tree}}")]);
    let out = run(c)?;
    let trees: Vec<&str> = out.lines().collect();
    Ok(trees.len() == 2 && trees[0] == trees[1])
}

/// The commit a ref, tag or sha points to, or None when it does not resolve.
pub fn resolve(repo: &Path, rev: &str) -> Option<String> {
    let mut c = git(repo);
    c.args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]);
    run(c).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// A commit as a branch shows it.
pub struct Tip {
    pub sha: String,
    pub time: i64,
    pub subject: String,
}

/// The newest first-parent commit of `rev`, from before `before` (a date and time in this computer's time zone) when
/// there is one.
pub fn last_before(repo: &Path, rev: &str, before: Option<&str>) -> Result<Option<Tip>> {
    let mut c = git(repo);
    c.args(["log", "-1", "--first-parent", "--no-color", "--format=%H%x09%ct%x09%s"]);
    if let Some(b) = before {
        c.arg(format!("--before={b}"));
    }
    c.args([rev, "--"]);
    let out = run(c)?;
    let mut f = out.trim_end().splitn(3, '\t');
    let (Some(sha), Some(time)) = (f.next().filter(|s| !s.is_empty()), f.next()) else { return Ok(None) };
    Ok(Some(Tip {
        sha: sha.to_string(),
        time: time.parse().unwrap_or(0),
        subject: f.next().unwrap_or_default().to_string(),
    }))
}

pub fn rev_list(repo: &Path, rev: &str, since: &str) -> Result<Vec<String>> {
    let mut c = git(repo);
    c.args(["rev-list", &format!("--since={since}"), rev, "--"]);
    Ok(run(c)?.lines().map(str::to_string).collect())
}

pub fn rev_list_first_parent(repo: &Path, rev: &str, since: &str) -> Result<Vec<String>> {
    let mut c = git(repo);
    c.args(["rev-list", "--first-parent", &format!("--since={since}"), rev, "--"]);
    Ok(run(c)?.lines().map(str::to_string).collect())
}

/// Commits reachable from `include` and not from `exclude`, at most `max` of them.
pub fn range(repo: &Path, include: &str, exclude: &str, max: usize) -> Result<Vec<String>> {
    let mut c = git(repo);
    c.args(["rev-list", &format!("--max-count={max}"), include, &format!("^{exclude}"), "--"]);
    Ok(run(c)?.lines().map(str::to_string).collect())
}

/// First-parent commits of `a` that are not reachable from `b`, oldest first.
pub fn first_parent_gap(repo: &Path, a: &str, b: &str, since: &str) -> Result<Vec<String>> {
    let mut c = git(repo);
    c.args(["rev-list", "--first-parent", "--reverse", &format!("--since={since}"), a, &format!("^{b}"), "--"]);
    Ok(run(c)?.lines().map(str::to_string).collect())
}

pub struct RawCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    pub subject: String,
    pub body: String,
    pub files: Vec<String>,
}

const LOCK_EXCLUDES: [&str; 4] = [
    ":(exclude,glob)**/package-lock.json",
    ":(exclude,glob)**/pnpm-lock.yaml",
    ":(exclude,glob)**/yarn.lock",
    ":(exclude,glob)**/*.lock",
];

pub fn log_meta(repo: &Path, shas: &[String]) -> Result<Vec<RawCommit>> {
    if shas.is_empty() {
        return Ok(vec![]);
    }
    let mut c = git(repo);
    c.args([
        "log",
        "--no-walk=unsorted",
        "--stdin",
        "--no-color",
        "--name-only",
        "--format=%x1e%H%x1f%P%x1f%an%x1f%ct%x1f%s%x1f%b%x1f",
    ]);
    let out = run_stdin(c, shas.join("\n") + "\n")?;
    let mut commits = Vec::with_capacity(shas.len());
    for rec in out.split('\x1e').filter(|r| !r.trim().is_empty()) {
        let parts: Vec<&str> = rec.splitn(7, '\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        commits.push(RawCommit {
            sha: parts[0].trim().to_string(),
            parents: parts[1].split_whitespace().map(str::to_string).collect(),
            author: parts[2].to_string(),
            time: parts[3].trim().parse().unwrap_or(0),
            subject: parts[4].to_string(),
            body: parts[5].trim().to_string(),
            files: parts[6].lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
        });
    }
    Ok(commits)
}

/// (sha, stable patch-id) for the non-merge commits among `shas`. Lock files are left out of
/// the diff so a regenerated lockfile does not hide an otherwise identical cherry-pick.
pub fn patch_ids(repo: &Path, shas: &[String]) -> Result<Vec<(String, String)>> {
    if shas.is_empty() {
        return Ok(vec![]);
    }
    let mut log = git(repo);
    log.args([
        "log",
        "--no-walk=unsorted",
        "--stdin",
        "--no-merges",
        "-p",
        "--no-color",
        "--no-ext-diff",
        "--format=commit %H",
        "--",
        ".",
    ]);
    log.args(LOCK_EXCLUDES);
    let mut log =
        log.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("spawning git log")?;
    let mut stdin = log.stdin.take().unwrap();
    let input = shas.join("\n") + "\n";
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let mut pid = git(repo);
    pid.args(["patch-id", "--stable"]);
    let out = pid
        .stdin(Stdio::from(log.stdout.take().unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .context("running git patch-id")?;
    let _ = writer.join();
    let _ = log.wait();
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(p, s)| (s.to_string(), p.to_string()))
        .collect())
}
