mod app;
mod config;
mod events;
mod github;
mod model;
mod notify;
mod ui;

use anyhow::Result;
use app::{App, Msg, Watched};
use events::Store;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;
use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

const USAGE: &str = "\
prwatch: track your GitHub pull requests and review requests

Usage: prwatch [--dump]

  --dump   Fetch once, print the result, and exit. Does not touch saved state.

Config:  $PRWATCH_CONFIG or ~/.config/prwatch/config.toml
State:   $PRWATCH_STATE or ~/.local/state/prwatch/state.json
Auth:    $GITHUB_TOKEN, or `gh auth token`
";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Ok(());
    }
    let cfg = config::load()?;
    let client = github::Client::new(github::token()?);

    if args.iter().any(|a| a == "--dump") {
        return dump(&client, &cfg.repos);
    }

    let store_path = config::state_path();
    let store = Store::load(&store_path)?;
    let (msg_tx, msg_rx) = mpsc::channel();
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let watched = Watched::default();
    let mut app = App::new(
        store,
        store_path,
        refresh_tx,
        watched.clone(),
        cfg.desktop_notifications,
    );
    spawn_poller(
        client,
        cfg.repos.clone(),
        Duration::from_secs(cfg.poll_interval_secs),
        watched,
        msg_tx,
        refresh_rx,
    );

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, &msg_rx);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App, rx: &Receiver<Msg>) -> Result<()> {
    while !app.quit {
        while let Ok(msg) = rx.try_recv() {
            app.on_msg(msg);
        }
        terminal.draw(|f| ui::draw(f, app))?;
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    app.on_key(key);
                }
            }
        }
    }
    Ok(())
}

/// Polls GitHub on a timer, or immediately when the UI sends a refresh request.
fn spawn_poller(
    client: github::Client,
    repos: Vec<String>,
    interval: Duration,
    watched: Watched,
    tx: Sender<Msg>,
    refresh: Receiver<()>,
) {
    thread::spawn(move || loop {
        if tx.send(Msg::Syncing).is_err() {
            return;
        }
        let ids = watched.lock().map(|w| w.clone()).unwrap_or_default();
        if tx.send(Msg::Done(client.fetch(&repos, &ids))).is_err() {
            return;
        }
        match refresh.recv_timeout(interval) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => while refresh.try_recv().is_ok() {},
            Err(RecvTimeoutError::Disconnected) => return,
        }
    });
}

fn dump(client: &github::Client, repos: &[String]) -> Result<()> {
    let snap = client.fetch(repos, &HashSet::new())?;
    println!("viewer: {}", snap.viewer);
    for p in &snap.prs {
        let mut tags = Vec::new();
        if p.is_mine {
            tags.push("mine".to_string());
        }
        if p.review_requested {
            tags.push(if p.requested_direct {
                "requested".to_string()
            } else {
                format!("requested via team {}", p.requested_teams.join(","))
            });
        }
        if p.reviews.iter().any(|r| r.author == snap.viewer) {
            tags.push("reviewed".into());
        }
        let participated = p.threads.iter().filter(|t| t.comments.iter().any(|c| c.author == snap.viewer)).count();
        println!(
            "{}#{} [{}] {} | by {} | {} | {} reviews, {} comments, {} threads ({} open, {} mine)",
            p.repo,
            p.number,
            tags.join(", "),
            p.title,
            p.author,
            p.status(),
            p.reviews.len(),
            p.comments.len(),
            p.threads.len(),
            p.open_threads(),
            participated,
        );
    }
    Ok(())
}
