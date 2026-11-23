//! Issues: the Issues view's inbox (assigned to me, created by me,
//! mentioning me where the forge has it, and one section per repository),
//! the issues open in tabs with their conversation and links, the issues a
//! pull request is linked to, and the writes on them: comments, replies,
//! close and reopen, assignees and labels.
//!
//! On fixtures every answer comes from [`FixtureIssues`] and a write
//! changes it as a forge would; live, they go through the forge hub.
//!
//! References elsewhere (a `#12` in a pull request's text or a commit
//! message) open here through [`open_reference`]: a number that may be
//! either an issue or a pull request is asked of the forge once and kept.

pub mod inbox;
pub mod panel;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use forge::Capabilities;
use forge::model::{
    CloseReason, Comment, ForgeKind, Issue, IssueLink, IssueNumber, IssueSection, IssueState,
    ItemKind, RepoRef, Resolution, Thread, ThreadId,
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, SharedString, Task,
};
use serde::{Deserialize, Serialize};

use crate::fixtures::issues::{FixtureIssues, VIEWER, forge_of};
use crate::lifecycle::Load;
use crate::model::{PrKey, PrNumber, SectionState};
use crate::panels::PanelKind;
use crate::people::{Field, PeopleState, PeopleWrite};
use crate::services::Services;
use crate::session::{OpenMode, Session};

/// An issue, by repository and number.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct IssueKey {
    pub repo: RepoRef,
    pub number: IssueNumber,
}

impl IssueKey {
    #[must_use]
    pub fn new(repo: RepoRef, number: IssueNumber) -> Self {
        Self { repo, number }
    }

    #[must_use]
    pub fn of(issue: &Issue) -> Self {
        Self::new(issue.repo.clone(), issue.number)
    }

    /// `name#12`, as a tab names it.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}#{}", self.repo.name, self.number)
    }

    fn same(&self, other: &Self) -> bool {
        self.number == other.number && self.repo.same_as(&other.repo)
    }
}

/// Which issues a section of the inbox lists.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SectionKind {
    AssignedToMe,
    CreatedByMe,
    /// Where the forge has the filter ([`Capabilities::issue_mentions`]).
    Mentioned,
    Repo(RepoRef),
}

impl SectionKind {
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::AssignedToMe => "Assigned to me".to_owned(),
            Self::CreatedByMe => "Created by me".to_owned(),
            Self::Mentioned => "Mentioning me".to_owned(),
            Self::Repo(repo) => format!("{}: open", repo.path()),
        }
    }

    fn query(&self) -> IssueSection {
        match self {
            Self::AssignedToMe => IssueSection::AssignedToMe,
            Self::CreatedByMe => IssueSection::CreatedByMe,
            Self::Mentioned => IssueSection::Mentioned,
            Self::Repo(repo) => IssueSection::OpenInRepo(repo.clone()),
        }
    }
}

/// One section of the issue inbox.
#[derive(Clone, Debug)]
pub struct IssueList {
    pub kind: SectionKind,
    pub title: SharedString,
    /// Indices into [`IssueInbox::issues`], most recently updated first.
    pub items: Vec<usize>,
    pub state: SectionState,
}

/// The issues the Issues view lists, each once, and its sections.
#[derive(Clone, Debug, Default)]
pub struct IssueInbox {
    pub issues: Vec<Issue>,
    pub sections: Vec<IssueList>,
}

impl IssueInbox {
    /// The open issues of `issues` that each section lists, the viewer
    /// being `me` (fixtures answer from the list itself).
    fn of_fixtures(all: &[Issue], repos: &[RepoRef], me: &str) -> Self {
        let mut issues: Vec<Issue> = all
            .iter()
            .filter(|issue| issue.state == IssueState::Open)
            .cloned()
            .collect();
        issues.sort_by_key(|issue| std::cmp::Reverse(issue.updated_at));
        let pick = |test: &dyn Fn(&Issue) -> bool| -> Vec<usize> {
            issues
                .iter()
                .enumerate()
                .filter(|(_, issue)| test(issue))
                .map(|(ix, _)| ix)
                .collect()
        };
        let mine = |login: &str| login.eq_ignore_ascii_case(me);
        let mentioned = |issue: &Issue| issue.body.contains(&format!("@{me}"));
        let mut kinds = vec![
            SectionKind::AssignedToMe,
            SectionKind::CreatedByMe,
            SectionKind::Mentioned,
        ];
        kinds.extend(repos.iter().cloned().map(SectionKind::Repo));
        let sections = kinds
            .into_iter()
            .map(|kind| {
                let items = match &kind {
                    SectionKind::AssignedToMe => {
                        pick(&|issue| issue.assignees.iter().any(|a| mine(&a.login)))
                    }
                    SectionKind::CreatedByMe => pick(&|issue| mine(&issue.author.login)),
                    SectionKind::Mentioned => pick(&mentioned),
                    SectionKind::Repo(repo) => pick(&|issue| issue.repo.same_as(repo)),
                };
                IssueList {
                    title: kind.title().into(),
                    kind,
                    items,
                    state: SectionState::Fresh,
                }
            })
            .collect();
        Self { issues, sections }
    }

