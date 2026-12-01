use crate::events::Event;
use std::collections::HashSet;
use std::process::{Command, Stdio};

/// Shows a macOS notification. One event gets its own banner. Several are grouped into one.
pub fn desktop(events: &[Event]) {
    if !cfg!(target_os = "macos") || events.is_empty() {
        return;
    }
    let (title, body) = match events {
        [e] => (
            format!("{}#{} · {}", e.repo, e.number, e.kind.label()),
            format!("{}: {}", e.actor, e.summary),
        ),
        _ => {
            let prs: HashSet<&str> = events.iter().map(|e| e.pr_id.as_str()).collect();
            (
                "prwatch".to_string(),
                format!("{} new events on {} PRs", events.len(), prs.len()),
            )
        }
    };
    let script = format!(
        "display notification \"{}\" with title \"{}\"",
        escape(&body),
        escape(&title)
    );
    std::thread::spawn(move || {
        let _ = Command::new("osascript")
            .arg("-e")
            .arg(script)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\n', '\r'], " ")
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(cmd)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|_| ())
}
