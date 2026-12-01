use crate::model::{Comment, Pr, Review, Snapshot, Thread};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::time::Duration;

const ENDPOINT: &str = "https://api.github.com/graphql";
/// GitHub rejects search queries longer than 256 characters.
const MAX_QUERY_LEN: usize = 256;
const DETAIL_BATCH: usize = 10;
const MERGED_BATCH: usize = 100;

const MERGED_QUERY: &str = r#"
query($ids: [ID!]!) {
  nodes(ids: $ids) { ... on PullRequest { id merged } }
}
"#;

const SEARCHES: [(&str, &str); 4] = [
    ("mine", "is:pr is:open author:@me"),
    ("requested", "is:pr is:open review-requested:@me"),
    ("reviewed", "is:pr is:open reviewed-by:@me"),
    ("commented", "is:pr is:open commenter:@me"),
];

const DETAIL_QUERY: &str = r#"
query($ids: [ID!]!) {
  nodes(ids: $ids) {
    ... on PullRequest {
      id number title url isDraft updatedAt reviewDecision
      author { login }
      repository { nameWithOwner }
      reviewRequests(first: 50) {
        nodes { requestedReviewer { __typename ... on User { login } ... on Team { slug } } }
      }
      reviews(last: 100) {
        nodes { id state body url submittedAt author { login } }
      }
      comments(last: 100) {
        nodes { id url createdAt bodyText author { login } }
      }
      reviewThreads(first: 100) {
        nodes {
          id isResolved path
          resolvedBy { login }
          comments(last: 50) { nodes { id url createdAt bodyText author { login } } }
        }
      }
    }
  }
}
"#;

