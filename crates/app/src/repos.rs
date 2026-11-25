//! Repos: the Repos view's list of the user's repositories, and a tab per
//! repository that walks its pull requests (merge requests on GitLab) and
//! issues the way the forge's web pages do: open, merged or closed, with
//! search words, a page at a time.
//!
//! The repositories are every one the app knows of: the inbox's and the
//! issue inbox's, the config's `[[repos]]` and the workspaces'. Each list a
//! tab reads stays cached while the app runs, so going back to it shows it
//! at once; the tab's refresh button reads it again.
//!
//! With the forge services up the pages come from the forge hub; on
//! fixtures, from the fixture pull requests and issues.

pub mod list;
pub mod panel;

use std::collections::HashMap;
use std::sync::Arc;

use forge::Capabilities;
use forge::model::{Issue, ListState, PrNumber, PrState, PullRequest, RepoQuery, RepoRef};
use gpui::{App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, SharedString};
use serde::{Deserialize, Serialize};

use crate::config::{RepoEntry, pinned_repo};
use crate::fixtures::Fixtures;
use crate::issues::Issues;
use crate::lifecycle::Load;
use crate::model::ForgeKind;
use crate::services::Services;
use crate::session::Session;
use crate::workspaces::Workspaces;

/// What a repository's tab lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    PullRequests,
    Issues,
}

impl Kind {
    /// Its name on `forge`, as the forge's web pages call it.
    #[must_use]
    pub fn title(self, forge: ForgeKind) -> &'static str {
        match (self, forge) {
            (Self::PullRequests, ForgeKind::GitLab) => "Merge requests",
            (Self::PullRequests, _) => "Pull requests",
            (Self::Issues, _) => "Issues",
        }
    }
}

/// One list a tab reads: a repository's pull requests or issues in a
/// state, with search words.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListKey {
    pub repo: RepoRef,
    pub kind: Kind,
    pub state: ListState,
    /// Trimmed; empty lists every one.
    pub search: String,
}

/// What has been read of one list.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// Most recently updated first, for [`Kind::PullRequests`].
    pub pulls: Vec<Arc<PullRequest>>,
    /// Likewise, for [`Kind::Issues`].
    pub issues: Vec<Issue>,
    /// Where the next page starts; `None` once the last one is in.
    pub next: Option<String>,
    /// The first page: being read, read, failed, or not on this forge.
    pub load: Load<()>,
    /// The next page is being read.
    pub more: bool,
    /// Why the last next page failed.
    pub more_error: Option<SharedString>,
    /// Each stacked open pull request's place in its stack, from the
    /// bottom, and the stack's size: stacks by base branch among the open
    /// pull requests read so far.
    pub stacks: HashMap<PrNumber, StackPlace>,
    /// Counts the reads from the first page; an older one's answers are
    /// dropped.
    generation: u64,
}

impl Listing {
    /// How many rows it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pulls.len() + self.issues.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A pull request's place in its stack: `at` of `of`, from the bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackPlace {
    pub at: usize,
    pub of: usize,
}

/// Each stacked pull request's place among `pulls`' open ones.
fn stack_places(pulls: &[Arc<PullRequest>]) -> HashMap<PrNumber, StackPlace> {
    let open: Vec<PullRequest> = pulls
        .iter()
        .filter(|pr| pr.state.is_open())
        .map(|pr| (**pr).clone())
        .collect();
    let mut places = HashMap::new();
    for pr in &open {
        if places.contains_key(&pr.number) {
            continue;
        }
        let links = forge::stack_by_base_branch(pr, &open).links;
        if links.len() < 2 {
            continue;
        }
        for (at, link) in links.iter().enumerate() {
            places.entry(link.number).or_insert(StackPlace {
                at: at + 1,
                of: links.len(),
            });
        }
    }
    places
}

/// One page's rows.
enum Rows {
    Pulls(Vec<PullRequest>),
    Issues(Vec<Issue>),
}

/// Requests to the shell.
#[derive(Clone, Debug)]
pub enum ReposEvent {
    /// Bring the repository's tab forward, building it when it has none.
    Show(RepoRef),
}

pub struct Repos {
    /// The fixture pull requests, on fixtures.
    fixtures: Option<Fixtures>,
    listings: HashMap<ListKey, Listing>,
    /// The dock panels showing repositories.
    panels: Vec<(EntityId, RepoRef)>,
    /// The repository of the last tab brought forward.
    focused: Option<RepoRef>,
    /// The Repositories section's filter and folds.
    ui: list::ListUi,
}

