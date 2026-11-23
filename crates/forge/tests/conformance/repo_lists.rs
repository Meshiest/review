//! A repository's pull requests and issues, a page at a time, on the three
//! backends. The `synthetic_repo_lists` cassettes are hand-made from rows
//! of the recorded ones (the sandboxes' open and closed pull requests, the
//! synthetic issues), with the paging each forge documents: GitHub and
//! GitLab GraphQL cursors, GitLab `X-Next-Page`, Forgejo `X-Total-Count`.

use forge::model::{ForgeKind, IssueState, ListState, PrState, RepoQuery, RepoRef};
use forge::{Capabilities, Error};

use crate::issues::{all_used, replay, sandbox};

fn query(repo: RepoRef, state: ListState, search: &str, after: Option<&str>) -> RepoQuery {
    RepoQuery {
        after: after.map(str::to_owned),
        ..RepoQuery::first(repo, state, search)
    }
}

fn unsupported<T: std::fmt::Debug>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Unsupported { .. }))
}

#[tokio::test]
async fn github_pages_by_cursor_and_states() {
    let (forge, replay) = replay(ForgeKind::GitHub, "synthetic_repo_lists").await;
    let repo = sandbox(ForgeKind::GitHub);

    let first = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Open, "", None))
        .await
        .unwrap();
    let numbers: Vec<u64> = first.items.iter().map(|pr| pr.number.0).collect();
    assert_eq!(numbers, [4, 8, 5, 3]);
    assert_eq!(first.next.as_deref(), Some("Y3Vyc29yOjQ="));
    let second = forge
        .repo_pull_requests(&query(
            repo.clone(),
            ListState::Open,
            "",
            first.next.as_deref(),
        ))
        .await
        .unwrap();
    let numbers: Vec<u64> = second.items.iter().map(|pr| pr.number.0).collect();
    assert_eq!(numbers, [2, 1]);
    assert_eq!(second.next, None, "the last page");

    let merged = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Merged, " note ", None))
        .await
        .unwrap();
    assert_eq!(merged.items.len(), 1);
    assert_eq!(merged.items[0].state, PrState::Merged);
    let closed = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Closed, "", None))
        .await
        .unwrap();
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].state, PrState::Closed);

    let issues = forge
        .repo_issues(&query(repo.clone(), ListState::Closed, "", None))
        .await
        .unwrap();
    assert_eq!(issues.items.len(), 1);
    assert_eq!(issues.items[0].state, IssueState::Closed);
    // Search words naming another repository find its issues; they stay out.
    let elsewhere = forge
        .repo_issues(&query(
            repo.clone(),
            ListState::Open,
            "crash repo:ada/tools",
            None,
        ))
        .await
        .unwrap();
    assert!(elsewhere.items.is_empty());
    assert!(unsupported(
        forge
            .repo_issues(&query(repo, ListState::Merged, "", None))
            .await
    ));
    all_used(replay);
}

#[tokio::test]
async fn gitlab_pages_merge_requests_by_cursor_and_issues_by_page() {
    let (forge, replay) = replay(ForgeKind::GitLab, "synthetic_repo_lists").await;
    let repo = sandbox(ForgeKind::GitLab);

    let first = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Open, "", None))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 3);
    assert_eq!(first.next.as_deref(), Some("eyJpZCI6IjMifQ"));
    let second = forge
        .repo_pull_requests(&query(
            repo.clone(),
            ListState::Open,
            "",
            first.next.as_deref(),
        ))
        .await
        .unwrap();
    assert_eq!(second.items.len(), 3);
    assert_eq!(second.next, None);
    assert!(second.items.iter().all(|pr| pr.repo == repo));

    let merged = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Merged, "merged", None))
        .await
        .unwrap();
    assert_eq!(merged.items.len(), 1);
    assert_eq!(merged.items[0].state, PrState::Merged);

    let first = forge
        .repo_issues(&query(repo.clone(), ListState::Closed, "crash", None))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].state, IssueState::Closed);
    assert_eq!(first.next.as_deref(), Some("2"));
    let second = forge
        .repo_issues(&query(repo.clone(), ListState::Closed, "crash", Some("2")))
        .await
        .unwrap();
    assert_eq!(second.items[0].number.0, 2);
    assert_eq!(second.next, None, "an empty X-Next-Page ends the list");
    all_used(replay);
}

#[tokio::test]
async fn forgejo_pages_by_number_without_merged_or_pull_search() {
    let (forge, replay) = replay(ForgeKind::Forgejo, "synthetic_repo_lists").await;
    let repo = sandbox(ForgeKind::Forgejo);
    let capabilities: Capabilities = forge.capabilities();
    assert!(!capabilities.merged_filter && !capabilities.pull_search);

    let closed = forge
        .repo_pull_requests(&query(repo.clone(), ListState::Closed, "", None))
        .await
        .unwrap();
    let states: Vec<PrState> = closed.items.iter().map(|pr| pr.state).collect();
    assert_eq!(
        states,
        [PrState::Closed, PrState::Merged],
        "closed lists both"
    );
    assert_eq!(closed.next, None);
    // Neither asks the server.
    assert!(unsupported(
        forge
            .repo_pull_requests(&query(repo.clone(), ListState::Merged, "", None))
            .await
    ));
    assert!(unsupported(
        forge
            .repo_pull_requests(&query(repo.clone(), ListState::Open, "crash", None))
            .await
    ));

    let first = forge
        .repo_issues(&query(repo.clone(), ListState::Open, "crash", None))
        .await
        .unwrap();
    let numbers: Vec<u64> = first.items.iter().map(|issue| issue.number.0).collect();
    assert_eq!(numbers, [9, 8]);
    assert_eq!(first.next.as_deref(), Some("2"));
    let second = forge
        .repo_issues(&query(repo.clone(), ListState::Open, "crash", Some("2")))
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.items.iter().all(|issue| issue.repo == repo));
    assert_eq!(second.next, None, "X-Total-Count is reached");
    all_used(replay);
}
