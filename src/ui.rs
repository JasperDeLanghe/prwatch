use crate::app::{App, Tab};
use crate::model::Pr;
use chrono::{DateTime, Utc};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, Tabs};
use ratatui::Frame;

const MAX_REPO_WIDTH: u16 = 32;

pub fn draw(f: &mut Frame, app: &mut App) {
    let [head, tabs, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    f.render_widget(header(app), head);
    f.render_widget(tab_bar(app), tabs);
    draw_body(f, app, body);
    f.render_widget(
        Paragraph::new(help(app)).style(Style::new().fg(Color::DarkGray)),
        foot,
    );
}

fn header(app: &App) -> Line<'static> {
    let mut spans = vec![Span::styled(
        " prwatch ",
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
    )];
    if let Some(s) = &app.snapshot {
        spans.push(Span::raw(format!("  @{}", s.viewer)));
    }
    if app.syncing {
        spans.push(Span::styled("  syncing…", Style::new().fg(Color::Yellow)));
    } else if let Some(t) = app.last_sync {
        spans.push(Span::styled(
            format!("  synced {}", t.format("%H:%M:%S")),
            Style::new().fg(Color::DarkGray),
        ));
    }
    if let Some(e) = &app.error {
        spans.push(Span::styled(format!("  {e}"), Style::new().fg(Color::Red)));
    }
    Line::from(spans)
}

fn tab_bar(app: &App) -> Tabs<'static> {
    let titles = vec![
        format!(" 1 Mine ({}) ", app.mine().len()),
        format!(" 2 Review requested ({}) ", app.requested().len()),
        format!(" 3 Inbox ({} unread) ", app.store.unread()),
    ];
    Tabs::new(titles)
        .select(app.tab.index())
        .highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED))
        .divider(" ")
        .padding("", "")
}

fn draw_body(f: &mut Frame, app: &mut App, area: Rect) {
    let area = area.inner(ratatui::layout::Margin::new(0, 1));
    if app.len(app.tab) == 0 {
        let msg = match (app.tab, app.snapshot.is_some()) {
            (Tab::Inbox, _) => "No events yet. New activity on your PRs and threads shows up here.",
            (_, false) => "Waiting for the first sync…",
            (Tab::Mine, true) => "You have no open pull requests in the configured repositories.",
            (Tab::Requested, true) => "No reviews requested.",
        };
        f.render_widget(
            Paragraph::new(format!(" {msg}")).style(Style::new().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let table = match app.tab {
        Tab::Mine => mine_table(app),
        Tab::Requested => requested_table(app),
        Tab::Inbox => inbox_table(app),
    };
    let state = &mut app.tables[app.tab.index()];
    f.render_stateful_widget(table, area, state);
}

fn mine_table(app: &App) -> Table<'static> {
    let prs = app.mine();
    let repo_w = ref_width(prs.iter().map(|p| pr_ref(&p.repo, p.number)));
    let rows: Vec<Row<'static>> = prs
        .iter()
        .map(|p| {
            let unread = app.store.unread_for(&p.id);
            let threads = p.open_threads();
            unread_style(
                Row::new(vec![
                    unread_cell(unread),
                    Cell::from(pr_ref(&p.repo, p.number)),
                    Cell::from(p.title.clone()),
                    Cell::from(p.status()).style(status_style(p)),
                    Cell::from(if threads > 0 { format!("{threads} open") } else { String::new() }),
                    Cell::from(ago(p.updated_at)),
                ]),
                unread,
            )
        })
        .collect();
    table(
        rows,
        ["", "PR", "Title", "Status", "Threads", "Upd"],
        [
            Constraint::Length(1),
            Constraint::Length(repo_w),
            Constraint::Fill(1),
            Constraint::Length(17),
            Constraint::Length(7),
            Constraint::Length(4),
        ],
    )
}

fn requested_table(app: &App) -> Table<'static> {
    let prs = app.requested();
    let repo_w = ref_width(prs.iter().map(|p| pr_ref(&p.repo, p.number)));
    let rows: Vec<Row<'static>> = prs
        .iter()
        .map(|p| {
            let unread = app.store.unread_for(&p.id);
            let via = if p.requested_direct {
                Cell::from("you")
            } else {
                Cell::from(format!("team {}", p.requested_teams.join(",")))
                    .style(Style::new().fg(Color::Magenta))
            };
            let title = if p.is_draft { format!("[draft] {}", p.title) } else { p.title.clone() };
            unread_style(
                Row::new(vec![
                    unread_cell(unread),
                    Cell::from(pr_ref(&p.repo, p.number)),
                    Cell::from(title),
                    Cell::from(p.author.clone()),
                    via,
                    Cell::from(ago(p.updated_at)),
                ]),
                unread,
            )
        })
        .collect();
    table(
        rows,
        ["", "PR", "Title", "Author", "Via", "Upd"],
        [
            Constraint::Length(1),
            Constraint::Length(repo_w),
            Constraint::Fill(1),
            Constraint::Length(16),
            Constraint::Length(16),
            Constraint::Length(4),
        ],
    )
}

fn inbox_table(app: &App) -> Table<'static> {
    let events = &app.store.events;
    let repo_w = ref_width(events.iter().map(|e| pr_ref(&e.repo, e.number)));
    let rows: Vec<Row<'static>> = events
        .iter()
        .map(|e| {
            let unread = usize::from(!e.read);
            let row = Row::new(vec![
                unread_cell(unread),
                Cell::from(ago(e.at)),
                Cell::from(e.kind.label()).style(Style::new().fg(Color::Cyan)),
                Cell::from(pr_ref(&e.repo, e.number)),
                Cell::from(e.actor.clone()),
                Cell::from(e.summary.clone()),
            ]);
            if e.read {
                row.style(Style::new().fg(Color::DarkGray))
            } else {
                unread_style(row, unread)
            }
        })
        .collect();
    table(
        rows,
        ["", "When", "Event", "PR", "Who", "Details"],
        [
            Constraint::Length(1),
            Constraint::Length(4),
            Constraint::Length(16),
            Constraint::Length(repo_w),
            Constraint::Length(16),
            Constraint::Fill(1),
        ],
    )
}

