use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct RawConfig {
    pub db: Option<String>,
    /// Only commits newer than this are indexed: "2025-06-01" or "12 months ago".
    pub since: Option<String>,
    pub claude_bin: Option<String>,
    pub enrich_model: Option<String>,
    /// Template for the "Port" link: {repo} {key} {branch} {shas}
    pub porter_url: Option<String>,
    pub port: Option<u16>,
    #[serde(default, rename = "repo")]
    pub repos: Vec<RawRepo>,
}

#[derive(Debug, Deserialize)]
pub struct RawRepo {
    pub name: String,
    pub path: String,
    pub branches: Vec<String>,
    #[serde(default)]
    pub twins: Vec<[String; 2]>,
    #[serde(default)]
    pub work_item_patterns: Vec<String>,
    /// Commit link template, e.g. https://dev.azure.com/org/project/_git/repo/commit/{sha}
    pub commit_url: Option<String>,
    /// Work item link template, e.g. https://dev.azure.com/org/project/_workitems/edit/{id}
    pub work_item_url: Option<String>,
    /// Pull request link template, e.g. https://dev.azure.com/org/project/_git/repo/pullrequest/{id}
    pub pr_url: Option<String>,
    /// Subjects matching this are noise (sync merges and similar) and never become changes.
    pub ignore_subjects: Option<String>,
}

pub struct Config {
    pub db: PathBuf,
    pub since: String,
    pub claude_bin: Option<String>,
    pub enrich_model: String,
    pub porter_url: Option<String>,
    pub port: u16,
    pub repos: Vec<RepoConfig>,
}

pub struct RepoConfig {
    pub name: String,
    pub path: PathBuf,
    pub branches: Vec<Regex>,
    pub twins: Vec<[String; 2]>,
    pub work_item_patterns: Vec<Regex>,
    pub commit_url: Option<String>,
    pub work_item_url: Option<String>,
    pub pr_url: Option<String>,
    pub ignore_subjects: Regex,
}

const DEFAULT_WORK_ITEM_PATTERN: &str = r"\b(\d{5,7})\b";
const DEFAULT_IGNORE_SUBJECTS: &str = r"(?i)^(merge (branch|remote-tracking|pull request)|merged? .* into |chore: merge |revert .merge|reapply .merge)|\b(dev|update|sync)/?[- ]?(sync|with latest|with main|with dev)\b";

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        home_dir().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// --config flag, then ATLAS_CONFIG, then ./atlas.toml, then ~/.atlas/atlas.toml
pub fn locate(explicit: Option<&str>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(expand(p));
    }
    if let Ok(p) = std::env::var("ATLAS_CONFIG") {
        return Ok(expand(&p));
    }
    let local = PathBuf::from("atlas.toml");
    if local.exists() {
        return Ok(local);
    }
    let global = home_dir().join(".atlas").join("atlas.toml");
    if global.exists() {
        return Ok(global);
    }
    bail!(
        "no atlas.toml found (tried --config, ATLAS_CONFIG, ./atlas.toml, {}). Copy atlas.example.toml to start.",
        global.display()
    )
}

pub fn load(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let raw: RawConfig = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    from_raw(raw, path)
}

pub fn from_raw(raw: RawConfig, path: &Path) -> Result<Config> {
    if raw.repos.is_empty() {
        bail!("{} has no [[repo]] entries", path.display());
    }
    let mut repos = Vec::new();
    for r in raw.repos {
        let branches = r
            .branches
            .iter()
            .map(|b| Regex::new(b).with_context(|| format!("branch pattern {b}")))
            .collect::<Result<Vec<_>>>()?;
        let pats = if r.work_item_patterns.is_empty() {
            vec![DEFAULT_WORK_ITEM_PATTERN.to_string()]
        } else {
            r.work_item_patterns.clone()
        };
        let work_item_patterns = pats
            .iter()
            .map(|p| Regex::new(p).with_context(|| format!("work item pattern {p}")))
            .collect::<Result<Vec<_>>>()?;
        let ignore = r.ignore_subjects.as_deref().unwrap_or(DEFAULT_IGNORE_SUBJECTS);
        repos.push(RepoConfig {
            name: r.name,
            path: expand(&r.path),
            branches,
            twins: r.twins,
            work_item_patterns,
            commit_url: r.commit_url,
            work_item_url: r.work_item_url,
            pr_url: r.pr_url,
            ignore_subjects: Regex::new(ignore).context("ignore_subjects")?,
        });
    }
    Ok(Config {
        db: raw.db.as_deref().map(expand).unwrap_or_else(|| home_dir().join(".atlas").join("atlas.db")),
        since: raw.since.unwrap_or_else(|| "12 months ago".into()),
        claude_bin: raw.claude_bin.filter(|s| !s.is_empty()),
        enrich_model: raw.enrich_model.unwrap_or_else(|| "haiku".into()),
        porter_url: raw.porter_url.filter(|s| !s.is_empty()),
        port: raw.port.unwrap_or(4377),
        repos,
    })
}
