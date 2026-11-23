//! GitLab issues, REST (`/projects/:id/issues/:iid...`) except the work item
//! hierarchy, which only GraphQL has (`IssueHierarchy`). Lists and reads ask
//! `with_labels_details=true` for label colors. Writes are one `PUT
//! .../issues/:iid` (state, `assignee_ids`, labels) followed by an issue
//! read, or a `POST` of a note; none is resent.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Connection, GitLab, PAGE, RestDiscussion, RestNote, RestReferences, RestUser, ThreadContext,
    build_threads, comment_of, people, pr_state, project_segment, repo_ref,
};
use crate::error::{Error, Result};
use crate::forge::{INBOX_LIMIT, REPO_PAGE};
use crate::http::{HttpRequest, Method, Url};
use crate::issues::tidy_links;
use crate::model::{
    Comment, ForgeKind, Issue, IssueId, IssueLink, IssueLinkKind, IssueNumber, IssueSection,
    IssueState, ItemKind, ItemRef, ItemState, Label, LinkedItem, ListState, Milestone, Page,
    PrNumber, RepoQuery, RepoRef, Thread, ThreadId, Timestamp, User,
};

/// Where a work item's parent and children are.
const HIERARCHY: &str = "query IssueHierarchy($path: ID!, $iid: String!, $after: String) {
  project(fullPath: $path) {
    workItems(iid: $iid) {
      nodes {
        widgets {
          ... on WorkItemWidgetHierarchy {
            parent { iid title state webUrl }
            children(first: 100, after: $after) {
              pageInfo { hasNextPage endCursor }
              nodes { iid title state webUrl }
            }
          }
        }
      }
    }
  }
}";

// ---- wire types -------------------------------------------------------------

#[derive(Deserialize)]
struct RestIssue {
    id: u64,
    iid: u64,
    #[serde(default)]
    title: String,
    description: Option<String>,
    #[serde(default)]
    state: String,
    created_at: Timestamp,
    updated_at: Timestamp,
    closed_at: Option<Timestamp>,
    author: Option<RestUser>,
    #[serde(default)]
    assignees: Vec<RestUser>,
    #[serde(default)]
    labels: Vec<RestIssueLabel>,
    milestone: Option<RestMilestone>,
    user_notes_count: Option<u32>,
    #[serde(default)]
    web_url: String,
    references: Option<RestReferences>,
}

/// A label as `with_labels_details=true` sends it, or a bare name.
#[derive(Deserialize)]
#[serde(untagged)]
enum RestIssueLabel {
    Detailed {
        name: String,
        color: Option<String>,
        description: Option<String>,
    },
    Name(String),
}

#[derive(Deserialize)]
struct RestMilestone {
    title: String,
}

/// An issue of `.../links`: the issue, and how it relates.
#[derive(Deserialize)]
struct RestLinkedIssue {
    #[serde(flatten)]
    issue: RestIssue,
    link_type: Option<String>,
}

/// The merge request rows of `closed_by` and `related_merge_requests`.
#[derive(Deserialize)]
struct RestMergeRequestLink {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    web_url: Option<String>,
    references: RestReferences,
}

#[derive(Deserialize)]
struct HierarchyData {
    project: Option<HierarchyProject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HierarchyProject {
    work_items: Option<Connection<WorkItem>>,
}

#[derive(Deserialize)]
struct WorkItem {
    #[serde(default)]
    widgets: Vec<Widget>,
}

/// Every widget of a work item; only the hierarchy one has these fields.
#[derive(Deserialize)]
struct Widget {
    #[serde(default)]
    parent: Option<WorkItemLink>,
    #[serde(default)]
    children: Option<Connection<WorkItemLink>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkItemLink {
    iid: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    web_url: Option<String>,
}

// ---- mapping ----------------------------------------------------------------

fn issue_path(repo: &RepoRef, number: IssueNumber, tail: &str) -> String {
    let base = format!("projects/{}/issues/{number}", project_segment(repo));
    if tail.is_empty() {
        base
    } else {
        format!("{base}/{tail}")
    }
}

/// `group/project#12` (or `!12`) -> `group/project`.
fn reference_project(full: &str) -> Option<&str> {
    full.rsplit_once(['#', '!']).map(|(project, _)| project)
}

/// The project of a work item URL (`https://host/group/project/-/...`);
/// `None` for a group-level item (`/groups/g/-/epics/1`).
fn url_project(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let (_, path) = rest.split_once('/')?;
    let (project, _) = path.split_once("/-/")?;
    (!project.starts_with("groups/")).then_some(project)
}

fn issue_state(state: &str) -> IssueState {
    if state == "closed" {
        IssueState::Closed
    } else {
        IssueState::Open
    }
}

impl RestIssue {
    fn repo(&self, host: &str, fallback: Option<&RepoRef>) -> Option<RepoRef> {
        self.references
            .as_ref()
            .and_then(|references| reference_project(&references.full))
            .map(|project| repo_ref(host, project))
            .or_else(|| fallback.cloned())
    }

