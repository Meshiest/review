//! The org focus: the orgs (the first segment of a repository's owner on
//! its host, so a GitLab group with its subgroups is one) that the Merges
//! inbox, the Issues section and the Repositories list show alone. The
//! title bar's picker checks them, a right-click on an org's header or a
//! repository focuses its org, and the settings keep them.
//!
//! Focusing is display only, like hiding a repository: every pull request
//! and issue is still read, watched and notified about, and tabs already
//! open stay open.

use std::cell::Cell;
use std::rc::Rc;

use forge::model::RepoRef;
use gpui::{
    Anchor, AnyElement, App, Bounds, FontWeight, InteractiveElement as _, IntoElement,
    MouseDownEvent, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, anchored, canvas, deferred, div, point, prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, h_flex, v_flex};

use crate::appearance::{self, Appearance};
use crate::inbox::{org_id, org_name};
use crate::issues::Issues;
use crate::repos::Repos;
use crate::sidebar::Sidebar;
use crate::ui::{self, Button, ButtonKind, TextExt as _};

/// An org the app knows of, as its repositories name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Org {
    pub host: String,
    /// The first segment of its repositories' owner.
    pub owner: String,
}

impl Org {
    /// Its key: `host/org`, lowercased.
    #[must_use]
    pub fn id(&self) -> String {
        org_id(&self.host, &self.owner)
    }
}

/// The focused orgs, as the settings hold them: lowercased `host/owner`s,
/// sorted. Empty focuses none, and every repository shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus(Vec<String>);

impl Focus {
    /// The focus the settings hold now.
    #[must_use]
    pub fn current(cx: &App) -> Self {
        Self(
            cx.try_global::<Appearance>()
                .map(|state| state.settings.focused_orgs.clone())
                .unwrap_or_default(),
        )
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The focused orgs' keys.
    #[must_use]
    pub fn ids(&self) -> &[String] {
        &self.0
    }

    /// Whether the org keyed `id` ([`org_id`]) is focused.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.0.binary_search_by(|org| org.as_str().cmp(id)).is_ok()
    }

    /// Whether `repo` shows: nothing is focused, or its org is.
    #[must_use]
    pub fn shows(&self, repo: &RepoRef) -> bool {
        self.is_empty() || self.contains(&org_id(&repo.host, &repo.owner))
    }

    /// What the picker's button says: "All orgs", the one focused owner,
    /// or the first and how many more ("acme +1"). Owners are named as
    /// `known` spells them.
    #[must_use]
    pub fn label(&self, known: &[Org]) -> String {
        let Some(first) = self.0.first() else {
            return "All orgs".to_owned();
        };
        let owner = known
            .iter()
            .find(|org| org.id() == *first)
            .map(|org| org.owner.clone())
            .or_else(|| first.split_once('/').map(|(_, owner)| owner.to_owned()))
            .unwrap_or_else(|| first.clone());
        match self.0.len() {
            1 => owner,
            n => format!("{owner} +{}", n - 1),
        }
    }
}

/// Every org the app knows of, from the repositories the Repos view
/// lists, each once, by host and then by owner.
#[must_use]
pub fn known(cx: &App) -> Vec<Org> {
    let Some(repos) = Repos::try_global(cx) else {
        return Vec::new();
    };
    let mut orgs: Vec<Org> = Vec::new();
    for repo in repos.read(cx).known(cx) {
        let org = Org {
            owner: org_name(&repo.owner).to_owned(),
            host: repo.host,
        };
        if !orgs.iter().any(|known| known.id() == org.id()) {
            orgs.push(org);
        }
    }
    orgs.sort_by_cached_key(|org| (org.host.to_lowercase(), org.owner.to_lowercase()));
    orgs
}

/// Focuses `orgs` (keys as [`org_id`] makes them) in place of the focus
/// before, and saves that in the settings.
pub fn set(orgs: Vec<String>, cx: &mut App) {
    let mut orgs: Vec<String> = orgs.into_iter().map(|org| org.to_lowercase()).collect();
    orgs.sort();
    orgs.dedup();
    if cx
        .try_global::<Appearance>()
        .is_none_or(|state| state.settings.focused_orgs == orgs)
    {
        return;
    }
    appearance::update_quiet(cx, move |settings| settings.focused_orgs = orgs);
    redraw(cx);
}

/// Focuses the org of `owner` on `host` alone.
pub fn focus_only(host: &str, owner: &str, cx: &mut App) {
    set(vec![org_id(host, owner)], cx);
}

