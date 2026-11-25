//! A repository's tab: its pull requests (merge requests on GitLab) or its
//! issues, as the forge's web pages list them. Under the name, the two
//! lists to pick from; then the state (open, merged where the forge tells
//! merged ones apart, closed), the search box where the forge searches
//! that list, and the refresh button; then the rows, most recently updated
//! first, with a button for the next page at the foot.
//!
//! A row is the item's state, title, number, author, age and labels; a
//! pull request's adds its place in a stack of the open ones, its review
//! status and checks, and its comment, unresolved thread and line counts,
//! as its inbox row says them. A click opens a pull request's conversation or an issue in the preview
//! tab, as the inboxes do; a double click keeps it.

use std::sync::Arc;

use forge::model::{
    ForgeKind, Issue, IssueState, ItemKind, ItemState, Label, ListState, PullRequest, RepoRef,
    Timestamp, User,
};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EntityId, FocusHandle,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::dock::{BasePanel, Panel, PanelInfo, PanelState};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, scroll::ScrollableElement as _, v_flex};
use theme::Theme;

use super::{Kind, ListKey, Listing, Repos, StackPlace};
use crate::inbox::{counts, forge_row_counts, row_review_color};
use crate::issues::{IssueKey, Issues};
use crate::lifecycle::Load;
use crate::model::{ReviewState, RowReview};
use crate::panels::{PanelKind, close_button, tab_label};
use crate::session::{OpenMode, Session};
use crate::side_column::{SEARCH_DEBOUNCE, item_style};
use crate::ui::{self, TextExt as _};

/// The name the dock saves a repository's tab under.
pub const REPO: &str = "Repository";

/// A row: the title line, then the number, author and age with the labels.
const ROW: f32 = 46.0;
/// How many labels a row shows before "+N".
const ROW_LABELS: usize = 3;

pub struct RepoPanel {
    focus: FocusHandle,
    id: EntityId,
    repos: Entity<Repos>,
    repo: RepoRef,
    kind: Kind,
    state: ListState,
    /// The search words the list is read with, trimmed.
    search: String,
    search_box: Entity<InputState>,
    search_task: Option<Task<()>>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

crate::panels::dock_panel!(@common RepoPanel);

/// The `debug_selector` of a repository tab's title.
#[must_use]
pub fn tab_selector(repo: &RepoRef) -> String {
    format!("tab-repo-{}", repo.path())
}

/// What a saved tab holds, and what [`RepoPanel`] dumps.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SavedRepo {
    pub repo: RepoRef,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub state: ListState,
}

/// The repository a saved tab was showing, from what [`RepoPanel`] dumps.
#[must_use]
pub fn restore(info: &PanelInfo) -> Option<SavedRepo> {
    let PanelInfo::Panel(value) = info else {
        return None;
    };
    serde_json::from_value(value.clone()).ok()
}

