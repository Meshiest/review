//! GitHub issues: GraphQL reads like the pull request's, and the writes
//! pull requests share (`AddComment`, the REST `.../issues/{n}/assignees`
//! and `labels` calls) plus `CloseIssue` and `ReopenIssue`. Issue node ids
//! (what the mutations take) are asked once per issue (`IssueId`).
//!
//! Operations: `IssueInbox`, `RepoIssues`, `Issue`, `IssueComments`, `IssueLinks` (and
//! `SubIssuesPage`, `BlockedByPage`, `BlockingPage`, `ClosedByPage`,
//! `CrossReferencesPage` past the first page), `PullRequestClosingIssues`,
//! `IssueOrPullRequest`, `IssueId`, `CloseIssue`, `ReopenIssue`.

use std::sync::PoisonError;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Actor, Connection, GitHub, IssueCommentNode, LabelNode, MilestoneNode, PrStateWire,
    RepoEnvelope, RepoName, TotalCount, conversation_thread, issue_comment, people, pr_state, user,
    writes,
};
use crate::error::{Error, Result};
use crate::forge::{INBOX_LIMIT, REPO_PAGE};
use crate::issues::tidy_links;
use crate::model::{
    CloseReason, Comment, ForgeKind, Issue, IssueId, IssueLink, IssueLinkKind, IssueNumber,
    IssueSection, IssueState, ItemKind, ItemRef, ItemState, Label, LinkedItem, ListState,
    Milestone, Page, PrNumber, RepoQuery, RepoRef, Thread, Timestamp, User,
};

macro_rules! issue_fields {
    () => {
        concat!(
            "id number title body author{",
            actor!(),
            "} state stateReason createdAt updatedAt closedAt url \
             labels(first:100){nodes{name color description}} \
             assignees(first:50){nodes{__typename id login name avatarUrl}} milestone{title} \
             comments{totalCount} repository{nameWithOwner}"
        )
    };
}

macro_rules! linked_issue {
    () => {
        "number title state url repository{nameWithOwner}"
    };
}

macro_rules! linked_pull {
    () => {
        "number title state isDraft url repository{nameWithOwner}"
    };
}

macro_rules! cross_reference {
    () => {
        concat!(
            "... on CrossReferencedEvent{willCloseTarget source{__typename \
             ... on Issue{",
            linked_issue!(),
            "} ... on PullRequest{",
            linked_pull!(),
            "}}}"
        )
    };
}

/// One connection of `repository.issue(number)`, a page at a time; `$args`
/// goes after `after:`.
macro_rules! on_issue_page {
    ($operation:literal, $connection:literal, $args:literal, $selection:expr) => {
        concat!(
            "query ",
            $operation,
            "($owner:String!,$name:String!,$number:Int!,$after:String){\
             repository(owner:$owner,name:$name){issue(number:$number){",
            $connection,
            "(first:50,after:$after",
            $args,
            "){",
            page_info!(),
            " nodes{",
            $selection,
            "}}}}}"
        )
    };
}

/// The first page of a link connection inside `IssueLinks`.
macro_rules! first_page {
    ($connection:literal, $selection:expr) => {
        concat!($connection, "{", page_info!(), " nodes{", $selection, "}} ")
    };
}

const ISSUE_INBOX: &str = concat!(
    "query IssueInbox($query:String!,$first:Int!){search(type:ISSUE,query:$query,first:$first){\
     nodes{__typename ... on Issue{",
    issue_fields!(),
    "}}}}"
);

const REPO_ISSUES: &str = concat!(
    "query RepoIssues($query:String!,$first:Int!,$after:String){\
     search(type:ISSUE,query:$query,first:$first,after:$after){",
    page_info!(),
    " nodes{__typename ... on Issue{",
    issue_fields!(),
    "}}}}"
);

const ISSUE: &str = concat!(
    "query Issue($owner:String!,$name:String!,$number:Int!){\
     repository(owner:$owner,name:$name){issue(number:$number){",
    issue_fields!(),
    "}}}"
);

const ISSUE_ID: &str = "query IssueId($owner:String!,$name:String!,$number:Int!){\
     repository(owner:$owner,name:$name){issue(number:$number){id}}}";

const ISSUE_COMMENTS: &str = on_issue_page!(
    "IssueComments",
    "comments",
    "",
    concat!("id author{", actor!(), "} body createdAt lastEditedAt url")
);

