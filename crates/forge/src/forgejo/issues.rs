//! Forgejo issues (REST). Issues and pull requests share
//! `/repos/{o}/{r}/issues/{i}`: a row with `pull_request` set is a pull
//! request, which the issue reads leave out. Writes go through the same
//! endpoints pull requests use (`PATCH .../issues/{i}`, `.../labels`,
//! `.../comments`) and are never resent.
//!
//! - Links: `GET .../issues/{i}/dependencies` (what blocks it), `GET
//!   .../issues/{i}/blocks`, and the timeline (`GET .../issues/{i}/timeline`):
//!   `issue_ref`, `comment_ref` and `pull_ref` events name the issue or pull
//!   request that referred to this one (`ref_issue`). A `pull_ref` is
//!   `ClosedBy` when the event's `ref_action` says it closes, or when the
//!   pull request's description has a closing keyword for this issue.
//!   Dependencies may be turned off for a repository; their 404 then reads
//!   as none.
//! - Linked issues of a pull request: there is no API, so its description
//!   is read with [`crate::refs::references`], and each issue it names is
//!   looked up (at most [`DESCRIPTION_REFERENCE_LIMIT`]).

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    ApiIssueComment, ApiLabel, ApiMilestone, ApiRowRepo, ApiUser, Forgejo, bounded, epoch,
    null_default, parse_query, people, real, writes,
};
use crate::error::{Error, Result};
use crate::forge::{DESCRIPTION_REFERENCE_LIMIT, INBOX_LIMIT};
use crate::http::Method;
use crate::issues::tidy_links;
use crate::model::{
    CloseReason, Comment, ForgeKind, Issue, IssueId, IssueLink, IssueLinkKind, IssueNumber,
    IssueSection, IssueState, ItemKind, ItemRef, ItemState, LinkedItem, ListState, Milestone, Page,
    PrNumber, RepoQuery, RepoRef, Thread, Timestamp, User,
};
use crate::refs::{RefContext, references};

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiIssue {
    id: u64,
    number: u64,
    #[serde(deserialize_with = "null_default")]
    title: String,
    #[serde(deserialize_with = "null_default")]
    body: String,
    user: Option<ApiUser>,
    #[serde(deserialize_with = "null_default")]
    state: String,
    created_at: Option<Timestamp>,
    updated_at: Option<Timestamp>,
    closed_at: Option<Timestamp>,
    #[serde(deserialize_with = "null_default")]
    labels: Vec<ApiLabel>,
    #[serde(deserialize_with = "null_default")]
    assignees: Vec<ApiUser>,
    milestone: Option<ApiMilestone>,
    comments: Option<u32>,
    #[serde(deserialize_with = "null_default")]
    html_url: String,
    /// Set on a pull request.
    pull_request: Option<ApiPullMeta>,
    /// Set on search, dependency and timeline rows.
    repository: Option<ApiRowRepo>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiPullMeta {
    merged: bool,
    draft: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiTimelineEvent {
    #[serde(rename = "type", deserialize_with = "null_default")]
    kind: String,
    ref_issue: Option<ApiIssue>,
    /// `closes` (or its number, 1) when the reference closes; not every
    /// version sends it.
    ref_action: Option<Value>,
}

impl ApiIssue {
    fn repo(&self, host: &str, fallback: &RepoRef) -> RepoRef {
        self.repository
            .as_ref()
            .and_then(|repository| repository.full_name.split_once('/'))
            .map_or_else(
                || fallback.clone(),
                |(owner, name)| RepoRef::new(host, owner, name),
            )
    }

    fn state(&self) -> IssueState {
        if self.state == "closed" {
            IssueState::Closed
        } else {
            IssueState::Open
        }
    }

    fn into_issue(self, host: &str, fallback: &RepoRef) -> Issue {
        Issue {
            id: IssueId::new(self.id.to_string()),
            repo: self.repo(host, fallback),
            number: IssueNumber(self.number),
            state: self.state(),
            title: self.title,
            body: self.body,
            author: self.user.unwrap_or_default().into_user(),
            close_reason: None,
            created_at: real(self.created_at).unwrap_or_else(epoch),
            updated_at: real(self.updated_at).unwrap_or_else(epoch),
            closed_at: real(self.closed_at),
            labels: self.labels.into_iter().map(ApiLabel::into_label).collect(),
            assignees: self.assignees.into_iter().map(ApiUser::into_user).collect(),
            milestone: self
                .milestone
                .filter(|milestone| !milestone.title.is_empty())
                .map(|milestone| Milestone {
                    title: milestone.title,
                }),
            comment_count: self.comments,
            web_url: self.html_url,
        }
    }

    fn linked(&self, host: &str, fallback: &RepoRef) -> LinkedItem {
        let (kind, state) = match &self.pull_request {
            None => (ItemKind::Issue, self.state().into()),
            Some(pull) => (
                ItemKind::PullRequest,
                if pull.merged {
                    ItemState::Merged
                } else if self.state == "closed" {
                    ItemState::Closed
                } else if pull.draft {
                    ItemState::Draft
                } else {
                    ItemState::Open
                },
            ),
        };
        LinkedItem {
            item: ItemRef {
                repo: self.repo(host, fallback),
                kind,
                number: self.number,
            },
            title: self.title.clone(),
            state,
            web_url: Some(self.html_url.clone()).filter(|url| !url.is_empty()),
        }
    }
}

impl ApiTimelineEvent {
    fn closes_by_action(&self) -> bool {
        match &self.ref_action {
            Some(Value::String(action)) => action == "closes",
            Some(Value::Number(action)) => action.as_u64() == Some(1),
            _ => false,
        }
    }
}

fn issue_segments<'a>(repo: &'a RepoRef, index: &'a str, tail: &[&'a str]) -> Vec<&'a str> {
    let mut segments = vec![
        "repos",
        repo.owner.as_str(),
        repo.name.as_str(),
        "issues",
        index,
    ];
    segments.extend_from_slice(tail);
    segments
}

