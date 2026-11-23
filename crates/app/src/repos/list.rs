//! The Repositories section of the Repos view: the filter box, then every
//! repository the app knows of under a header per host, which folds.
//! Grouped by org, each host's repositories sit under a header per owner
//! (a GitLab group with its subgroups), which folds too. A click on a
//! repository opens its tab; a right-click offers it on its forge.

use std::collections::HashSet;

use forge::model::RepoRef;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use serde::{Deserialize, Serialize};
use theme::Theme;

use super::Repos;
use crate::inbox::{
    ClearFilter, FILTER_CONTEXT, GROUP_INDENT, GROUP_ROW, ToggleFold, group_toggle as group_switch,
    header_row, matches_filter, org_id, org_name, org_row, repo_id,
};
use crate::issues::Issues;
use crate::model::SectionState;
use crate::orgs::{self, Focus};
use crate::session::Session;
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::ui;
use crate::workspaces::Workspaces;

/// What the section draws besides the repositories: the filter box and
/// what it holds, the grouping, and the folded hosts and owners.
#[derive(Default)]
pub struct ListUi {
    filter: Option<Entity<InputState>>,
    /// Lowercased: only repositories whose `host/owner/name` contains it.
    text: String,
    group_by_org: bool,
    /// Lowercased hosts.
    folded: HashSet<String>,
    /// Lowercased `host/owner`s of the grouped tree.
    folded_orgs: HashSet<String>,
    _filter: Option<Subscription>,
}

/// What the layout saves of the Repositories section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedRepos {
    pub group_by_org: bool,
    /// Folded hosts, lowercased.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded: Vec<String>,
    /// Folded owners of the grouped tree, as lowercased `host/owner`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded_orgs: Vec<String>,
}

