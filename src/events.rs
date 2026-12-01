//! Detects notification-worthy changes by comparing each snapshot with what was seen before.

use crate::model::{Comment, Pr, Review, Snapshot};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const MAX_EVENTS: usize = 500;
/// PRs missing from the searches this long are forgotten.
const FORGET_AFTER_DAYS: i64 = 7;
/// Logins the Copilot code review bot posts under.
const COPILOT_LOGINS: [&str; 2] = ["copilot-pull-request-reviewer", "Copilot"];
/// Copilot verdicts that do not need a notification. Compared case-insensitively.
const QUIET_COPILOT_VERDICTS: [&str; 2] = ["approval recommended", "needs a closer look"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    ReviewRequested,
    ReviewReceived,
    Comment,
    ThreadComment,
    ThreadResolved,
    ReviewDismissed,
}

impl EventKind {
    pub fn label(self) -> &'static str {
        match self {
            EventKind::ReviewRequested => "review requested",
            EventKind::ReviewReceived => "review",
            EventKind::Comment => "comment",
            EventKind::ThreadComment => "thread comment",
            EventKind::ThreadResolved => "thread resolved",
            EventKind::ReviewDismissed => "review dismissed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub kind: EventKind,
    pub pr_id: String,
    pub repo: String,
    pub number: u64,
    pub pr_title: String,
    pub url: String,
    pub actor: String,
    pub summary: String,
    pub at: DateTime<Utc>,
    pub read: bool,
}

/// What was seen of one PR in the last snapshot that contained it.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrState {
    reviews: HashMap<String, String>,
    issue_comments: HashSet<String>,
    thread_comments: HashSet<String>,
    resolved_threads: HashSet<String>,
    /// Threads the viewer has commented in. Kept across polls because only recent comments are fetched.
    participated_threads: HashSet<String>,
    commented: bool,
    requested: bool,
    last_seen: Option<DateTime<Utc>>,
}

/// Persistent state: seen activity per PR plus the inbox.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    initialized: bool,
    prs: HashMap<String, PrState>,
    pub events: Vec<Event>,
}

impl PrState {
    fn observe(pr: &Pr, me: &str, now: DateTime<Utc>) -> Self {
        let mut s = PrState {
            requested: pr.review_requested,
            last_seen: Some(now),
            ..Default::default()
        };
        for r in pr.reviews.iter().filter(|r| r.state != "PENDING") {
            s.reviews.insert(r.id.clone(), r.state.clone());
        }
        for c in &pr.comments {
            s.issue_comments.insert(c.id.clone());
            s.commented |= c.author == me;
        }
        for t in &pr.threads {
            for c in &t.comments {
                s.thread_comments.insert(c.id.clone());
                if c.author == me {
                    s.participated_threads.insert(t.id.clone());
                }
            }
            if t.is_resolved {
                s.resolved_threads.insert(t.id.clone());
            }
        }
        s
    }
}

impl Store {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(self)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// PRs that have inbox events.
    pub fn event_prs(&self) -> HashSet<String> {
        self.events.iter().map(|e| e.pr_id.clone()).collect()
    }

    pub fn unread(&self) -> usize {
        self.events.iter().filter(|e| !e.read).count()
    }

    pub fn unread_for(&self, pr_id: &str) -> usize {
        self.events
            .iter()
            .filter(|e| !e.read && e.pr_id == pr_id)
            .count()
    }

    pub fn mark_pr_read(&mut self, pr_id: &str) {
        for e in self.events.iter_mut().filter(|e| e.pr_id == pr_id) {
            e.read = true;
        }
    }

    pub fn mark_all_read(&mut self) {
        for e in &mut self.events {
            e.read = true;
        }
    }

