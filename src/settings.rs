//! The Settings tab: checks a draft of atlas.toml against git, applies visual edits to it without losing comments or
//! layout, and tells twin candidates apart (replayed lines versus one line merged into the other).

use crate::config::{self, RawConfig};
use crate::remote::Links;
use crate::{git, index};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

/// A draft checked the way `atlas` would load it, with what each repo's branch patterns match in git. `ok` is false
/// when the draft cannot be saved; `error` then says why, with the line when the TOML itself is broken.
pub fn check(text: &str, path: &Path) -> Value {
    let raw: RawConfig = match toml::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            let line = e.span().map(|s| text[..s.start.min(text.len())].lines().count().max(1));
            return json!({ "ok": false, "error": { "message": e.message(), "line": line }, "repos": [] });
        }
    };
    let repos: Vec<Value> = raw.repos.iter().map(repo_report).collect();
    let on_close = raw.on_close.unwrap_or_default();
    let error = config::from_raw(raw, path).err().map(|e| json!({ "message": format!("{e:#}"), "line": null }));
    json!({ "ok": error.is_none(), "error": error, "repos": repos, "on_close": on_close })
}

/// One repo of a draft: its refs and which pattern tracks each, twins and environments, and warnings for things that
/// load but are likely mistakes.
fn repo_report(r: &config::RawRepo) -> Value {
    let path = config::expand(&r.path);
    let mut warnings = Vec::new();
    let refs = match git::list_refs_dated(&path) {
        Ok(refs) => refs,
        Err(e) => {
            warnings.push(format!("{} is not a git repository git can read: {e:#}", path.display()));
            vec![]
        }
    };
    let patterns: Vec<Option<regex::Regex>> = r.branches.iter().map(|p| regex::Regex::new(p).ok()).collect();
    let mut counts = vec![0usize; patterns.len()];
    let mut tracked = Vec::new();
    let refs_json: Vec<Value> = refs
        .iter()
        .map(|(name, time)| {
            let hit = patterns.iter().position(|re| re.as_ref().is_some_and(|re| re.is_match(name)));
            if let Some(i) = hit {
                counts[i] += 1;
                tracked.push(name.as_str());
            }
            json!({ "name": name, "time": time, "pattern": hit })
        })
        .collect();
    if !refs.is_empty() {
        for (p, n) in r.branches.iter().zip(&counts) {
            if *n == 0 {
                warnings.push(format!("branch pattern {p} matches no branch"));
            }
        }
    }
    for [a, b] in &r.twins {
        for side in [a, b] {
            if !refs.is_empty() && !tracked.contains(&side.as_str()) {
                warnings.push(format!("twin {side} is not a tracked branch"));
            }
        }
    }
    let environments: Vec<Value> = r
        .environments
        .iter()
        .map(|e| {
            let resolves = !refs.is_empty() && git::resolve(&path, &e.git_ref).is_some();
            if !refs.is_empty() && !resolves {
                warnings.push(format!("environment {} points at {}, which does not resolve", e.name, e.git_ref));
            }
            json!({ "name": e.name, "ref": e.git_ref, "note": e.note, "resolves": resolves })
        })
        .collect();
    json!({
        "name": r.name,
        "path": path.to_string_lossy(),
        "patterns": r.branches.iter().zip(&counts).map(|(p, n)| json!({ "pattern": p, "count": n })).collect::<Vec<_>>(),
        "refs": refs_json,
        "twins": r.twins,
        "environments": environments,
        "warnings": warnings,
    })
}

/// A visual edit, applied to the draft text. `repo` is the index of the `[[repo]]` table.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Edit {
    /// Track one branch by its exact name.
    TrackBranch {
        repo: usize,
        branch: String,
    },
    RemovePattern {
        repo: usize,
        index: usize,
    },
    AddTwin {
        repo: usize,
        variant: String,
        base: String,
    },
    RemoveTwin {
        repo: usize,
        index: usize,
    },
    AddEnvironment {
        repo: usize,
        name: String,
        git_ref: String,
    },
    RemoveEnvironment {
        repo: usize,
        index: usize,
    },
    /// Point environments at new refs, by name; the ones that are not there yet are added.
    SetEnvironments {
        repo: usize,
        environments: Vec<NewEnvironment>,
    },
    /// What closing the app's window does.
    OnClose {
        value: config::OnClose,
    },
}

#[derive(Deserialize)]
pub struct NewEnvironment {
    pub name: String,
    pub git_ref: String,
    pub note: String,
}

