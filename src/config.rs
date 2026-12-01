use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::env;
use std::fs;
use std::path::PathBuf;

const MIN_INTERVAL_SECS: u64 = 30;

const TEMPLATE: &str = r#"# prwatch configuration

# Repositories to watch, as "owner/name".
repos = [
  # "my-org/my-repo",
]

# Seconds between GitHub polls. Minimum 30.
poll_interval_secs = 120

# Show a macOS notification when new events arrive.
desktop_notifications = true
"#;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub repos: Vec<String>,
    #[serde(default = "default_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_true")]
    pub desktop_notifications: bool,
}

fn default_interval() -> u64 {
    120
}

fn default_true() -> bool {
    true
}

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn xdg_dir(var: &str, fallback: &[&str]) -> PathBuf {
    match env::var_os(var) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => fallback.iter().fold(home(), |p, part| p.join(part)),
    }
}

pub fn config_path() -> PathBuf {
    match env::var_os("PRWATCH_CONFIG") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => xdg_dir("XDG_CONFIG_HOME", &[".config"]).join("prwatch/config.toml"),
    }
}

pub fn state_path() -> PathBuf {
    match env::var_os("PRWATCH_STATE") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => xdg_dir("XDG_STATE_HOME", &[".local", "state"]).join("prwatch/state.json"),
    }
}

pub fn load() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(&path, TEMPLATE).with_context(|| format!("writing {}", path.display()))?;
        bail!(
            "Created {}. Add repositories to it and run prwatch again.",
            path.display()
        );
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: Config =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    cfg.repos.retain(|r| !r.trim().is_empty());
    if cfg.repos.is_empty() {
        bail!("No repositories configured in {}", path.display());
    }
    for repo in &mut cfg.repos {
        *repo = repo.trim().to_string();
        let valid = repo.split('/').count() == 2
            && !repo.starts_with('/')
            && !repo.ends_with('/')
            && !repo.contains(char::is_whitespace);
        if !valid {
            bail!("Invalid repository {repo:?} in {}. Use \"owner/name\".", path.display());
        }
    }
    cfg.poll_interval_secs = cfg.poll_interval_secs.max(MIN_INTERVAL_SECS);
    Ok(cfg)
}
