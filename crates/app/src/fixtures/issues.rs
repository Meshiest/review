//! Invented issues for `--fixtures`: a dozen across the three fixture
//! repositories, with comments (a GitLab discussion with replies among
//! them), labels, assignees and links of every kind the forges report.
//! Pull request #41 closes one of them and mentions another.

use std::collections::HashMap;

use chrono::{Duration, Utc};
use forge::model::{
    CloseReason, Comment, CommentId, Issue, IssueId, IssueLink, IssueLinkKind, IssueNumber,
    IssueState, ItemKind, ItemRef, ItemState, LinkedItem, Milestone, RepoRef, Resolution, Thread,
    ThreadId,
};

use super::{API, ME, REVIEW, WEB, labels, repo_of, user};
use crate::issues::IssueKey;
use crate::model::{ForgeKind, PrKey};

/// One invented issue, before it is built.
struct Spec {
    repo: usize,
    number: u64,
    title: &'static str,
    body: &'static str,
    author: &'static str,
    assignees: &'static [&'static str],
    labels: &'static [&'static str],
    /// Closed, and why.
    closed: Option<CloseReason>,
    hours_ago: i64,
    /// Each thread's comments, by author and text, oldest first.
    threads: &'static [&'static [(&'static str, &'static str)]],
    /// Links to other fixture issues and pull requests: kind, repository,
    /// what the number is, and the number.
    links: &'static [(IssueLinkKind, usize, ItemKind, u64)],
}

const PR: ItemKind = ItemKind::PullRequest;
const ISSUE: ItemKind = ItemKind::Issue;