/// Applies `edit` to the draft and returns the new text. Comments, order and the rest of the layout are kept.
pub fn apply(text: &str, edit: &Edit) -> Result<String> {
    if let Edit::OnClose { value } = edit {
        let value = match value {
            config::OnClose::Tray => "tray",
            config::OnClose::Quit => "quit",
        };
        return set_key(text, "on_close", value);
    }
    let mut doc: DocumentMut = text.parse().context("fix the TOML error first")?;
    let repos = doc.get_mut("repo").and_then(Item::as_array_of_tables_mut).ok_or_else(|| anyhow!("no [[repo]]"))?;
    let repo_index = match edit {
        Edit::TrackBranch { repo, .. }
        | Edit::RemovePattern { repo, .. }
        | Edit::AddTwin { repo, .. }
        | Edit::RemoveTwin { repo, .. }
        | Edit::AddEnvironment { repo, .. }
        | Edit::RemoveEnvironment { repo, .. }
        | Edit::SetEnvironments { repo, .. } => *repo,
        Edit::OnClose { .. } => unreachable!("handled above"),
    };
    let repo = repos.get_mut(repo_index).ok_or_else(|| anyhow!("there is no repo {repo_index}"))?;
    match edit {
        Edit::TrackBranch { branch, .. } => {
            if branch.trim().is_empty() {
                bail!("which branch?");
            }
            push_line(array(repo, "branches")?, literal(&format!("^{}$", escape_name(branch))));
        }
        Edit::RemovePattern { index, .. } => remove_at(array(repo, "branches")?, *index)?,
        Edit::AddTwin { variant, base, .. } => {
            if variant == base || variant.is_empty() || base.is_empty() {
                bail!("a twin pair needs two different branches");
            }
            let mut pair = toml_edit::Array::new();
            pair.push(variant.as_str());
            pair.push(base.as_str());
            push_line(array(repo, "twins")?, pair.into());
        }
        Edit::RemoveTwin { index, .. } => remove_at(array(repo, "twins")?, *index)?,
        Edit::AddEnvironment { name, git_ref, .. } => {
            if name.trim().is_empty() || git_ref.trim().is_empty() {
                bail!("an environment needs a name and a ref");
            }
            environments(repo)?.push(environment(name, git_ref));
        }
        Edit::SetEnvironments { environments: new, .. } => {
            let envs = environments(repo)?;
            for (i, e) in new.iter().enumerate() {
                let name = e.name.trim();
                if name.is_empty() || e.git_ref.trim().is_empty() {
                    bail!("an environment needs a name and a ref");
                }
                if new[..i].iter().any(|o| o.name.trim() == name) {
                    bail!("{name} is there twice: give each environment its own name");
                }
                let old = envs.iter_mut().find(|t| t.get("name").and_then(Item::as_str) == Some(name));
                match old {
                    Some(t) => {
                        set_value(t, "ref", e.git_ref.trim());
                        set_value(t, "note", &e.note);
                    }
                    None => {
                        let mut t = environment(name, &e.git_ref);
                        t.insert("note", toml_edit::value(&e.note));
                        envs.push(t);
                    }
                }
            }
        }
        Edit::RemoveEnvironment { index, .. } => {
            let envs = repo
                .get_mut("environment")
                .and_then(Item::as_array_of_tables_mut)
                .ok_or_else(|| anyhow!("this repo has no environments"))?;
            if *index >= envs.len() {
                bail!("there is no environment {index}");
            }
            envs.remove(*index);
        }
        Edit::OnClose { .. } => {}
    }
    Ok(place_new_tables(doc))
}

/// The `[[repo.environment]]` tables of a repo, none yet included.
fn environments(repo: &mut Table) -> Result<&mut ArrayOfTables> {
    repo.entry("environment")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| anyhow!("environment is not a list of [[repo.environment]] tables"))
}

fn environment(name: &str, git_ref: &str) -> Table {
    let mut t = Table::new();
    t.insert("name", toml_edit::value(name.trim()));
    t.insert("ref", toml_edit::value(git_ref.trim()));
    t
}