    /// Records the snapshot and returns the new events. The first snapshot ever only sets a baseline.
    pub fn apply(&mut self, snap: &Snapshot) -> Vec<Event> {
        let me = snap.viewer.as_str();
        let now = snap.fetched_at;
        let mut out = Vec::new();

        for pr in &snap.prs {
            let mut cur = PrState::observe(pr, me, now);
            match self.prs.remove(&pr.id) {
                Some(prev) => {
                    cur.participated_threads
                        .extend(prev.participated_threads.iter().cloned());
                    cur.commented |= prev.commented;
                    diff(&prev, &cur, pr, me, now, &mut out);
                }
                None if self.initialized && pr.review_requested => {
                    out.push(requested_event(pr, now));
                }
                None => {}
            }
            self.prs.insert(pr.id.clone(), cur);
        }

        self.events.retain(|e| !snap.merged.contains(&e.pr_id));
        for id in &snap.merged {
            self.prs.remove(id);
        }

        let cutoff = now - Duration::days(FORGET_AFTER_DAYS);
        self.prs
            .retain(|_, s| s.last_seen.is_some_and(|t| t >= cutoff));
        self.initialized = true;

        let known: HashSet<&str> = self.events.iter().map(|e| e.id.as_str()).collect();
        out.retain(|e| !known.contains(e.id.as_str()));
        self.events.extend(out.iter().cloned());
        self.events.sort_by_key(|e| std::cmp::Reverse(e.at));
        self.events.truncate(MAX_EVENTS);
        out
    }
}

fn diff(prev: &PrState, cur: &PrState, pr: &Pr, me: &str, now: DateTime<Utc>, out: &mut Vec<Event>) {
    let mine = pr.is_mine;

    if pr.review_requested && !prev.requested {
        out.push(requested_event(pr, now));
    }

    for r in pr.reviews.iter().filter(|r| r.state != "PENDING") {
        match prev.reviews.get(&r.id) {
            None if mine && r.author != me && is_substantive(r) => {
                let mut e = event(
                    pr,
                    EventKind::ReviewReceived,
                    format!("review:{}", r.id),
                    &r.author,
                    review_summary(r),
                    &r.url,
                    r.submitted_at.unwrap_or(now),
                );
                // Quiet Copilot verdicts stay in the inbox as read, so they do not notify.
                e.read = copilot_verdict(r).is_some_and(|v| is_quiet_verdict(&v));
                out.push(e);
            }
            Some(old) if r.author == me && r.state == "DISMISSED" && old != "DISMISSED" => {
                out.push(event(
                    pr,
                    EventKind::ReviewDismissed,
                    format!("dismissed:{}", r.id),
                    &pr.author,
                    "your review was dismissed".into(),
                    &r.url,
                    now,
                ))
            }
            _ => {}
        }
    }

    if mine || cur.commented {
        for c in &pr.comments {
            if c.author != me && !prev.issue_comments.contains(&c.id) {
                out.push(event(
                    pr,
                    EventKind::Comment,
                    format!("comment:{}", c.id),
                    &c.author,
                    snippet(&c.body),
                    &c.url,
                    c.created_at,
                ));
            }
        }
    }

    for t in &pr.threads {
        if !(mine || cur.participated_threads.contains(&t.id)) {
            continue;
        }
        let fresh: Vec<&Comment> = t
            .comments
            .iter()
            .filter(|c| c.author != me && !prev.thread_comments.contains(&c.id))
            .collect();
        if let Some(last) = fresh.last() {
            let mut authors: Vec<&str> = Vec::new();
            for c in &fresh {
                if !authors.contains(&c.author.as_str()) {
                    authors.push(&c.author);
                }
            }
            let summary = if fresh.len() == 1 {
                format!("{}: {}", t.path, snippet(&last.body))
            } else {
                format!("{} new on {}: {}", fresh.len(), t.path, snippet(&last.body))
            };
            out.push(event(
                pr,
                EventKind::ThreadComment,
                format!("thread:{}", last.id),
                &authors.join(", "),
                summary,
                &last.url,
                last.created_at,
            ));
        }
        if t.is_resolved
            && !prev.resolved_threads.contains(&t.id)
            && t.resolved_by.as_deref() != Some(me)
        {
            out.push(event(
                pr,
                EventKind::ThreadResolved,
                format!("resolved:{}:{}", t.id, now.timestamp()),
                t.resolved_by.as_deref().unwrap_or("someone"),
                format!("thread on {}", t.path),
                t.comments.first().map_or(&pr.url, |c| &c.url),
                now,
            ));
        }
    }
}

