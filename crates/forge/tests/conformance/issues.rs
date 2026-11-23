//! Issues on the three backends.
//!
//! - `issue_refs` cassettes are recorded from the sandboxes
//!   (`REVIEW_RECORD=1 cargo test -p forge --test conformance issues::sandbox`),
//!   read-only. The sandboxes have pull requests but no issues, so they
//!   check the queries against the real APIs, the number kinds, the empty
//!   link lists and the not-found answers.
//! - `synthetic_issues` and `synthetic_issue_writes` are hand-written, shaped
//!   from each forge's documented responses (GitHub GraphQL schema, GitLab
//!   REST and GraphQL docs, the Forgejo 17 OpenAPI spec), for what the
//!   sandboxes cannot show: issues with comments, labels, assignees and
//!   links, and the writes. They always replay, even with `REVIEW_RECORD=1`.

use std::sync::Arc;
use std::time::Duration;

use forge::auth::{Credential, StaticCredential, Token};
use forge::forgejo::Forgejo;
use forge::github::GitHub;
use forge::gitlab::GitLab;
use forge::http::{HttpClient, HttpOptions, ManualClock};
use forge::model::IssueLinkKind::{
    BlockedBy, Blocks, Child, ClosedBy, Closes, Mentioned, Parent, Relates,
};
use forge::model::ItemKind::{Issue as IssueItem, PullRequest as PullItem};
use forge::model::{
    CloseReason, ForgeKind, Issue, IssueLink, IssueLinkKind, IssueNumber, IssueSection, IssueState,
    ItemKind, ItemState, Label, PrNumber, RepoRef, Resolution, Thread, ThreadId, User, UserId,
};
use forge::record::{RECORD_ENV, ReplayTransport, fixture_client, fixture_path};
use forge::{Error, Forge};

fn host(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::GitHub => "github.com",
        ForgeKind::GitLab => "gitlab.com",
        ForgeKind::Forgejo => "forgejo.example.com",
    }
}

pub(crate) fn sandbox(kind: ForgeKind) -> RepoRef {
    let owner = match kind {
        ForgeKind::Forgejo => "cora",
        ForgeKind::GitHub | ForgeKind::GitLab => "Lovelace",
    };
    RepoRef::new(host(kind), owner, "review-sandbox")
}

fn recording() -> bool {
    std::env::var(RECORD_ENV).is_ok_and(|v| v == "1")
}

async fn connect(kind: ForgeKind, http: HttpClient) -> Box<dyn Forge> {
    match kind {
        ForgeKind::GitHub => Box::new(GitHub::connect(http).await.unwrap()),
        ForgeKind::GitLab => Box::new(GitLab::connect(http).await.unwrap()),
        ForgeKind::Forgejo => Box::new(Forgejo::connect(http).await.unwrap()),
    }
}

/// A backend replaying `<forge>/<name>.json`, and the replay to check.
pub(crate) async fn replay(
    kind: ForgeKind,
    name: &str,
) -> (Box<dyn Forge>, Option<Arc<ReplayTransport>>) {
    let replay = Arc::new(ReplayTransport::load(&fixture_path(kind, name)).unwrap());
    let http = HttpClient::new(
        kind,
        host(kind),
        replay.clone(),
        Arc::new(StaticCredential(Credential::bearer(Token::new("replay")))),
        HttpOptions {
            clock: Arc::new(ManualClock::new(Duration::from_secs(1_700_000_000))),
            ..HttpOptions::for_kind(kind)
        },
    );
    (connect(kind, http).await, Some(replay))
}

/// A recorded cassette: replayed, or recorded with `REVIEW_RECORD=1`.
async fn recorded(kind: ForgeKind, name: &str) -> (Box<dyn Forge>, Option<Arc<ReplayTransport>>) {
    if recording() {
        let http = fixture_client(kind, host(kind), name).unwrap();
        return (connect(kind, http).await, None);
    }
    replay(kind, name).await
}