    fn into_issue(self, host: &str, fallback: Option<&RepoRef>) -> Result<Issue> {
        let repo = self.repo(host, fallback).ok_or_else(|| Error::Decode {
            request: format!("issue {}", self.iid),
            reason: "no project reference".to_owned(),
        })?;
        let to_user = |user: &RestUser| user.to_user(host);
        Ok(Issue {
            id: IssueId::new(format!("gid://gitlab/Issue/{}", self.id)),
            repo,
            number: IssueNumber(self.iid),
            title: self.title,
            body: self.description.unwrap_or_default(),
            author: self
                .author
                .as_ref()
                .map_or_else(|| User::new("ghost"), to_user),
            state: issue_state(&self.state),
            close_reason: None,
            created_at: self.created_at,
            updated_at: self.updated_at,
            closed_at: self.closed_at,
            labels: self
                .labels
                .into_iter()
                .map(|label| match label {
                    RestIssueLabel::Detailed {
                        name,
                        color,
                        description,
                    } => Label {
                        name,
                        color: color
                            .map(|color| color.trim_start_matches('#').to_owned())
                            .filter(|color| !color.is_empty()),
                        description: description.filter(|text| !text.is_empty()),
                    },
                    RestIssueLabel::Name(name) => Label {
                        name,
                        color: None,
                        description: None,
                    },
                })
                .collect(),
            assignees: self.assignees.iter().map(to_user).collect(),
            milestone: self.milestone.map(|milestone| Milestone {
                title: milestone.title,
            }),
            comment_count: self.user_notes_count,
            web_url: self.web_url,
        })
    }

    fn linked(&self, host: &str) -> Option<LinkedItem> {
        Some(LinkedItem {
            item: ItemRef {
                repo: self.repo(host, None)?,
                kind: ItemKind::Issue,
                number: self.iid,
            },
            title: self.title.clone(),
            state: issue_state(&self.state).into(),
            web_url: Some(self.web_url.clone()).filter(|url| !url.is_empty()),
        })
    }
}

impl RestMergeRequestLink {
    fn linked(self, host: &str) -> Option<LinkedItem> {
        Some(LinkedItem {
            item: ItemRef {
                repo: repo_ref(host, reference_project(&self.references.full)?),
                kind: ItemKind::PullRequest,
                number: self.iid,
            },
            title: self.title,
            state: pr_state(&self.state, self.draft).into(),
            web_url: self.web_url,
        })
    }
}

impl WorkItemLink {
    fn linked(self, host: &str) -> Option<LinkedItem> {
        let url = self.web_url?;
        Some(LinkedItem {
            item: ItemRef {
                repo: repo_ref(host, url_project(&url)?),
                kind: ItemKind::Issue,
                number: self.iid.parse().ok()?,
            },
            title: self.title,
            state: if self.state == "CLOSED" {
                ItemState::Closed
            } else {
                ItemState::Open
            },
            web_url: Some(url),
        })
    }
}

impl GitLab {
    fn issue_web_url(&self, repo: &RepoRef, number: IssueNumber) -> String {
        format!(
            "https://{}/{}/-/issues/{number}",
            self.http.host(),
            repo.path()
        )
    }

    fn issue_note(&self, note: &RestNote, repo: &RepoRef, number: IssueNumber) -> Comment {
        let web_url = self.issue_web_url(repo, number);
        let context = ThreadContext {
            host: self.http.host(),
            head: "",
            web_url: &web_url,
        };
        comment_of(note, &context, None)
    }