fn not_an_issue(repo: &RepoRef, number: u64) -> Error {
    Error::NotFound {
        request: format!("{repo} issue {number}"),
    }
}

impl Forgejo {
    /// Issue or pull request `index` as the issue endpoint has it.
    async fn issue_row(&self, repo: &RepoRef, index: u64) -> Result<ApiIssue> {
        let index = index.to_string();
        self.api.get(&issue_segments(repo, &index, &[]), &[]).await
    }

    /// Every row of an issue list under `.../issues/{i}/`.
    async fn issue_list<T: serde::de::DeserializeOwned>(
        &self,
        repo: &RepoRef,
        index: u64,
        tail: &str,
    ) -> Result<Vec<T>> {
        let index = index.to_string();
        self.api
            .paged(
                &issue_segments(repo, &index, &[tail]),
                &[],
                usize::MAX,
                |rows| rows,
            )
            .await
    }

    /// `BlockedBy` and `Blocks` of issue or pull request `index`; none when
    /// the repository has dependencies turned off.
    async fn dependencies(&self, repo: &RepoRef, index: u64) -> Result<Vec<IssueLink>> {
        // One after the other: the first 404 means dependencies are off.
        let blocked_by: Vec<ApiIssue> = match self.issue_list(repo, index, "dependencies").await {
            Err(Error::NotFound { .. }) => return Ok(Vec::new()),
            rows => rows?,
        };
        let blocks: Vec<ApiIssue> = self.issue_list(repo, index, "blocks").await?;
        let host = &self.api.host;
        Ok(blocked_by
            .iter()
            .map(|row| (IssueLinkKind::BlockedBy, row))
            .chain(blocks.iter().map(|row| (IssueLinkKind::Blocks, row)))
            .map(|(kind, row)| IssueLink {
                kind,
                target: row.linked(host, repo),
            })
            .collect())
    }

