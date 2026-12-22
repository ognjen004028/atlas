//! The desktop app as seen from outside its window: what it remembers between starts, which config it opens, and
//! `atlas app`, which starts it from a terminal. The window itself is `src/bin/atlas-app`.

use crate::{config, update};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `~/.atlas/app.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// The config last named with `--config`: the icons start the app without one.
    pub config: Option<PathBuf>,
    /// The icons were made. Never again, so that a deleted one stays deleted.
    pub shortcuts: bool,
    /// The note that closing the window leaves Atlas in the tray was shown.
    pub told_tray: bool,
}

pub fn memory_path() -> PathBuf {
    config::home_dir().join(".atlas").join("app.json")
}

impl Memory {
    /// What the last start left; empty when there is nothing, or nothing readable.
    pub fn load(path: &Path) -> Memory {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?).with_context(|| format!("writing {}", path.display()))
    }
}

/// The config the app opens: the one last named with `--config` while it is there, then $ATLAS_CONFIG, then
/// ~/.atlas/atlas.toml. Not ./atlas.toml, as `atlas` does: an icon has no folder it is started from.
pub fn config_path(memory: &Memory) -> PathBuf {
    if let Some(p) = memory.config.as_ref().filter(|p| p.exists()) {
        return p.clone();
    }
    match std::env::var("ATLAS_CONFIG") {
        Ok(p) if !p.is_empty() => config::expand(&p),
        _ => config::default_path(),
    }
}

/// A config named with `--config` as the app keeps it. It has to be there: a mistyped path should not become a new file.
pub fn named_config(arg: &str) -> Result<PathBuf> {
    let path = std::path::absolute(config::expand(arg))?;
    if !path.is_file() {
        bail!("there is no file {}", path.display());
    }
    Ok(path)
}

/// `atlas app`: opens the window and returns. Downloads `atlas-app` first when it is not next to `atlas`, as after an
/// update from 0.7.0, which only knew the one program.
pub fn open(config_arg: Option<&str>, mut progress: impl FnMut(&str)) -> Result<()> {
    if !cfg!(windows) {
        bail!("the app is Windows only: `atlas serve --open` opens Atlas in your browser");
    }
    let config = config_arg.map(named_config).transpose()?;
    let exe = update::sibling(update::APP)?;
    if !exe.exists() {
        if update::is_cargo_build(&exe) {
            bail!("{} is not built yet: run `cargo build --features app`", exe.display());
        }
        update::add_app(&mut progress)?;
    }
    let mut c = Command::new(&exe);
    if let Some(path) = config {
        c.arg("--config").arg(path);
    }
    // On its own from here: not tied to this terminal, nor to the folder it is in.
    c.current_dir(config::home_dir()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.spawn().map_err(|e| anyhow!("starting {}: {e}", exe.display()))?;
    Ok(())
}

/// Whether a link in the page leads out of Atlas and into the browser. Only web pages: a link can come from
/// `atlas.toml` or a commit, and must not start a program.
pub fn opens_in_browser(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    url.starts_with("https://") || url.starts_with("http://")
}
