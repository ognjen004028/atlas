use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
pub struct RawConfig {
    pub db: Option<String>,
    /// Only commits newer than this are indexed: "2025-06-01" or "12 months ago".
    pub since: Option<String>,
    pub claude_bin: Option<String>,
    pub enrich_model: Option<String>,
    /// Batches `atlas enrich` describes at once (default 4).
    pub enrich_parallel: Option<usize>,
    /// Template for the "Port" link: {repo} {key} {branch} {shas}
    pub porter_url: Option<String>,
    pub port: Option<u16>,
    /// Look for a newer release once a day while Atlas runs, and install it (default true).
    pub check_updates: Option<bool>,
    /// What closing the window of the desktop app does (default "tray").
    pub on_close: Option<OnClose>,
    #[serde(default, rename = "repo")]
    pub repos: Vec<RawRepo>,
}

/// What closing the window of the desktop app does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OnClose {
    /// Atlas stays in the tray: it opens at once, and takes up new versions by itself.
    #[default]
    Tray,
    Quit,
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
    /// A commit whose files all match one of these belongs to the first line of a twin pair
    /// only (for example an auth stack) and is never expected on the second line.
    #[serde(default)]
    pub variant_only_paths: Vec<String>,
    /// Subjects that mark a commit or change as variant-only, as above.
    pub variant_only_subjects: Option<String>,
    /// Label for variant-only changes in the UI. Default "variant only".
    pub variant_label: Option<String>,
    /// Environments: a name and the ref deployed there (tracked branch, other branch, tag or sha).
    #[serde(default, rename = "environment")]
    pub environments: Vec<RawEnv>,
    /// Azure DevOps organisation URL for work item titles, e.g. https://dev.azure.com/org
    pub work_item_api: Option<String>,
    /// Environment variable holding a personal access token with Work Items (Read). Default ATLAS_ADO_TOKEN.
    pub work_item_token_env: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RawEnv {
    pub name: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// What the ref stands for, shown instead of it: a sha says little.
    pub note: Option<String>,
}

#[derive(Clone)]
pub struct Config {
    pub db: PathBuf,
    pub since: String,
    pub claude_bin: Option<String>,
    pub enrich_model: String,
    pub enrich_parallel: usize,
    pub porter_url: Option<String>,
    pub port: u16,
    pub check_updates: bool,
    pub on_close: OnClose,
    pub repos: Vec<RepoConfig>,
    /// Why there are no repos, when `load_or_setup` could not read any.
    pub problem: Option<Problem>,
}

/// What keeps `atlas serve` from having a config in force. The page then sets Atlas up, or shows the file's error.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Problem {
    /// No file yet, or one without a single repo.
    Missing,
    /// There is a file, but it does not load.
    Broken,
}

#[derive(Clone)]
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
    pub variant_only_paths: Vec<Regex>,
    pub variant_only_subjects: Option<Regex>,
    pub variant_label: String,
    pub environments: Vec<Env>,
    pub work_item_api: Option<String>,
    pub work_item_token_env: String,
}

#[derive(Clone)]
pub struct Env {
    pub name: String,
    pub git_ref: String,
    pub note: Option<String>,
}

impl RepoConfig {
    /// Second lines of twin pairs: where variant-only changes are not expected.
    pub fn is_base_line(&self, branch: &str) -> bool {
        self.twins.iter().any(|t| t[1] == branch)
    }

    /// Settings that shape changes without touching git: when they differ from the last
    /// index, changes are rebuilt even if no branch moved.
    pub fn rebuild_key(&self) -> String {
        let paths: Vec<&str> = self.variant_only_paths.iter().map(Regex::as_str).collect();
        format!(
            "v4|{}|{}|{}",
            self.ignore_subjects.as_str(),
            paths.join("\u{1f}"),
            self.variant_only_subjects.as_ref().map_or("", Regex::as_str)
        )
    }

    pub fn is_variant_subject(&self, subject: &str) -> bool {
        self.variant_only_subjects.as_ref().is_some_and(|re| re.is_match(subject))
    }

    /// Non-empty file list that only touches variant-only paths.
    pub fn is_variant_files<'a>(&self, mut files: impl Iterator<Item = &'a str>) -> bool {
        if self.variant_only_paths.is_empty() {
            return false;
        }
        let mut any = false;
        let all = files.all(|f| {
            any = true;
            self.variant_only_paths.iter().any(|re| re.is_match(f))
        });
        any && all
    }
}

const DEFAULT_WORK_ITEM_PATTERN: &str = r"\b(\d{5,7})\b";
const DEFAULT_IGNORE_SUBJECTS: &str = r"(?i)^(merge (branch|remote-tracking|pull request)|merged? .* into |chore: merge |revert .merge|reapply .merge)|\b(dev|update|sync)/?[- ]?(sync|with latest|with main|with dev)\b";

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        home_dir().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// ~/.atlas/atlas.toml: the last place looked at, and where setup writes one.
pub fn default_path() -> PathBuf {
    home_dir().join(".atlas").join("atlas.toml")
}

