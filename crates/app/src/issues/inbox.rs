//! The Issues section of the sidebar: the filter box, then each section of
//! the issue inbox under the header the pull request inbox draws, its rows
//! the issue's state, title, reference, author, age, labels and comments.
//! Grouped by repository, it is one tree instead: each repository under
//! the pull request inbox's group header, each issue once. A click opens
//! the issue in the preview tab, a double click keeps it. The section's tab
//! counts the issues, groups them and refreshes them.

use std::collections::HashSet;

use chrono::Utc;
use forge::model::{Issue, IssueState, ItemKind, ItemState};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, h_flex, v_flex};
use serde::{Deserialize, Serialize};
use theme::Theme;

use super::{IssueKey, Issues};
use crate::inbox::{
    ClearFilter, FILTER_CONTEXT, GROUP_INDENT, GROUP_ROW, RepoGroup, ToggleFold, by_repo,
    forge_menu, group_toggle as group_switch, header_row, matches_filter, repo_group_row,
};
use crate::model::relative_time;
use crate::session::OpenMode;
use crate::side_column::item_style;
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::ui::spinner::SpinnerSlots;
use crate::ui::{self, TextExt as _};

/// An issue row: the title line, then the reference, author and age with
/// the labels and the comment count.
const ROW: f32 = 46.0;
/// How many labels a row shows before "+N".
const ROW_LABELS: usize = 2;

/// What the section draws besides the issues: the filter box and what it
/// holds, the grouping, the folded sections by title and repositories by
/// [`repo_id`](crate::inbox::repo_id), and the refresh button's spinner.
#[derive(Default)]
pub struct InboxUi {
    filter: Option<Entity<InputState>>,
    /// Lowercased: rows show only issues whose repository or title
    /// contains it.
    text: String,
    group_by_repo: bool,
    folded: HashSet<SharedString>,
    folded_repos: HashSet<String>,
    pub(crate) refresh_slots: SpinnerSlots,
    _filter: Option<Subscription>,
}

/// What the layout saves of the Issues section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedIssues {
    pub group_by_repo: bool,
    /// Folded sections, by title.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded: Vec<String>,
    /// Folded repositories of the tree, by [`repo_id`](crate::inbox::repo_id).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded_repos: Vec<String>,
}

/// What the Issues section draws from, for its panel and body to follow.
pub fn observe<T: 'static>(cx: &mut Context<T>) -> Vec<Subscription> {
    Issues::try_global(cx)
        .map(|issues| cx.observe(&issues, |_, _, cx| cx.notify()))
        .into_iter()
        .collect()
}

/// What the section's tab says after its name: how many open issues it
/// lists, each once.
#[must_use]
pub fn note(cx: &App) -> String {
    Issues::try_global(cx)
        .map(|issues| format!("{} open", issues.read(cx).inbox().issues.len()))
        .unwrap_or_default()
}

/// The refresh button in the section's tab.
pub fn refresh_button(t: &Theme, cx: &App) -> Option<AnyElement> {
    let issues = Issues::try_global(cx)?;
    let issues = issues.read(cx);
    let running = issues.is_refreshing();
    let tip = if running {
        "Refreshing the issues"
    } else {
        "Refresh the issues"
    };
    Some(crate::inbox::refresh::button(
        "issues-refresh",
        running,
        tip.to_owned(),
        &issues.ui.refresh_slots,
        t,
        refresh,
    ))
}

/// Reads every issue section again.
pub fn refresh(cx: &mut App) {
    if let Some(issues) = Issues::try_global(cx) {
        issues.update(cx, Issues::refresh);
    }
}

impl Issues {
    /// Where the refresh button's spinner is drawn while it runs.
    #[must_use]
    pub fn refresh_slots(&self) -> &SpinnerSlots {
        &self.ui.refresh_slots
    }