    /// Issues from a REST list, newest update first, at most [`INBOX_LIMIT`].
    async fn issue_rows(&self, mut url: Url, fallback: Option<&RepoRef>) -> Result<Vec<Issue>> {
        with_list_defaults(&mut url);
        let rows: Vec<RestIssue> = self.rest_pages(url, INBOX_LIMIT).await?;
        let host = self.http.host();
        rows.into_iter()
            .map(|row| row.into_issue(host, fallback))
            .collect()
    }

    /// Every merge request row of a REST list.
    async fn merge_request_links(
        &self,
        path: String,
        kind: IssueLinkKind,
    ) -> Result<Vec<IssueLink>> {
        let url = self.rest_url(&path, &[("per_page", &PAGE.to_string())])?;
        let rows: Vec<RestMergeRequestLink> = self.rest_pages(url, usize::MAX).await?;
        let host = self.http.host();
        Ok(rows
            .into_iter()
            .filter_map(|row| row.linked(host))
            .map(|target| IssueLink { kind, target })
            .collect())
    }

    /// Every issue row of a REST list.
    async fn issue_links_at(&self, path: String, kind: IssueLinkKind) -> Result<Vec<IssueLink>> {
        let url = self.rest_url(&path, &[("per_page", &PAGE.to_string())])?;
        let rows: Vec<RestIssue> = self.rest_pages(url, usize::MAX).await?;
        let host = self.http.host();
        Ok(rows
            .iter()
            .filter_map(|row| row.linked(host))
            .map(|target| IssueLink { kind, target })
            .collect())
    }