    /// How many open issues in repositories `shows` lets in are assigned
    /// to the viewer: the Issues button's badge.
    #[must_use]
    pub fn assigned(&self, shows: impl Fn(&RepoRef) -> bool) -> usize {
        self.sections
            .iter()
            .filter(|section| section.kind == SectionKind::AssignedToMe)
            .flat_map(|section| &section.items)
            .filter_map(|&item| self.issues.get(item))
            .filter(|issue| shows(&issue.repo))
            .count()
    }

    fn get_mut(&mut self, key: &IssueKey) -> Option<&mut Issue> {
        self.issues
            .iter_mut()
            .find(|issue| IssueKey::of(issue).same(key))
    }
}

/// Everything loaded for one issue open in a tab.
pub struct OpenIssue {
    pub key: IssueKey,
    pub forge: ForgeKind,
    pub issue: Load<Issue>,
    /// Oldest first; every thread has no anchor.
    pub threads: Load<Arc<[Thread]>>,
    pub links: Load<Vec<IssueLink>>,
    /// The assignee or label write in flight, and the last failure.
    pub people: PeopleState,
    /// A comment or reply being sent, by thread (`None` for a new one).
    pub posting: Option<Option<ThreadId>>,
    /// Why the last comment failed, by thread.
    pub post_error: Option<(Option<ThreadId>, SharedString)>,
    /// Closing or reopening is in flight.
    pub changing_state: bool,
    pub state_error: Option<SharedString>,
}

impl OpenIssue {
    fn new(key: IssueKey, forge: ForgeKind) -> Self {
        Self {
            key,
            forge,
            issue: Load::Loading,
            threads: Load::Loading,
            links: Load::Loading,
            people: PeopleState::default(),
            posting: None,
            post_error: None,
            changing_state: false,
            state_error: None,
        }
    }
}

/// Requests to the shell.
#[derive(Clone, Debug)]
pub enum IssuesEvent {
    /// Bring the issue's tab forward, building it when it has none.
    Show {
        key: IssueKey,
        /// The preview this open replaces: its tab closes and the new one
        /// takes its place.
        replace: Option<IssueKey>,
        beside: bool,
    },
    /// Close this dock panel: its tab's close button was clicked.
    ClosePanel(EntityId),
}

enum Source {
    Fixtures(FixtureIssues),
    Live,
}

pub struct Issues {
    source: Source,
    inbox: Arc<IssueInbox>,
    /// The live inbox was asked for once the services were up.
    started: bool,
    refreshing: bool,
    open: Vec<OpenIssue>,
    /// The one the keyboard acts on: the last tab brought forward.
    focused: Option<IssueKey>,
    /// The issue in the preview tab, which the next preview open replaces.
    preview: Option<IssueKey>,
    /// The dock panels showing issues.
    panels: Vec<(EntityId, IssueKey)>,
    /// The ones shown in their tab group.
    active: HashSet<EntityId>,
    /// What the user started writing, per issue and thread (`None` for a
    /// new comment), kept while the app runs.
    drafts: HashMap<(IssueKey, Option<ThreadId>), String>,
    /// The issues each pull request is linked to.
    pr_links: HashMap<PrKey, Load<Vec<IssueLink>>>,
    /// Whether a number is an issue or a pull request, per repository,
    /// lowercase.
    kinds: HashMap<(String, String, u64), ItemKind>,
    /// The Issues section's filter, folds and spinner.
    ui: inbox::InboxUi,
}

struct IssuesHandle(Entity<Issues>);

impl Global for IssuesHandle {}

impl EventEmitter<IssuesEvent> for Issues {}

fn kind_key(repo: &RepoRef, number: u64) -> (String, String, u64) {
    (
        repo.host.to_ascii_lowercase(),
        repo.path().to_ascii_lowercase(),
        number,
    )
}

fn loaded<T>(result: forge::Result<T>) -> Load<T> {
    match result {
        Ok(value) => Load::Ready(value),
        Err(forge::Error::Unsupported { .. }) => Load::Unsupported,
        Err(error) => Load::Failed(error.to_string().into()),
    }
}

fn services(cx: &App) -> Option<Services> {
    Session::try_global(cx).and_then(|session| session.read(cx).services().cloned())
}

impl Issues {
    /// Installs the issues of `--fixtures`, or an empty inbox the forges
    /// fill once the services are up.
    pub fn install(fixtures: bool, cx: &mut App) -> Entity<Self> {
        let source = if fixtures {
            Source::Fixtures(FixtureIssues::load())
        } else {
            Source::Live
        };
        let issues = cx.new(|cx| {
            let mut issues = Self {
                source,
                inbox: Arc::default(),
                started: false,
                refreshing: false,
                open: Vec::new(),
                focused: None,
                preview: None,
                panels: Vec::new(),
                active: HashSet::new(),
                drafts: HashMap::new(),
                pr_links: HashMap::new(),
                kinds: HashMap::new(),
                ui: inbox::InboxUi::default(),
            };
            if let Some(session) = Session::try_global(cx) {
                cx.observe(&session, |this: &mut Self, _, cx| this.start_live(cx))
                    .detach();
            }
            issues.fixture_inbox();
            issues
        });
        cx.set_global(IssuesHandle(issues.clone()));
        issues
    }