struct ReposHandle(Entity<Repos>);

impl Global for ReposHandle {}

impl EventEmitter<ReposEvent> for Repos {}

fn services(cx: &App) -> Option<Services> {
    Session::try_global(cx).and_then(|session| session.read(cx).services().cloned())
}

impl Repos {
    /// Installs the repositories, reading fixture pages on `--fixtures`
    /// until forge services are up.
    pub fn install(fixtures: bool, cx: &mut App) -> Entity<Self> {
        let repos = cx.new(|_| Self {
            fixtures: fixtures.then(Fixtures::load),
            listings: HashMap::new(),
            panels: Vec::new(),
            focused: None,
            ui: list::ListUi::default(),
        });
        cx.set_global(ReposHandle(repos.clone()));
        repos
    }

    #[must_use]
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<ReposHandle>()
            .map(|handle| handle.0.clone())
    }

    /// Every repository the app knows of, each once (forges compare names
    /// ignoring case), by host and then by `owner/name`.
    #[must_use]
    pub fn known(&self, cx: &App) -> Vec<RepoRef> {
        let mut repos: Vec<RepoRef> = Vec::new();
        let mut add = |repo: &RepoRef| {
            if !repo.host.is_empty() && !repos.iter().any(|known| known.same_as(repo)) {
                repos.push(repo.clone());
            }
        };
        if self.fixtures.is_some() {
            crate::fixtures::repos().iter().for_each(&mut add);
            add(&crate::fixtures::subgroup_repo());
        }
        let mut only_host = None;
        if let Some(session) = Session::try_global(cx) {
            let session = session.read(cx);
            session.inbox.prs.iter().for_each(|pr| add(&pr.key.repo));
            session
                .inbox
                .sections
                .iter()
                .filter_map(|section| section.repo.as_ref())
                .for_each(&mut add);
            if let Some(services) = session.services() {
                services
                    .config
                    .repos
                    .iter()
                    .filter_map(RepoEntry::repo_ref)
                    .for_each(|repo| add(&repo));
                if let [forge] = services.config.forges.as_slice() {
                    only_host = Some(forge.host.clone());
                }
            }
        }
        if let Some(issues) = Issues::try_global(cx) {
            let inbox = issues.read(cx).inbox().clone();
            inbox.issues.iter().for_each(|issue| add(&issue.repo));
            for section in &inbox.sections {
                if let crate::issues::SectionKind::Repo(repo) = &section.kind {
                    add(repo);
                }
            }
        }
        if let Some(workspaces) = Workspaces::global(cx) {
            for pattern in workspaces.read(cx).entries().flat_map(|entry| &entry.repos) {
                // `owner/name` names a repository on any forge: one only
                // when there is one forge.
                let unpinned = || {
                    let host = only_host.as_deref()?;
                    let (owner, name) = pattern.trim().trim_matches('/').rsplit_once('/')?;
                    Some(RepoRef::new(host, owner, name))
                };
                if let Some(repo) = pinned_repo(pattern).or_else(unpinned) {
                    add(&repo);
                }
            }
        }
        for (_, repo) in &self.panels {
            add(repo);
        }
        repos.sort_by_cached_key(|repo| (repo.host.to_lowercase(), repo.path().to_lowercase()));
        repos
    }

    /// The forge `repo` is on.
    #[must_use]
    pub fn forge_of(&self, repo: &RepoRef, cx: &App) -> ForgeKind {
        match services(cx) {
            Some(services) => services
                .config
                .forge(&repo.host)
                .map_or(ForgeKind::GitHub, |forge| forge.kind),
            None => crate::fixtures::issues::forge_of(repo),
        }
    }

    /// What `repo`'s forge can do.
    #[must_use]
    pub fn capabilities(&self, repo: &RepoRef, cx: &App) -> Capabilities {
        let forge = self.forge_of(repo, cx);
        services(cx)
            .and_then(|services| services.capabilities(&repo.host))
            .unwrap_or_else(|| Capabilities::baseline(forge))
    }

    #[must_use]
    pub fn listing(&self, key: &ListKey) -> Option<&Listing> {
        self.listings.get(key)
    }

    /// Reads `key`'s first page unless it was read already.
    pub fn ensure(&mut self, key: &ListKey, cx: &mut Context<Self>) {
        if !self.listings.contains_key(key) {
            self.read(key, false, cx);
        }
    }

    /// Reads `key` again from its first page; the rows read before stay
    /// until the answer comes.
    pub fn reload(&mut self, key: &ListKey, cx: &mut Context<Self>) {
        self.read(key, false, cx);
    }

    /// Reads `key`'s next page, if it has one and it is not being read.
    pub fn load_more(&mut self, key: &ListKey, cx: &mut Context<Self>) {
        self.read(key, true, cx);
    }

    fn read(&mut self, key: &ListKey, more: bool, cx: &mut Context<Self>) {
        let listing = self.listings.entry(key.clone()).or_default();
        let after = if more {
            if listing.more || listing.next.is_none() {
                return;
            }
            listing.more = true;
            listing.more_error = None;
            listing.next.clone()
        } else {
            listing.generation += 1;
            listing.load = Load::Loading;
            listing.more = false;
            listing.more_error = None;
            None
        };
        let generation = listing.generation;
        let query = RepoQuery {
            after,
            ..RepoQuery::first(key.repo.clone(), key.state, &key.search)
        };
        cx.notify();
        if let Some(services) = services(cx) {
            let (key, kind, host) = (key.clone(), key.kind, key.repo.host.clone());
            cx.spawn(async move |this, cx| {
                let answer = match kind {
                    Kind::PullRequests => services
                        .forge(&host, move |forge| async move {
                            forge.repo_pull_requests(&query).await
                        })
                        .await
                        .map(|page| (Rows::Pulls(page.items), page.next)),
                    Kind::Issues => services
                        .forge(&host, move |forge| async move {
                            forge.repo_issues(&query).await
                        })
                        .await
                        .map(|page| (Rows::Issues(page.items), page.next)),
                };
                this.update(cx, |this, cx| {
                    this.page_read(&key, generation, more, answer, cx);
                })
                .ok();
            })
            .detach();
            return;
        }
        let answer = self.fixture_page(key.kind, &query, cx);
        self.page_read(key, generation, more, answer, cx);
    }

    fn page_read(
        &mut self,
        key: &ListKey,
        generation: u64,
        more: bool,
        answer: forge::Result<(Rows, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(listing) = self.listings.get_mut(key) else {
            return;
        };
        if listing.generation != generation {
            return;
        }
        match answer {
            Ok((rows, next)) => {
                if !more {
                    listing.pulls.clear();
                    listing.issues.clear();
                    listing.load = Load::Ready(());
                }
                // A row updated while paging moves up a page; it is kept
                // where it was first read.
                match rows {
                    Rows::Pulls(rows) => {
                        for pr in rows {
                            if !listing.pulls.iter().any(|known| known.number == pr.number) {
                                listing.pulls.push(Arc::new(pr));
                            }
                        }
                        listing.stacks = stack_places(&listing.pulls);
                    }
                    Rows::Issues(rows) => {
                        for issue in rows {
                            if !listing
                                .issues
                                .iter()
                                .any(|known| known.number == issue.number)
                            {
                                listing.issues.push(issue);
                            }
                        }
                    }
                }
                listing.next = next;
                listing.more = false;
            }
            Err(error) if more => {
                listing.more = false;
                listing.more_error = Some(error.to_string().into());
            }
            Err(forge::Error::Unsupported { .. }) => listing.load = Load::Unsupported,
            Err(error) => listing.load = Load::Failed(error.to_string().into()),
        }
        cx.notify();
    }

    /// A page of the fixture pull requests or issues, filtered and paged
    /// as `repo`'s forge would. The cursor is the offset of the page.
    fn fixture_page(
        &self,
        kind: Kind,
        query: &RepoQuery,
        cx: &App,
    ) -> forge::Result<(Rows, Option<String>)> {
        let forge = self.forge_of(&query.repo, cx);
        let capabilities = Capabilities::baseline(forge);
        let unsupported = |feature| {
            Err(forge::Error::Unsupported {
                kind: forge,
                feature,
            })
        };
        let merged_apart = kind == Kind::PullRequests && capabilities.merged_filter;
        if query.state == ListState::Merged && !merged_apart {
            return unsupported("merged");
        }
        if kind == Kind::PullRequests && !query.search.is_empty() && !capabilities.pull_search {
            return unsupported("searching pull requests");
        }
        let start: usize = query
            .after
            .as_deref()
            .map_or(0, |after| after.parse().unwrap_or(0));
        let words = query.search.to_lowercase();
        match kind {
            Kind::PullRequests => {
                let Some(fixtures) = &self.fixtures else {
                    return Ok((Rows::Pulls(Vec::new()), None));
                };
                let mut rows: Vec<PullRequest> =
                    crate::fixtures::repos::pull_requests(fixtures, &query.repo)
                        .into_iter()
                        .filter(|pr| in_state(pr.state, query.state, merged_apart))
                        .filter(|pr| matches_words(&pr.title, &pr.body, &words))
                        .collect();
                rows.sort_by_key(|pr| std::cmp::Reverse(pr.updated_at));
                let (rows, next) = page(rows, start);
                Ok((Rows::Pulls(rows), next))
            }
            Kind::Issues => {
                let issues = Issues::try_global(cx);
                let all = issues
                    .as_ref()
                    .and_then(|issues| issues.read(cx).fixture_issues())
                    .unwrap_or_default();
                let wanted = match query.state {
                    ListState::Open => forge::model::IssueState::Open,
                    ListState::Closed | ListState::Merged => forge::model::IssueState::Closed,
                };
                let mut rows: Vec<Issue> = all
                    .iter()
                    .filter(|issue| issue.repo.same_as(&query.repo) && issue.state == wanted)
                    .filter(|issue| matches_words(&issue.title, &issue.body, &words))
                    .cloned()
                    .collect();
                rows.sort_by_key(|issue| std::cmp::Reverse(issue.updated_at));
                let (rows, next) = page(rows, start);
                Ok((Rows::Issues(rows), next))
            }
        }
    }

    /// Asks the shell for `repo`'s tab.
    pub fn show(&mut self, repo: &RepoRef, cx: &mut Context<Self>) {
        self.focused = Some(repo.clone());
        cx.emit(ReposEvent::Show(repo.clone()));
        cx.notify();
    }

    /// The repository of the last tab brought forward.
    #[must_use]
    pub fn focused(&self) -> Option<&RepoRef> {
        self.focused.as_ref()
    }

    pub fn focus(&mut self, repo: &RepoRef, cx: &mut Context<Self>) {
        if self.focused.as_ref() != Some(repo) {
            self.focused = Some(repo.clone());
            cx.notify();
        }
    }

    pub fn register_panel(&mut self, id: EntityId, repo: RepoRef) {
        self.panels.retain(|(known, _)| *known != id);
        self.panels.push((id, repo));
    }

    /// A panel left the dock.
    pub fn panel_removed(&mut self, id: EntityId, cx: &mut Context<Self>) {
        self.panels.retain(|(known, _)| *known != id);
        cx.notify();
    }

    /// The panel showing `repo`, if one does.
    #[must_use]
    pub fn panel_of(&self, repo: &RepoRef) -> Option<EntityId> {
        self.panels
            .iter()
            .find(|(_, shown)| shown.same_as(repo))
            .map(|(id, _)| *id)
    }
}