const ISSUE_LINKS: &str = concat!(
    "query IssueLinks($owner:String!,$name:String!,$number:Int!){\
     repository(owner:$owner,name:$name){issue(number:$number){parent{",
    linked_issue!(),
    "} ",
    first_page!("subIssues(first:50)", linked_issue!()),
    first_page!("blockedBy(first:50)", linked_issue!()),
    first_page!("blocking(first:50)", linked_issue!()),
    first_page!(
        "closedByPullRequestsReferences(first:50,includeClosedPrs:true)",
        linked_pull!()
    ),
    first_page!(
        "timelineItems(first:50,itemTypes:[CROSS_REFERENCED_EVENT])",
        cross_reference!()
    ),
    "}}}"
);

const SUB_ISSUES_PAGE: &str = on_issue_page!("SubIssuesPage", "subIssues", "", linked_issue!());

const BLOCKED_BY_PAGE: &str = on_issue_page!("BlockedByPage", "blockedBy", "", linked_issue!());

const BLOCKING_PAGE: &str = on_issue_page!("BlockingPage", "blocking", "", linked_issue!());

const CLOSED_BY_PAGE: &str = on_issue_page!(
    "ClosedByPage",
    "closedByPullRequestsReferences",
    ",includeClosedPrs:true",
    linked_pull!()
);

const CROSS_REFERENCES_PAGE: &str = on_issue_page!(
    "CrossReferencesPage",
    "timelineItems",
    ",itemTypes:[CROSS_REFERENCED_EVENT]",
    cross_reference!()
);

const CLOSING_ISSUES: &str = on_pull_request_page!(
    "PullRequestClosingIssues",
    "closingIssuesReferences",
    linked_issue!()
);

const ISSUE_OR_PULL_REQUEST: &str = "query IssueOrPullRequest($owner:String!,$name:String!,$number:Int!){\
     repository(owner:$owner,name:$name){issueOrPullRequest(number:$number){__typename}}}";

const CLOSE_ISSUE: &str = concat!(
    "mutation CloseIssue($issueId:ID!,$stateReason:IssueClosedStateReason){\
     closeIssue(input:{issueId:$issueId,stateReason:$stateReason}){issue{",
    issue_fields!(),
    "}}}"
);

const REOPEN_ISSUE: &str = concat!(
    "mutation ReopenIssue($issueId:ID!){reopenIssue(input:{issueId:$issueId}){issue{",
    issue_fields!(),
    "}}}"
);