#[expect(clippy::too_many_lines, reason = "a flat table of fixture issues")]
fn specs() -> Vec<Spec> {
    use IssueLinkKind::{BlockedBy, Blocks, Child, ClosedBy, Mentioned, Parent, Relates};
    vec![
        Spec {
            repo: REVIEW,
            number: 33,
            title: "Split view drifts a pixel at 125% scaling",
            body: "With display scaling at 125% the right side of the split view ends one pixel lower per screen of rows.\n\nThe row height is rounded per side, so the two sides add up differently. Seen on Windows only so far.",
            author: "mira",
            assignees: &[ME],
            labels: &["bug"],
            closed: None,
            hours_ago: 30,
            threads: &[
                &[("tobias", "Same here at 150%. It is fine at 100% and 200%.")],
                &[(
                    ME,
                    "Rounding once for both sides fixes it locally; I'll fold it into #41.",
                )],
            ],
            links: &[(Mentioned, REVIEW, PR, 41), (Mentioned, REVIEW, ISSUE, 36)],
        },
        Spec {
            repo: REVIEW,
            number: 34,
            title: "Side-by-side diff layout",
            body: "A split layout with the old file on the left and the new one on the right, rows aligned and one scroll position for both.\n\n- toggled with `s`\n- remembered per window",
            author: ME,
            assignees: &[ME],
            labels: &["enhancement"],
            closed: None,
            hours_ago: 5 * 24,
            threads: &[&[("mira", "Would be great for the renames in #38.")]],
            links: &[(ClosedBy, REVIEW, PR, 41), (Blocks, REVIEW, ISSUE, 36)],
        },
        Spec {
            repo: REVIEW,
            number: 35,
            title: "Hunk cache misses after a rebase",
            body: "After a rebase every file is diffed again, although most blobs did not change. The cache key includes the commit id.",
            author: "tobias",
            assignees: &[ME],
            labels: &["bug", "performance"],
            closed: None,
            hours_ago: 50,
            threads: &[],
            links: &[(Mentioned, REVIEW, PR, 40), (Mentioned, REVIEW, ISSUE, 32)],
        },
        Spec {
            repo: REVIEW,
            number: 36,
            title: "Document the split view",
            body: "Once #34 lands: a page under `docs/` with the keys and a screenshot.",
            author: ME,
            assignees: &[],
            labels: &["documentation"],
            closed: None,
            hours_ago: 26,
            threads: &[],
            links: &[(BlockedBy, REVIEW, ISSUE, 34)],
        },
        Spec {
            repo: REVIEW,
            number: 37,
            title: "Pack reader reads loose objects twice",
            body: "When an object is missing from every pack the reader looks it up as a loose object, misses the cache, and reads it again.\n\n@cora is this the fallback from #38?",
            author: "wen",
            assignees: &["mira"],
            labels: &["performance"],
            closed: None,
            hours_ago: 7,
            threads: &[&[(
                "mira",
                "Looks like it. A negative cache entry would cover it.",
            )]],
            links: &[(Mentioned, REVIEW, PR, 38)],
        },
        Spec {
            repo: REVIEW,
            number: 32,
            title: "Crash on an empty repository",
            body: "Opening a repository without commits panics in the tree walk.",
            author: "priya",
            assignees: &[ME],
            labels: &["bug"],
            closed: Some(CloseReason::Completed),
            hours_ago: 9 * 24,
            threads: &[&[(ME, "Fixed on main, thanks for the report.")]],
            links: &[(Mentioned, REVIEW, ISSUE, 35)],
        },
        Spec {
            repo: API,
            number: 1280,
            title: "Rate limit headers are ignored",
            body: "The client retries at once when the API answers 403 with `x-ratelimit-remaining: 0`, and burns the next hour's budget.",
            author: "priya",
            assignees: &[ME],
            labels: &["bug"],
            closed: None,
            hours_ago: 3 * 24,
            threads: &[
                &[(
                    "ansel",
                    "The reset time is in the `x-ratelimit-reset` header, in epoch seconds.",
                )],
                &[(ME, "Splitting the backoff into its own issue.")],
            ],
            links: &[(Child, API, ISSUE, 1284), (ClosedBy, API, PR, 1288)],
        },
        Spec {
            repo: API,
            number: 1284,
            title: "Retry with backoff on 429",
            body: "Retry `429 Too Many Requests` with exponential backoff and jitter, honoring `Retry-After`.",
            author: ME,
            assignees: &[],
            labels: &["enhancement"],
            closed: None,
            hours_ago: 60,
            threads: &[],
            links: &[(Parent, API, ISSUE, 1280)],
        },
        Spec {
            repo: API,
            number: 1290,
            title: "Pagination drops the last page",
            body: "With exactly 100 results the last page is never asked for.\n\ncc @cora, this is the cursor change from #1288.",
            author: "dara",
            assignees: &[],
            labels: &["bug", "good first issue"],
            closed: None,
            hours_ago: 11,
            threads: &[],
            links: &[(Mentioned, API, PR, 1288)],
        },
        Spec {
            repo: WEB,
            number: 57,
            title: "Dialog focus returns to the page",
            body: "Closing a dialog opened from another dialog moves focus to the page body instead of the outer dialog.",
            author: "jun",
            assignees: &[ME],
            labels: &["bug"],
            closed: None,
            hours_ago: 4 * 24,
            threads: &[
                &[
                    ("mira", "The focus trap only remembers one opener."),
                    (ME, "A stack of openers would fix it; !415 does that."),
                    ("jun", "Confirmed on the preview build."),
                ],
                &[("wen", "Also happens with the command menu.")],
            ],
            links: &[(ClosedBy, WEB, PR, 415), (Relates, WEB, ISSUE, 61)],
        },
        Spec {
            repo: WEB,
            number: 61,
            title: "Button colors ignore the theme",
            body: "Buttons keep their light colors in the dark theme; the family should read the design tokens.",
            author: ME,
            assignees: &["wen"],
            labels: &["enhancement"],
            closed: None,
            hours_ago: 6 * 24,
            threads: &[&[("wen", "Taking this in !418.")]],
            links: &[(Mentioned, WEB, PR, 418), (Relates, WEB, ISSUE, 57)],
        },
        Spec {
            repo: WEB,
            number: 64,
            title: "Settings route loads slowly",
            body: "The settings screens are in the main chunk, so the first load pays for them.",
            author: "priya",
            assignees: &[],
            labels: &["performance"],
            closed: None,
            hours_ago: 2 * 24,
            threads: &[],
            links: &[(Mentioned, WEB, PR, 412)],
        },
    ]
}