    /// The filter box, made on first use. Each change filters the rows at
    /// once.
    fn filter_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(filter) = &self.ui.filter {
            return filter.clone();
        }
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter issues"));
        self.ui._filter = Some(cx.observe(&filter, |this: &mut Self, filter, cx| {
            let text = filter.read(cx).value().trim().to_lowercase();
            if text != this.ui.text {
                this.ui.text = text;
                cx.notify();
            }
        }));
        self.ui.filter = Some(filter.clone());
        filter
    }

    /// Empties the filter box (`Esc` in it).
    pub fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(filter) = self.ui.filter.clone() {
            filter.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.ui.text.clear();
        cx.notify();
    }

    /// Folds or unfolds the section titled `title`.
    pub fn toggle_section(&mut self, title: &SharedString, cx: &mut Context<Self>) {
        if !self.ui.folded.remove(title) {
            self.ui.folded.insert(title.clone());
        }
        layout_changed(cx);
    }

    /// Whether the section is one tree by repository.
    #[must_use]
    pub fn grouped_by_repo(&self) -> bool {
        self.ui.group_by_repo
    }

    pub fn set_grouped_by_repo(&mut self, grouped: bool, cx: &mut Context<Self>) {
        if self.ui.group_by_repo != grouped {
            self.ui.group_by_repo = grouped;
            layout_changed(cx);
        }
    }

    /// Folds or unfolds a repository (by [`repo_id`](crate::inbox::repo_id)) of the tree.
    pub fn toggle_repo(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.ui.folded_repos.remove(id) {
            self.ui.folded_repos.insert(id.to_owned());
        }
        layout_changed(cx);
    }

    #[must_use]
    pub fn is_repo_folded(&self, id: &str) -> bool {
        self.ui.folded_repos.contains(id)
    }

    /// What the layout saves of the section, sorted so an unchanged one
    /// saves the same.
    #[must_use]
    pub fn saved_ui(&self) -> SavedIssues {
        let mut folded: Vec<String> = self.ui.folded.iter().map(ToString::to_string).collect();
        let mut folded_repos: Vec<String> = self.ui.folded_repos.iter().cloned().collect();
        folded.sort();
        folded_repos.sort();
        SavedIssues {
            group_by_repo: self.ui.group_by_repo,
            folded,
            folded_repos,
        }
    }

    /// Takes the section's part of a restored layout.
    pub fn restore_ui(&mut self, saved: SavedIssues, cx: &mut Context<Self>) {
        self.ui.group_by_repo = saved.group_by_repo;
        self.ui.folded = saved.folded.into_iter().map(SharedString::from).collect();
        self.ui.folded_repos = saved.folded_repos.into_iter().collect();
        cx.notify();
    }

    #[must_use]
    pub fn is_section_folded(&self, title: &str) -> bool {
        self.ui.folded.iter().any(|folded| folded.as_ref() == title)
    }

    /// Whether `issue` passes the filter box.
    fn shown(&self, issue: &Issue) -> bool {
        matches_filter(&issue.repo.path(), &self.ui.text)
            || issue.title.to_lowercase().contains(&self.ui.text)
    }
}

/// Redraws the section and saves the layout with its new state.
fn layout_changed(cx: &mut Context<Issues>) {
    cx.notify();
    if let Some(sidebar) = Sidebar::try_global(cx) {
        sidebar.update(cx, |_, cx| cx.emit(SidebarEvent::LayoutChanged));
    }
}

/// The "Group by repo" switch, in the section's tab.
pub fn group_toggle(t: &Theme, cx: &App) -> Option<AnyElement> {
    let issues = Issues::try_global(cx)?;
    let grouped = issues.read(cx).ui.group_by_repo;
    Some(group_switch("issue-group-by-repo", grouped, t, move |cx| {
        issues.update(cx, |issues, cx| issues.set_grouped_by_repo(!grouped, cx));
    }))
}