    /// The work item's parent and children.
    async fn hierarchy(&self, repo: &RepoRef, number: IssueNumber) -> Result<Vec<IssueLink>> {
        let host = self.http.host();
        let mut links = Vec::new();
        let mut after = Value::Null;
        loop {
            let data: HierarchyData = self
                .query(
                    "IssueHierarchy",
                    HIERARCHY,
                    json!({"path": repo.path(), "iid": number.to_string(), "after": after}),
                )
                .await?;
            let widgets = data
                .project
                .and_then(|project| project.work_items)
                .and_then(|items| items.nodes.into_iter().next())
                .map(|item| item.widgets)
                .unwrap_or_default();
            let mut next = None;
            for widget in widgets {
                if after.is_null()
                    && let Some(target) = widget.parent.and_then(|parent| parent.linked(host))
                {
                    links.push(IssueLink {
                        kind: IssueLinkKind::Parent,
                        target,
                    });
                }
                let Some(children) = widget.children else {
                    continue;
                };
                links.extend(
                    children
                        .nodes
                        .into_iter()
                        .filter_map(|child| child.linked(host))
                        .map(|target| IssueLink {
                            kind: IssueLinkKind::Child,
                            target,
                        }),
                );
                if let Some(page) = children.page_info
                    && page.has_next_page
                {
                    next = page.end_cursor;
                }
            }
            match next {
                Some(cursor) => after = Value::String(cursor),
                None => return Ok(links),
            }
        }
    }
}

/// GitLab's defaults where the list's query left them out: the largest
/// page, newest update first, label details.
fn with_list_defaults(url: &mut Url) {
    let has = |url: &Url, key: &str| url.query_pairs().any(|(name, _)| name == key);
    let mut add: Vec<(&str, String)> = Vec::new();
    if !has(url, "per_page") {
        add.push(("per_page", PAGE.to_string()));
    }
    if !has(url, "order_by") && !has(url, "sort") {
        add.push(("order_by", "updated_at".to_owned()));
        add.push(("sort", "desc".to_owned()));
    }
    if !has(url, "with_labels_details") {
        add.push(("with_labels_details", "true".to_owned()));
    }
    if !add.is_empty() {
        url.query_pairs_mut().extend_pairs(add);
    }
}

pub(super) async fn issue_inbox(gitlab: &GitLab, section: &IssueSection) -> Result<Vec<Issue>> {
    let (url, fallback) = match section {
        IssueSection::AssignedToMe => (
            gitlab.rest_url(
                "issues",
                &[("scope", "assigned_to_me"), ("state", "opened")],
            )?,
            None,
        ),
        IssueSection::CreatedByMe => (
            gitlab.rest_url("issues", &[("scope", "created_by_me"), ("state", "opened")])?,
            None,
        ),
        IssueSection::Mentioned => {
            return Err(Error::Unsupported {
                kind: ForgeKind::GitLab,
                feature: "issues mentioning you",
            });
        }
        IssueSection::OpenInRepo(repo) => {
            let path = format!("projects/{}/issues", project_segment(repo));
            (gitlab.rest_url(&path, &[("state", "opened")])?, Some(repo))
        }
        IssueSection::Query(query) => {
            let mut url = gitlab.rest_url("issues", &[])?;
            url.set_query(Some(query.trim().trim_start_matches('?')));
            (url, None)
        }
    };
    gitlab.issue_rows(url, fallback).await
}

/// One page of a project's issues; the next page is the one
/// `X-Next-Page` names.
pub(super) async fn repo_issues(gitlab: &GitLab, query: &RepoQuery) -> Result<Page<Issue>> {
    let state = match query.state {
        ListState::Open => "opened",
        ListState::Closed => "closed",
        ListState::Merged => {
            return Err(Error::Unsupported {
                kind: ForgeKind::GitLab,
                feature: "merged issues",
            });
        }
    };
    let repo = &query.repo;
    let path = format!("projects/{}/issues", project_segment(repo));
    let per_page = REPO_PAGE.to_string();
    let page = query.after.as_deref().unwrap_or("1");
    let mut params = vec![("state", state), ("per_page", &per_page), ("page", page)];
    let words = query.search.trim();
    if !words.is_empty() {
        params.push(("search", words));
    }
    let mut url = gitlab.rest_url(&path, &params)?;
    with_list_defaults(&mut url);
    let request = HttpRequest::get(url);
    let describe = request.describe();
    let response = gitlab.http.send(request).await?;
    let next = response
        .header("x-next-page")
        .map(str::trim)
        .filter(|page| !page.is_empty())
        .map(str::to_owned);
    let rows: Vec<RestIssue> = response.json(&describe)?;
    let host = gitlab.http.host();
    let items = rows
        .into_iter()
        .map(|row| row.into_issue(host, Some(repo)))
        .collect::<Result<_>>()?;
    Ok(Page { items, next })
}

pub(super) async fn issue(gitlab: &GitLab, repo: &RepoRef, number: IssueNumber) -> Result<Issue> {
    let url = gitlab.rest_url(
        &issue_path(repo, number, ""),
        &[("with_labels_details", "true")],
    )?;
    let row: RestIssue = gitlab.http.get_json(url).await?;
    row.into_issue(gitlab.http.host(), Some(repo))
}

pub(super) async fn issue_threads(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<Thread>> {
    let url = gitlab.rest_url(
        &issue_path(repo, number, "discussions"),
        &[("per_page", &PAGE.to_string())],
    )?;
    let discussions: Vec<RestDiscussion> = gitlab.rest_pages(url, usize::MAX).await?;
    let web_url = gitlab.issue_web_url(repo, number);
    let context = ThreadContext {
        host: gitlab.http.host(),
        head: "",
        web_url: &web_url,
    };
    Ok(build_threads(&discussions, &context))
}

pub(super) async fn issue_links(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
) -> Result<Vec<IssueLink>> {
    let links_url = gitlab.rest_url(&issue_path(repo, number, "links"), &[])?;
    let (related, closed_by, mentioned, hierarchy) = tokio::try_join!(
        gitlab.http.get_json::<Vec<RestLinkedIssue>>(links_url),
        gitlab.merge_request_links(
            issue_path(repo, number, "closed_by"),
            IssueLinkKind::ClosedBy
        ),
        gitlab.merge_request_links(
            issue_path(repo, number, "related_merge_requests"),
            IssueLinkKind::Mentioned
        ),
        gitlab.hierarchy(repo, number),
    )?;
    let host = gitlab.http.host();
    let mut links: Vec<IssueLink> = related
        .iter()
        .filter_map(|row| {
            let kind = match row.link_type.as_deref() {
                Some("blocks") => IssueLinkKind::Blocks,
                Some("is_blocked_by") => IssueLinkKind::BlockedBy,
                _ => IssueLinkKind::Relates,
            };
            Some(IssueLink {
                kind,
                target: row.issue.linked(host)?,
            })
        })
        .collect();
    links.extend(closed_by);
    links.extend(mentioned);
    links.extend(hierarchy);
    Ok(tidy_links(links))
}

pub(super) async fn pull_request_links(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: PrNumber,
) -> Result<Vec<IssueLink>> {
    let path = |tail: &str| {
        format!(
            "projects/{}/merge_requests/{number}/{tail}",
            project_segment(repo)
        )
    };
    let (closes, related) = tokio::try_join!(
        gitlab.issue_links_at(path("closes_issues"), IssueLinkKind::Closes),
        gitlab.issue_links_at(path("related_issues"), IssueLinkKind::Mentioned),
    )?;
    Ok(tidy_links([closes, related].concat()))
}

pub(super) async fn add_issue_comment(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    body: &str,
) -> Result<Comment> {
    let note: RestNote = gitlab
        .write(
            Method::Post,
            &issue_path(repo, number, "notes"),
            Some(json!({"body": body})),
        )
        .await?;
    Ok(gitlab.issue_note(&note, repo, number))
}

pub(super) async fn reply_issue_thread(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    thread: &ThreadId,
    body: &str,
) -> Result<Comment> {
    let note: RestNote = gitlab
        .write(
            Method::Post,
            &issue_path(repo, number, &format!("discussions/{thread}/notes")),
            Some(json!({"body": body})),
        )
        .await?;
    Ok(gitlab.issue_note(&note, repo, number))
}

/// `PUT .../issues/:iid` with `body`, then the issue as it now reads.
async fn update_issue(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    body: Value,
) -> Result<Issue> {
    gitlab
        .write_empty(Method::Put, &issue_path(repo, number, ""), Some(body))
        .await?;
    issue(gitlab, repo, number).await
}

pub(super) async fn set_issue_state(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    event: &str,
) -> Result<Issue> {
    update_issue(gitlab, repo, number, json!({"state_event": event})).await
}

pub(super) async fn set_issue_assignees(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    users: &[User],
) -> Result<Issue> {
    let current = issue(gitlab, repo, number).await?;
    match people::assignee_body(gitlab, &current.assignees, users).await? {
        Some(body) => update_issue(gitlab, repo, number, body).await,
        None => Ok(current),
    }
}

pub(super) async fn set_issue_labels(
    gitlab: &GitLab,
    repo: &RepoRef,
    number: IssueNumber,
    labels: &[String],
) -> Result<Issue> {
    let wanted = people::resolve_labels(gitlab, repo, labels).await?;
    let current = issue(gitlab, repo, number).await?;
    match people::label_body(&current.labels, &wanted) {
        Some(body) => update_issue(gitlab, repo, number, body).await,
        None => Ok(current),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_from_references_and_urls() {
        assert_eq!(reference_project("g/sub/p#12"), Some("g/sub/p"));
        assert_eq!(reference_project("g/p!3"), Some("g/p"));
        assert_eq!(
            url_project("https://gitlab.com/g/sub/p/-/work_items/4"),
            Some("g/sub/p")
        );
        assert_eq!(url_project("https://gitlab.com/groups/g/-/epics/1"), None);
    }

    #[test]
    fn list_defaults_keep_what_the_caller_set() {
        let mut url = Url::parse("https://gitlab.com/api/v4/issues?state=opened").unwrap();
        with_list_defaults(&mut url);
        assert_eq!(
            url.query(),
            Some(
                "state=opened&per_page=100&order_by=updated_at&sort=desc&with_labels_details=true"
            )
        );
        let mut url = Url::parse("https://gitlab.com/api/v4/issues?sort=asc&per_page=5").unwrap();
        with_list_defaults(&mut url);
        assert_eq!(
            url.query(),
            Some("sort=asc&per_page=5&with_labels_details=true")
        );
    }

    #[test]
    fn the_hierarchy_query_is_named() {
        assert!(HIERARCHY.starts_with("query IssueHierarchy("));
    }
}