/// The invented issues, their threads and links: what a forge would answer
/// for them, kept in memory so writes change it as a forge would.
#[derive(Clone, Debug, Default)]
pub struct FixtureIssues {
    pub issues: Vec<Issue>,
    pub threads: HashMap<IssueKey, Vec<Thread>>,
    pub links: HashMap<IssueKey, Vec<IssueLink>>,
    /// Pull requests by repository and number, with their titles and
    /// states: the far ends of the links.
    prs: HashMap<(RepoRef, u64), (String, ItemState)>,
}

/// The fixture user, as the issue sections see them.
pub const VIEWER: &str = ME;

impl FixtureIssues {
    #[must_use]
    pub fn load() -> Self {
        let specs = specs();
        let prs = super::specs()
            .into_iter()
            .map(|spec| {
                let state = if spec.review == crate::model::ReviewState::Draft {
                    ItemState::Draft
                } else {
                    ItemState::Open
                };
                let key = (repo_of(spec.repo).1, u64::from(spec.number));
                (key, (spec.title.to_owned(), state))
            })
            .collect();
        let catalog = labels();
        let now = Utc::now();
        let mut issues = Vec::new();
        let mut threads = HashMap::new();
        for spec in &specs {
            let repo = repo_of(spec.repo).1;
            let created = now - Duration::hours(spec.hours_ago);
            let key = IssueKey::new(repo.clone(), IssueNumber(spec.number));
            let list: Vec<Thread> = spec
                .threads
                .iter()
                .enumerate()
                .map(|(t, comments)| Thread {
                    id: ThreadId::new(format!("fixture-issue-{}-{}-{t}", repo.name, spec.number)),
                    anchor: None,
                    resolution: Resolution::NotResolvable,
                    outdated: false,
                    comments: comments
                        .iter()
                        .enumerate()
                        .map(|(c, (author, body))| {
                            let id = format!("fixture-issue-{}-{}-{t}-{c}", repo.name, spec.number);
                            let at =
                                created + Duration::minutes(90 * (t as i64 + 1) + 20 * c as i64);
                            Comment {
                                id: CommentId::new(id),
                                author: user(author),
                                body: (*body).to_owned(),
                                created_at: at,
                                edited_at: None,
                                web_url: None,
                                review: None,
                                verdict: None,
                                suggestions: Vec::new(),
                            }
                        })
                        .collect(),
                })
                .collect();
            let count = list.iter().map(|t| t.comments.len()).sum::<usize>();
            issues.push(Issue {
                id: IssueId::new(format!("fixture-issue-{}-{}", repo.name, spec.number)),
                repo: repo.clone(),
                number: IssueNumber(spec.number),
                title: spec.title.to_owned(),
                body: spec.body.to_owned(),
                author: user(spec.author),
                state: if spec.closed.is_some() {
                    IssueState::Closed
                } else {
                    IssueState::Open
                },
                close_reason: spec.closed,
                created_at: created,
                updated_at: created + Duration::hours(2),
                closed_at: spec.closed.map(|_| created + Duration::hours(3)),
                labels: spec
                    .labels
                    .iter()
                    .filter_map(|name| catalog.iter().find(|l| l.name == *name).cloned())
                    .collect(),
                assignees: spec.assignees.iter().map(|login| user(login)).collect(),
                milestone: (spec.number % 2 == 0).then(|| Milestone {
                    title: "v0.5".to_owned(),
                }),
                comment_count: u32::try_from(count).ok(),
                web_url: format!(
                    "https://{}/{}/issues/{}",
                    repo.host,
                    repo.path(),
                    spec.number
                ),
            });
            threads.insert(key, list);
        }
        let mut fixtures = Self {
            issues,
            threads,
            links: HashMap::new(),
            prs,
        };
        for spec in &specs {
            let repo = repo_of(spec.repo).1;
            let links: Vec<IssueLink> = spec
                .links
                .iter()
                .filter_map(|&(kind, at, item, number)| {
                    Some(IssueLink {
                        kind,
                        target: fixtures.linked(&repo_of(at).1, item, number)?,
                    })
                })
                .collect();
            fixtures
                .links
                .insert(IssueKey::new(repo, IssueNumber(spec.number)), links);
        }
        fixtures
    }