// ---- wire types -------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum IssueStateWire {
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum StateReasonWire {
    Completed,
    NotPlanned,
    Duplicate,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueNode {
    id: String,
    number: u64,
    title: String,
    #[serde(default)]
    body: String,
    author: Option<Actor>,
    state: IssueStateWire,
    state_reason: Option<StateReasonWire>,
    created_at: Timestamp,
    updated_at: Timestamp,
    closed_at: Option<Timestamp>,
    url: String,
    #[serde(default)]
    labels: Connection<LabelNode>,
    #[serde(default)]
    assignees: Connection<Actor>,
    milestone: Option<MilestoneNode>,
    comments: Option<TotalCount>,
    repository: Option<RepoName>,
}

/// A search row: an issue, or anything else a free query matched.
#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum SearchNode {
    Issue(Box<IssueNode>),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct SearchEnvelope {
    search: Connection<SearchNode>,
}

#[derive(Debug, Deserialize)]
struct IdNode {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentsSection {
    comments: Option<Connection<IssueCommentNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedIssueNode {
    number: u64,
    title: String,
    state: IssueStateWire,
    url: Option<String>,
    repository: RepoName,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedPullNode {
    number: u64,
    title: String,
    state: PrStateWire,
    #[serde(default)]
    is_draft: bool,
    url: Option<String>,
    repository: RepoName,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "__typename")]
enum Subject {
    Issue(LinkedIssueNode),
    PullRequest(LinkedPullNode),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrossReference {
    #[serde(default)]
    will_close_target: bool,
    source: Option<Subject>,
}

/// The link connections of an issue; a query selects some of them.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkSections {
    parent: Option<LinkedIssueNode>,
    sub_issues: Option<Connection<LinkedIssueNode>>,
    blocked_by: Option<Connection<LinkedIssueNode>>,
    blocking: Option<Connection<LinkedIssueNode>>,
    closed_by_pull_requests_references: Option<Connection<LinkedPullNode>>,
    timeline_items: Option<Connection<CrossReference>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClosingSection {
    closing_issues_references: Option<Connection<LinkedIssueNode>>,
}

#[derive(Debug, Deserialize)]
struct Typename {
    #[serde(rename = "__typename")]
    typename: String,
}

#[derive(Debug, Deserialize)]
struct IssuePayload {
    issue: Option<IssueNode>,
}

// ---- mapping ----------------------------------------------------------------

fn issue_variables(repo: &RepoRef, number: u64) -> Value {
    json!({"owner": repo.owner, "name": repo.name, "number": number})
}

fn not_found(repo: &RepoRef, number: IssueNumber) -> Error {
    Error::NotFound {
        request: format!("{repo} issue {number}"),
    }
}

impl GitHub {
    fn issue_from(&self, node: IssueNode, fallback: Option<&RepoRef>) -> Result<Issue> {
        let repo = node
            .repository
            .as_ref()
            .and_then(|repo| self.repo_ref(&repo.name_with_owner))
            .or_else(|| fallback.cloned())
            .ok_or_else(|| Error::Decode {
                request: format!("Issue {}", node.number),
                reason: "no repository".to_owned(),
            })?;
        let state = match node.state {
            IssueStateWire::Open => IssueState::Open,
            IssueStateWire::Closed => IssueState::Closed,
        };
        let close_reason = match (state, node.state_reason) {
            (IssueState::Closed, Some(StateReasonWire::Completed)) => Some(CloseReason::Completed),
            (IssueState::Closed, Some(StateReasonWire::NotPlanned)) => {
                Some(CloseReason::NotPlanned)
            }
            (IssueState::Closed, Some(StateReasonWire::Duplicate)) => Some(CloseReason::Duplicate),
            _ => None,
        };
        Ok(Issue {
            id: IssueId::new(node.id),
            repo,
            number: IssueNumber(node.number),
            title: node.title,
            body: node.body,
            author: user(node.author),
            state,
            close_reason,
            created_at: node.created_at,
            updated_at: node.updated_at,
            closed_at: node.closed_at,
            labels: node
                .labels
                .into_parts()
                .0
                .into_iter()
                .map(Label::from)
                .collect(),
            assignees: node
                .assignees
                .into_parts()
                .0
                .into_iter()
                .map(|actor| user(Some(actor)))
                .collect(),
            milestone: node.milestone.map(|milestone| Milestone {
                title: milestone.title,
            }),
            comment_count: node.comments.map(|count| count.total_count),
            web_url: node.url,
        })
    }

    fn linked_issue(&self, node: LinkedIssueNode) -> Option<LinkedItem> {
        Some(LinkedItem {
            item: ItemRef {
                repo: self.repo_ref(&node.repository.name_with_owner)?,
                kind: ItemKind::Issue,
                number: node.number,
            },
            title: node.title,
            state: match node.state {
                IssueStateWire::Open => ItemState::Open,
                IssueStateWire::Closed => ItemState::Closed,
            },
            web_url: node.url,
        })
    }

    fn linked_pull(&self, node: LinkedPullNode) -> Option<LinkedItem> {
        Some(LinkedItem {
            item: ItemRef {
                repo: self.repo_ref(&node.repository.name_with_owner)?,
                kind: ItemKind::PullRequest,
                number: node.number,
            },
            title: node.title,
            state: pr_state(node.state, node.is_draft).into(),
            web_url: node.url,
        })
    }

    /// The issue's node id, which the mutations take; asked once per issue.
    async fn issue_id(&self, repo: &RepoRef, number: IssueNumber) -> Result<IssueId> {
        let key = (repo.clone(), number);
        let lock = || {
            self.issue_ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(id) = lock().get(&key) {
            return Ok(id.clone());
        }
        let envelope: RepoEnvelope<IdNode> = self
            .query("IssueId", ISSUE_ID, issue_variables(repo, number.0))
            .await?;
        let id = IssueId::new(envelope.issue().ok_or_else(|| not_found(repo, number))?.id);
        lock().insert(key, id.clone());
        Ok(id)
    }

    /// Every node of one link connection: the first page as `IssueLinks`
    /// brought it, the rest from `operation`.
    async fn link_pages<T>(
        &self,
        first: Option<Connection<T>>,
        operation: &str,
        query: &str,
        repo: &RepoRef,
        number: IssueNumber,
        pick: impl Fn(LinkSections) -> Option<Connection<T>>,
    ) -> Result<Vec<T>> {
        let Some(first) = first else {
            return Ok(Vec::new());
        };
        self.paginate(
            Some(first),
            operation,
            query,
            issue_variables(repo, number.0),
            |envelope: RepoEnvelope<LinkSections>| pick(envelope.issue()?),
        )
        .await
    }
}

pub(super) async fn issue_inbox(github: &GitHub, section: &IssueSection) -> Result<Vec<Issue>> {
    let envelope: SearchEnvelope = github
        .query(
            "IssueInbox",
            ISSUE_INBOX,
            json!({"query": issue_query(section), "first": INBOX_LIMIT}),
        )
        .await?;
    let fallback = match section {
        IssueSection::OpenInRepo(repo) => Some(repo),
        _ => None,
    };
    envelope
        .search
        .into_parts()
        .0
        .into_iter()
        .filter_map(|node| match node {
            SearchNode::Issue(issue) => Some(issue),
            SearchNode::Other => None,
        })
        .take(INBOX_LIMIT)
        .map(|node| github.issue_from(*node, fallback))
        .collect()
}

pub(super) async fn repo_issues(github: &GitHub, query: &RepoQuery) -> Result<Page<Issue>> {
    let state = match query.state {
        ListState::Open => "is:open",
        ListState::Closed => "is:closed",
        ListState::Merged => {
            return Err(Error::Unsupported {
                kind: ForgeKind::GitHub,
                feature: "merged issues",
            });
        }
    };
    let envelope: SearchEnvelope = github
        .query(
            "RepoIssues",
            REPO_ISSUES,
            json!({
                "query": super::repo_query("is:issue", query, state),
                "first": REPO_PAGE,
                "after": query.after,
            }),
        )
        .await?;
    let (nodes, page) = envelope.search.into_parts();
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        let SearchNode::Issue(node) = node else {
            continue;
        };
        let issue = github.issue_from(*node, Some(&query.repo))?;
        // Search words may name another repository; its rows stay out.
        if issue.repo.same_as(&query.repo) {
            items.push(issue);
        }
    }
    Ok(Page {
        items,
        next: page.end_cursor.filter(|_| page.has_next_page),
    })
}

/// The search text of an issue inbox section: always issues, newest update
/// first. Only [`IssueSection::Query`] may list closed ones.
#[must_use]
pub fn issue_query(section: &IssueSection) -> String {
    let terms = match section {
        IssueSection::AssignedToMe => "is:open assignee:@me".to_owned(),
        IssueSection::CreatedByMe => "is:open author:@me".to_owned(),
        IssueSection::Mentioned => "is:open mentions:@me".to_owned(),
        IssueSection::OpenInRepo(repo) => format!("is:open repo:{}", repo.path()),
        IssueSection::Query(query) => query.trim().to_owned(),
    };
    if terms.contains("sort:") {
        format!("is:issue {terms}")
    } else {
        format!("is:issue {terms} sort:updated-desc")
    }
}

pub(super) async fn issue(github: &GitHub, repo: &RepoRef, number: IssueNumber) -> Result<Issue> {
    let envelope: RepoEnvelope<IssueNode> = github
        .query("Issue", ISSUE, issue_variables(repo, number.0))
        .await?;
    let node = envelope.issue().ok_or_else(|| not_found(repo, number))?;
    github.issue_from(node, Some(repo))
}

pub(super) async fn issue_threads(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<Thread>> {
    let comments = github
        .paginate(
            None,
            "IssueComments",
            ISSUE_COMMENTS,
            issue_variables(repo, number.0),
            |envelope: RepoEnvelope<CommentsSection>| envelope.issue()?.comments,
        )
        .await?;
    let mut threads: Vec<Thread> = comments
        .into_iter()
        .map(|node| conversation_thread(issue_comment(node)))
        .collect();
    threads.sort_by_key(|thread| thread.comments[0].created_at);
    Ok(threads)
}

pub(super) async fn issue_links(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<IssueLink>> {
    let envelope: RepoEnvelope<LinkSections> = github
        .query("IssueLinks", ISSUE_LINKS, issue_variables(repo, number.0))
        .await?;
    let sections = envelope.issue().ok_or_else(|| not_found(repo, number))?;
    let children = github
        .link_pages(
            sections.sub_issues,
            "SubIssuesPage",
            SUB_ISSUES_PAGE,
            repo,
            number,
            |s| s.sub_issues,
        )
        .await?;
    let blocked_by = github
        .link_pages(
            sections.blocked_by,
            "BlockedByPage",
            BLOCKED_BY_PAGE,
            repo,
            number,
            |s| s.blocked_by,
        )
        .await?;
    let blocking = github
        .link_pages(
            sections.blocking,
            "BlockingPage",
            BLOCKING_PAGE,
            repo,
            number,
            |s| s.blocking,
        )
        .await?;
    let closed_by = github
        .link_pages(
            sections.closed_by_pull_requests_references,
            "ClosedByPage",
            CLOSED_BY_PAGE,
            repo,
            number,
            |s| s.closed_by_pull_requests_references,
        )
        .await?;
    let mentions = github
        .link_pages(
            sections.timeline_items,
            "CrossReferencesPage",
            CROSS_REFERENCES_PAGE,
            repo,
            number,
            |s| s.timeline_items,
        )
        .await?;

    let mut links = Vec::new();
    let mut push = |kind: IssueLinkKind, target: Option<LinkedItem>| {
        if let Some(target) = target {
            links.push(IssueLink { kind, target });
        }
    };
    push(
        IssueLinkKind::Parent,
        sections.parent.and_then(|node| github.linked_issue(node)),
    );
    for (kind, nodes) in [
        (IssueLinkKind::Child, children),
        (IssueLinkKind::BlockedBy, blocked_by),
        (IssueLinkKind::Blocks, blocking),
    ] {
        for node in nodes {
            push(kind, github.linked_issue(node));
        }
    }
    for node in closed_by {
        push(IssueLinkKind::ClosedBy, github.linked_pull(node));
    }
    for event in mentions {
        // A closing pull request is usually in `closedBy...` already;
        // `willCloseTarget` also catches one that list leaves out.
        match event.source {
            Some(Subject::Issue(node)) => push(IssueLinkKind::Mentioned, github.linked_issue(node)),
            Some(Subject::PullRequest(node)) => {
                let kind = if event.will_close_target {
                    IssueLinkKind::ClosedBy
                } else {
                    IssueLinkKind::Mentioned
                };
                push(kind, github.linked_pull(node));
            }
            None => {}
        }
    }
    // The issue's own number can come back as a self-reference.
    links.retain(|link| {
        !(link.target.item.kind == ItemKind::Issue
            && link.target.item.number == number.0
            && link.target.item.repo.same_as(repo))
    });
    Ok(tidy_links(links))
}

pub(super) async fn pull_request_links(
    github: &GitHub,
    repo: &RepoRef,
    number: PrNumber,
) -> Result<Vec<IssueLink>> {
    let nodes = github
        .paginate(
            None,
            "PullRequestClosingIssues",
            CLOSING_ISSUES,
            issue_variables(repo, number.0),
            |envelope: RepoEnvelope<ClosingSection>| {
                envelope.pull_request()?.closing_issues_references
            },
        )
        .await?;
    Ok(tidy_links(
        nodes
            .into_iter()
            .filter_map(|node| github.linked_issue(node))
            .map(|target| IssueLink {
                kind: IssueLinkKind::Closes,
                target,
            })
            .collect(),
    ))
}

pub(super) async fn item_kind(github: &GitHub, repo: &RepoRef, number: u64) -> Result<ItemKind> {
    github
        .kinds
        .get(repo, number, || async {
            let envelope: RepoEnvelope<Typename> = github
                .query(
                    "IssueOrPullRequest",
                    ISSUE_OR_PULL_REQUEST,
                    issue_variables(repo, number),
                )
                .await?;
            let found = envelope
                .repository
                .and_then(|repository| repository.issue_or_pull_request);
            match found.map(|node| node.typename).as_deref() {
                Some("Issue") => Ok(ItemKind::Issue),
                Some("PullRequest") => Ok(ItemKind::PullRequest),
                _ => Err(Error::NotFound {
                    request: format!("{repo} issue or pull request {number}"),
                }),
            }
        })
        .await
}

pub(super) async fn add_issue_comment(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
    body: &str,
) -> Result<Comment> {
    let id = github.issue_id(repo, number).await?;
    writes::comment_on(github, id.as_str(), body).await
}

async fn set_state(
    github: &GitHub,
    repo: &RepoRef,
    operation: &str,
    field: &str,
    query: &str,
    variables: Value,
) -> Result<Issue> {
    let payload: IssuePayload = github.mutate(operation, field, query, variables).await?;
    let node = payload.issue.ok_or_else(|| Error::Decode {
        request: operation.to_owned(),
        reason: "no issue in the payload".to_owned(),
    })?;
    github.issue_from(node, Some(repo))
}

pub(super) async fn close_issue(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
    reason: Option<CloseReason>,
) -> Result<Issue> {
    let reason = match reason {
        None => Value::Null,
        Some(CloseReason::Completed) => json!("COMPLETED"),
        Some(CloseReason::NotPlanned) => json!("NOT_PLANNED"),
        Some(CloseReason::Duplicate) => {
            return Err(Error::Unsupported {
                kind: ForgeKind::GitHub,
                feature: "closing as a duplicate",
            });
        }
    };
    let id = github.issue_id(repo, number).await?;
    set_state(
        github,
        repo,
        "CloseIssue",
        "closeIssue",
        CLOSE_ISSUE,
        json!({"issueId": id, "stateReason": reason}),
    )
    .await
}

pub(super) async fn reopen_issue(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Issue> {
    let id = github.issue_id(repo, number).await?;
    set_state(
        github,
        repo,
        "ReopenIssue",
        "reopenIssue",
        REOPEN_ISSUE,
        json!({"issueId": id}),
    )
    .await
}

pub(super) async fn set_issue_assignees(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
    users: &[User],
) -> Result<Issue> {
    let current = issue(github, repo, number).await?;
    if !people::apply_assignees(github, repo, number.0, &current.assignees, users).await? {
        return Ok(current);
    }
    issue(github, repo, number).await
}

pub(super) async fn set_issue_labels(
    github: &GitHub,
    repo: &RepoRef,
    number: IssueNumber,
    labels: &[String],
) -> Result<Issue> {
    let wanted = people::resolve_labels(github, repo, labels).await?;
    let current = issue(github, repo, number).await?;
    if !people::apply_labels(github, repo, number.0, &current.labels, &wanted).await? {
        return Ok(current);
    }
    issue(github, repo, number).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_are_named() {
        for (operation, query) in [
            ("IssueInbox", ISSUE_INBOX),
            ("Issue", ISSUE),
            ("IssueId", ISSUE_ID),
            ("IssueComments", ISSUE_COMMENTS),
            ("IssueLinks", ISSUE_LINKS),
            ("SubIssuesPage", SUB_ISSUES_PAGE),
            ("BlockedByPage", BLOCKED_BY_PAGE),
            ("BlockingPage", BLOCKING_PAGE),
            ("ClosedByPage", CLOSED_BY_PAGE),
            ("CrossReferencesPage", CROSS_REFERENCES_PAGE),
            ("PullRequestClosingIssues", CLOSING_ISSUES),
            ("IssueOrPullRequest", ISSUE_OR_PULL_REQUEST),
        ] {
            assert!(
                query.starts_with(&format!("query {operation}(")),
                "{operation}"
            );
        }
        assert!(CLOSE_ISSUE.starts_with("mutation CloseIssue("));
        assert!(REOPEN_ISSUE.starts_with("mutation ReopenIssue("));
    }

    #[test]
    fn issue_sections_search_issues_only() {
        let repo = RepoRef::new("github.com", "o", "r");
        let cases = [
            (
                IssueSection::AssignedToMe,
                "is:issue is:open assignee:@me sort:updated-desc",
            ),
            (
                IssueSection::Mentioned,
                "is:issue is:open mentions:@me sort:updated-desc",
            ),
            (
                IssueSection::OpenInRepo(repo),
                "is:issue is:open repo:o/r sort:updated-desc",
            ),
            (
                IssueSection::Query("label:bug sort:created-asc".to_owned()),
                "is:issue label:bug sort:created-asc",
            ),
        ];
        for (section, query) in cases {
            assert_eq!(issue_query(&section), query);
        }
    }

    #[test]
    fn link_query_balances_braces() {
        for query in [ISSUE_LINKS, CROSS_REFERENCES_PAGE, CLOSING_ISSUES] {
            let open = query.matches('{').count();
            assert_eq!(open, query.matches('}').count(), "{query}");
        }
    }
}