    #[must_use]
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<IssuesHandle>()
            .map(|handle| handle.0.clone())
    }

    #[must_use]
    pub fn inbox(&self) -> &Arc<IssueInbox> {
        &self.inbox
    }

    /// Every fixture issue as the writes left it, open and closed; `None`
    /// live.
    #[must_use]
    pub fn fixture_issues(&self) -> Option<&[Issue]> {
        match &self.source {
            Source::Fixtures(fixtures) => Some(&fixtures.issues),
            Source::Live => None,
        }
    }

    /// Whether the inbox is being read again.
    #[must_use]
    pub fn is_refreshing(&self) -> bool {
        self.refreshing
    }

    /// The fixture inbox, again from the fixture issues as they are now.
    fn fixture_inbox(&mut self) {
        if let Source::Fixtures(fixtures) = &self.source {
            let repos = crate::fixtures::repos();
            self.inbox = Arc::new(IssueInbox::of_fixtures(&fixtures.issues, &repos, VIEWER));
        }
    }

    /// Reads the live inbox the first time the services are up.
    fn start_live(&mut self, cx: &mut Context<Self>) {
        if self.started || !matches!(self.source, Source::Live) || services(cx).is_none() {
            return;
        }
        self.started = true;
        self.refresh(cx);
    }

    /// Reads every section again: fixtures set the same rows again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(self.source, Source::Fixtures(_)) {
            self.fixture_inbox();
            cx.notify();
            return;
        }
        let Some(services) = services(cx) else {
            return;
        };
        if self.refreshing {
            return;
        }
        // Per section, each forge's part of it.
        let mut wanted: Vec<(SectionKind, Vec<String>)> = Vec::new();
        for kind in [
            SectionKind::AssignedToMe,
            SectionKind::CreatedByMe,
            SectionKind::Mentioned,
        ] {
            let hosts: Vec<String> = services
                .config
                .forges
                .iter()
                .filter(|forge| {
                    kind != SectionKind::Mentioned
                        || capabilities(&services, &forge.host, forge.kind).issue_mentions
                })
                .map(|forge| forge.host.clone())
                .collect();
            if !hosts.is_empty() {
                wanted.push((kind, hosts));
            }
        }
        for repo in services
            .config
            .repos
            .iter()
            .filter_map(crate::config::RepoEntry::repo_ref)
        {
            let host = repo.host.clone();
            wanted.push((SectionKind::Repo(repo), vec![host]));
        }
        // The rows read before stay listed until the answers come.
        let mut inbox = IssueInbox::clone(&self.inbox);
        inbox.sections = wanted
            .iter()
            .map(|(kind, _)| {
                let old = self.inbox.sections.iter().find(|s| &s.kind == kind);
                IssueList {
                    kind: kind.clone(),
                    title: kind.title().into(),
                    items: old.map(|s| s.items.clone()).unwrap_or_default(),
                    state: if old.is_some() {
                        SectionState::Cached
                    } else {
                        SectionState::Loading
                    },
                }
            })
            .collect();
        self.inbox = Arc::new(inbox);
        self.refreshing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut answers: Vec<(SectionKind, forge::Result<Vec<Issue>>)> = Vec::new();
            for (kind, hosts) in wanted {
                let mut all = Vec::new();
                let mut failed = None;
                for host in hosts {
                    let section = kind.query();
                    let part = services.forge(&host, move |forge| async move {
                        forge.issue_inbox(&section).await
                    });
                    match part.await {
                        Ok(issues) => all.extend(issues),
                        Err(error) => failed = Some(error),
                    }
                }
                answers.push((kind, failed.map_or(Ok(all), Err)));
            }
            this.update(cx, |this, cx| this.inbox_read(answers, cx))
                .ok();
        })
        .detach();
    }

    fn inbox_read(
        &mut self,
        answers: Vec<(SectionKind, forge::Result<Vec<Issue>>)>,
        cx: &mut Context<Self>,
    ) {
        self.refreshing = false;
        let mut issues: Vec<Issue> = Vec::new();
        let mut sections = Vec::new();
        for (kind, answer) in answers {
            let old = self.inbox.sections.iter().find(|s| s.kind == kind);
            let (listed, state): (Vec<Issue>, SectionState) = match answer {
                Ok(listed) => (listed, SectionState::Fresh),
                Err(error) => {
                    let kept = old
                        .map(|s| {
                            s.items
                                .iter()
                                .filter_map(|&ix| self.inbox.issues.get(ix).cloned())
                                .collect()
                        })
                        .unwrap_or_default();
                    (kept, SectionState::Failed(error.to_string().into()))
                }
            };
            let mut items = Vec::new();
            for issue in listed {
                let key = IssueKey::of(&issue);
                let ix = issues
                    .iter()
                    .position(|known| IssueKey::of(known).same(&key))
                    .unwrap_or_else(|| {
                        issues.push(issue);
                        issues.len() - 1
                    });
                items.push(ix);
            }
            items.sort_by_key(|&ix| std::cmp::Reverse(issues[ix].updated_at));
            sections.push(IssueList {
                title: kind.title().into(),
                kind,
                items,
                state,
            });
        }
        self.inbox = Arc::new(IssueInbox { issues, sections });
        cx.notify();
    }

    // ---- open issues

    #[must_use]
    pub fn get(&self, key: &IssueKey) -> Option<&OpenIssue> {
        self.open.iter().find(|open| open.key.same(key))
    }

    fn get_mut(&mut self, key: &IssueKey) -> Option<&mut OpenIssue> {
        self.open.iter_mut().find(|open| open.key.same(key))
    }

    #[must_use]
    pub fn is_open(&self, key: &IssueKey) -> bool {
        self.get(key).is_some()
    }

    /// The issues open, in the order they were opened.
    pub fn open_issues(&self) -> impl Iterator<Item = &OpenIssue> {
        self.open.iter()
    }

    /// The issue the keyboard acts on.
    #[must_use]
    pub fn focused(&self) -> Option<&IssueKey> {
        self.focused.as_ref()
    }

    #[must_use]
    pub fn is_preview(&self, key: &IssueKey) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.same(key))
    }

    /// The forge `repo` is on.
    #[must_use]
    pub fn forge_of(&self, repo: &RepoRef, cx: &App) -> ForgeKind {
        match &self.source {
            Source::Fixtures(_) => forge_of(repo),
            Source::Live => services(cx)
                .and_then(|services| services.config.forge(&repo.host).map(|forge| forge.kind))
                .unwrap_or(ForgeKind::GitHub),
        }
    }

    /// What `key`'s forge can do.
    #[must_use]
    pub fn capabilities(&self, key: &IssueKey, cx: &App) -> Capabilities {
        let forge = self.forge_of(&key.repo, cx);
        match services(cx) {
            Some(services) => capabilities(&services, &key.repo.host, forge),
            None => Capabilities::baseline(forge),
        }
    }

    /// Opens `key` if needed and focuses it, without a tab: [`Self::show`]
    /// asks for one.
    pub fn open(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        if !self.is_open(key) {
            let forge = self.forge_of(&key.repo, cx);
            let mut open = OpenIssue::new(key.clone(), forge);
            // The inbox row draws the header until the forge answers.
            if let Some(row) = self.inbox.issues.iter().find(|i| IssueKey::of(i).same(key)) {
                open.issue = Load::Ready(row.clone());
            }
            self.open.push(open);
            self.load(key, cx);
        }
        self.focused = Some(key.clone());
        cx.notify();
    }

    /// Reads the issue, its threads and its links again.
    pub fn reload(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        if self.is_open(key) {
            self.load(key, cx);
        }
    }

    fn load(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        if let Source::Fixtures(fixtures) = &self.source {
            let issue = fixtures.issue(key).cloned();
            let threads: Arc<[Thread]> = fixtures
                .threads
                .get(key)
                .cloned()
                .unwrap_or_default()
                .into();
            let links = fixtures.links.get(key).cloned().unwrap_or_default();
            if let Some(open) = self.get_mut(key) {
                open.issue =
                    issue.map_or_else(|| Load::Failed("No such issue".into()), Load::Ready);
                open.threads = Load::Ready(threads);
                open.links = Load::Ready(links);
            }
            cx.notify();
            return;
        }
        let Some(services) = services(cx) else {
            return;
        };
        let (repo, number) = (key.repo.clone(), key.number);
        let host = repo.host.clone();
        let asked = repo.clone();
        let issue = services.forge(&host, move |forge| async move {
            forge.issue(&asked, number).await
        });
        let asked = repo.clone();
        let threads = services.forge(&host, move |forge| async move {
            forge.issue_threads(&asked, number).await
        });
        let links = services.forge(&host, move |forge| async move {
            forge.issue_links(&repo, number).await
        });
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let issue = issue.await;
            this.update(cx, |this, cx| {
                if let Some(open) = this.get_mut(&key) {
                    // A row already drawn stays while a reread fails.
                    match (loaded(issue), &open.issue) {
                        (Load::Ready(issue), _) => open.issue = Load::Ready(issue),
                        (_, Load::Ready(_)) => {}
                        (failed, _) => open.issue = failed,
                    }
                    cx.notify();
                }
            })
            .ok();
            let threads = threads.await;
            this.update(cx, |this, cx| {
                if let Some(open) = this.get_mut(&key) {
                    open.threads = loaded(threads.map(Arc::from));
                    cx.notify();
                }
            })
            .ok();
            let links = links.await;
            this.update(cx, |this, cx| {
                if let Some(open) = this.get_mut(&key) {
                    open.links = loaded(links);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens `key` if needed and brings its tab forward. A preview open of
    /// an issue that is not open replaces the current preview.
    pub fn show(&mut self, key: &IssueKey, mode: OpenMode, cx: &mut Context<Self>) {
        let was_open = self.is_open(key);
        let replace = match mode {
            OpenMode::Preview if !was_open => self.preview.take().filter(|old| !old.same(key)),
            _ => None,
        };
        self.open(key, cx);
        match mode {
            OpenMode::Preview if !was_open => self.preview = Some(key.clone()),
            OpenMode::Preview => {}
            OpenMode::Permanent | OpenMode::Beside => self.keep(key, cx),
        }
        cx.emit(IssuesEvent::Show {
            key: key.clone(),
            replace,
            beside: mode == OpenMode::Beside,
        });
        cx.notify();
    }

    /// The preview tab of `key` becomes a permanent one.
    pub fn keep(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        if self.is_preview(key) {
            self.preview = None;
            cx.notify();
        }
    }

    /// Its tab came forward: it takes the focus.
    pub fn focus(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        if self.is_open(key) && self.focused.as_ref() != Some(key) {
            self.focused = Some(key.clone());
            cx.notify();
        }
    }

    /// Drops everything loaded for `key`: its last tab closed.
    pub fn release(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        self.open.retain(|open| !open.key.same(key));
        if self.is_preview(key) {
            self.preview = None;
        }
        if self
            .focused
            .as_ref()
            .is_some_and(|focused| focused.same(key))
        {
            self.focused = self.open.last().map(|open| open.key.clone());
        }
        cx.notify();
    }

    pub fn register_panel(&mut self, id: EntityId, key: IssueKey) {
        self.panels.retain(|(known, _)| *known != id);
        self.panels.push((id, key));
    }

    /// A panel left the dock; an issue whose last panel it was is released.
    pub fn panel_removed(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some(ix) = self.panels.iter().position(|(known, _)| *known == id) else {
            return;
        };
        let (_, key) = self.panels.remove(ix);
        self.active.remove(&id);
        if !self.panels.iter().any(|(_, other)| other.same(&key)) {
            self.release(&key, cx);
        }
    }

    /// An issue's tab came forward in its group, or left it.
    pub fn set_panel_active(&mut self, id: EntityId, active: bool) {
        if active {
            self.active.insert(id);
        } else {
            self.active.remove(&id);
        }
    }

    /// Whether an issue's tab is shown in its group.
    #[must_use]
    pub fn is_tab_shown(&self) -> bool {
        !self.active.is_empty()
    }

    /// The dock panels showing issues, with their issues.
    #[must_use]
    pub fn panels(&self) -> &[(EntityId, IssueKey)] {
        &self.panels
    }

    /// The panel showing `key`.
    #[must_use]
    pub fn panel_of(&self, key: &IssueKey) -> Option<EntityId> {
        self.panels
            .iter()
            .find(|(_, shown)| shown.same(key))
            .map(|(id, _)| *id)
    }

    /// Asks the shell to close a dock panel.
    pub fn close_panel(&mut self, id: EntityId, cx: &mut Context<Self>) {
        cx.emit(IssuesEvent::ClosePanel(id));
    }

    // ---- drafts

    #[must_use]
    pub fn draft(&self, key: &IssueKey, thread: Option<&ThreadId>) -> String {
        self.drafts
            .get(&(key.clone(), thread.cloned()))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_draft(&mut self, key: &IssueKey, thread: Option<ThreadId>, text: String) {
        let slot = (key.clone(), thread);
        if text.is_empty() {
            self.drafts.remove(&slot);
        } else {
            self.drafts.insert(slot, text);
        }
    }

    // ---- writes

    /// Sends a comment on `key`, or a reply in `thread`. Resolves to
    /// whether it was posted; a failure is kept for the composer.
    pub fn comment(
        &mut self,
        key: &IssueKey,
        thread: Option<ThreadId>,
        body: String,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let Some(open) = self.open.iter_mut().find(|open| open.key.same(key)) else {
            return Task::ready(false);
        };
        if open.posting.is_some() {
            return Task::ready(false);
        }
        open.post_error = None;
        if let Source::Fixtures(fixtures) = &mut self.source {
            let comment = fixture_comment(&body);
            let list = fixtures.threads.entry(key.clone()).or_default();
            append(list, thread.as_ref(), comment);
            let threads: Arc<[Thread]> = list.clone().into();
            if let Some(issue) = fixtures.issue_mut(key) {
                issue.comment_count = Some(issue.comment_count.unwrap_or(0) + 1);
            }
            if let Some(open) = self.get_mut(key) {
                open.threads = Load::Ready(threads);
            }
            self.drafts.remove(&(key.clone(), thread));
            cx.notify();
            return Task::ready(true);
        }
        let Some(services) = services(cx) else {
            return Task::ready(false);
        };
        open.posting = Some(thread.clone());
        cx.notify();
        let (repo, number, to) = (key.repo.clone(), key.number, thread.clone());
        let call = services.forge(&key.repo.host, move |forge| async move {
            match to {
                Some(id) => forge.reply_issue_thread(&repo, number, &id, &body).await,
                None => forge.add_issue_comment(&repo, number, &body).await,
            }
        });
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let comment = call.await;
            this.update(cx, |this, cx| {
                let Some(open) = this.get_mut(&key) else {
                    return false;
                };
                open.posting = None;
                let posted = match comment {
                    Ok(comment) => {
                        let mut list = open.threads.ready().map(|t| t.to_vec()).unwrap_or_default();
                        append(&mut list, thread.as_ref(), comment);
                        open.threads = Load::Ready(list.into());
                        this.drafts.remove(&(key.clone(), thread));
                        true
                    }
                    Err(error) => {
                        open.post_error = Some((thread, format!("Not sent: {error}").into()));
                        false
                    }
                };
                cx.notify();
                posted
            })
            .unwrap_or(false)
        })
    }

    /// Closes `key`, with `reason` where the forge takes one.
    pub fn close(&mut self, key: &IssueKey, reason: Option<CloseReason>, cx: &mut Context<Self>) {
        let reason = reason.filter(|_| self.capabilities(key, cx).issue_close_reasons);
        self.set_state(key, Some(reason), cx);
    }

    pub fn reopen(&mut self, key: &IssueKey, cx: &mut Context<Self>) {
        self.set_state(key, None, cx);
    }

    /// `Some(reason)` closes, `None` reopens.
    fn set_state(
        &mut self,
        key: &IssueKey,
        close: Option<Option<CloseReason>>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.iter_mut().find(|open| open.key.same(key)) else {
            return;
        };
        if open.changing_state {
            return;
        }
        open.state_error = None;
        if let Source::Fixtures(fixtures) = &mut self.source {
            let Some(issue) = fixtures.issue_mut(key) else {
                return;
            };
            match close {
                Some(reason) => {
                    issue.state = IssueState::Closed;
                    issue.close_reason = Some(reason.unwrap_or(CloseReason::Completed));
                    issue.closed_at = Some(chrono::Utc::now());
                }
                None => {
                    issue.state = IssueState::Open;
                    issue.close_reason = None;
                    issue.closed_at = None;
                }
            }
            let issue = issue.clone();
            self.patched(issue, cx);
            self.fixture_inbox();
            cx.notify();
            return;
        }
        let Some(services) = services(cx) else {
            return;
        };
        open.changing_state = true;
        cx.notify();
        let (repo, number) = (key.repo.clone(), key.number);
        let call = services.forge(&key.repo.host, move |forge| async move {
            match close {
                Some(reason) => forge.close_issue(&repo, number, reason).await,
                None => forge.reopen_issue(&repo, number).await,
            }
        });
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let answer = call.await;
            this.update(cx, |this, cx| {
                if let Some(open) = this.get_mut(&key) {
                    open.changing_state = false;
                }
                match answer {
                    Ok(issue) => this.patched(issue, cx),
                    Err(error) => this.state_failed(&key, &error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn state_failed(&mut self, key: &IssueKey, error: &forge::Error) {
        if let Some(open) = self.get_mut(key) {
            open.state_error = Some(format!("Not changed: {error}").into());
        }
    }

    /// Takes the forge's answer to a write: the open issue's and the
    /// inbox row's record.
    fn patched(&mut self, issue: Issue, cx: &mut Context<Self>) {
        let key = IssueKey::of(&issue);
        if let Some(open) = self.get_mut(&key) {
            open.issue = Load::Ready(issue.clone());
        }
        let mut inbox = IssueInbox::clone(&self.inbox);
        if let Some(row) = inbox.get_mut(&key) {
            *row = issue;
            self.inbox = Arc::new(inbox);
        }
        cx.notify();
    }

    /// Changes `key`'s assignees or labels, as the side column asks.
    pub fn people_write(&mut self, key: &IssueKey, write: PeopleWrite, cx: &mut Context<Self>) {
        let field = write.field();
        let Some(open) = self.open.iter_mut().find(|open| open.key.same(key)) else {
            return;
        };
        if open.people.busy.is_some() || field == Field::Reviewers {
            return;
        }
        open.people.error = None;
        if let Source::Fixtures(fixtures) = &mut self.source {
            let Some(issue) = fixtures.issue_mut(key) else {
                return;
            };
            apply_locally(issue, &write, &crate::fixtures::labels());
            let issue = issue.clone();
            self.patched(issue, cx);
            self.fixture_inbox();
            return;
        }
        let Some(services) = services(cx) else {
            return;
        };
        open.people.busy = Some(field);
        cx.notify();
        let (repo, number, sent) = (key.repo.clone(), key.number, write.clone());
        let call = services.forge(&key.repo.host, move |forge| async move {
            match &sent {
                PeopleWrite::SetLabels(names) => forge.set_issue_labels(&repo, number, names).await,
                PeopleWrite::SetAssignees(users) => {
                    forge.set_issue_assignees(&repo, number, users).await
                }
                PeopleWrite::RequestReviewer(_)
                | PeopleWrite::RequestAgain(_)
                | PeopleWrite::RemoveReviewer(_) => Err(forge::Error::Unsupported {
                    kind: forge.kind(),
                    feature: "reviewers on issues",
                }),
            }
        });
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let answer = call.await;
            this.update(cx, |this, cx| {
                if let Some(open) = this.get_mut(&key) {
                    open.people.busy = None;
                }
                let failed = match answer {
                    Ok(issue) => {
                        this.patched(issue, cx);
                        None
                    }
                    Err(error) => Some(error),
                };
                if let (Some(error), Some(open)) = (failed, this.get_mut(&key)) {
                    let what = match field {
                        Field::Labels => "Changing labels",
                        _ => "Changing assignees",
                    };
                    open.people.error = Some((field, format!("{what} failed: {error}").into()));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- pull requests' links

    /// The issues `pr` is linked to, once read.
    #[must_use]
    pub fn pr_links(&self, pr: &PrKey) -> Option<&Load<Vec<IssueLink>>> {
        self.pr_links.get(pr)
    }

    /// Reads the issues `pr` is linked to, once.
    pub fn ensure_pr_links(&mut self, pr: &PrKey, cx: &mut Context<Self>) {
        if self.pr_links.contains_key(pr) {
            return;
        }
        if let Source::Fixtures(fixtures) = &self.source {
            self.pr_links
                .insert(pr.clone(), Load::Ready(fixtures.pr_links(pr)));
            cx.notify();
            return;
        }
        let Some(services) = services(cx) else {
            return;
        };
        self.pr_links.insert(pr.clone(), Load::Loading);
        let (repo, number) = (pr.repo.clone(), pr.number);
        let call = services.forge(&pr.repo.host, move |forge| async move {
            forge.pull_request_links(&repo, number).await
        });
        let pr = pr.clone();
        cx.spawn(async move |this, cx| {
            let links = call.await;
            this.update(cx, |this, cx| {
                this.pr_links.insert(pr, loaded(links));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- references

    /// What `number` in `repo` is, when known without asking the forge.
    #[must_use]
    pub fn known_kind(&self, repo: &RepoRef, number: u64) -> Option<ItemKind> {
        if let Source::Fixtures(fixtures) = &self.source {
            return fixtures.kind(repo, number);
        }
        self.kinds.get(&kind_key(repo, number)).copied()
    }

    /// Whether the forge of `repo` can be asked about its numbers.
    fn can_ask(&self, repo: &RepoRef, cx: &App) -> bool {
        match &self.source {
            Source::Fixtures(_) => true,
            Source::Live => {
                services(cx).is_some_and(|services| services.config.forge(&repo.host).is_some())
            }
        }
    }
}

fn capabilities(services: &Services, host: &str, forge: ForgeKind) -> Capabilities {
    services
        .capabilities(host)
        .unwrap_or_else(|| Capabilities::baseline(forge))
}

/// A comment the fixture user just wrote.
fn fixture_comment(body: &str) -> Comment {
    let now = chrono::Utc::now();
    Comment {
        id: forge::model::CommentId::new(format!(
            "fixture-new-{}",
            now.timestamp_nanos_opt().unwrap_or_default()
        )),
        author: crate::fixtures::fixture_user(VIEWER),
        body: body.to_owned(),
        created_at: now,
        edited_at: None,
        web_url: None,
        review: None,
        verdict: None,
        suggestions: Vec::new(),
    }
}

/// Adds `comment` to `thread`'s comments, or as a thread of its own.
fn append(threads: &mut Vec<Thread>, thread: Option<&ThreadId>, comment: Comment) {
    if let Some(id) = thread
        && let Some(found) = threads.iter_mut().find(|t| &t.id == id)
    {
        found.comments.push(comment);
        return;
    }
    threads.push(Thread {
        id: ThreadId::new(format!("thread-{}", comment.id)),
        anchor: None,
        resolution: Resolution::NotResolvable,
        outdated: false,
        comments: vec![comment],
    });
}

/// `write` applied to `issue` as a forge would answer it, for fixtures.
fn apply_locally(issue: &mut Issue, write: &PeopleWrite, catalog: &[forge::model::Label]) {
    match write {
        PeopleWrite::SetAssignees(users) => issue.assignees.clone_from(users),
        PeopleWrite::SetLabels(names) => {
            issue.labels = names
                .iter()
                .map(|name| {
                    catalog
                        .iter()
                        .find(|label| label.name.eq_ignore_ascii_case(name))
                        .cloned()
                        .unwrap_or_else(|| forge::model::Label {
                            name: name.clone(),
                            color: None,
                            description: None,
                        })
                })
                .collect();
        }
        PeopleWrite::RequestReviewer(_)
        | PeopleWrite::RequestAgain(_)
        | PeopleWrite::RemoveReviewer(_) => {}
    }
}

/// Opens an issue or a pull request a reference names, in the preview tab:
/// an issue in its tab, a pull request in its Conversation. `kind` is what
/// the text says (GitLab `#` and `!`, a URL's path); a bare `#12` is looked
/// up, once per number. A number the forge does not know, one on a host no
/// forge is set up for, and the pull request already on screen open `web`
/// in the browser.
pub fn open_reference(
    repo: RepoRef,
    number: u64,
    kind: Option<ItemKind>,
    web: Option<String>,
    cx: &mut App,
) {
    let Some(issues) = Issues::try_global(cx).filter(|issues| issues.read(cx).can_ask(&repo, cx))
    else {
        browse(web.as_deref(), cx);
        return;
    };
    let pr = PrKey::new(repo.clone(), PrNumber(number));
    let known = kind
        .or_else(|| issues.read(cx).known_kind(&repo, number))
        .or_else(|| {
            let session = Session::try_global(cx)?;
            session
                .read(cx)
                .known_key(&pr)
                .map(|_| ItemKind::PullRequest)
        });
    if let Some(kind) = known {
        open_kind(&issues, repo, number, kind, web, cx);
        return;
    }
    let Some(services) = services(cx) else {
        browse(web.as_deref(), cx);
        return;
    };
    let asked = (repo.clone(), number);
    let call = services.forge(&repo.host.clone(), move |forge| async move {
        let (repo, number) = asked;
        match forge.item_kind(&repo, number).await {
            // A forge that cannot tell is asked for a pull request.
            Err(forge::Error::Unsupported { .. }) => forge
                .pull_request(&repo, PrNumber(number))
                .await
                .map(|_| ItemKind::PullRequest),
            answer => answer,
        }
    });
    cx.spawn(async move |cx| {
        let answer = call.await;
        cx.update(|cx| match answer {
            Ok(kind) => {
                issues.update(cx, |issues, _| {
                    issues.kinds.insert(kind_key(&repo, number), kind);
                });
                open_kind(&issues, repo, number, kind, web, cx);
            }
            Err(_) => browse(web.as_deref(), cx),
        })
    })
    .detach();
}

/// Whether [`open_reference`] can open what `repo`'s numbers name here:
/// its forge is set up (fixtures always are).
#[must_use]
pub fn can_open(repo: &RepoRef, cx: &App) -> bool {
    Issues::try_global(cx).is_some_and(|issues| issues.read(cx).can_ask(repo, cx))
}

fn browse(web: Option<&str>, cx: &mut App) {
    if let Some(url) = web.filter(|url| crate::untrusted::is_web_url(url)) {
        cx.open_url(url);
    }
}

fn open_kind(
    issues: &Entity<Issues>,
    repo: RepoRef,
    number: u64,
    kind: ItemKind,
    web: Option<String>,
    cx: &mut App,
) {
    match kind {
        ItemKind::Issue => {
            let key = IssueKey::new(repo, IssueNumber(number));
            issues.update(cx, |issues, cx| issues.show(&key, OpenMode::Preview, cx));
        }
        ItemKind::PullRequest => {
            let key = PrKey::new(repo, PrNumber(number));
            let session = Session::global(cx);
            let known = session.read(cx).known_key(&key).unwrap_or(key);
            // The pull request on screen is already shown: its link goes
            // to the web. From an issue's tab it opens here.
            if session
                .read(cx)
                .open_pr()
                .is_some_and(|open| open.key == known)
                && web.is_some()
                && !issues.read(cx).is_tab_shown()
            {
                browse(web.as_deref(), cx);
                return;
            }
            session.update(cx, |session, cx| {
                session.show(&known, PanelKind::Conversation, OpenMode::Preview, cx);
            });
        }
    }
}

/// An issue a web URL names, by the URL shapes of the three forges:
/// `/o/r/issues/12` (which may also be a pull request's on GitHub and
/// Forgejo, so its kind is unknown) and GitLab's `/group/r/-/issues/12`.
#[must_use]
pub fn issue_target(url: &str) -> Option<(RepoRef, u64, Option<ItemKind>)> {
    if !crate::untrusted::is_web_url(url) {
        return None;
    }
    let rest = url.split_once("://")?.1;
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/')?;
    if host.is_empty() || host.contains(['@', ':']) {
        return None;
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let at = segments.iter().position(|s| *s == "issues")?;
    let number: u64 = segments.get(at + 1)?.parse().ok()?;
    let (owner_end, kind) = if at >= 1 && segments[at - 1] == "-" {
        (at - 1, Some(ItemKind::Issue))
    } else {
        (at, None)
    };
    if owner_end < 2 {
        return None;
    }
    let name = segments[owner_end - 1];
    let owner = &segments[..owner_end - 1];
    if !valid(name) || !owner.iter().all(|s| valid(s)) {
        return None;
    }
    // Only GitLab nests groups; elsewhere the path is owner/name.
    if kind.is_none() && owner.len() != 1 {
        return None;
    }
    Some((
        RepoRef::new(host.to_lowercase(), owner.join("/"), name),
        number,
        kind,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_urls_of_the_three_forges() {
        assert_eq!(
            issue_target("https://github.com/acme/api/issues/12"),
            Some((RepoRef::new("github.com", "acme", "api"), 12, None))
        );
        assert_eq!(
            issue_target("https://gitlab.com/group/sub/web/-/issues/7#note_1"),
            Some((
                RepoRef::new("gitlab.com", "group/sub", "web"),
                7,
                Some(ItemKind::Issue)
            ))
        );
        assert_eq!(issue_target("https://github.com/acme/api/pull/12"), None);
        assert_eq!(issue_target("https://github.com/acme/api/issues/x"), None);
        assert_eq!(issue_target("file:///acme/api/issues/1"), None);
    }

    #[test]
    fn fixture_sections_list_open_issues_by_viewer() {
        let fixtures = FixtureIssues::load();
        let repos = [RepoRef::new("forgejo.example.com", "cora", "review")];
        let inbox = IssueInbox::of_fixtures(&fixtures.issues, &repos, VIEWER);
        let numbers = |kind: &SectionKind| -> Vec<u64> {
            let section = inbox.sections.iter().find(|s| &s.kind == kind).unwrap();
            let mut numbers: Vec<u64> = section
                .items
                .iter()
                .map(|&ix| inbox.issues[ix].number.0)
                .collect();
            numbers.sort_unstable();
            numbers
        };
        assert_eq!(numbers(&SectionKind::AssignedToMe), [33, 34, 35, 57, 1280]);
        assert_eq!(numbers(&SectionKind::CreatedByMe), [34, 36, 61, 1284]);
        assert_eq!(numbers(&SectionKind::Mentioned), [37, 1290]);
        assert_eq!(
            numbers(&SectionKind::Repo(repos[0].clone())),
            [33, 34, 35, 36, 37]
        );
        assert_eq!(inbox.assigned(|_| true), 5, "the closed #32 is left out");
    }
}