    /// The issue with this key.
    #[must_use]
    pub fn issue(&self, key: &IssueKey) -> Option<&Issue> {
        self.issues
            .iter()
            .find(|issue| issue.repo.same_as(&key.repo) && issue.number == key.number)
    }

    pub fn issue_mut(&mut self, key: &IssueKey) -> Option<&mut Issue> {
        self.issues
            .iter_mut()
            .find(|issue| issue.repo.same_as(&key.repo) && issue.number == key.number)
    }

    /// Whether `number` in `repo` is a fixture issue or pull request; `None`
    /// for neither.
    #[must_use]
    pub fn kind(&self, repo: &RepoRef, number: u64) -> Option<ItemKind> {
        let issue = IssueKey::new(repo.clone(), IssueNumber(number));
        if self.issue(&issue).is_some() {
            return Some(ItemKind::Issue);
        }
        self.pr(repo, number).map(|_| ItemKind::PullRequest)
    }

    fn pr(&self, repo: &RepoRef, number: u64) -> Option<&(String, ItemState)> {
        self.prs
            .iter()
            .find(|((at, n), _)| *n == number && at.same_as(repo))
            .map(|(_, pr)| pr)
    }

    /// The far end of a link to `number` in `repo`, as a row shows it.
    fn linked(&self, repo: &RepoRef, kind: ItemKind, number: u64) -> Option<LinkedItem> {
        let (title, state) = match kind {
            ItemKind::Issue => {
                let issue = self.issue(&IssueKey::new(repo.clone(), IssueNumber(number)))?;
                (issue.title.clone(), ItemState::from(issue.state))
            }
            ItemKind::PullRequest => self.pr(repo, number)?.clone(),
        };
        Some(LinkedItem {
            item: ItemRef {
                repo: repo.clone(),
                kind,
                number,
            },
            title,
            state,
            web_url: None,
        })
    }

    /// The issues a fixture pull request is linked to: the ones that say
    /// it closes them or mentions them, from its side.
    #[must_use]
    pub fn pr_links(&self, pr: &PrKey) -> Vec<IssueLink> {
        let mut links: Vec<IssueLink> = self
            .links
            .iter()
            .flat_map(|(issue, links)| links.iter().map(move |link| (issue, link)))
            .filter(|(_, link)| {
                link.target.item.kind == ItemKind::PullRequest
                    && link.target.item.number == pr.number.0
                    && link.target.item.repo.same_as(&pr.repo)
            })
            .filter_map(|(issue, link)| {
                let kind = match link.kind {
                    IssueLinkKind::ClosedBy => IssueLinkKind::Closes,
                    _ => IssueLinkKind::Mentioned,
                };
                Some(IssueLink {
                    kind,
                    target: self.linked(&issue.repo, ItemKind::Issue, issue.number.0)?,
                })
            })
            .collect();
        links.sort_by(|a, b| (a.kind, &a.target.item).cmp(&(b.kind, &b.target.item)));
        links
    }
}

/// The forge of a fixture repository's host.
#[must_use]
pub fn forge_of(repo: &RepoRef) -> ForgeKind {
    super::repo_of_host(&repo.host)
}
