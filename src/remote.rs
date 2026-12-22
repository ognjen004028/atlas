//! Git remote URLs: who hosts a repository, and the web pages of its commits, pull requests and work items.

use serde::Serialize;

/// Link templates as atlas.toml takes them, with `{sha}` and `{id}` left to fill in.
#[derive(Debug, PartialEq, Serialize)]
pub struct Links {
    pub commit_url: String,
    pub pr_url: String,
    pub work_item_url: String,
}

/// The host and the path segments of a remote URL, in URL form (`https://user:token@host:443/a/b.git`) or the short ssh
/// form (`git@host:a/b.git`). User names, tokens and ports are dropped. None for a path on this machine.
fn split(url: &str) -> Option<(String, Vec<String>)> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        rest.split_once('/')?
    } else {
        // One letter before the colon is a Windows drive.
        url.split_once(':').filter(|(host, _)| host.len() > 1 && !host.contains(['/', '\\']))?
    };
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(encode).collect();
    (!host.is_empty() && !segments.is_empty()).then_some((host, segments))
}

/// A path segment that is safe inside a link template: anything unusual percent-encoded, `%20` and the like kept.
fn encode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let hex = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_hexdigit);
    let mut out = String::with_capacity(segment.len());
    for (i, b) in bytes.iter().enumerate() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(b) || (*b == b'%' && hex(i + 1) && hex(i + 2)) {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Organisation, project and repository of an Azure DevOps remote, in any of the forms it has had.
fn azure(host: &str, path: &[String]) -> Option<[String; 3]> {
    let owned = |a: &str, b: &str, c: &str| Some([a.to_string(), b.to_string(), c.to_string()]);
    if host == "ssh.dev.azure.com" || host == "vs-ssh.visualstudio.com" {
        let [v, org, project, repo] = path else { return None };
        return if v == "v3" { owned(org, project, repo) } else { None };
    }
    // https://dev.azure.com/org/project/_git/repo, or org.visualstudio.com with an optional DefaultCollection. A
    // repository with the name of its project may leave the project out.
    let (org, rest) = match host.strip_suffix(".visualstudio.com") {
        Some(org) => (org.to_string(), path),
        None if host == "dev.azure.com" => (path.first()?.clone(), &path[1..]),
        None => return None,
    };
    let rest =
        if rest.first().is_some_and(|s| s.eq_ignore_ascii_case("DefaultCollection")) { &rest[1..] } else { rest };
    let git = rest.iter().position(|s| s == "_git")?;
    let repo = rest[git + 1..].iter().find(|s| *s != "_optimized" && *s != "_full")?;
    let project = if git == 0 { repo } else { &rest[git - 1] };
    owned(&org, project, repo)
}

fn github(host: &str, path: &[String]) -> Option<[String; 2]> {
    let [owner, repo] = path else { return None };
    matches!(host, "github.com" | "www.github.com" | "ssh.github.com").then(|| [owner.clone(), repo.clone()])
}

/// Who hosts the remote, as people say it; the bare host name when it is none of the known ones.
pub fn host(url: &str) -> Option<String> {
    let (host, path) = split(url)?;
    Some(if azure(&host, &path).is_some() {
        "Azure DevOps".into()
    } else if github(&host, &path).is_some() {
        "GitHub".into()
    } else {
        match host.as_str() {
            "gitlab.com" => "GitLab".into(),
            "bitbucket.org" => "Bitbucket".into(),
            _ => host,
        }
    })
}

/// Link templates for a remote on GitHub or Azure DevOps.
pub fn links(url: &str) -> Option<Links> {
    let (host, path) = split(url)?;
    if let Some([org, project, repo]) = azure(&host, &path) {
        let base = format!("https://dev.azure.com/{org}/{project}");
        return Some(Links {
            commit_url: format!("{base}/_git/{repo}/commit/{{sha}}"),
            pr_url: format!("{base}/_git/{repo}/pullrequest/{{id}}"),
            work_item_url: format!("{base}/_workitems/edit/{{id}}"),
        });
    }
    let [owner, repo] = github(&host, &path)?;
    let base = format!("https://github.com/{owner}/{repo}");
    Some(Links {
        commit_url: format!("{base}/commit/{{sha}}"),
        pr_url: format!("{base}/pull/{{id}}"),
        work_item_url: format!("{base}/issues/{{id}}"),
    })
}

/// The remote that counts: `origin`, else the first one.
pub fn preferred(remotes: &[(String, String)]) -> Option<&(String, String)> {
    remotes.iter().find(|(name, _)| name == "origin").or(remotes.first())
}