    async fn search_issues(&self, params: &[(&str, &str)]) -> Result<Vec<ApiIssue>> {
        let mut query: Vec<(&str, &str)> = params
            .iter()
            .copied()
            .filter(|(key, _)| !matches!(*key, "type" | "page" | "limit"))
            .collect();
        query.push(("type", "issues"));
        if !query.iter().any(|(key, _)| *key == "sort") {
            query.push(("sort", "recentupdate"));
        }
        self.api
            .paged(
                &["repos", "issues", "search"],
                &query,
                INBOX_LIMIT,
                |rows| rows,
            )
            .await
    }
}

pub(super) async fn issue_inbox(forgejo: &Forgejo, section: &IssueSection) -> Result<Vec<Issue>> {
    let (rows, fallback) = match section {
        IssueSection::AssignedToMe => (
            forgejo
                .search_issues(&[("state", "open"), ("assigned", "true")])
                .await?,
            None,
        ),
        IssueSection::CreatedByMe => (
            forgejo
                .search_issues(&[("state", "open"), ("created", "true")])
                .await?,
            None,
        ),
        IssueSection::Mentioned => (
            forgejo
                .search_issues(&[("state", "open"), ("mentioned", "true")])
                .await?,
            None,
        ),
        IssueSection::Query(query) => {
            let pairs = parse_query(query)?;
            let pairs: Vec<(&str, &str)> = pairs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            (forgejo.search_issues(&pairs).await?, None)
        }
        IssueSection::OpenInRepo(repo) => {
            // The list has no `sort`; it comes newest first and is sorted
            // by update below.
            let rows: Vec<ApiIssue> = forgejo
                .api
                .paged(
                    &["repos", &repo.owner, &repo.name, "issues"],
                    &[("state", "open"), ("type", "issues")],
                    INBOX_LIMIT,
                    |rows| rows,
                )
                .await?;
            (rows, Some(repo))
        }
    };
    let host = &forgejo.api.host;
    let mut issues = Vec::with_capacity(rows.len());
    for row in rows {
        if row.pull_request.is_some() {
            continue;
        }
        let repo = match (fallback, row.repository.as_ref()) {
            (Some(repo), _) => repo.clone(),
            (None, Some(repository)) => {
                let (owner, name) =
                    repository
                        .full_name
                        .split_once('/')
                        .ok_or_else(|| Error::Decode {
                            request: "GET /api/v1/repos/issues/search".to_owned(),
                            reason: format!("row without a repository: {:?}", repository.full_name),
                        })?;
                RepoRef::new(host, owner, name)
            }
            (None, None) => {
                return Err(Error::Decode {
                    request: "GET /api/v1/repos/issues/search".to_owned(),
                    reason: format!("issue {} without a repository", row.number),
                });
            }
        };
        issues.push(row.into_issue(host, &repo));
    }
    issues.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(a.number.cmp(&b.number))
    });
    issues.truncate(INBOX_LIMIT);
    Ok(issues)
}

/// One page of a repository's issues, newest first (the list has no
/// `sort`); the cursor is the page number.
pub(super) async fn repo_issues(forgejo: &Forgejo, query: &RepoQuery) -> Result<Page<Issue>> {
    let state = match query.state {
        ListState::Open => "open",
        ListState::Closed => "closed",
        ListState::Merged => {
            return Err(Error::Unsupported {
                kind: ForgeKind::Forgejo,
                feature: "merged issues",
            });
        }
    };
    let repo = &query.repo;
    let mut params = vec![("state", state), ("type", "issues")];
    let words = query.search.trim();
    if !words.is_empty() {
        params.push(("q", words));
    }
    let (rows, next): (Vec<ApiIssue>, _) = forgejo
        .api
        .page(
            &["repos", &repo.owner, &repo.name, "issues"],
            &params,
            query.after.as_deref(),
        )
        .await?;
    let host = &forgejo.api.host;
    let items = rows
        .into_iter()
        .filter(|row| row.pull_request.is_none())
        .map(|row| row.into_issue(host, repo))
        .collect();
    Ok(Page { items, next })
}