/// Whether a pull request in `state` is listed under `wanted`; without
/// the merged state apart, closed lists the merged ones too.
fn in_state(state: PrState, wanted: ListState, merged_apart: bool) -> bool {
    match wanted {
        ListState::Open => state.is_open(),
        ListState::Merged => state == PrState::Merged,
        ListState::Closed => {
            state == PrState::Closed || (!merged_apart && state == PrState::Merged)
        }
    }
}

/// Whether a title or text holds every one of the lowercased `words`, as a
/// forge's search finds it (roughly).
fn matches_words(title: &str, body: &str, words: &str) -> bool {
    let (title, body) = (title.to_lowercase(), body.to_lowercase());
    words
        .split_whitespace()
        .all(|word| title.contains(word) || body.contains(word))
}

/// The page of `rows` at `start`, and where the next one starts.
fn page<T>(rows: Vec<T>, start: usize) -> (Vec<T>, Option<String>) {
    let end = start + forge::REPO_PAGE;
    let next = (rows.len() > end).then(|| end.to_string());
    (
        rows.into_iter()
            .skip(start)
            .take(forge::REPO_PAGE)
            .collect(),
        next,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_run_to_the_end() {
        let rows: Vec<usize> = (0..60).collect();
        let (first, next) = page(rows.clone(), 0);
        assert_eq!((first.len(), next.as_deref()), (25, Some("25")));
        let (last, next) = page(rows, 50);
        assert_eq!((last, next), ((50..60).collect(), None));
    }

    #[test]
    fn closed_lists_merged_ones_only_where_the_forge_cannot_tell_them_apart() {
        assert!(in_state(PrState::Draft, ListState::Open, true));
        assert!(!in_state(PrState::Merged, ListState::Closed, true));
        assert!(in_state(PrState::Merged, ListState::Closed, false));
        assert!(in_state(PrState::Merged, ListState::Merged, true));
    }
}