pub(crate) fn all_used(replay: Option<Arc<ReplayTransport>>) {
    if let Some(replay) = replay {
        assert_eq!(
            replay.unused(),
            Vec::<String>::new(),
            "recorded but never requested"
        );
    }
}

fn not_found<T: std::fmt::Debug>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::NotFound { .. }))
}

// ---- recorded: the sandboxes -------------------------------------------------

/// What every sandbox shows: pull request #4 is not an issue, the open
/// issue list holds only open issues of the sandbox, and #4 links to no
/// issue.
async fn sandbox_basics(forge: &dyn Forge, kind: ForgeKind) {
    let repo = sandbox(kind);
    let open = forge
        .issue_inbox(&IssueSection::OpenInRepo(repo.clone()))
        .await
        .unwrap();
    assert!(
        open.iter()
            .all(|issue| issue.repo.same_as(&repo) && issue.state == IssueState::Open)
    );
    let links = forge.pull_request_links(&repo, PrNumber(4)).await.unwrap();
    assert!(links.is_empty(), "{links:?}");
}

#[tokio::test]
async fn sandbox_github() {
    let kind = ForgeKind::GitHub;
    let (forge, replay) = recorded(kind, "issue_refs").await;
    let repo = sandbox(kind);
    sandbox_basics(forge.as_ref(), kind).await;
    assert_eq!(
        forge.item_kind(&repo, 4).await.unwrap(),
        ItemKind::PullRequest
    );
    // Kept: the second ask sends nothing.
    assert_eq!(
        forge.item_kind(&repo, 4).await.unwrap(),
        ItemKind::PullRequest
    );
    assert!(not_found(forge.item_kind(&repo, 9999).await));
    // A pull request's number is no issue, for every issue read.
    assert!(not_found(forge.issue(&repo, IssueNumber(4)).await));
    assert!(not_found(forge.issue_threads(&repo, IssueNumber(4)).await));
    assert!(not_found(forge.issue_links(&repo, IssueNumber(4)).await));
    all_used(replay);
}

#[tokio::test]
async fn sandbox_gitlab() {
    let kind = ForgeKind::GitLab;
    let (forge, replay) = recorded(kind, "issue_refs").await;
    let repo = sandbox(kind);
    sandbox_basics(forge.as_ref(), kind).await;
    assert!(not_found(forge.issue(&repo, IssueNumber(9999)).await));
    // Numbered apart from merge requests: there is nothing to ask.
    assert!(matches!(
        forge.item_kind(&repo, 4).await,
        Err(Error::Unsupported { .. })
    ));
    all_used(replay);
}

#[tokio::test]
async fn sandbox_forgejo() {
    let kind = ForgeKind::Forgejo;
    let (forge, replay) = recorded(kind, "issue_refs").await;
    let repo = sandbox(kind);
    sandbox_basics(forge.as_ref(), kind).await;
    assert_eq!(
        forge.item_kind(&repo, 4).await.unwrap(),
        ItemKind::PullRequest
    );
    assert_eq!(
        forge.item_kind(&repo, 4).await.unwrap(),
        ItemKind::PullRequest
    );
    assert!(not_found(forge.item_kind(&repo, 9999).await));
    assert!(not_found(forge.issue(&repo, IssueNumber(4)).await));
    all_used(replay);
}

// ---- hand-written: issue content and writes -----------------------------------

type LinkRow = (IssueLinkKind, String, ItemKind, u64, ItemState);

/// Each link as (kind, `owner/name`, item kind, number, state).
fn rows(links: &[IssueLink]) -> Vec<LinkRow> {
    links
        .iter()
        .map(|link| {
            let item = &link.target.item;
            (
                link.kind,
                item.repo.path(),
                item.kind,
                item.number,
                link.target.state,
            )
        })
        .collect()
}

fn row(kind: IssueLinkKind, path: &str, item: ItemKind, number: u64, state: ItemState) -> LinkRow {
    (kind, path.to_owned(), item, number, state)
}

