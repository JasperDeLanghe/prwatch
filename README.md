# prwatch

A terminal dashboard for GitHub pull requests in a configured set of repositories.

Tabs:

1. **Mine**: your open PRs, with review status and open thread count.
2. **Review requested**: open PRs where you or one of your teams is a requested reviewer. Team requests are marked.
3. **Inbox**: activity you should look at.

The inbox records:

- your review on a PR was dismissed
- a review or comment on one of your PRs
- a new comment in a review thread you commented in
- a review thread you commented in was resolved by someone else
- a new comment in a PR conversation you commented in
- you or your team was requested as a reviewer, including re-requests

New inbox events also trigger a macOS notification while prwatch runs.

Copilot code reviews show their status heading as the summary. Reviews with the status "Approval recommended" or "Needs a closer look" go into the inbox already marked read and do not trigger a notification. Any other status, such as "Changes recommended", notifies as usual.

When a PR is merged, its inbox events are removed. Closed PRs that were not merged keep their events.

## Setup

```sh
cargo install --path .
prwatch            # creates ~/.config/prwatch/config.toml on first run
```

On first run, or whenever the config lists no repositories, prwatch asks for repositories to watch and saves them to the config. Your other settings and comments are kept. If stdin is not a terminal, it exits with an error instead.

To change settings later, edit the config:

```toml
repos = ["my-org/repo-a", "my-org/repo-b"]
poll_interval_secs = 120
desktop_notifications = true
```

Authentication uses `$GITHUB_TOKEN`, or `gh auth token` if it is not set.

The first sync sets a baseline and records no events. State is kept in `~/.local/state/prwatch/state.json`, so activity that happens while prwatch is closed shows up on the next start.

`prwatch --dump` fetches once and prints what it found.

## Keys

| Key | Action |
|---|---|
| `1` `2` `3`, `tab`, `h` `l` | switch tab |
| `j` `k`, arrows, `g` `G` | move |
| `enter`, `o` | open in browser and mark read |
| `m` | toggle read (inbox) |
| `M` | mark everything read |
| `t` | show or hide team requests (review tab) |
| `r` | refresh now |
| `q` | quit |

## Limits

- Each search returns at most 100 PRs. Per PR, the last 100 reviews and conversation comments, the first 100 review threads, and the last 50 comments per thread are fetched.
- The team marker lists every team requested on the PR. Some may be teams you are not in.
- macOS notifications are sent through `osascript`. The first one may ask for notification permission for Script Editor.