impl RepoPanel {
    /// A tab for `saved`'s repository, listing what it says.
    pub fn new(saved: SavedRepo, window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let repos = Repos::try_global(cx).expect("the repositories are installed");
            let id = cx.entity_id();
            let search_box = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
            let typed = cx.subscribe(
                &search_box,
                |this: &mut Self, state, event, cx| match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().trim().to_owned();
                        this.search_typed(text, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        let text = state.read(cx).value().trim().to_owned();
                        this.search_task = None;
                        this.set_search(text, cx);
                    }
                    _ => {}
                },
            );
            let subscriptions = vec![typed, cx.observe(&repos, |_: &mut Self, _, cx| cx.notify())];
            let mut panel = Self {
                focus: cx.focus_handle(),
                id,
                repos: repos.clone(),
                repo: saved.repo,
                kind: saved.kind,
                state: saved.state,
                search: String::new(),
                search_box,
                search_task: None,
                scroll: ScrollHandle::new(),
                _subscriptions: subscriptions,
            };
            // A tab restored without its repository has nothing to read.
            if !panel.repo.host.is_empty() {
                let repo = panel.repo.clone();
                repos.update(cx, |repos, _| repos.register_panel(id, repo));
                panel.state = panel.allowed_state(panel.state, cx);
                panel.read_list(cx);
            }
            panel
        })
    }

    #[must_use]
    pub fn repo(&self) -> &RepoRef {
        &self.repo
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn state(&self) -> ListState {
        self.state
    }

    /// The list the tab shows.
    #[must_use]
    pub fn key(&self) -> ListKey {
        ListKey {
            repo: self.repo.clone(),
            kind: self.kind,
            state: self.state,
            search: self.search.clone(),
        }
    }

    fn forge(&self, cx: &App) -> ForgeKind {
        self.repos.read(cx).forge_of(&self.repo, cx)
    }

    /// The states the forge lists this kind in.
    fn states(&self, cx: &App) -> Vec<ListState> {
        let merged = self.kind == Kind::PullRequests
            && self
                .repos
                .read(cx)
                .capabilities(&self.repo, cx)
                .merged_filter;
        let mut states = vec![ListState::Open];
        if merged {
            states.push(ListState::Merged);
        }
        states.push(ListState::Closed);
        states
    }

    /// `state`, or open when the forge does not list this kind in it.
    fn allowed_state(&self, state: ListState, cx: &App) -> ListState {
        if self.states(cx).contains(&state) {
            state
        } else {
            ListState::Open
        }
    }

    /// Whether the forge searches this kind by text.
    fn searchable(&self, cx: &App) -> bool {
        self.kind == Kind::Issues || self.repos.read(cx).capabilities(&self.repo, cx).pull_search
    }

    fn read_list(&mut self, cx: &mut Context<Self>) {
        let key = self.key();
        self.repos.update(cx, |repos, cx| repos.ensure(&key, cx));
        self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        cx.notify();
    }

    /// Shows the pull requests or the issues.
    pub fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.state = self.allowed_state(self.state, cx);
        if !self.searchable(cx) {
            self.search.clear();
        }
        self.read_list(cx);
    }

    /// Shows the open, merged or closed ones.
    pub fn set_state(&mut self, state: ListState, cx: &mut Context<Self>) {
        let state = self.allowed_state(state, cx);
        if self.state != state {
            self.state = state;
            self.read_list(cx);
        }
    }

    /// Reads the list with new search words, a moment after the typing
    /// stops.
    fn search_typed(&mut self, text: String, cx: &mut Context<Self>) {
        if text == self.search {
            self.search_task = None;
            return;
        }
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            this.update(cx, |this, cx| this.set_search(text, cx)).ok();
        }));
    }

    /// Reads the list with `text` as its search words.
    pub fn set_search(&mut self, text: String, cx: &mut Context<Self>) {
        if self.search != text && self.searchable(cx) {
            self.search = text;
            self.read_list(cx);
        }
    }

    /// Reads the list again from its first page.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let key = self.key();
        self.repos.update(cx, |repos, cx| repos.reload(&key, cx));
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let key = self.key();
        self.repos.update(cx, |repos, cx| repos.load_more(&key, cx));
    }

    /// The tab's title: the repository's `owner/name`, and the close
    /// button.
    fn tab_title(&self, cx: &App) -> AnyElement {
        let selector = tab_selector(&self.repo);
        let label = tab_label(div().id("repo-tab-title"))
            .debug_selector(move || selector)
            .cursor_pointer()
            .child(self.repo.path());
        let close = close_button(self.id, format!("close-{}", tab_selector(&self.repo)), cx);
        h_flex()
            .cursor_pointer()
            .gap(px(6.0))
            .items_center()
            .child(Icon::new(IconName::BookMarked).size(px(12.0)))
            .child(label)
            .child(close)
            .into_any_element()
    }

    /// The name, the two lists, and the state, search and refresh row.
    fn controls(&self, listing: Option<&Listing>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let c = &t.colors;
        let forge = self.forge(cx);
        let this = cx.entity();
        let kinds = ui::toggle_group(
            cx,
            [
                (
                    Kind::PullRequests,
                    "repo-kind-pulls",
                    Kind::PullRequests.title(forge),
                ),
                (Kind::Issues, "repo-kind-issues", Kind::Issues.title(forge)),
            ],
            {
                let kind = self.kind;
                move |value| *value == kind
            },
            {
                let this = this.clone();
                move |kind, _, cx| this.update(cx, |this, cx| this.set_kind(*kind, cx))
            },
        );
        let states = ui::toggle_group(
            cx,
            self.states(cx).into_iter().map(|state| {
                let (id, label) = match state {
                    ListState::Open => ("repo-state-open", "Open"),
                    ListState::Merged => ("repo-state-merged", "Merged"),
                    ListState::Closed => ("repo-state-closed", "Closed"),
                };
                (state, id, label)
            }),
            {
                let state = self.state;
                move |value| *value == state
            },
            {
                let this = this.clone();
                move |state, _, cx| this.update(cx, |this, cx| this.set_state(*state, cx))
            },
        );
        let search = if self.searchable(cx) {
            div()
                .debug_selector(|| "repo-search".into())
                .w(px(240.0))
                .min_w_0()
                .child(ui::search_input(&self.search_box, cx))
                .into_any_element()
        } else {
            div()
                .tiny(t)
                .text_color(c.text_muted)
                .child(format!("{forge} has no search for this list"))
                .into_any_element()
        };
        let reading = listing.is_some_and(|l| matches!(l.load, Load::Loading));
        let refresh = ui::icon_button(cx, "repo-refresh", IconName::RefreshCw, {
            let this = this.clone();
            move |_, _, cx| this.update(cx, Self::refresh)
        })
        .debug_selector(|| "repo-refresh".into())
        .when(reading, |el| el.opacity(0.5));
        let count = listing.map(|l| {
            let more = if l.next.is_some() { "+" } else { "" };
            format!("{}{more}", l.len())
        });
        let url = format!("https://{}/{}", self.repo.host, self.repo.path());
        v_flex()
            .flex_none()
            .px(px(16.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .gap(px(10.0))
            .border_b_1()
            .border_color(c.border)
            .child(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        Icon::new(IconName::BookMarked)
                            .size(px(16.0))
                            .text_color(c.text_muted),
                    )
                    .child(
                        div()
                            .debug_selector(|| "repo-title".into())
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .child(self.repo.path()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .tiny(t)
                            .text_color(c.text_muted)
                            .child(self.repo.host.clone()),
                    )
                    .child(div().flex_1())
                    .child(ui::web_link("repo-on-forge", "Open on the forge", url, cx)),
            )
            .child(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .flex_wrap()
                    .child(kinds)
                    .child(states)
                    .child(search)
                    .child(div().flex_1())
                    .children(count.map(|count| {
                        div()
                            .debug_selector(|| "repo-count".into())
                            .mono(t)
                            .tiny(t)
                            .text_color(c.text_muted)
                            .child(count)
                    }))
                    .child(refresh),
            )
            .into_any_element()
    }

    /// The rows, or what stands in for them, and the next page's button.
    fn rows(&self, listing: Option<&Listing>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(listing) = listing else {
            return ui::empty_note(cx, "Reading").into_any_element();
        };
        let forge = self.forge(cx);
        let what = Kind::title(self.kind, forge).to_lowercase();
        let note = match &listing.load {
            Load::Failed(error) if listing.is_empty() => {
                Some(format!("Could not read the {what}: {error}"))
            }
            Load::Unsupported => Some(format!("{forge} cannot list these {what}")),
            Load::Loading | Load::Idle if listing.is_empty() => Some(format!("Reading the {what}")),
            Load::Ready(()) if listing.is_empty() => Some(if self.search.is_empty() {
                format!("No {what} here")
            } else {
                format!("No {what} match")
            }),
            _ => None,
        };
        if let Some(note) = note {
            return div()
                .debug_selector(|| "repo-empty".into())
                .child(ui::empty_note(cx, &note))
                .into_any_element();
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for pr in &listing.pulls {
            let stack = listing.stacks.get(&pr.number).copied();
            rows.push(pull_row(pr, forge, stack, t, cx));
        }
        for issue in &listing.issues {
            rows.push(issue_row(issue, t, cx));
        }
        let foot = match (listing.more, &listing.more_error) {
            (true, _) => Some("Reading more".to_owned()),
            (false, Some(error)) => Some(format!("Could not read more: {error}")),
            (false, None) => None,
        }
        .map(|text| note_line(&text, t));
        let more = listing.next.is_some() && !listing.more;
        let this = cx.entity();
        v_flex()
            .w_full()
            .children(rows)
            .children(foot)
            .when(more, |el| {
                el.child(
                    h_flex().w_full().justify_center().py(px(8.0)).child(
                        ui::Button::toolbar("repo-load-more", "Load more")
                            .on_click(move |_, _, cx| this.update(cx, Self::load_more)),
                    ),
                )
            })
            .into_any_element()
    }
}

fn note_line(text: &str, t: &Theme) -> AnyElement {
    div()
        .px(px(16.0))
        .py(px(6.0))
        .small(t)
        .text_color(t.colors.text_muted)
        .child(text.to_owned())
        .into_any_element()
}

/// How a click opens what a row shows: the first into the preview tab, a
/// double click keeps it.
fn open_mode(event: &ClickEvent) -> OpenMode {
    if event.click_count() >= 2 {
        OpenMode::Permanent
    } else {
        OpenMode::Preview
    }
}

/// A pull request's row; a click opens its conversation.
fn pull_row(
    pr: &Arc<PullRequest>,
    forge: ForgeKind,
    stack: Option<StackPlace>,
    t: &Theme,
    cx: &App,
) -> AnyElement {
    let sigil = if forge == ForgeKind::GitLab { '!' } else { '#' };
    let number = pr.number;
    let mut status = Vec::new();
    if let Some(StackPlace { at, of }) = stack {
        status.push(
            h_flex()
                .debug_selector(move || format!("repo-pr-stack-{number}:{at}/{of}"))
                .flex_none()
                .gap(px(3.0))
                .items_center()
                .child(Icon::new(IconName::Layers).size(px(11.0)))
                .child(format!("{at}/{of}"))
                .into_any_element(),
        );
    }
    let viewer = Session::global(cx).read(cx).account(&pr.repo.host);
    let review = RowReview::of(pr, viewer);
    // A draft's icon already says so.
    if pr.state.is_open() && review != RowReview::Overall(ReviewState::Draft) {
        let label = review.label();
        status.push(
            div()
                .debug_selector(move || format!("repo-pr-review-{number}:{label}"))
                .min_w_0()
                .truncate()
                .text_color(row_review_color(t, review))
                .child(label)
                .into_any_element(),
        );
    }
    if let Some((icon, color)) = pr.ci.and_then(|ci| ui::ci_style(t, ci)) {
        let ci = pr.ci.map(ui::ci_label).unwrap_or_default();
        status.push(
            div()
                .debug_selector(move || format!("repo-pr-ci-{number}:{ci}"))
                .flex_none()
                .child(Icon::new(icon).size(px(12.0)).text_color(color))
                .into_any_element(),
        );
    }
    let row = Row {
        selector: format!("repo-pr-row-{}", pr.number),
        kind: ItemKind::PullRequest,
        state: pr.state.into(),
        title: &pr.title,
        reference: format!("{sigil}{}", pr.number),
        author: &pr.author,
        updated_at: pr.updated_at,
        labels: &pr.labels,
        status,
        end: counts(t, format!("repo-pr-counts-{number}"), forge_row_counts(pr)),
    };
    let pr = pr.clone();
    row.draw(t, cx, move |event, cx| {
        let listed = crate::model::PullRequest::from_forge(pr.clone(), forge);
        let session = Session::global(cx);
        session.update(cx, |session, cx| {
            session.show_listed(listed, PanelKind::Conversation, open_mode(event), cx);
        });
    })
}

/// An issue's row; a click opens it in its tab.
fn issue_row(issue: &Issue, t: &Theme, cx: &App) -> AnyElement {
    let row = Row {
        selector: format!("repo-issue-row-{}", issue.number),
        kind: ItemKind::Issue,
        state: match issue.state {
            IssueState::Open => ItemState::Open,
            IssueState::Closed => ItemState::Closed,
        },
        title: &issue.title,
        reference: format!("#{}", issue.number),
        author: &issue.author,
        updated_at: issue.updated_at,
        labels: &issue.labels,
        status: Vec::new(),
        end: None,
    };
    let key = IssueKey::of(issue);
    row.draw(t, cx, move |event, cx| {
        if let Some(issues) = Issues::try_global(cx) {
            issues.update(cx, |issues, cx| issues.show(&key, open_mode(event), cx));
        }
    })
}

/// What a row shows, for either kind.
struct Row<'a> {
    selector: String,
    kind: ItemKind,
    state: ItemState,
    title: &'a str,
    reference: String,
    author: &'a User,
    updated_at: Timestamp,
    labels: &'a [Label],
    /// After the age, each set off by a dot.
    status: Vec<AnyElement>,
    /// At the end of the line.
    end: Option<AnyElement>,
}

impl Row<'_> {
    fn draw(
        self,
        t: &Theme,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut App) + 'static,
    ) -> AnyElement {
        let c = &t.colors;
        let hover = c.hover;
        let (icon, color) = item_style(t, self.kind, self.state);
        let labels = self.labels.iter().take(ROW_LABELS).map(|label| {
            ui::label_chip(cx, label.name.clone(), label.color.as_deref()).into_any_element()
        });
        let more = self.labels.len().saturating_sub(ROW_LABELS);
        let selector = self.selector;
        let age = SharedString::from(format!("{selector}-age"));
        h_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .h(px(ROW))
            .flex_none()
            .px(px(16.0))
            .gap(px(8.0))
            .items_start()
            .pt(px(5.0))
            .border_b_1()
            .border_color(c.border)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(move |event, _, cx| on_click(event, cx))
            .child(
                div()
                    .pt(px(3.0))
                    .flex_none()
                    .child(Icon::new(icon).size(px(14.0)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c.text)
                                    .child(self.title.to_owned()),
                            )
                            .children(labels)
                            .when(more > 0, |el| {
                                el.child(
                                    div()
                                        .tiny(t)
                                        .text_color(c.text_muted)
                                        .child(format!("+{more}")),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.0))
                            .items_center()
                            .tiny(t)
                            .text_color(c.text_muted)
                            .child(div().flex_none().mono(t).child(self.reference))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("by {}", self.author.login)),
                            )
                            .child(ui::time(age, self.updated_at).flex_none())
                            .children(self.status.into_iter().flat_map(|item| {
                                [
                                    div()
                                        .flex_none()
                                        .text_color(c.text_faint)
                                        .child("\u{b7}")
                                        .into_any_element(),
                                    item,
                                ]
                            }))
                            .children(self.end.map(|end| div().flex_none().ml_auto().child(end))),
                    ),
            )
            .into_any_element()
    }
}