/// Adds the org keyed `id` to the focus, or takes it out.
pub fn toggle(id: &str, cx: &mut App) {
    let mut orgs = Focus::current(cx).0;
    match orgs.iter().position(|org| org == id) {
        Some(at) => {
            orgs.remove(at);
        }
        None => orgs.push(id.to_owned()),
    }
    set(orgs, cx);
}

/// Drops the focus: every repository shows again.
pub fn clear(cx: &mut App) {
    set(Vec::new(), cx);
}

/// The views draw from the settings, which nothing observes: each is told
/// to draw again.
fn redraw(cx: &mut App) {
    if let Some(sidebar) = Sidebar::try_global(cx) {
        sidebar.update(cx, |_, cx| cx.notify());
    }
    if let Some(issues) = Issues::try_global(cx) {
        issues.update(cx, |_, cx| cx.notify());
    }
    if let Some(repos) = Repos::try_global(cx) {
        repos.update(cx, |_, cx| cx.notify());
    }
    cx.refresh_windows();
}

/// A right-click menu's items for the org of `owner` on `host`: focus it
/// alone, and clear the focus while there is one.
pub(crate) fn menu(menu: PopupMenu, host: &str, owner: &str, cx: &App) -> PopupMenu {
    let owner = org_name(owner);
    let (focus_host, focus_owner) = (host.to_owned(), owner.to_owned());
    let menu = menu.item(
        PopupMenuItem::new(format!("Focus org {owner}"))
            .on_click(move |_, _, cx| focus_only(&focus_host, &focus_owner, cx)),
    );
    if Focus::current(cx).is_empty() {
        return menu;
    }
    menu.item(PopupMenuItem::new("Clear org focus").on_click(|_, _, cx| clear(cx)))
}

/// A repository's right-click menu: open it on its forge, then focus its
/// org.
pub(crate) fn repo_menu(menu: PopupMenu, repo: &RepoRef, cx: &App) -> PopupMenu {
    let menu = crate::inbox::forge_menu(menu, repo);
    self::menu(menu, &repo.host, &repo.owner, cx)
}

/// What an emptied view shows when the focus hides all it holds: which
/// `things` are hidden, and a button that clears the focus. `id` names the
/// button.
pub(crate) fn hidden_note(id: &'static str, things: &str, cx: &App) -> AnyElement {
    let t = ui::theme(cx);
    v_flex()
        .debug_selector(move || format!("{id}-note"))
        .size_full()
        .p(px(16.0))
        .gap(px(8.0))
        .items_center()
        .justify_center()
        .text_color(t.colors.text_muted)
        .child(
            div()
                .text_center()
                .child(format!("The org focus hides every {things}")),
        )
        .child(
            Button::new(id, "Clear org focus", ButtonKind::Secondary)
                .on_click(|_, _, cx| clear(cx)),
        )
        .into_any_element()
}