/// The filter box's row, at the top of the section. `Esc` in it empties it.
pub fn filter_row(window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let issues = Issues::try_global(cx)?;
    let filter = issues.update(cx, |issues, cx| issues.filter_box(window, cx));
    Some(
        h_flex()
            .id("issue-filter")
            .debug_selector(|| "issue-filter".into())
            .key_context(FILTER_CONTEXT)
            .on_action(move |_: &ClearFilter, window, cx| {
                issues.update(cx, |issues, cx| issues.clear_filter(window, cx));
            })
            .flex_none()
            .px(px(8.0))
            .py(px(3.0))
            .child(ui::search_input(&filter, cx))
            .into_any_element(),
    )
}

/// The sections, each under its header, folded ones as their header alone;
/// grouped by repository, the tree.
pub fn body(t: &Theme, cx: &mut App) -> AnyElement {
    let Some(issues) = Issues::try_global(cx) else {
        return div().into_any_element();
    };
    let this = issues.read(cx);
    let inbox = this.inbox().clone();
    if inbox.sections.is_empty() {
        return ui::empty_note(cx, "No issue sections: add a forge to the config")
            .into_any_element();
    }
    if this.ui.group_by_repo {
        return tree(&issues, t, cx);
    }
    let focused = this.focused().cloned();
    let filtering = !this.ui.text.is_empty();
    let mut blocks = Vec::new();
    for (ix, section) in inbox.sections.iter().enumerate() {
        let collapsed = this.is_section_folded(&section.title);
        let shown: Vec<&Issue> = section
            .items
            .iter()
            .filter_map(|&item| inbox.issues.get(item))
            .filter(|issue| this.shown(issue))
            .collect();
        let note = match &section.state {
            crate::model::SectionState::Loading => "loading".to_owned(),
            crate::model::SectionState::Failed(_) => format!("{} offline", section.items.len()),
            _ if filtering => format!("{} of {}", shown.len(), section.items.len()),
            _ => section.items.len().to_string(),
        };
        let title = section.title.clone();
        let toggle = {
            let (issues, title) = (issues.clone(), title.clone());
            move |cx: &mut App| {
                issues.update(cx, |issues, cx| issues.toggle_section(&title, cx));
            }
        };
        let on_key = toggle.clone();
        let header = header_row(
            ("issue-section", ix).into(),
            format!("issue-section-{ix}"),
            title,
            note,
            &section.state,
            collapsed,
            t,
        )
        .on_click(move |_, _, cx| toggle(cx))
        .on_action(move |_: &ToggleFold, _, cx| on_key(cx));
        let rows = (!collapsed).then(|| {
            let rows: Vec<AnyElement> = shown
                .iter()
                .map(|issue| {
                    let key = IssueKey::of(issue);
                    let on = focused.as_ref().is_some_and(|f| f.same(&key));
                    row(issue, &ix.to_string(), 0.0, on, &issues, t, cx)
                })
                .collect();
            if rows.is_empty() {
                vec![nothing(filtering, t)]
            } else {
                rows
            }
        });
        blocks.push(
            v_flex()
                .debug_selector(move || format!("issue-section-block-{ix}"))
                .w_full()
                .child(header)
                .children(rows.into_iter().flatten())
                .into_any_element(),
        );
    }
    v_flex()
        .id("issue-sections")
        .w_full()
        .children(blocks)
        .into_any_element()
}

/// What an empty section or tree says.
fn nothing(filtering: bool, t: &Theme) -> AnyElement {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .small(t)
        .text_color(t.colors.text_muted)
        .child(if filtering {
            "No issue matches"
        } else {
            "Nothing here"
        })
        .into_any_element()
}