fn numbers(issues: &[Issue]) -> Vec<u64> {
    issues.iter().map(|issue| issue.number.0).collect()
}

fn logins(users: &[User]) -> Vec<&str> {
    users.iter().map(|user| user.login.as_str()).collect()
}

fn label_names(labels: &[Label]) -> Vec<&str> {
    labels.iter().map(|label| label.name.as_str()).collect()
}

/// The comment bodies of each thread.
fn bodies(threads: &[Thread]) -> Vec<Vec<&str>> {
    threads
        .iter()
        .map(|thread| {
            assert!(thread.anchor.is_none(), "issue threads have no anchor");
            thread.comments.iter().map(|c| c.body.as_str()).collect()
        })
        .collect()
}

const N9: IssueNumber = IssueNumber(9);

#[tokio::test]
async fn github_issue_conversation_and_links() {
    let kind = ForgeKind::GitHub;
    let (forge, replay) = replay(kind, "synthetic_issues").await;
    let repo = sandbox(kind);

    let inbox = forge
        .issue_inbox(&IssueSection::AssignedToMe)
        .await
        .unwrap();
    assert_eq!(numbers(&inbox), [9]);
    let issue = &inbox[0];
    assert_eq!(issue.repo, repo);
    assert_eq!(
        (issue.state, issue.close_reason, issue.closed_at),
        (IssueState::Open, None, None)
    );
    assert_eq!(issue.title, "Crash when the diff is empty");
    assert_eq!(label_names(&issue.labels), ["bug"]);
    assert_eq!(issue.labels[0].color.as_deref(), Some("d73a4a"));
    assert_eq!(logins(&issue.assignees), ["Lovelace"]);
    assert_eq!(
        issue.milestone.as_ref().map(|m| m.title.as_str()),
        Some("v1")
    );
    assert_eq!(issue.comment_count, Some(2));
    assert_eq!(issue.author.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(
        issue.web_url,
        "https://github.com/Lovelace/review-sandbox/issues/9"
    );

    // A free query: closed issues with their reason; a pull request row is
    // left out.
    let closed = forge
        .issue_inbox(&IssueSection::Query("is:closed".to_owned()))
        .await
        .unwrap();
    assert_eq!(numbers(&closed), [10]);
    assert_eq!(closed[0].state, IssueState::Closed);
    assert_eq!(closed[0].close_reason, Some(CloseReason::NotPlanned));
    assert!(closed[0].closed_at.is_some());

    assert_eq!(&forge.issue(&repo, N9).await.unwrap(), issue);

    // Two pages of comments, one thread each, oldest first.
    let threads = forge.issue_threads(&repo, N9).await.unwrap();
    assert_eq!(
        bodies(&threads),
        [vec!["Reproduced on main."], vec!["Fix in #13."]]
    );
    assert!(
        threads
            .iter()
            .all(|t| t.resolution == Resolution::NotResolvable)
    );
    assert!(threads[0].comments[0].edited_at.is_none());
    assert!(threads[1].comments[0].edited_at.is_some());
    assert_eq!(threads[1].id.as_str(), threads[1].comments[0].id.as_str());

    // The closing pull request is both a closer and a cross-reference: it
    // shows once, as `ClosedBy`. The timeline's second page adds #6.
    let links = forge.issue_links(&repo, N9).await.unwrap();
    let here = "Lovelace/review-sandbox";
    assert_eq!(
        rows(&links),
        [
            row(Parent, here, IssueItem, 11, ItemState::Open),
            row(Child, here, IssueItem, 12, ItemState::Closed),
            row(BlockedBy, here, IssueItem, 10, ItemState::Closed),
            row(ClosedBy, here, PullItem, 13, ItemState::Draft),
            row(Mentioned, here, PullItem, 6, ItemState::Merged),
            row(Mentioned, "octo/notes", IssueItem, 2, ItemState::Open),
        ]
    );
    assert_eq!(
        links[3].target.web_url.as_deref(),
        Some("https://github.com/Lovelace/review-sandbox/pull/13")
    );

    let closes = forge.pull_request_links(&repo, PrNumber(13)).await.unwrap();
    assert_eq!(
        rows(&closes),
        [row(Closes, here, IssueItem, 9, ItemState::Open)]
    );

    assert_eq!(forge.item_kind(&repo, 9).await.unwrap(), IssueItem);
    assert_eq!(forge.item_kind(&repo, 13).await.unwrap(), PullItem);
    assert_eq!(forge.item_kind(&repo, 9).await.unwrap(), IssueItem);
    all_used(replay);
}

#[tokio::test]
async fn github_issue_writes() {
    let kind = ForgeKind::GitHub;
    let (forge, replay) = replay(kind, "synthetic_issue_writes").await;
    let repo = sandbox(kind);

    // The issue's node id is asked once, for all three mutations.
    let comment = forge.add_issue_comment(&repo, N9, "On it.").await.unwrap();
    assert_eq!(comment.body, "On it.");
    assert_eq!(comment.author.login, "Lovelace");
    let closed = forge
        .close_issue(&repo, N9, Some(CloseReason::NotPlanned))
        .await
        .unwrap();
    assert_eq!(
        (closed.state, closed.close_reason),
        (IssueState::Closed, Some(CloseReason::NotPlanned))
    );
    let reopened = forge.reopen_issue(&repo, N9).await.unwrap();
    assert_eq!(
        (reopened.state, reopened.close_reason),
        (IssueState::Open, None)
    );
    assert!(matches!(
        forge
            .close_issue(&repo, N9, Some(CloseReason::Duplicate))
            .await,
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        forge
            .reply_issue_thread(&repo, N9, &ThreadId::new("IC_1"), "x")
            .await,
        Err(Error::Unsupported { .. })
    ));

    let users = [User::new("Lovelace"), User::new("mira")];
    let assigned = forge.set_issue_assignees(&repo, N9, &users).await.unwrap();
    assert_eq!(logins(&assigned.assignees), ["Lovelace", "mira"]);
    let wanted = ["bug".to_owned(), "docs".to_owned()];
    let labeled = forge.set_issue_labels(&repo, N9, &wanted).await.unwrap();
    assert_eq!(label_names(&labeled.labels), ["bug", "docs"]);
    all_used(replay);
}

#[tokio::test]
async fn gitlab_issue_conversation_and_links() {
    let kind = ForgeKind::GitLab;
    let (forge, replay) = replay(kind, "synthetic_issues").await;
    let repo = sandbox(kind);
    let here = "Lovelace/review-sandbox";

    let inbox = forge
        .issue_inbox(&IssueSection::AssignedToMe)
        .await
        .unwrap();
    assert_eq!(numbers(&inbox), [9, 3]);
    assert_eq!(inbox[0].repo, repo);
    assert_eq!(inbox[1].repo.path(), "Lovelace/tools");
    let issue = &inbox[0];
    assert_eq!(issue.id.as_str(), "gid://gitlab/Issue/160000009");
    assert_eq!(label_names(&issue.labels), ["bug"]);
    assert_eq!(issue.labels[0].color.as_deref(), Some("dc143c"));
    assert_eq!(logins(&issue.assignees), ["Lovelace"]);
    assert_eq!(
        issue.assignees[0].id.as_ref().map(UserId::as_str),
        Some("gid://gitlab/User/7654321")
    );
    assert_eq!(
        issue.milestone.as_ref().map(|m| m.title.as_str()),
        Some("v1")
    );
    assert_eq!(issue.comment_count, Some(3));
    assert!(matches!(
        forge.issue_inbox(&IssueSection::Mentioned).await,
        Err(Error::Unsupported { .. })
    ));

    assert_eq!(&forge.issue(&repo, N9).await.unwrap(), issue);

    // Discussions keep their replies; the system note is left out.
    let threads = forge.issue_threads(&repo, N9).await.unwrap();
    assert_eq!(
        bodies(&threads),
        [
            vec!["Reproduced on main."],
            vec!["Is it the stats call?", "Yes, it divides by zero."],
        ]
    );
    assert_eq!(
        threads[1].comments[1].web_url.as_deref(),
        Some("https://gitlab.com/Lovelace/review-sandbox/-/issues/9#note_103")
    );

    // Links, closers, mentions and children (two pages); the parent epic
    // lives in a group and is left out, and the closing merge request is
    // not also a mention.
    let links = forge.issue_links(&repo, N9).await.unwrap();
    assert_eq!(
        rows(&links),
        [
            row(Child, here, IssueItem, 12, ItemState::Closed),
            row(Child, here, IssueItem, 14, ItemState::Open),
            row(Blocks, "Lovelace/tools", IssueItem, 3, ItemState::Open),
            row(BlockedBy, here, IssueItem, 15, ItemState::Open),
            row(Relates, here, IssueItem, 10, ItemState::Closed),
            row(ClosedBy, here, PullItem, 13, ItemState::Draft),
            row(Mentioned, here, PullItem, 6, ItemState::Merged),
        ]
    );

    let linked = forge.pull_request_links(&repo, PrNumber(13)).await.unwrap();
    assert_eq!(
        rows(&linked),
        [
            row(Closes, here, IssueItem, 9, ItemState::Open),
            row(Mentioned, here, IssueItem, 10, ItemState::Closed),
        ]
    );
    all_used(replay);
}

#[tokio::test]
async fn gitlab_issue_writes() {
    let kind = ForgeKind::GitLab;
    let (forge, replay) = replay(kind, "synthetic_issue_writes").await;
    let repo = sandbox(kind);

    let comment = forge.add_issue_comment(&repo, N9, "On it.").await.unwrap();
    assert_eq!(comment.id.as_str(), "105");
    assert_eq!(
        comment.web_url.as_deref(),
        Some("https://gitlab.com/Lovelace/review-sandbox/-/issues/9#note_105")
    );
    let thread = ThreadId::new("6a9c1d0e8f7b6a5c4d3e2f1a0b9c8d7e6f5a4b3c");
    let reply = forge
        .reply_issue_thread(&repo, N9, &thread, "Agreed.")
        .await
        .unwrap();
    assert_eq!((reply.id.as_str(), reply.body.as_str()), ("106", "Agreed."));

    // GitLab has no close reason; it is not sent.
    let closed = forge
        .close_issue(&repo, N9, Some(CloseReason::NotPlanned))
        .await
        .unwrap();
    assert_eq!(
        (closed.state, closed.close_reason),
        (IssueState::Closed, None)
    );
    let reopened = forge.reopen_issue(&repo, N9).await.unwrap();
    assert_eq!(reopened.state, IssueState::Open);

    let user = |login: &str, id: u64| User {
        id: Some(UserId::new(format!("gid://gitlab/User/{id}"))),
        ..User::new(login)
    };
    let users = [user("Lovelace", 7_654_321), user("mira", 2_345_678)];
    let assigned = forge.set_issue_assignees(&repo, N9, &users).await.unwrap();
    assert_eq!(logins(&assigned.assignees), ["Lovelace", "mira"]);
    let wanted = ["bug".to_owned(), "docs".to_owned()];
    let labeled = forge.set_issue_labels(&repo, N9, &wanted).await.unwrap();
    assert_eq!(label_names(&labeled.labels), ["bug", "docs"]);
    all_used(replay);
}

#[tokio::test]
async fn forgejo_issue_conversation_and_links() {
    let kind = ForgeKind::Forgejo;
    let (forge, replay) = replay(kind, "synthetic_issues").await;
    let repo = sandbox(kind);
    let here = "cora/review-sandbox";

    // Same update time: by number.
    let inbox = forge
        .issue_inbox(&IssueSection::AssignedToMe)
        .await
        .unwrap();
    assert_eq!(numbers(&inbox), [3, 9]);
    assert_eq!(inbox[0].repo.path(), "ada/tools");
    let issue = &inbox[1];
    assert_eq!(issue.repo, repo);
    assert_eq!(label_names(&issue.labels), ["bug"]);
    assert_eq!(issue.labels[0].color.as_deref(), Some("ee0701"));
    assert_eq!(logins(&issue.assignees), ["cora"]);
    assert_eq!(
        issue.milestone.as_ref().map(|m| m.title.as_str()),
        Some("v1")
    );
    assert_eq!(issue.comment_count, Some(2));

    assert_eq!(&forge.issue(&repo, N9).await.unwrap(), issue);
    // #13 is a pull request.
    assert!(not_found(forge.issue(&repo, IssueNumber(13)).await));

    let threads = forge.issue_threads(&repo, N9).await.unwrap();
    assert_eq!(
        bodies(&threads),
        [vec!["Reproduced on main."], vec!["Fix in #13."]]
    );
    assert!(threads[1].comments[0].edited_at.is_some());

    // #13 closes #9 by its description's `Fixes #9`, #7 by the event's
    // `ref_action`; the rest only mention it.
    let links = forge.issue_links(&repo, N9).await.unwrap();
    assert_eq!(
        rows(&links),
        [
            row(Blocks, "ada/tools", IssueItem, 3, ItemState::Open),
            row(BlockedBy, here, IssueItem, 12, ItemState::Open),
            row(ClosedBy, here, PullItem, 7, ItemState::Closed),
            row(ClosedBy, here, PullItem, 13, ItemState::Open),
            row(Mentioned, here, IssueItem, 10, ItemState::Closed),
            row(Mentioned, here, PullItem, 6, ItemState::Merged),
        ]
    );

    // From the description: `Fixes #9` closes; #10 and ada/tools#3 are
    // named; `Closes #6` names a pull request and is dropped. Dependencies
    // are turned off on this repository (404).
    let linked = forge.pull_request_links(&repo, PrNumber(13)).await.unwrap();
    assert_eq!(
        rows(&linked),
        [
            row(Closes, here, IssueItem, 9, ItemState::Open),
            row(Mentioned, "ada/tools", IssueItem, 3, ItemState::Open),
            row(Mentioned, here, IssueItem, 10, ItemState::Closed),
        ]
    );

    assert_eq!(forge.item_kind(&repo, 13).await.unwrap(), PullItem);
    assert_eq!(forge.item_kind(&repo, 9).await.unwrap(), IssueItem);
    all_used(replay);
}

#[tokio::test]
async fn forgejo_issue_writes() {
    let kind = ForgeKind::Forgejo;
    let (forge, replay) = replay(kind, "synthetic_issue_writes").await;
    let repo = sandbox(kind);

    let comment = forge.add_issue_comment(&repo, N9, "On it.").await.unwrap();
    assert_eq!(
        (comment.id.as_str(), comment.body.as_str()),
        ("503", "On it.")
    );
    // The PATCH answers with the whole issue: no second read.
    let closed = forge.close_issue(&repo, N9, None).await.unwrap();
    assert_eq!(closed.state, IssueState::Closed);
    assert!(closed.closed_at.is_some());
    let reopened = forge.reopen_issue(&repo, N9).await.unwrap();
    assert_eq!(reopened.state, IssueState::Open);
    assert!(matches!(
        forge
            .reply_issue_thread(&repo, N9, &ThreadId::new("501"), "x")
            .await,
        Err(Error::Unsupported { .. })
    ));

    let users = [User::new("cora"), User::new("mira")];
    let assigned = forge.set_issue_assignees(&repo, N9, &users).await.unwrap();
    assert_eq!(logins(&assigned.assignees), ["cora", "mira"]);
    let wanted = ["bug".to_owned(), "docs".to_owned()];
    let labeled = forge.set_issue_labels(&repo, N9, &wanted).await.unwrap();
    assert_eq!(label_names(&labeled.labels), ["bug", "docs"]);
    all_used(replay);
}