/// The title bar's org picker: a button saying what is focused, with a
/// clear button while something is, and while `open` a list of every org
/// the app knows of under its host, each checked when focused. A click on
/// a row focuses its org or drops it, keeping the list open; `toggle_open`
/// opens or closes it, `close` closes it on a press outside it and the
/// button, whose bounds `button` keeps from frame to frame.
pub fn picker(
    open: bool,
    button: &Rc<Cell<Bounds<Pixels>>>,
    toggle_open: impl Fn(&mut Window, &mut App) + 'static,
    close: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = ui::theme(cx);
    let c = &t.colors;
    let hover = c.hover;
    let focus = Focus::current(cx);
    let known = known(cx);
    let recorded = button.clone();
    let clear_button = (!focus.is_empty()).then(|| {
        div()
            .id("org-focus-clear")
            .debug_selector(|| "org-focus-clear".into())
            .flex_none()
            .size(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius.sm)
            .cursor_pointer()
            .occlude()
            .hover(move |s| s.bg(hover))
            .on_click(|_, _, cx| {
                // The button under it must not open the list too.
                cx.stop_propagation();
                clear(cx);
            })
            .child(
                Icon::new(IconName::Close)
                    .size(px(12.0))
                    .text_color(c.text_muted),
            )
    });
    let trigger = ui::secondary_style(h_flex().id("org-focus"), cx)
        .debug_selector(|| "org-focus".into())
        .max_w(px(220.0))
        .pl(px(8.0))
        .pr(px(4.0))
        .gap(px(6.0))
        .small(&t)
        .cursor_pointer()
        .occlude()
        .when(open, |el| el.bg(c.selected))
        .on_click(move |_, window, cx| toggle_open(window, cx))
        .child(
            Icon::new(IconName::Users)
                .size(px(13.0))
                .text_color(c.text_muted),
        )
        .child(
            div()
                .debug_selector(|| "org-focus-label".into())
                .min_w_0()
                .truncate()
                .text_color(if focus.is_empty() {
                    c.text_secondary
                } else {
                    c.text
                })
                .child(focus.label(&known)),
        )
        .children(clear_button)
        .child(
            Icon::new(IconName::ChevronDown)
                .size(px(12.0))
                .text_color(c.text_muted),
        )
        .child(
            canvas(
                move |bounds, window, _| {
                    // The list hangs from where the button is now.
                    if recorded.replace(bounds) != bounds && open {
                        window.refresh();
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );
    let control = button.get();
    let list = open.then(|| {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut host: Option<&str> = None;
        for org in &known {
            if !host.is_some_and(|host| host.eq_ignore_ascii_case(&org.host)) {
                host = Some(&org.host);
                rows.push(
                    div()
                        .px(px(6.0))
                        .pt(px(if rows.is_empty() { 2.0 } else { 8.0 }))
                        .pb(px(2.0))
                        .tiny(&t)
                        .text_color(c.text_faint)
                        .child(org.host.clone())
                        .into_any_element(),
                );
            }
            let id = org.id();
            let on = focus.contains(&id);
            let selector = format!("org-pick-{id}");
            rows.push(
                h_flex()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .px(px(6.0))
                    .py(px(4.0))
                    .gap(px(6.0))
                    .items_center()
                    .rounded(t.radius.sm)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, _, cx| toggle(&id, cx))
                    .child(div().size(px(14.0)).flex_none().when(on, |el| {
                        el.child(
                            Icon::new(IconName::Check)
                                .size(px(14.0))
                                .text_color(c.accent_fg),
                        )
                    }))
                    .child(
                        Icon::new(IconName::Users)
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
                            .child(org.owner.clone()),
                    )
                    .into_any_element(),
            );
        }
        if rows.is_empty() {
            rows.push(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .text_color(c.text_muted)
                    .child("No orgs yet: add a forge or a repository to the config")
                    .into_any_element(),
            );
        }
        let close_outside = move |event: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            // A press on the button toggles the list itself.
            if !control.contains(&event.position) {
                close(window, cx);
            }
        };
        deferred(
            anchored()
                .attach(control, Anchor::BottomLeft)
                .offset(point(px(0.0), px(4.0)))
                .child(
                    v_flex()
                        .id("org-picker")
                        .debug_selector(|| "org-picker".into())
                        .occlude()
                        .w(px(260.0))
                        .max_h(px(360.0))
                        .p(px(6.0))
                        .rounded(t.radius.lg)
                        .border_1()
                        .border_color(c.border_strong)
                        .bg(c.surface_menu)
                        .small(&t)
                        .on_mouse_down_out(close_outside)
                        .child(
                            v_flex()
                                .id("org-picker-list")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .children(rows),
                        ),
                ),
        )
        .with_priority(1)
    });
    h_flex()
        .flex_none()
        .child(trigger.relative())
        .children(list)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org(host: &str, owner: &str) -> Org {
        Org {
            host: host.into(),
            owner: owner.into(),
        }
    }

    #[test]
    fn the_focus_shows_its_orgs_alone_ignoring_case() {
        let none = Focus::default();
        let api = RepoRef::new("github.com", "Acme", "api");
        let web = RepoRef::new("gitlab.com", "acme", "web");
        assert!(none.shows(&api) && none.shows(&web), "no focus shows all");
        let focus = Focus(vec!["github.com/acme".into()]);
        assert!(focus.shows(&api));
        assert!(!focus.shows(&web), "the same owner on another host");
    }

    #[test]
    fn the_label_names_the_first_org_and_counts_the_rest() {
        let known = [org("github.com", "Acme"), org("gitlab.com", "cora")];
        assert_eq!(Focus::default().label(&known), "All orgs");
        assert_eq!(Focus(vec!["github.com/acme".into()]).label(&known), "Acme");
        assert_eq!(
            Focus(vec!["github.com/acme".into(), "gitlab.com/cora".into()]).label(&known),
            "Acme +1"
        );
        assert_eq!(
            Focus(vec!["example.com/gone".into()]).label(&known),
            "gone",
            "an org no longer known is named by its key"
        );
    }
}