/// Token from `GITHUB_TOKEN`, or from the GitHub CLI.
pub fn token() -> Result<String> {
    if let Ok(t) = std::env::var("GITHUB_TOKEN") {
        let t = t.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
    }
    let out = Command::new("gh")
        .args(["auth", "token"])
        .output()
        .context("GITHUB_TOKEN is not set and the `gh` CLI could not be run")?;
    if !out.status.success() {
        bail!(
            "`gh auth token` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let t = String::from_utf8(out.stdout)?.trim().to_string();
    if t.is_empty() {
        bail!("`gh auth token` returned an empty token. Run `gh auth login`.");
    }
    Ok(t)
}

pub struct Client {
    agent: ureq::Agent,
    token: String,
}

impl Client {
    pub fn new(token: String) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .build();
        Self { agent, token }
    }

    /// Fetches open PRs, and checks which `watched` PRs that are no longer open were merged.
    pub fn fetch(&self, repos: &[String], watched: &HashSet<String>) -> Result<Snapshot> {
        let (viewer, sets) = self.search(repos)?;
        let requested = &sets["requested"];

        let mut seen = HashSet::new();
        let ids: Vec<String> = SEARCHES
            .iter()
            .flat_map(|(kind, _)| sets[kind].iter())
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect();

        let mut prs = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(DETAIL_BATCH) {
            let data: NodesData = self.graphql(DETAIL_QUERY, json!({ "ids": chunk }))?;
            for raw in data.nodes.into_iter().flatten() {
                let is_requested = requested.contains(&raw.id);
                prs.push(convert(raw, &viewer, is_requested));
            }
        }

        let gone: Vec<&String> = watched.iter().filter(|id| !seen.contains(id.as_str())).collect();
        let mut merged = HashSet::new();
        for chunk in gone.chunks(MERGED_BATCH) {
            // A deleted PR or a lost repo makes GitHub report an error for that id. The rest still resolve.
            let data = self.graphql_partial(MERGED_QUERY, json!({ "ids": chunk }))?;
            let data: MergedData = serde_json::from_value(data).context("unexpected GitHub API response shape")?;
            merged.extend(
                data.nodes
                    .into_iter()
                    .flatten()
                    .filter(|n| n.merged == Some(true))
                    .filter_map(|n| n.id),
            );
        }

        Ok(Snapshot {
            viewer,
            prs,
            merged,
            fetched_at: Utc::now(),
        })
    }

    /// Runs all searches in one request. Returns the viewer login and PR ids per search kind.
    fn search(&self, repos: &[String]) -> Result<(String, HashMap<&'static str, HashSet<String>>)> {
        let longest = SEARCHES.iter().map(|(_, q)| q.len()).max().unwrap_or(0);
        let groups = group_repos(repos, MAX_QUERY_LEN - longest - 1);

        let mut decls = Vec::new();
        let mut fields = Vec::new();
        let mut vars = Map::new();
        let mut aliases = Vec::new();
        for (gi, group) in groups.iter().enumerate() {
            for (kind, base) in SEARCHES {
                let alias = format!("{kind}_{gi}");
                decls.push(format!("${alias}: String!"));
                fields.push(format!(
                    "{alias}: search(query: ${alias}, type: ISSUE, first: 100) {{ nodes {{ ... on PullRequest {{ id }} }} }}"
                ));
                vars.insert(alias.clone(), Value::String(format!("{base} {group}")));
                aliases.push((kind, alias));
            }
        }
        let query = format!(
            "query({}) {{ viewer {{ login }} {} }}",
            decls.join(", "),
            fields.join(" ")
        );

        let mut data: HashMap<String, Value> = self.graphql(&query, Value::Object(vars))?;
        let viewer = data
            .get("viewer")
            .and_then(|v| v["login"].as_str())
            .ok_or_else(|| anyhow!("GitHub response is missing the viewer login"))?
            .to_string();

        let mut sets: HashMap<&'static str, HashSet<String>> =
            SEARCHES.iter().map(|(k, _)| (*k, HashSet::new())).collect();
        for (kind, alias) in aliases {
            let value = data
                .remove(&alias)
                .ok_or_else(|| anyhow!("GitHub response is missing search {alias}"))?;
            let conn: SearchConn = serde_json::from_value(value)?;
            sets.get_mut(kind)
                .expect("every search kind has a set")
                .extend(conn.nodes.into_iter().flatten().filter_map(|n| n.id));
        }
        Ok((viewer, sets))
    }

    fn graphql<T: DeserializeOwned>(&self, query: &str, variables: Value) -> Result<T> {
        let body = self.post(query, variables)?;
        if let Some(errors) = body.errors.filter(|e| !e.is_empty()) {
            let msgs: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            bail!("GitHub API error: {}", msgs.join("; "));
        }
        let data = body
            .data
            .ok_or_else(|| anyhow!("GitHub API returned no data"))?;
        serde_json::from_value(data).context("unexpected GitHub API response shape")
    }

    /// Like `graphql`, but accepts errors when GitHub still returned data.
    fn graphql_partial(&self, query: &str, variables: Value) -> Result<Value> {
        let body = self.post(query, variables)?;
        match (body.data, body.errors) {
            (Some(data), _) if !data.is_null() => Ok(data),
            (_, Some(errors)) if !errors.is_empty() => {
                let msgs: Vec<String> = errors.into_iter().map(|e| e.message).collect();
                bail!("GitHub API error: {}", msgs.join("; "))
            }
            _ => bail!("GitHub API returned no data"),
        }
    }

    fn post(&self, query: &str, variables: Value) -> Result<GqlResponse> {
        let resp = self
            .agent
            .post(ENDPOINT)
            .set("Authorization", &format!("bearer {}", self.token))
            .set("User-Agent", "prwatch")
            .send_json(json!({ "query": query, "variables": variables }));
        let resp = match resp {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                bail!("GitHub API returned HTTP {code}: {}", body.trim());
            }
            Err(e) => return Err(anyhow::Error::new(e).context("GitHub API request failed")),
        };
        resp.into_json().context("invalid GitHub API response")
    }
}