impl BasePanel for RepoPanel {
    fn panel_name(&self) -> &'static str {
        REPO
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            let repo = self.repo.clone();
            self.repos.update(cx, |repos, cx| repos.focus(&repo, cx));
        }
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let id = self.id;
        self.repos
            .update(cx, |repos, cx| repos.panel_removed(id, cx));
    }

    fn dump(&self, _: &App) -> PanelState {
        let saved = SavedRepo {
            repo: self.repo.clone(),
            kind: self.kind,
            state: self.state,
        };
        PanelState {
            panel_name: REPO.to_owned(),
            children: Vec::new(),
            info: PanelInfo::panel(serde_json::to_value(saved).unwrap_or_default()),
        }
    }
}

impl Panel for RepoPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_title(cx)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for RepoPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ui::theme(cx);
        let c = &t.colors;
        let root = v_flex()
            .track_focus(&self.focus)
            .size_full()
            .bg(c.surface)
            .font_family(t.fonts.interface.family())
            .text_size(t.fonts.interface.size_px());
        if self.repo.host.is_empty() {
            return root.child(ui::empty_note(cx, "No repository"));
        }
        let listing = self.repos.read(cx).listing(&self.key()).cloned();
        let controls = self.controls(listing.as_ref(), &t, cx);
        let rows = self.rows(listing.as_ref(), &t, cx);
        root.child(controls).child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    div()
                        .id("repo-rows")
                        .debug_selector(|| "repo-rows".into())
                        .size_full()
                        .track_scroll(&self.scroll)
                        .overflow_y_scroll()
                        .child(rows),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}
