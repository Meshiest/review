//! Invented pull request lists for the Repos view behind `--fixtures`: the
//! inbox's open pull requests, and a few merged and closed ones in each
//! fixture repository besides.

use chrono::{Duration, Utc};
use forge::model::{
    BranchRef, PrNumber, PrState, PullRequest, PullRequestId, RepoRef, ReviewDecision, Sha,
};

use super::{API, Fixtures, REVIEW, WEB, fixture_labels_of, repo_of, user};

const MERGED: PrState = PrState::Merged;
const CLOSED: PrState = PrState::Closed;

/// The pull requests that are no longer open: repository, number, title,
/// author, state and how many hours ago they last changed.
#[rustfmt::skip]
const DONE: [(usize, u64, &str, &str, PrState, i64); 8] = [
    (REVIEW, 31, "Keep the scroll position when a diff reloads", "cora", MERGED, 20),
    (REVIEW, 30, "Draw the gutter in the theme's colors", "mira", MERGED, 60),
    (REVIEW, 29, "Prototype a minimap beside the diff", "tobias", CLOSED, 90),
    (API, 1279, "Cache the token scopes per host", "jun", MERGED, 30),
    (API, 1275, "Retry rate-limited requests once", "cora", CLOSED, 120),
    (WEB, 405, "Load fonts before the first paint", "wen", MERGED, 50),
    (WEB, 409, "Replace the date picker", "jun", CLOSED, 140),
    (WEB, 407, "Move the footer links into the menu", "wen", MERGED, 200),
];

fn build(
    (repo, number, title, author, state, hours_ago): (usize, u64, &str, &str, PrState, i64),
) -> PullRequest {
    let repo = repo_of(repo).1;
    let at = Utc::now() - Duration::hours(hours_ago);
    let branch = |name: String| BranchRef {
        repo: Some(repo.clone()),
        name,
        sha: Sha::new(format!("{number:040x}")),
    };
    PullRequest {
        id: PullRequestId::new(format!("fixture-{number}")),
        repo: repo.clone(),
        number: PrNumber(number),
        title: title.to_owned(),
        body: String::new(),
        author: user(author),
        state,
        base: branch("main".to_owned()),
        head: branch(format!("{author}/{number}")),
        merge_base: None,
        created_at: at - Duration::hours(30),
        updated_at: at,
        review_decision: ReviewDecision::None,
        reviewers: Vec::new(),
        ci: None,
        comment_count: None,
        unresolved_threads: None,
        labels: fixture_labels_of(number),
        diff_stat: None,
        assignees: Vec::new(),
        milestone: None,
        web_url: String::new(),
        head_writable: false,
        conflicts: None,
    }
}

/// Every pull request of `repo` the fixtures know: the inbox's, then the
/// merged and closed ones.
#[must_use]
pub fn pull_requests(fixtures: &Fixtures, repo: &RepoRef) -> Vec<PullRequest> {
    let open = fixtures
        .inbox
        .prs
        .iter()
        .filter(|pr| pr.key.repo.same_as(repo))
        .filter_map(|pr| fixtures.forge_pr(&pr.key));
    let done = DONE
        .into_iter()
        .map(build)
        .filter(|pr| pr.repo.same_as(repo));
    open.chain(done).collect()
}
