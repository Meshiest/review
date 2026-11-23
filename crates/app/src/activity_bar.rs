//! The activity bar: a strip down the window's left edge, outside the dock,
//! that picks what the sidebar shows (Merges: the inbox and the focused
//! pull request; Issues: the issue inbox; Repos: the repositories, each
//! opening a tab that browses it; Remotes: the workspaces and the machines)
//! and opens the settings from its foot. The picked view has an
//! accent edge while the sidebar is open; a click on it hides or shows the
//! sidebar, as Ctrl+B does.

use gpui::{
    Action, AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, Window, actions, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::Tooltip, v_flex};

use crate::shell::{self, OpenSettings, Shell};
use crate::sidebar_panels::View;
use crate::ui::{self, TextExt as _};

actions!(
    activity_bar,
    [
        /// `Ctrl+Shift+M`: the sidebar shows Merges; when it does already,
        /// hides or shows it.
        ShowMerges,
        /// `Ctrl+Shift+I`: the sidebar shows Issues, the same way.
        ShowIssues,
        /// `Ctrl+Shift+E`: the sidebar shows Repos, the same way.
        ShowRepos,
        /// `Ctrl+Shift+R`: the sidebar shows Remotes, the same way.
        ShowRemotes
    ]
);

/// How wide the bar is, and how tall each of its buttons.
pub const WIDTH: f32 = 44.0;
const ICON: f32 = 20.0;
/// The selected view's accent edge.
const EDGE: f32 = 2.0;
/// A count over this reads as this and a plus.
const BADGE_MAX: usize = 99;

impl View {
    fn icon(self) -> IconName {
        match self {
            Self::Merges => IconName::GitPullRequest,
            Self::Issues => IconName::CircleDot,
            Self::Repos => IconName::BookMarked,
            Self::Remotes => IconName::Server,
        }
    }

    fn selector(self) -> &'static str {
        match self {
            Self::Merges => "activity-merges",
            Self::Issues => "activity-issues",
            Self::Repos => "activity-repos",
            Self::Remotes => "activity-remotes",
        }
    }

    fn action(self) -> Box<dyn Action> {
        match self {
            Self::Merges => Box::new(ShowMerges),
            Self::Issues => Box::new(ShowIssues),
            Self::Repos => Box::new(ShowRepos),
            Self::Remotes => Box::new(ShowRemotes),
        }
    }
}

/// What the bar draws: the view shown, whether the sidebar is open (the
/// accent edge marks the view only then), how many inbox pull requests
/// wait on the user's review (Merges' badge, none at 0) and how many open
/// issues are assigned to them (Issues' badge).
pub struct Bar {
    pub view: View,
    pub open: bool,
    pub awaiting: usize,
    pub assigned: usize,
}

/// A view's count in its corner, capped at [`BADGE_MAX`]. Its text is
/// `{selector}:{count}` to a test.
fn badge(selector: &'static str, count: usize, cx: &Context<Shell>) -> gpui::Div {
    let t = ui::theme(cx);
    let c = &t.colors;
    let count = if count > BADGE_MAX {
        format!("{BADGE_MAX}+")
    } else {
        count.to_string()
    };
    div()
        .debug_selector(move || selector.into())
        .absolute()
        .top(px(5.0))
        .right(px(4.0))
        .min_w(px(16.0))
        .h(px(16.0))
        .px(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(c.accent)
        .text_color(c.accent_text)
        .mono(&t)
        .tiny(&t)
        .child({
            let text = format!("{selector}:{count}");
            div().debug_selector(move || text).child(count)
        })
}

impl Bar {
    pub fn render(self, cx: &mut Context<Shell>) -> AnyElement {
        let t = ui::theme(cx);
        let c = &t.colors;
        let views = View::ALL.map(|view| {
            let badge = match view {
                View::Merges if self.awaiting > 0 => {
                    Some(badge("activity-merges-badge", self.awaiting, cx))
                }
                View::Issues if self.assigned > 0 => {
                    Some(badge("activity-issues-badge", self.assigned, cx))
                }
                _ => None,
            };
            button(
                view.selector(),
                view.icon(),
                self.open && view == self.view,
                view.name(),
                view.action(),
                cx.listener(move |this, _, window, cx| this.show_view(view, window, cx)),
                cx,
            )
            .children(badge)
        });
        let settings = button(
            "activity-settings",
            IconName::Settings,
            false,
            "Settings",
            Box::new(OpenSettings),
            cx.listener(|this, _, window, cx| this.show_settings(window, cx)),
            cx,
        );
        v_flex()
            .id("activity-bar")
            .w(px(WIDTH))
            .h_full()
            .flex_none()
            .bg(c.background)
            .border_r_1()
            .border_color(c.border)
            .children(views)
            .child(div().flex_1())
            .child(settings)
            .into_any_element()
    }
}

/// One of the bar's square buttons: its icon full color when `selected`,
/// with the accent edge on its left, muted otherwise and brighter under the
/// pointer. The tooltip names it and its key.
fn button(
    selector: &'static str,
    icon: IconName,
    selected: bool,
    name: &'static str,
    action: Box<dyn Action>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    cx: &Context<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let t = ui::theme(cx);
    let c = &t.colors;
    let (hover, bright) = (c.hover, c.text);
    div()
        .id(SharedString::from(selector))
        .debug_selector(move || selector.to_owned())
        .relative()
        .w(px(WIDTH))
        .h(px(WIDTH))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(if selected { c.text } else { c.text_muted })
        .hover(move |s| s.bg(hover).text_color(bright))
        .tooltip(move |window, cx| {
            Tooltip::new(name)
                .action(action.as_ref(), Some(shell::KEY_CONTEXT))
                .build(window, cx)
        })
        .on_click(on_click)
        .when(selected, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(EDGE))
                    .bg(c.accent),
            )
        })
        // No color of its own: it takes the button's, which the hover
        // brightens.
        .child(Icon::new(icon).size(px(ICON)))
}