/// Packs `repo:` qualifiers into groups whose length stays within `max`.
fn group_repos(repos: &[String], max: usize) -> Vec<String> {
    let mut groups = Vec::new();
    let mut cur = String::new();
    for repo in repos {
        let term = format!("repo:{repo}");
        if !cur.is_empty() && cur.len() + 1 + term.len() > max {
            groups.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&term);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn convert(raw: RawPr, viewer: &str, review_requested: bool) -> Pr {
    let mut direct = false;
    let mut teams = Vec::new();
    for req in items(raw.review_requests) {
        match req.requested_reviewer {
            Some(Reviewer::User { login }) if login == viewer => direct = true,
            Some(Reviewer::Team { slug }) => teams.push(slug),
            _ => {}
        }
    }
    let author = login(raw.author);
    Pr {
        is_mine: author == viewer,
        review_requested,
        // Search says the viewer is requested. Without a visible team, treat it as direct.
        requested_direct: direct || teams.is_empty(),
        requested_teams: teams,
        id: raw.id,
        number: raw.number,
        title: raw.title,
        url: raw.url,
        repo: raw.repository.name_with_owner,
        author,
        is_draft: raw.is_draft,
        updated_at: raw.updated_at,
        review_decision: raw.review_decision,
        reviews: items(raw.reviews)
            .into_iter()
            .map(|r| Review {
                id: r.id,
                author: login(r.author),
                state: r.state,
                body: r.body,
                url: r.url,
                submitted_at: r.submitted_at,
            })
            .collect(),
        comments: items(raw.comments).into_iter().map(comment).collect(),
        threads: items(raw.review_threads)
            .into_iter()
            .map(|t| Thread {
                id: t.id,
                path: t.path,
                is_resolved: t.is_resolved,
                resolved_by: t.resolved_by.map(|a| a.login),
                comments: items(t.comments).into_iter().map(comment).collect(),
            })
            .collect(),
    }
}

fn comment(c: RawComment) -> Comment {
    Comment {
        id: c.id,
        author: login(c.author),
        body: c.body_text,
        url: c.url,
        created_at: c.created_at,
    }
}

fn login(actor: Option<Login>) -> String {
    actor.map(|a| a.login).unwrap_or_else(|| "ghost".into())
}

fn items<T>(conn: Option<Conn<T>>) -> Vec<T> {
    conn.map(|c| c.nodes.into_iter().flatten().collect())
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct GqlResponse {
    data: Option<Value>,
    errors: Option<Vec<GqlError>>,
}

#[derive(Deserialize)]
struct GqlError {
    message: String,
}

#[derive(Deserialize)]
struct SearchConn {
    #[serde(default)]
    nodes: Vec<Option<IdNode>>,
}

#[derive(Deserialize)]
struct IdNode {
    id: Option<String>,
}

#[derive(Deserialize)]
struct NodesData {
    nodes: Vec<Option<RawPr>>,
}

#[derive(Deserialize)]
struct MergedData {
    nodes: Vec<Option<MergedNode>>,
}

#[derive(Deserialize)]
struct MergedNode {
    id: Option<String>,
    merged: Option<bool>,
}

#[derive(Deserialize)]
struct Conn<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepo {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    id: String,
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    updated_at: DateTime<Utc>,
    review_decision: Option<String>,
    author: Option<Login>,
    repository: RawRepo,
    review_requests: Option<Conn<RawRequest>>,
    reviews: Option<Conn<RawReview>>,
    comments: Option<Conn<RawComment>>,
    review_threads: Option<Conn<RawThread>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRequest {
    requested_reviewer: Option<Reviewer>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum Reviewer {
    User {
        login: String,
    },
    Team {
        slug: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReview {
    id: String,
    state: String,
    body: String,
    url: String,
    submitted_at: Option<DateTime<Utc>>,
    author: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawComment {
    id: String,
    url: String,
    created_at: DateTime<Utc>,
    body_text: String,
    author: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    id: String,
    is_resolved: bool,
    path: String,
    resolved_by: Option<Login>,
    comments: Option<Conn<RawComment>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_stay_within_limit() {
        let repos: Vec<String> = (0..30).map(|i| format!("some-org/repository-{i}")).collect();
        let groups = group_repos(&repos, 200);
        assert!(groups.len() > 1);
        assert!(groups.iter().all(|g| g.len() <= 200));
        let total: usize = groups.iter().map(|g| g.split(' ').count()).sum();
        assert_eq!(total, 30);
    }

    #[test]
    fn parses_team_and_user_requests() {
        let raw: RawPr = serde_json::from_value(json!({
            "id": "PR_1", "number": 7, "title": "t", "url": "u", "isDraft": false,
            "updatedAt": "2026-11-19T10:00:00Z", "reviewDecision": null,
            "author": null, "repository": { "nameWithOwner": "o/r" },
            "reviewRequests": { "nodes": [
                { "requestedReviewer": { "__typename": "Team", "slug": "core" } },
                { "requestedReviewer": { "__typename": "Bot" } }
            ] },
            "reviews": null,
            "comments": { "nodes": [] },
            "reviewThreads": { "nodes": [] }
        }))
        .unwrap();
        let pr = convert(raw, "me", true);
        assert_eq!(pr.author, "ghost");
        assert!(!pr.requested_direct);
        assert_eq!(pr.requested_teams, vec!["core"]);
    }
}
