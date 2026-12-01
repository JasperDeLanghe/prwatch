use crate::events::Store;
use crate::model::{Pr, Snapshot};
use crate::notify;
use chrono::{DateTime, Local};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// PR ids with inbox events, shared with the poller so it can check whether they were merged.
pub type Watched = Arc<Mutex<HashSet<String>>>;

pub enum Msg {
    Syncing,
    Done(anyhow::Result<Snapshot>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Mine,
    Requested,
    Inbox,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Mine, Tab::Requested, Tab::Inbox];

    pub fn index(self) -> usize {
        self as usize
    }

    fn next(self) -> Tab {
        Tab::ALL[(self.index() + 1) % 3]
    }

    fn prev(self) -> Tab {
        Tab::ALL[(self.index() + 2) % 3]
    }
}

pub struct App {
    pub tab: Tab,
    pub snapshot: Option<Snapshot>,
    pub store: Store,
    pub tables: [TableState; 3],
    pub syncing: bool,
    pub last_sync: Option<DateTime<Local>>,
    pub error: Option<String>,
    pub hide_team: bool,
    pub quit: bool,
    notify: bool,
    store_path: PathBuf,
    refresh: Sender<()>,
    watched: Watched,
}

impl App {
    pub fn new(
        store: Store,
        store_path: PathBuf,
        refresh: Sender<()>,
        watched: Watched,
        notify: bool,
    ) -> Self {
        let tab = if store.unread() > 0 { Tab::Inbox } else { Tab::Requested };
        let mut app = Self {
            tab,
            snapshot: None,
            store,
            tables: Default::default(),
            syncing: false,
            last_sync: None,
            error: None,
            hide_team: false,
            quit: false,
            notify,
            store_path,
            refresh,
            watched,
        };
        app.update_watched();
        app.clamp();
        app
    }

    pub fn mine(&self) -> Vec<&Pr> {
        self.prs(|p| p.is_mine)
    }

    pub fn requested(&self) -> Vec<&Pr> {
        self.prs(|p| p.review_requested && (p.requested_direct || !self.hide_team))
    }

    fn prs(&self, keep: impl Fn(&Pr) -> bool) -> Vec<&Pr> {
        let mut prs: Vec<&Pr> = self
            .snapshot
            .iter()
            .flat_map(|s| s.prs.iter())
            .filter(|p| keep(p))
            .collect();
        prs.sort_by_key(|p| std::cmp::Reverse(p.updated_at));
        prs
    }

    pub fn len(&self, tab: Tab) -> usize {
        match tab {
            Tab::Mine => self.mine().len(),
            Tab::Requested => self.requested().len(),
            Tab::Inbox => self.store.events.len(),
        }
    }

    pub fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Syncing => self.syncing = true,
            Msg::Done(Ok(snap)) => {
                self.syncing = false;
                self.error = None;
                self.last_sync = Some(Local::now());
                let fresh = self.store.apply(&snap);
                self.save();
                if self.notify {
                    let unread: Vec<_> = fresh.into_iter().filter(|e| !e.read).collect();
                    notify::desktop(&unread);
                }
                self.snapshot = Some(snap);
            }
            Msg::Done(Err(e)) => {
                self.syncing = false;
                self.error = Some(one_line(&format!("{e:#}")));
            }
        }
        self.clamp();
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.tab = self.tab.next(),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.tab = self.tab.prev(),
            KeyCode::Char('1') => self.tab = Tab::Mine,
            KeyCode::Char('2') => self.tab = Tab::Requested,
            KeyCode::Char('3') => self.tab = Tab::Inbox,
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Home | KeyCode::Char('g') => self.table().select(Some(0)),
            KeyCode::End | KeyCode::Char('G') => self.table().select(Some(usize::MAX)),
            KeyCode::Enter | KeyCode::Char('o') => self.open_selected(),
            KeyCode::Char('r') => {
                let _ = self.refresh.send(());
            }
            KeyCode::Char('m') if self.tab == Tab::Inbox => self.toggle_read(),
            KeyCode::Char('M') => {
                self.store.mark_all_read();
                self.save();
            }
            KeyCode::Char('t') if self.tab == Tab::Requested => self.hide_team = !self.hide_team,
            _ => {}
        }
        self.clamp();
    }

    fn table(&mut self) -> &mut TableState {
        &mut self.tables[self.tab.index()]
    }

    fn selected(&self) -> Option<usize> {
        self.tables[self.tab.index()].selected()
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.len(self.tab);
        if len == 0 {
            return;
        }
        let cur = self.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, len as isize - 1) as usize;
        self.table().select(Some(next));
    }

    /// Keeps every table's selection inside its row count.
    fn clamp(&mut self) {
        for tab in Tab::ALL {
            let len = self.len(tab);
            let state = &mut self.tables[tab.index()];
            match (len, state.selected()) {
                (0, _) => state.select(None),
                (_, None) => state.select(Some(0)),
                (n, Some(i)) if i >= n => state.select(Some(n - 1)),
                _ => {}
            }
        }
    }

    fn open_selected(&mut self) {
        let Some(i) = self.selected() else { return };
        let url = match self.tab {
            Tab::Mine | Tab::Requested => {
                let list = if self.tab == Tab::Mine { self.mine() } else { self.requested() };
                let Some(pr) = list.get(i) else { return };
                let (id, url) = (pr.id.clone(), pr.url.clone());
                self.store.mark_pr_read(&id);
                url
            }
            Tab::Inbox => {
                let Some(e) = self.store.events.get_mut(i) else { return };
                e.read = true;
                e.url.clone()
            }
        };
        self.save();
        if let Err(e) = notify::open_url(&url) {
            self.error = Some(format!("could not open browser: {e}"));
        }
    }

    fn toggle_read(&mut self) {
        let Some(i) = self.selected() else { return };
        if let Some(e) = self.store.events.get_mut(i) {
            e.read = !e.read;
            self.save();
        }
    }

    fn save(&mut self) {
        self.update_watched();
        if let Err(e) = self.store.save(&self.store_path) {
            self.error = Some(one_line(&format!("{e:#}")));
        }
    }

    fn update_watched(&self) {
        if let Ok(mut w) = self.watched.lock() {
            *w = self.store.event_prs();
        }
    }
}

fn one_line(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 200 {
        flat.chars().take(200).chain(std::iter::once('…')).collect()
    } else {
        flat
    }
}
