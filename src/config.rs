use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::env;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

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

fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(owner), Some(name), None) if !owner.is_empty() && !name.is_empty()
    ) && !repo.contains(char::is_whitespace)
}

/// Loads the config. If the file is missing or lists no repositories and
/// stdin is a terminal, asks for repositories and saves them to the file.
pub fn load() -> Result<Config> {
    let path = config_path();
    if !path.exists() {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(&path, TEMPLATE).with_context(|| format!("writing {}", path.display()))?;
        eprintln!("Created {}.", path.display());
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: Config =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    cfg.repos = cfg
        .repos
        .iter()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    if cfg.repos.is_empty() {
        if !io::stdin().is_terminal() {
            bail!("No repositories configured in {}", path.display());
        }
        cfg.repos = prompt_repos()?;
        save_repos(&path, &text, &cfg.repos)?;
        eprintln!("Saved {} repositories to {}.", cfg.repos.len(), path.display());
    }
    for repo in &cfg.repos {
        if !valid_repo(repo) {
            bail!("Invalid repository {repo:?} in {}. Use \"owner/name\".", path.display());
        }
    }
    cfg.poll_interval_secs = cfg.poll_interval_secs.max(MIN_INTERVAL_SECS);
    Ok(cfg)
}

/// Reads repositories from stdin, one or more per line (comma or space
/// separated), until an empty line. Invalid entries are reported and skipped.
fn prompt_repos() -> Result<Vec<String>> {
    eprintln!("No repositories configured. Enter repositories to watch as \"owner/name\".");
    eprintln!("Separate with commas or spaces, or add one per line. Empty line to finish.");
    let stdin = io::stdin();
    let mut repos: Vec<String> = Vec::new();
    loop {
        eprint!("repo> ");
        io::stderr().flush().ok();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break; // EOF
        }
        let line = line.trim();
        if line.is_empty() {
            if repos.is_empty() {
                eprintln!("Add at least one repository (Ctrl-C to quit).");
                continue;
            }
            break;
        }
        for repo in line.split(|c: char| c == ',' || c.is_whitespace()) {
            let repo = repo.trim();
            if repo.is_empty() {
                continue;
            }
            if !valid_repo(repo) {
                eprintln!("  skipping {repo:?}: use \"owner/name\"");
            } else if repos.iter().any(|r| r.eq_ignore_ascii_case(repo)) {
                eprintln!("  {repo} already added");
            } else {
                repos.push(repo.to_string());
            }
        }
    }
    if repos.is_empty() {
        bail!("No repositories entered.");
    }
    Ok(repos)
}

/// Writes `repos` into the config file, keeping its other settings and comments.
fn save_repos(path: &Path, text: &str, repos: &[String]) -> Result<()> {
    let mut doc: toml_edit::DocumentMut =
        text.parse().with_context(|| format!("parsing {}", path.display()))?;
    let mut array = toml_edit::Array::new();
    for repo in repos {
        array.push_formatted(toml_edit::Value::from(repo.as_str()).decorated("\n  ", ""));
    }
    array.set_trailing("\n");
    array.set_trailing_comma(true);
    match doc.get_mut("repos").and_then(|item| item.as_value_mut()) {
        Some(value) => {
            let decor = value.decor().clone();
            *value = toml_edit::Value::Array(array);
            *value.decor_mut() = decor;
        }
        None => doc["repos"] = toml_edit::value(array),
    }
    fs::write(path, doc.to_string()).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_repos() {
        assert!(valid_repo("org/repo"));
        assert!(!valid_repo("org"));
        assert!(!valid_repo("/repo"));
        assert!(!valid_repo("org/"));
        assert!(!valid_repo("a/b/c"));
        assert!(!valid_repo("org/re po"));
    }

    #[test]
    fn save_repos_keeps_other_settings() {
        let dir = env::temp_dir().join(format!("prwatch-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let template = TEMPLATE.replace("poll_interval_secs = 120", "poll_interval_secs = 60");
        save_repos(&path, &template, &["a/b".into(), "c/d".into()]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(&dir).ok();
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.repos, vec!["a/b", "c/d"]);
        assert_eq!(cfg.poll_interval_secs, 60);
        assert!(text.contains("# Repositories to watch"));
        assert!(text.contains("# Seconds between GitHub polls"));
    }
}