fn requested_event(pr: &Pr, now: DateTime<Utc>) -> Event {
    let summary = if pr.requested_direct {
        "you were requested".to_string()
    } else {
        format!("team {} was requested", pr.requested_teams.join(", "))
    };
    event(
        pr,
        EventKind::ReviewRequested,
        format!("requested:{}:{}", pr.id, now.timestamp()),
        &pr.author,
        summary,
        &pr.url,
        now,
    )
}

fn is_substantive(r: &Review) -> bool {
    match r.state.as_str() {
        "APPROVED" | "CHANGES_REQUESTED" => true,
        // Every inline reply creates an empty COMMENTED review. Those are reported as thread comments.
        "COMMENTED" => !r.body.trim().is_empty(),
        _ => false,
    }
}

/// The status heading of a Copilot review, such as "Changes recommended".
fn copilot_verdict(r: &Review) -> Option<String> {
    if !COPILOT_LOGINS.contains(&r.author.as_str()) {
        return None;
    }
    let heading = r.body.lines().map(str::trim).find(|l| l.starts_with('#'))?;
    let text = heading.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn is_quiet_verdict(verdict: &str) -> bool {
    QUIET_COPILOT_VERDICTS
        .iter()
        .any(|q| verdict.eq_ignore_ascii_case(q))
}

fn review_summary(r: &Review) -> String {
    if let Some(verdict) = copilot_verdict(r) {
        return verdict;
    }
    let verdict = match r.state.as_str() {
        "APPROVED" => "approved",
        "CHANGES_REQUESTED" => "requested changes",
        _ => "commented",
    };
    let body = snippet(&r.body);
    if body.is_empty() {
        verdict.to_string()
    } else {
        format!("{verdict}: {body}")
    }
}

fn snippet(body: &str) -> String {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut s: String = line.chars().take(100).collect();
    if line.chars().count() > 100 {
        s.push('…');
    }
    s
}

fn event(
    pr: &Pr,
    kind: EventKind,
    id: String,
    actor: &str,
    summary: String,
    url: &str,
    at: DateTime<Utc>,
) -> Event {
    Event {
        id,
        kind,
        pr_id: pr.id.clone(),
        repo: pr.repo.clone(),
        number: pr.number,
        pr_title: pr.title.clone(),
        url: url.to_string(),
        actor: actor.to_string(),
        summary,
        at,
        read: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Thread;
    use chrono::TimeZone;

    fn t(min: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + min * 60, 0).unwrap()
    }

    fn comment(id: &str, author: &str) -> Comment {
        Comment {
            id: id.into(),
            author: author.into(),
            body: format!("body {id}"),
            url: format!("https://x/{id}"),
            created_at: t(1),
        }
    }

    fn review(id: &str, author: &str, state: &str, body: &str) -> Review {
        Review {
            id: id.into(),
            author: author.into(),
            state: state.into(),
            body: body.into(),
            url: format!("https://x/{id}"),
            submitted_at: Some(t(1)),
        }
    }

    fn thread(id: &str, comments: Vec<Comment>) -> Thread {
        Thread {
            id: id.into(),
            path: "src/lib.rs".into(),
            is_resolved: false,
            resolved_by: None,
            comments,
        }
    }

    fn pr(id: &str, author: &str) -> Pr {
        Pr {
            id: id.into(),
            number: 1,
            title: "Title".into(),
            url: "https://x/pr".into(),
            repo: "o/r".into(),
            author: author.into(),
            is_draft: false,
            updated_at: t(0),
            review_decision: None,
            is_mine: author == "me",
            review_requested: false,
            requested_direct: false,
            requested_teams: vec![],
            reviews: vec![],
            comments: vec![],
            threads: vec![],
        }
    }

    fn snap(prs: Vec<Pr>, min: i64) -> Snapshot {
        Snapshot {
            viewer: "me".into(),
            prs,
            merged: HashSet::new(),
            fetched_at: t(min),
        }
    }

    fn kinds(events: &[Event]) -> Vec<EventKind> {
        events.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn first_sync_is_silent() {
        let mut p = pr("A", "me");
        p.comments.push(comment("c1", "bob"));
        let mut q = pr("B", "bob");
        q.review_requested = true;
        let mut store = Store::default();
        assert!(store.apply(&snap(vec![p, q], 0)).is_empty());
        assert!(store.events.is_empty());
    }

    #[test]
    fn comments_and_reviews_on_my_pr() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me")], 0));

        let mut p = pr("A", "me");
        p.comments.push(comment("c1", "bob"));
        p.comments.push(comment("c2", "me"));
        p.reviews.push(review("r1", "bob", "APPROVED", ""));
        p.reviews.push(review("r2", "ann", "COMMENTED", ""));
        p.threads.push(thread("t1", vec![comment("tc1", "ann")]));
        let ev = store.apply(&snap(vec![p], 1));
        assert_eq!(
            kinds(&ev),
            vec![EventKind::ReviewReceived, EventKind::Comment, EventKind::ThreadComment]
        );
        assert_eq!(store.unread(), 3);
    }

    #[test]
    fn same_snapshot_twice_yields_nothing() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me")], 0));
        let mut p = pr("A", "me");
        p.comments.push(comment("c1", "bob"));
        assert_eq!(store.apply(&snap(vec![p.clone()], 1)).len(), 1);
        assert!(store.apply(&snap(vec![p], 2)).is_empty());
    }

    #[test]
    fn replies_only_in_threads_i_joined() {
        let mut p = pr("B", "bob");
        p.threads.push(thread("t1", vec![comment("a", "me")]));
        p.threads.push(thread("t2", vec![comment("b", "ann")]));
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));

        p.threads[0].comments.push(comment("a2", "bob"));
        p.threads[0].comments.push(comment("a3", "ann"));
        p.threads[1].comments.push(comment("b2", "bob"));
        let ev = store.apply(&snap(vec![p], 1));
        assert_eq!(kinds(&ev), vec![EventKind::ThreadComment]);
        assert_eq!(ev[0].actor, "bob, ann");
        assert_eq!(ev[0].url, "https://x/a3");
    }

    #[test]
    fn participation_survives_comment_window() {
        let mut p = pr("B", "bob");
        p.threads.push(thread("t1", vec![comment("a", "me")]));
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));

        // My comment scrolled out of the fetched window.
        p.threads[0].comments = vec![comment("x", "bob")];
        store.apply(&snap(vec![p.clone()], 1));
        p.threads[0].comments.push(comment("y", "ann"));
        let ev = store.apply(&snap(vec![p], 2));
        assert_eq!(kinds(&ev), vec![EventKind::ThreadComment]);
    }

    #[test]
    fn thread_resolution() {
        let mut p = pr("B", "bob");
        p.threads.push(thread("t1", vec![comment("a", "me")]));
        p.threads.push(thread("t2", vec![comment("b", "me")]));
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));

        p.threads[0].is_resolved = true;
        p.threads[0].resolved_by = Some("bob".into());
        p.threads[1].is_resolved = true;
        p.threads[1].resolved_by = Some("me".into());
        let ev = store.apply(&snap(vec![p], 1));
        assert_eq!(kinds(&ev), vec![EventKind::ThreadResolved]);
        assert_eq!(ev[0].actor, "bob");
    }

    #[test]
    fn dismissed_review() {
        let mut p = pr("B", "bob");
        p.reviews.push(review("r1", "me", "APPROVED", ""));
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));

        p.reviews[0].state = "DISMISSED".into();
        let ev = store.apply(&snap(vec![p.clone()], 1));
        assert_eq!(kinds(&ev), vec![EventKind::ReviewDismissed]);
        assert!(store.apply(&snap(vec![p], 2)).is_empty());
    }

    #[test]
    fn conversation_comments_on_others_pr_need_participation() {
        let mut p = pr("B", "bob");
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));

        p.comments.push(comment("c1", "ann"));
        assert!(store.apply(&snap(vec![p.clone()], 1)).is_empty());

        p.comments.push(comment("c2", "me"));
        store.apply(&snap(vec![p.clone()], 2));
        p.comments.push(comment("c3", "bob"));
        let ev = store.apply(&snap(vec![p], 3));
        assert_eq!(kinds(&ev), vec![EventKind::Comment]);
    }

    #[test]
    fn review_requests_after_baseline() {
        let mut store = Store::default();
        let mut b = pr("B", "bob");
        store.apply(&snap(vec![b.clone()], 0));

        // Request on a known PR.
        b.review_requested = true;
        let mut c = pr("C", "ann");
        c.review_requested = true;
        c.requested_teams = vec!["core".into()];
        let ev = store.apply(&snap(vec![b.clone(), c.clone()], 1));
        assert_eq!(ev.len(), 2);
        assert!(ev.iter().all(|e| e.kind == EventKind::ReviewRequested));

        // Removed and requested again.
        b.review_requested = false;
        store.apply(&snap(vec![b.clone(), c.clone()], 2));
        b.review_requested = true;
        let ev = store.apply(&snap(vec![b, c], 3));
        assert_eq!(kinds(&ev), vec![EventKind::ReviewRequested]);
    }

    #[test]
    fn missing_prs_are_kept_for_a_while() {
        let mut p = pr("A", "me");
        let mut store = Store::default();
        store.apply(&snap(vec![p.clone()], 0));
        store.apply(&snap(vec![], 1));
        p.comments.push(comment("c1", "bob"));
        assert_eq!(store.apply(&snap(vec![p], 2)).len(), 1);
    }

    fn copilot_review(id: &str, heading: &str) -> Review {
        let body = format!("<!-- ccr-overview-v2 -->\n\n{heading}\n\nSummary text.");
        review(id, "copilot-pull-request-reviewer", "COMMENTED", &body)
    }

    #[test]
    fn copilot_verdicts() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me")], 0));

        let mut p = pr("A", "me");
        p.reviews.push(copilot_review("r1", "### 🟢 Approval recommended"));
        p.reviews.push(copilot_review("r2", "### 🔵 Needs a closer look"));
        p.reviews.push(copilot_review("r3", "### 🟡 Changes recommended"));
        p.reviews.push(copilot_review("r4", "## Copilot review overview"));
        p.reviews.push(review("r5", "copilot-pull-request-reviewer", "COMMENTED", "no heading"));
        let ev = store.apply(&snap(vec![p], 1));

        let got: Vec<(&str, bool)> = ev.iter().map(|e| (e.summary.as_str(), e.read)).collect();
        assert_eq!(
            got,
            vec![
                ("Approval recommended", true),
                ("Needs a closer look", true),
                ("Changes recommended", false),
                ("Copilot review overview", false),
                ("commented: no heading", false),
            ]
        );
        assert_eq!(store.unread(), 3);
    }

    #[test]
    fn verdict_heading_from_other_reviewers_is_ignored() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me")], 0));
        let mut p = pr("A", "me");
        p.reviews.push(review("r1", "bob", "COMMENTED", "### Approval recommended"));
        let ev = store.apply(&snap(vec![p], 1));
        assert!(!ev[0].read);
    }

    #[test]
    fn merged_pr_events_are_removed() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me"), pr("B", "me")], 0));
        let mut a = pr("A", "me");
        a.comments.push(comment("c1", "bob"));
        let mut b = pr("B", "me");
        b.comments.push(comment("c2", "bob"));
        store.apply(&snap(vec![a, b.clone()], 1));
        assert_eq!(store.event_prs(), HashSet::from(["A".to_string(), "B".to_string()]));

        let mut s = snap(vec![b], 2);
        s.merged.insert("A".into());
        store.apply(&s);
        assert_eq!(store.event_prs(), HashSet::from(["B".to_string()]));
    }

    #[test]
    fn mark_read() {
        let mut store = Store::default();
        store.apply(&snap(vec![pr("A", "me")], 0));
        let mut p = pr("A", "me");
        p.comments.push(comment("c1", "bob"));
        store.apply(&snap(vec![p], 1));
        assert_eq!(store.unread_for("A"), 1);
        store.mark_pr_read("A");
        assert_eq!(store.unread(), 0);
    }
}