/// Sets a key of a table in place: `insert` would drop the comment above it.
fn set_value(t: &mut Table, key: &str, value: &str) {
    let mut new: toml_edit::Value = value.into();
    match t.get_mut(key) {
        Some(item) => {
            if let Some(old) = item.as_value() {
                *new.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(new);
        }
        None => {
            t.insert(key, Item::Value(new));
        }
    }
}

/// The draft, or the start of a new file when there is none yet.
pub fn or_new(text: &str) -> String {
    if !text.trim().is_empty() {
        return text.to_string();
    }
    "# What Atlas reads. Change it here or in the Settings tab. Every key is explained in\n\
     # https://github.com/ognjen004028/atlas/blob/main/atlas.example.toml\n\
     since = \"12 months ago\"\n"
        .to_string()
}

/// Sets a key above the `[[repo]]` tables, keeping a comment behind the old value.
pub fn set_key(text: &str, key: &str, value: &str) -> Result<String> {
    let mut doc: DocumentMut = text.parse().context("fix the TOML error first")?;
    set_value(doc.as_table_mut(), key, value);
    Ok(doc.to_string())
}

/// Adds a `[[repo]]` after the others. A name that is taken gets a number: the index tells repos apart by name.
pub fn add_repo(text: &str, name: &str, path: &str, patterns: &[String], links: Option<&Links>) -> Result<String> {
    let mut doc: DocumentMut = text.parse().context("fix the TOML error first")?;
    let repos = doc
        .entry("repo")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| anyhow!("repo is not a list of [[repo]] tables"))?;
    let taken = |name: &str| repos.iter().any(|r| r.get("name").and_then(Item::as_str) == Some(name));
    let name = std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{name}-{n}")))
        .find(|n| !taken(n))
        .expect("there is always another number");

    let mut t = Table::new();
    t.decor_mut().set_prefix("\n");
    t.insert("name", toml_edit::value(name));
    // Forward slashes work in git and need no escaping in TOML.
    t.insert("path", toml_edit::value(if cfg!(windows) { path.replace('\\', "/") } else { path.to_string() }));
    let mut branches = toml_edit::Array::new();
    for p in patterns {
        let mut v = literal(p);
        v.decor_mut().set_prefix("\n  ");
        branches.push_formatted(v);
    }
    branches.set_trailing("\n");
    branches.set_trailing_comma(true);
    t.insert("branches", toml_edit::value(branches));
    if let Some(l) = links {
        t.insert("commit_url", toml_edit::value(&l.commit_url));
        t.insert("pr_url", toml_edit::value(&l.pr_url));
        t.insert("work_item_url", toml_edit::value(&l.work_item_url));
    }
    repos.push(t);
    Ok(place_new_tables(doc))
}

/// `[[repo.environment]]` tables made here have no position, and toml_edit writes those at the end of the document,
/// where they would belong to the last `[[repo]]`. Number every table in document order, each new one right after
/// the tables of its own repo.
fn place_new_tables(mut doc: DocumentMut) -> String {
    let mut pos = 0isize;
    if let Some(repos) = doc.get_mut("repo").and_then(Item::as_array_of_tables_mut) {
        for repo in repos.iter_mut() {
            match repo.position() {
                Some(p) => pos = pos.max(p),
                None => repo.set_position(Some(pos)),
            }
            if let Some(envs) = repo.get_mut("environment").and_then(Item::as_array_of_tables_mut) {
                for env in envs.iter_mut() {
                    match env.position() {
                        Some(p) => pos = pos.max(p),
                        None => env.set_position(Some(pos)),
                    }
                }
            }
        }
    }
    doc.to_string()
}

/// A branch name as a regex that matches only it. Unlike `regex::escape`, `-` stays as it is: it only means something
/// inside a character class, and branch names are full of it.
pub(crate) fn escape_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if r"\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn array<'a>(repo: &'a mut Table, key: &str) -> Result<&'a mut toml_edit::Array> {
    let item = repo.entry(key).or_insert(Item::Value(toml_edit::Array::new().into()));
    item.as_array_mut().ok_or_else(|| anyhow!("{key} is not a list"))
}

/// A regex as a TOML literal string ('...'), so backslashes stay as typed; a basic string when it cannot be one.
fn literal(s: &str) -> toml_edit::Value {
    if !s.contains('\'')
        && !s.contains('\n')
        && let Ok(v) = format!("'{s}'").parse()
    {
        return v;
    }
    s.into()
}