fn table<const N: usize>(
    rows: Vec<Row<'static>>,
    headers: [&'static str; N],
    widths: [Constraint; N],
) -> Table<'static> {
    Table::new(rows, widths)
        .header(Row::new(headers).style(Style::new().add_modifier(Modifier::UNDERLINED)))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .column_spacing(2)
}

fn unread_cell(unread: usize) -> Cell<'static> {
    if unread > 0 {
        Cell::from("●").style(Style::new().fg(Color::Cyan))
    } else {
        Cell::from("")
    }
}

fn unread_style(row: Row<'static>, unread: usize) -> Row<'static> {
    if unread > 0 {
        row.style(Style::new().add_modifier(Modifier::BOLD))
    } else {
        row
    }
}

fn status_style(p: &Pr) -> Style {
    let color = match p.status() {
        "approved" => Color::Green,
        "changes requested" => Color::Red,
        "review required" => Color::Yellow,
        "draft" => Color::DarkGray,
        _ => Color::Reset,
    };
    Style::new().fg(color)
}

fn pr_ref(repo: &str, number: u64) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    format!("{name}#{number}")
}

fn ref_width(refs: impl Iterator<Item = String>) -> u16 {
    let longest = refs.map(|r| r.chars().count()).max().unwrap_or(2);
    (longest as u16).clamp(2, MAX_REPO_WIDTH)
}

fn ago(t: DateTime<Utc>) -> String {
    let s = (Utc::now() - t).num_seconds().max(0);
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        86_400..=604_799 => format!("{}d", s / 86_400),
        _ => format!("{}w", s / 604_800),
    }
}

fn help(app: &App) -> String {
    let common = "↑↓ move  ⏎ open  tab switch  r refresh  M all read  q quit";
    match app.tab {
        Tab::Mine => format!(" {common}"),
        Tab::Requested => format!(
            " {common}  t team requests: {}",
            if app.hide_team { "hidden" } else { "shown" }
        ),
        Tab::Inbox => format!(" {common}  m toggle read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Msg;
    use crate::events::Store;
    use crate::model::{Pr, Snapshot};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn pr(id: &str, number: u64, author: &str, requested: bool, teams: &[&str]) -> Pr {
        Pr {
            id: id.into(),
            number,
            title: format!("Pull request {number}"),
            url: String::new(),
            repo: "org/service".into(),
            author: author.into(),
            is_draft: false,
            updated_at: Utc::now() - chrono::Duration::hours(3),
            review_decision: Some("REVIEW_REQUIRED".into()),
            is_mine: author == "me",
            review_requested: requested,
            requested_direct: teams.is_empty(),
            requested_teams: teams.iter().map(|t| t.to_string()).collect(),
            reviews: vec![],
            comments: vec![],
            threads: vec![],
        }
    }

    #[test]
    fn renders_review_tab() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let path = std::env::temp_dir().join("prwatch-ui-test.json");
        let mut app = App::new(Store::default(), path, tx, Default::default(), false);
        app.on_msg(Msg::Done(Ok(Snapshot {
            viewer: "me".into(),
            prs: vec![
                pr("A", 12, "me", false, &[]),
                pr("B", 34, "bob", true, &[]),
                pr("C", 56, "ann", true, &["core"]),
            ],
            merged: Default::default(),
            fetched_at: Utc::now(),
        })));
        let mut terminal = Terminal::new(TestBackend::new(100, 8)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let screen = format!("{}", terminal.backend());
        println!("{screen}");
        assert!(screen.contains("2 Review requested (2)"));
        assert!(screen.contains("team core"));
    }
}