/// --config flag, then ATLAS_CONFIG, then ./atlas.toml, then ~/.atlas/atlas.toml. A file named by the first two is
/// returned whether it exists or not, so that a mistyped path is an error rather than a new file.
pub fn find(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(expand(p));
    }
    if let Ok(p) = std::env::var("ATLAS_CONFIG") {
        return Some(expand(&p));
    }
    [PathBuf::from("atlas.toml"), default_path()].into_iter().find(|p| p.exists())
}

pub fn locate(explicit: Option<&str>) -> Result<PathBuf> {
    find(explicit).with_context(|| {
        format!(
            "no atlas.toml found (tried --config, ATLAS_CONFIG, ./atlas.toml, {}). Run `atlas serve --open` to set \
             Atlas up, or start from a copy of atlas.example.toml.",
            default_path().display()
        )
    })
}

/// The config at `path` for a server whose page can fix what is wrong with it: without repos and with `problem` set
/// when there is no such file, no repo in it, or an error, which is returned as well.
pub fn load_or_setup(path: &Path) -> (Config, Option<anyhow::Error>) {
    let blank = |raw: Option<RawConfig>, problem| {
        let raw = raw.map(|r| RawConfig { repos: vec![], ..r }).unwrap_or_default();
        let cfg = build(raw).expect("nothing to go wrong without repos");
        Config { problem: Some(problem), ..cfg }
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (blank(None, Problem::Missing), None),
        Err(e) => {
            let e = anyhow::Error::from(e).context(format!("reading {}", path.display()));
            return (blank(None, Problem::Broken), Some(e));
        }
    };
    let parse = || toml::from_str::<RawConfig>(&text).with_context(|| format!("parsing {}", path.display()));
    match parse() {
        Ok(raw) if raw.repos.is_empty() => (blank(Some(raw), Problem::Missing), None),
        Ok(raw) => match from_raw(raw, path) {
            Ok(cfg) => (cfg, None),
            // Its port and database still count: the page comes up where it always does.
            Err(e) => (blank(parse().ok(), Problem::Broken), Some(e)),
        },
        Err(e) => (blank(None, Problem::Broken), Some(e)),
    }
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
    build(raw)
}

fn build(raw: RawConfig) -> Result<Config> {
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
        let variant_only_paths = r
            .variant_only_paths
            .iter()
            .map(|p| Regex::new(p).with_context(|| format!("variant_only_paths {p}")))
            .collect::<Result<Vec<_>>>()?;
        let variant_only_subjects = r
            .variant_only_subjects
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| Regex::new(s).context("variant_only_subjects"))
            .transpose()?;
        let mut env_names = std::collections::HashSet::new();
        for e in &r.environments {
            if e.name.trim().is_empty() || e.git_ref.trim().is_empty() {
                bail!("[[repo.environment]] in {} needs a name and a ref", r.name);
            }
            if !env_names.insert(e.name.as_str()) {
                bail!("environment {} appears twice in {}", e.name, r.name);
            }
            if branches.iter().any(|re| re.is_match(&e.name)) {
                bail!("environment name {} in {} matches a tracked branch pattern; pick another name", e.name, r.name);
            }
        }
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
            variant_only_paths,
            variant_only_subjects,
            variant_label: r.variant_label.filter(|s| !s.is_empty()).unwrap_or_else(|| "variant only".into()),
            environments: r
                .environments
                .into_iter()
                .map(|e| Env { name: e.name, git_ref: e.git_ref, note: e.note })
                .collect(),
            work_item_api: r.work_item_api.filter(|s| !s.is_empty()).map(|s| s.trim_end_matches('/').to_string()),
            work_item_token_env: r
                .work_item_token_env
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "ATLAS_ADO_TOKEN".into()),
        });
    }
    Ok(Config {
        db: raw.db.as_deref().map(expand).unwrap_or_else(|| home_dir().join(".atlas").join("atlas.db")),
        since: raw.since.unwrap_or_else(|| "12 months ago".into()),
        claude_bin: raw.claude_bin.filter(|s| !s.is_empty()),
        enrich_model: raw.enrich_model.unwrap_or_else(|| "haiku".into()),
        enrich_parallel: raw.enrich_parallel.unwrap_or(4).clamp(1, 16),
        porter_url: raw.porter_url.filter(|s| !s.is_empty()),
        port: raw.port.unwrap_or(4377),
        check_updates: raw.check_updates.unwrap_or(true),
        on_close: raw.on_close.unwrap_or_default(),
        repos,
        problem: None,
    })
}