/// Appends to an array in its own style: on a line of its own when the array is written one item per line. A comment
/// after the old last item sits in the array's trailing text, so it moves in front of the new item.
fn push_line(arr: &mut toml_edit::Array, mut v: toml_edit::Value) {
    v.decor_mut().clear();
    let prefix = arr
        .iter()
        .last()
        .and_then(|last| last.decor().prefix())
        .and_then(|p| p.as_str())
        .and_then(|p| p.rfind('\n').map(|i| p[i..].to_string()));
    let Some(prefix) = prefix else {
        arr.push_formatted(v);
        return;
    };
    let trailing = arr.trailing().as_str().unwrap_or("").to_string();
    let (comment, rest) = trailing.split_at(trailing.find('\n').unwrap_or(trailing.len()));
    v.decor_mut().set_prefix(format!("{comment}{prefix}"));
    v.decor_mut().set_suffix("");
    arr.push_formatted(v);
    arr.set_trailing_comma(true);
    arr.set_trailing(if rest.is_empty() { "\n".to_string() } else { rest.to_string() });
}

/// Removes an item with its own comment, keeping the comment of the item before it.
fn remove_at(arr: &mut toml_edit::Array, index: usize) -> Result<()> {
    if index >= arr.len() {
        bail!("there is no item {index}");
    }
    let removed = arr.remove(index);
    let prefix = removed.decor().prefix().and_then(|p| p.as_str()).unwrap_or("").to_string();
    if let Some(next) = arr.get_mut(index) {
        // The next item's prefix starts with the removed item's comment; the removed prefix holds the one before.
        next.decor_mut().set_prefix(prefix);
    } else if let Some(nl) = prefix.rfind('\n') {
        // It was the last of a one-per-line list: its comment is in the trailing text.
        let trailing = arr.trailing().as_str().unwrap_or("").to_string();
        let rest = trailing.find('\n').map_or("\n", |i| &trailing[i..]).to_string();
        arr.set_trailing(format!("{}{rest}", &prefix[..nl]));
        if arr.is_empty() {
            arr.set_trailing("");
            arr.set_trailing_comma(false);
        }
    }
    Ok(())
}

/// How two branches relate, to tell whether they fit a twin pair: lines that get the same work replayed into each
/// other do; a line that merges the other in does not, because Atlas already sees what it merged.
pub fn relation(repo: &Path, a: &str, b: &str) -> Result<Value> {
    for side in [a, b] {
        if side.is_empty() || side.starts_with('-') || side.contains("..") || side.chars().any(char::is_whitespace) {
            bail!("{side:?} is not a branch name");
        }
    }
    let (a_only, b_only) = git::left_right_count(repo, a, b)?;
    // A commit counts as copied when the other side has the same patch, or one with the same subject (a replay with
    // a different diff), as Atlas matches changes.
    let commits = git::one_sided(repo, a, b)?;
    let subjects = |side: char| -> std::collections::HashSet<String> {
        commits.iter().filter(|(m, _)| *m == side).map(|(_, s)| index::normalize_subject(s)).collect()
    };
    let (left, right) = (subjects('<'), subjects('>'));
    let copied = commits
        .iter()
        .filter(|(m, s)| {
            let n = index::normalize_subject(s);
            *m == '=' || (!n.is_empty() && if *m == '<' { right.contains(&n) } else { left.contains(&n) })
        })
        .count();
    let unique = commits.len() - copied;
    let same_files = git::same_tree(repo, a, b)?;
    let (verdict, text) = if a_only == 0 && b_only == 0 {
        ("same", format!("{a} and {b} point at the same history. A twin pair adds nothing."))
    } else if b_only == 0 {
        ("contains", format!("{a} has every commit of {b}: it merges {b} in. Atlas sees that without a twin pair."))
    } else if a_only == 0 {
        ("contains", format!("{b} has every commit of {a}: it merges {a} in. Atlas sees that without a twin pair."))
    } else if copied > 0 {
        // A copy ratio says nothing here: a twin that has not been synced for a while lacks much of the other.
        (
            "fits",
            format!(
                "Neither merges the other: {a} has {a_only} commits that {b} lacks, {b} has {b_only} that {a} lacks, \
                 and {copied} already have a copy across (cherry-picked or replayed). That is how twins look, if work \
                 moves between them by replaying. Put the line with the extra variant first."
            ),
        )
    } else {
        (
            "unrelated",
            "No commit of one has a copy on the other, so no work is replayed between them yet. A twin pair only \
             helps if it will be."
                .to_string(),
        )
    };
    Ok(json!({
        "verdict": verdict, "text": text, "a_only": a_only, "b_only": b_only,
        "copied": copied, "unique": unique, "same_files": same_files,
    }))
}