pub(super) async fn issue(forgejo: &Forgejo, repo: &RepoRef, number: IssueNumber) -> Result<Issue> {
    let row = forgejo.issue_row(repo, number.0).await?;
    if row.pull_request.is_some() {
        return Err(not_an_issue(repo, number.0));
    }
    Ok(row.into_issue(&forgejo.api.host, repo))
}

pub(super) async fn issue_threads(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<Thread>> {
    let comments: Vec<ApiIssueComment> = forgejo.issue_list(repo, number.0, "comments").await?;
    let mut threads: Vec<Thread> = comments
        .into_iter()
        .map(ApiIssueComment::into_thread)
        .collect();
    threads.sort_by_key(|thread| thread.comments[0].created_at);
    Ok(threads)
}

/// The pull request's description names `issue` with a closing keyword.
fn description_closes(pull: &ApiIssue, host: &str, fallback: &RepoRef, issue: &ItemRef) -> bool {
    let repo = pull.repo(host, fallback);
    let context = RefContext {
        kind: ForgeKind::Forgejo,
        repo: &repo,
    };
    references(&pull.body, &context).iter().any(|reference| {
        reference.closing
            && reference.number == issue.number
            && reference.repo.same_as(&issue.repo)
            && reference.kind != Some(ItemKind::PullRequest)
    })
}

pub(super) async fn issue_links(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<IssueLink>> {
    let events: Vec<ApiTimelineEvent> = forgejo.issue_list(repo, number.0, "timeline").await?;
    let mut links = forgejo.dependencies(repo, number.0).await?;
    let host = &forgejo.api.host;
    let this = ItemRef {
        repo: repo.clone(),
        kind: ItemKind::Issue,
        number: number.0,
    };
    for event in events {
        if !matches!(
            event.kind.as_str(),
            "issue_ref" | "comment_ref" | "pull_ref"
        ) {
            continue;
        }
        let closes = event.closes_by_action();
        let Some(source) = event.ref_issue else {
            continue;
        };
        let target = source.linked(host, repo);
        let kind = if target.item.kind == ItemKind::PullRequest
            && (closes || description_closes(&source, host, repo, &this))
        {
            IssueLinkKind::ClosedBy
        } else {
            IssueLinkKind::Mentioned
        };
        links.push(IssueLink { kind, target });
    }
    links.retain(|link| link.target.item != this);
    Ok(tidy_links(links))
}

pub(super) async fn pull_request_links(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: PrNumber,
) -> Result<Vec<IssueLink>> {
    let pull = forgejo.issue_row(repo, number.0).await?;
    let dependencies = forgejo.dependencies(repo, number.0).await?;
    let context = RefContext {
        kind: ForgeKind::Forgejo,
        repo,
    };
    // Each issue once, closing if any mention of it closes.
    let mut named: Vec<(RepoRef, u64, bool)> = Vec::new();
    for reference in references(&pull.body, &context) {
        if reference.kind == Some(ItemKind::PullRequest)
            || (reference.repo.same_as(repo) && reference.number == number.0)
        {
            continue;
        }
        match named
            .iter_mut()
            .find(|(repo, n, _)| repo.same_as(&reference.repo) && *n == reference.number)
        {
            Some((_, _, closing)) => *closing |= reference.closing,
            None => named.push((reference.repo, reference.number, reference.closing)),
        }
    }
    named.truncate(DESCRIPTION_REFERENCE_LIMIT);
    let api = forgejo.api.clone();
    let looked_up = bounded(named, move |(target, index, closing)| {
        let api = api.clone();
        async move {
            let index_text = index.to_string();
            let row: Result<ApiIssue> = api
                .get(&issue_segments(&target, &index_text, &[]), &[])
                .await;
            match row {
                Ok(row) => Ok(Some((target, row, closing))),
                // A number that does not exist is just text.
                Err(Error::NotFound { .. }) => Ok(None),
                Err(error) => Err(error),
            }
        }
    })
    .await?;
    let host = &forgejo.api.host;
    let mut links = dependencies;
    for (target, row, closing) in looked_up.into_iter().flatten() {
        if row.pull_request.is_some() {
            continue;
        }
        links.push(IssueLink {
            kind: if closing {
                IssueLinkKind::Closes
            } else {
                IssueLinkKind::Mentioned
            },
            target: row.linked(host, &target),
        });
    }
    Ok(tidy_links(links))
}

pub(super) async fn item_kind(forgejo: &Forgejo, repo: &RepoRef, number: u64) -> Result<ItemKind> {
    forgejo
        .kinds
        .get(repo, number, || async {
            let row = forgejo.issue_row(repo, number).await?;
            Ok(if row.pull_request.is_some() {
                ItemKind::PullRequest
            } else {
                ItemKind::Issue
            })
        })
        .await
}

pub(super) async fn add_issue_comment(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
    body: &str,
) -> Result<Comment> {
    writes::comment_on(forgejo, repo, number.0, body).await
}

/// `PATCH .../issues/{i}` with `state`; its answer is the whole issue.
pub(super) async fn set_issue_state(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
    state: &str,
    reason: Option<CloseReason>,
) -> Result<Issue> {
    // Forgejo records no reason; it is not sent.
    let _ = reason;
    let index = number.to_string();
    let segments = issue_segments(repo, &index, &[]);
    let describe = format!("PATCH /api/v1/{}", segments.join("/"));
    let response = forgejo
        .api
        .write(Method::Patch, &segments, Some(json!({"state": state})))
        .await?;
    let row: ApiIssue = response.json(&describe)?;
    if row.pull_request.is_some() {
        return Err(not_an_issue(repo, number.0));
    }
    Ok(row.into_issue(&forgejo.api.host, repo))
}

pub(super) async fn set_issue_assignees(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
    users: &[User],
) -> Result<Issue> {
    let current = issue(forgejo, repo, number).await?;
    if !people::apply_assignees(forgejo, repo, number.0, &current.assignees, users).await? {
        return Ok(current);
    }
    issue(forgejo, repo, number).await
}

pub(super) async fn set_issue_labels(
    forgejo: &Forgejo,
    repo: &RepoRef,
    number: IssueNumber,
    labels: &[String],
) -> Result<Issue> {
    let wanted = people::resolve_labels(forgejo, repo, labels).await?;
    let current = issue(forgejo, repo, number).await?;
    if !people::apply_labels(forgejo, repo, number.0, &current.labels, &wanted).await? {
        return Ok(current);
    }
    issue(forgejo, repo, number).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_actions_as_text_or_number() {
        let event = |action: Value| ApiTimelineEvent {
            ref_action: Some(action),
            ..ApiTimelineEvent::default()
        };
        assert!(event(json!("closes")).closes_by_action());
        assert!(event(json!(1)).closes_by_action());
        assert!(!event(json!("neutered")).closes_by_action());
        assert!(!ApiTimelineEvent::default().closes_by_action());
    }

    #[test]
    fn a_pull_request_row_links_as_one() {
        let repo = RepoRef::new("forgejo.example.com", "cora", "review-sandbox");
        let row = ApiIssue {
            number: 4,
            state: "closed".to_owned(),
            pull_request: Some(ApiPullMeta {
                merged: true,
                draft: false,
            }),
            ..ApiIssue::default()
        };
        let linked = row.linked("forgejo.example.com", &repo);
        assert_eq!(linked.item.kind, ItemKind::PullRequest);
        assert_eq!(linked.state, ItemState::Merged);
        assert_eq!(linked.item.repo, repo);
    }
}
