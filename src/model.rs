use chrono::{DateTime, Utc};
use std::collections::HashSet;

/// Everything fetched from GitHub in one poll.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub viewer: String,
    pub prs: Vec<Pr>,
    /// Ids of watched PRs that are no longer open and have been merged.
    pub merged: HashSet<String>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Pr {
    pub id: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub repo: String,
    pub author: String,
    pub is_draft: bool,
    pub updated_at: DateTime<Utc>,
    pub review_decision: Option<String>,
    /// The viewer authored this PR.
    pub is_mine: bool,
    /// The viewer, or a team the viewer belongs to, is a requested reviewer.
    pub review_requested: bool,
    /// The viewer is requested by name (as opposed to only via a team).
    pub requested_direct: bool,
    pub requested_teams: Vec<String>,
    pub reviews: Vec<Review>,
    pub comments: Vec<Comment>,
    pub threads: Vec<Thread>,
}

#[derive(Debug, Clone)]
pub struct Review {
    pub id: String,
    pub author: String,
    pub state: String,
    pub body: String,
    pub url: String,
    pub submitted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct Thread {
    pub id: String,
    pub path: String,
    pub is_resolved: bool,
    pub resolved_by: Option<String>,
    pub comments: Vec<Comment>,
}

impl Pr {
    pub fn open_threads(&self) -> usize {
        self.threads.iter().filter(|t| !t.is_resolved).count()
    }

    pub fn status(&self) -> &'static str {
        if self.is_draft {
            return "draft";
        }
        match self.review_decision.as_deref() {
            Some("APPROVED") => "approved",
            Some("CHANGES_REQUESTED") => "changes requested",
            Some("REVIEW_REQUIRED") => "review required",
            _ => "open",
        }
    }
}