/// The tree by repository: each repository with the issues the filter
/// leaves in, in the order its newest appears, and under it, unless folded,
/// those issues, each once however many sections list it.
fn tree(issues: &Entity<Issues>, t: &Theme, cx: &App) -> AnyElement {
    let this = issues.read(cx);
    let inbox = this.inbox().clone();
    let focused = this.focused().cloned();
    let groups = by_repo(
        inbox.issues.iter().filter(|issue| this.shown(issue)),
        |issue| &issue.repo,
    );
    let mut rows = Vec::new();
    for (id, members) in &groups {
        let repo = &members[0].repo;
        let folded = this.is_repo_folded(id);
        let toggle = {
            let (issues, id) = (issues.clone(), id.clone());
            move |cx: &mut App| issues.update(cx, |issues, cx| issues.toggle_repo(&id, cx))
        };
        let header = repo_group_row(
            &RepoGroup {
                id: SharedString::from(format!("issue-repo-group-{id}")),
                selector: format!("issue-repo-group-{}", repo.name),
                prefix: "issue-repo",
                repo,
                count: members.len(),
                folded,
            },
            t,
            toggle,
            forge_menu,
        );
        rows.push(
            div()
                .w_full()
                .h(px(GROUP_ROW))
                .flex_none()
                .child(header)
                .into_any_element(),
        );
        if folded {
            continue;
        }
        for issue in members {
            let key = IssueKey::of(issue);
            let on = focused.as_ref().is_some_and(|f| f.same(&key));
            rows.push(row(issue, "tree", GROUP_INDENT, on, issues, t, cx));
        }
    }
    if rows.is_empty() {
        rows.push(nothing(!this.ui.text.is_empty(), t));
    }
    v_flex()
        .id("issue-tree")
        .debug_selector(|| "issue-tree".into())
        .w_full()
        .children(rows)
        .into_any_element()
}

/// How long ago `issue` changed: "5m", "3d".
fn age(issue: &Issue) -> String {
    let minutes = (Utc::now() - issue.updated_at).num_minutes().max(0);
    relative_time(u32::try_from(minutes).unwrap_or(u32::MAX))
}

/// One issue's row in `place` (a section's index, or the tree), `indent`
/// further in under a repository; `on` when its tab has the focus.
fn row(
    issue: &Issue,
    place: &str,
    indent: f32,
    on: bool,
    issues: &Entity<Issues>,
    t: &Theme,
    cx: &App,
) -> AnyElement {
    let c = &t.colors;
    let hover = c.hover;
    let key = IssueKey::of(issue);
    let state = match issue.state {
        IssueState::Open => ItemState::Open,
        IssueState::Closed => ItemState::Closed,
    };
    let (icon, color) = item_style(t, ItemKind::Issue, state);
    let selector = format!("issue-row-{place}-{}-{}", key.repo.name, key.number);
    let labels = issue.labels.iter().take(ROW_LABELS).map(|label| {
        ui::label_chip(cx, label.name.clone(), label.color.as_deref()).into_any_element()
    });
    let more = issue.labels.len().saturating_sub(ROW_LABELS);
    let comments = issue.comment_count.filter(|n| *n > 0).map(|n| {
        h_flex()
            .flex_none()
            .gap(px(3.0))
            .items_center()
            .child(Icon::new(IconName::MessageSquare).size(px(11.0)))
            .child(n.to_string())
    });
    let (issues, open) = (issues.clone(), key.clone());
    h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .w_full()
        .h(px(ROW))
        .flex_none()
        .px(px(10.0))
        .pl(px(10.0 + indent))
        .gap(px(8.0))
        .items_start()
        .pt(px(5.0))
        .cursor_pointer()
        .when(on, |el| el.bg(c.selected))
        .hover(move |s| s.bg(hover))
        .on_click(move |event: &ClickEvent, _, cx| {
            let mode = if event.click_count() >= 2 {
                OpenMode::Permanent
            } else {
                OpenMode::Preview
            };
            issues.update(cx, |issues, cx| issues.show(&open, mode, cx));
        })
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
                    div()
                        .w_full()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.text)
                        .child(issue.title.clone()),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(6.0))
                        .items_center()
                        .tiny(t)
                        .text_color(c.text_muted)
                        .child(div().flex_none().mono(t).child(key.label()))
                        .child(div().min_w_0().truncate().child(format!(
                            "{} {}",
                            issue.author.login,
                            age(issue)
                        )))
                        .child(div().flex_1())
                        .children(labels)
                        .when(more > 0, |el| el.child(format!("+{more}")))
                        .children(comments),
                ),
        )
        .into_any_element()
}