/// What the section draws from, for its panel and body to follow: the
/// repositories' own state, and where [`Repos::known`] finds them.
pub fn observe<T: 'static>(cx: &mut Context<T>) -> Vec<Subscription> {
    [
        Repos::try_global(cx).map(|repos| cx.observe(&repos, |_, _, cx| cx.notify())),
        Session::try_global(cx).map(|session| cx.observe(&session, |_, _, cx| cx.notify())),
        Issues::try_global(cx).map(|issues| cx.observe(&issues, |_, _, cx| cx.notify())),
        Workspaces::global(cx).map(|spaces| cx.observe(&spaces, |_, _, cx| cx.notify())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What the section's tab says after its name: how many repositories it
/// lists, those of the focused orgs while some are.
#[must_use]
pub fn note(cx: &App) -> String {
    let focus = Focus::current(cx);
    Repos::try_global(cx)
        .map(|repos| {
            let known = repos.read(cx).known(cx);
            known
                .iter()
                .filter(|repo| focus.shows(repo))
                .count()
                .to_string()
        })
        .unwrap_or_default()
}

impl Repos {
    /// The filter box, made on first use. Each change filters at once.
    fn filter_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(filter) = &self.ui.filter {
            return filter.clone();
        }
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter repositories"));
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

    /// Folds or unfolds the repositories of `host`.
    pub fn toggle_host(&mut self, host: &str, cx: &mut Context<Self>) {
        let host = host.to_lowercase();
        if !self.ui.folded.remove(&host) {
            self.ui.folded.insert(host);
        }
        layout_changed(cx);
    }

    #[must_use]
    pub fn is_host_folded(&self, host: &str) -> bool {
        self.ui.folded.contains(&host.to_lowercase())
    }

    /// Whether each host's repositories sit under their owners.
    #[must_use]
    pub fn grouped_by_org(&self) -> bool {
        self.ui.group_by_org
    }

    pub fn set_grouped_by_org(&mut self, grouped: bool, cx: &mut Context<Self>) {
        if self.ui.group_by_org != grouped {
            self.ui.group_by_org = grouped;
            layout_changed(cx);
        }
    }

    /// Folds or unfolds the repositories of `owner` on `host`.
    pub fn toggle_org(&mut self, host: &str, owner: &str, cx: &mut Context<Self>) {
        let org = org_id(host, owner);
        if !self.ui.folded_orgs.remove(&org) {
            self.ui.folded_orgs.insert(org);
        }
        layout_changed(cx);
    }

    #[must_use]
    pub fn is_org_folded(&self, host: &str, owner: &str) -> bool {
        self.ui.folded_orgs.contains(&org_id(host, owner))
    }

    /// What the layout saves of the section, sorted so an unchanged one
    /// saves the same.
    #[must_use]
    pub fn saved_ui(&self) -> SavedRepos {
        let sorted = |set: &HashSet<String>| {
            let mut list: Vec<String> = set.iter().cloned().collect();
            list.sort();
            list
        };
        SavedRepos {
            group_by_org: self.ui.group_by_org,
            folded: sorted(&self.ui.folded),
            folded_orgs: sorted(&self.ui.folded_orgs),
        }
    }

    /// Takes the section's part of a restored layout.
    pub fn restore_ui(&mut self, saved: SavedRepos, cx: &mut Context<Self>) {
        self.ui.group_by_org = saved.group_by_org;
        self.ui.folded = saved.folded.into_iter().collect();
        self.ui.folded_orgs = saved.folded_orgs.into_iter().collect();
        cx.notify();
    }

    /// The repositories the section lists: those of the focused orgs (all
    /// when none is) that the filter leaves in.
    #[must_use]
    pub fn listed(&self, cx: &App) -> Vec<RepoRef> {
        let focus = Focus::current(cx);
        self.known(cx)
            .into_iter()
            .filter(|repo| focus.shows(repo) && matches_filter(&repo_id(repo), &self.ui.text))
            .collect()
    }
}

/// Redraws the section and saves the layout with its new state.
fn layout_changed(cx: &mut Context<Repos>) {
    cx.notify();
    if let Some(sidebar) = Sidebar::try_global(cx) {
        sidebar.update(cx, |_, cx| cx.emit(SidebarEvent::LayoutChanged));
    }
}

/// The "Group by org" switch, in the section's tab.
pub fn group_toggle(t: &Theme, cx: &App) -> Option<AnyElement> {
    let repos = Repos::try_global(cx)?;
    let grouped = repos.read(cx).grouped_by_org();
    Some(group_switch(
        "repos-group-by-org",
        "Group by org",
        grouped,
        t,
        move |cx| repos.update(cx, |repos, cx| repos.set_grouped_by_org(!grouped, cx)),
    ))
}

/// The filter box's row, at the top of the section. `Esc` in it empties it.
pub fn filter_row(window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let repos = Repos::try_global(cx)?;
    let filter = repos.update(cx, |repos, cx| repos.filter_box(window, cx));
    Some(
        h_flex()
            .id("repos-filter")
            .debug_selector(|| "repos-filter".into())
            .key_context(FILTER_CONTEXT)
            .on_action(move |_: &ClearFilter, window, cx| {
                repos.update(cx, |repos, cx| repos.clear_filter(window, cx));
            })
            .flex_none()
            .px(px(8.0))
            .py(px(3.0))
            .child(ui::search_input(&filter, cx))
            .into_any_element(),
    )
}

/// Each host's header, and under it, unless folded, its repositories;
/// grouped by org, its owners' headers with their repositories under them.
pub fn body(t: &Theme, cx: &mut App) -> AnyElement {
    let Some(repos) = Repos::try_global(cx) else {
        return div().into_any_element();
    };
    let this = repos.read(cx);
    let listed = this.listed(cx);
    let focus = Focus::current(cx);
    if listed.is_empty() && !focus.is_empty() && !this.known(cx).is_empty() {
        return orgs::hidden_note("repos-org-focus-clear", "repository", cx);
    }
    if listed.is_empty() {
        let note = if this.ui.text.is_empty() {
            "No repositories yet: add a forge or a repository to the config"
        } else {
            "No repository matches"
        };
        return ui::empty_note(cx, note).into_any_element();
    }
    let focused = this.focused().cloned();
    let grouped = this.grouped_by_org();
    let mut hosts: Vec<(&str, Vec<&RepoRef>)> = Vec::new();
    for repo in &listed {
        match hosts.last_mut() {
            Some((host, members)) if host.eq_ignore_ascii_case(&repo.host) => members.push(repo),
            _ => hosts.push((&repo.host, vec![repo])),
        }
    }
    let mut rows = Vec::new();
    for (ix, (host, members)) in hosts.into_iter().enumerate() {
        let folded = this.is_host_folded(host);
        let toggle = {
            let (repos, host) = (repos.clone(), host.to_owned());
            move |cx: &mut App| repos.update(cx, |repos, cx| repos.toggle_host(&host, cx))
        };
        let on_key = toggle.clone();
        rows.push(
            header_row(
                ("repos-host", ix).into(),
                format!("repos-host-{host}"),
                SharedString::from(host.to_owned()),
                members.len().to_string(),
                &SectionState::Fresh,
                folded,
                t,
            )
            .on_click(move |_, _, cx| toggle(cx))
            .on_action(move |_: &ToggleFold, _, cx| on_key(cx))
            .into_any_element(),
        );
        if folded {
            continue;
        }
        if !grouped {
            for repo in members {
                let on = focused.as_ref().is_some_and(|f| f.same_as(repo));
                rows.push(row(repo, on, 1, &repos, t));
            }
            continue;
        }
        let mut orgs: Vec<(&str, Vec<&RepoRef>)> = Vec::new();
        for repo in members {
            let org = org_name(&repo.owner);
            match orgs
                .iter_mut()
                .find(|(owner, _)| owner.eq_ignore_ascii_case(org))
            {
                Some((_, list)) => list.push(repo),
                None => orgs.push((org, vec![repo])),
            }
        }
        orgs.sort_by_key(|(owner, _)| owner.to_lowercase());
        for (owner, list) in orgs {
            let folded = this.is_org_folded(host, owner);
            let toggle = {
                let (repos, host, owner) = (repos.clone(), host.to_owned(), owner.to_owned());
                move |cx: &mut App| {
                    repos.update(cx, |repos, cx| repos.toggle_org(&host, &owner, cx))
                }
            };
            rows.push(org_row(
                format!("repos-org-{host}/{owner}"),
                host,
                owner,
                false,
                list.len(),
                folded,
                GROUP_INDENT,
                t,
                toggle,
            ));
            if folded {
                continue;
            }
            for repo in list {
                let on = focused.as_ref().is_some_and(|f| f.same_as(repo));
                rows.push(row(repo, on, 2, &repos, t));
            }
        }
    }
    v_flex()
        .id("repos-list")
        .debug_selector(|| "repos-list".into())
        .w_full()
        .children(rows)
        .into_any_element()
}

/// `repo`'s path below its org: its subgroups and name.
fn below_org(repo: &RepoRef) -> String {
    match repo.owner.split_once('/') {
        Some((_, subgroups)) => format!("{subgroups}/{}", repo.name),
        None => repo.name.clone(),
    }
}

/// One repository's row, `on` while its tab was the last brought forward,
/// `depth` levels in: under its host, or its org too, where it shows its
/// path below the org (`content/name` for `rackn/content/name`).
fn row(repo: &RepoRef, on: bool, depth: u8, repos: &Entity<Repos>, t: &Theme) -> AnyElement {
    let c = &t.colors;
    let hover = c.hover;
    let id = repo_id(repo);
    let selector = format!("repos-row-{id}");
    let (repos, open, menu) = (repos.clone(), repo.clone(), repo.clone());
    h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .w_full()
        .h(px(GROUP_ROW))
        .flex_none()
        .pl(px(10.0 + GROUP_INDENT * f32::from(depth)))
        .pr(px(10.0))
        .gap(px(6.0))
        .items_center()
        .cursor_pointer()
        .when(on, |el| el.bg(c.selected))
        .hover(move |s| s.bg(hover))
        .on_click(move |_, _, cx| repos.update(cx, |repos, cx| repos.show(&open, cx)))
        .context_menu(move |m, _, cx| orgs::repo_menu(m, &menu, cx))
        .child(
            Icon::new(IconName::BookMarked)
                .size(px(13.0))
                .text_color(c.text_muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text)
                .child(if depth > 1 {
                    below_org(repo)
                } else {
                    repo.path()
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_under_its_org_shows_its_path_below_it() {
        let nested = RepoRef::new("gitlab.com", "rackn/content", "name");
        assert_eq!(below_org(&nested), "content/name");
        assert_eq!(org_id(&nested.host, &nested.owner), "gitlab.com/rackn");
        let top = RepoRef::new("gitlab.com", "rackn", "name");
        assert_eq!(below_org(&top), "name");
        assert_eq!(org_name("Rackn/content"), "Rackn");
    }
}
