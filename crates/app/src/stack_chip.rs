//! The stack chip of a pull request's header, as GitHub draws it: "k/n"
//! with a stack icon beside the state chip, for a pull request in a stack
//! of two or more. A click opens the stack top first: each pull request's
//! state, title, number and head branch, the open one marked, one known to
//! conflict with its base marked so, and the branch the bottom one merges
//! into last. Clicking another one opens it as an inbox row does.

use std::rc::Rc;

use forge::model::PrState;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, FontWeight, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, anchored, deferred, div, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};

use crate::model::PrKey;
use crate::panels::PanelKind;
use crate::session::{OpenMode, OpenPr};
use crate::sidebar::Sidebar;
use crate::ui::{self, TextExt as _};

/// The state's icon and color, as the stack lists it.
fn state_icon(state: PrState, c: &theme::Colors) -> (IconName, gpui::Hsla) {
    match state {
        PrState::Open => (IconName::GitPullRequest, c.ok),
        PrState::Draft => (IconName::GitPullRequestDraft, c.text_muted),
        PrState::Merged => (IconName::GitMerge, c.accent_fg),
        PrState::Closed => (IconName::GitPullRequestClosed, c.danger),
    }
}

/// The chip, with the stack under it while `shown`; `None` for a pull
/// request that is not stacked. `show` opens (`true`) and closes the list:
/// a click on the chip flips it, a click outside or on an entry closes it.
pub fn chip(
    open: &OpenPr,
    shown: bool,
    show: impl Fn(bool, &mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let stack = &open.stack;
    let at = stack.position(&open.key)?;
    let count = stack.members.len();
    if count < 2 {
        return None;
    }
    let t = ui::theme(cx);
    let c = &t.colors;
    let show = Rc::new(show);
    let on_chip = show.clone();
    let label = format!("{}/{count}", at + 1);
    let button = div()
        .id("stack-chip")
        .debug_selector(|| "stack-chip".into())
        .flex_none()
        .cursor_pointer()
        .rounded(t.radius.sm)
        // On press, as the list's click-outside closes it: on release the
        // chip would be the next frame's and open it again.
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            on_chip(!shown, cx);
        })
        .child(
            ui::chip(cx, label, c.info)
                .gap(px(4.0))
                .child(Icon::new(IconName::Layers).size(px(12.0))),
        );
    let popover = shown.then(|| {
        let close = show.clone();
        let close: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| close(false, cx));
        let outside = close.clone();
        deferred(
            anchored().anchor(Anchor::TopLeft).child(
                div()
                    .id("stack-popover")
                    .occlude()
                    .on_mouse_down_out(move |_, _, cx| outside(cx))
                    .mt(px(4.0))
                    .child(list(open, close, cx)),
            ),
        )
        .with_priority(1)
    });
    Some(
        div()
            .relative()
            .flex_none()
            .child(button)
            .children(popover)
            .into_any_element(),
    )
}

/// The stack top first, then the trunk.
fn list(open: &OpenPr, close: Rc<dyn Fn(&mut App)>, cx: &App) -> AnyElement {
    let t = ui::theme(cx);
    let c = &t.colors;
    let hover = c.hover;
    let stack = &open.stack;
    let sigil = open.pr.forge.sigil();
    let title = stack
        .number
        .map_or_else(|| "Stack".to_owned(), |number| format!("Stack #{number}"));
    let rows = stack.members.iter().rev().map(|member| {
        let current = member.key == open.key;
        let (icon, color) = state_icon(member.state, c);
        let number = member.key.number;
        let key = member.key.clone();
        let close = close.clone();
        h_flex()
            .id(gpui::ElementId::Name(
                format!("stack-entry-{number}").into(),
            ))
            .debug_selector(move || format!("stack-entry-{number}"))
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .gap(px(8.0))
            .items_start()
            .rounded(t.radius.sm)
            .cursor_pointer()
            .when(current, |el| el.bg(c.selected))
            .when(!current, |el| el.hover(move |s| s.bg(hover)))
            .on_click(move |_, _, cx| {
                close(cx);
                if !current {
                    open_member(&key, cx);
                }
            })
            .child(
                Icon::new(icon)
                    .size(px(14.0))
                    .text_color(color)
                    .flex_none()
                    .mt(px(1.0)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_color(c.text)
                            .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                            .child(member.title.clone()),
                    )
                    .child(
                        h_flex()
                            .tiny(&t)
                            .gap(px(6.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(c.text_muted)
                                    .child(format!("{sigil}{number} \u{00B7} {}", member.head)),
                            )
                            .when(member.conflicts, |el| {
                                el.child(
                                    h_flex()
                                        .debug_selector(move || {
                                            format!("stack-entry-{number}-conflict")
                                        })
                                        .flex_none()
                                        .gap(px(3.0))
                                        .text_color(c.danger)
                                        .child(Icon::new(IconName::TriangleAlert).size(px(11.0)))
                                        .child("Conflicts"),
                                )
                            }),
                    ),
            )
    });
    let base = h_flex()
        .debug_selector(|| "stack-base".into())
        .px(px(8.0))
        .py(px(6.0))
        .gap(px(8.0))
        .items_center()
        .text_color(c.text_muted)
        .child(
            Icon::new(IconName::GitBranch)
                .size(px(14.0))
                .text_color(c.text_faint),
        )
        .child(div().mono(&t).truncate().child(stack.base.clone()));
    v_flex()
        .debug_selector(|| "stack-popover".into())
        .w(px(360.0))
        .p(px(4.0))
        .rounded(t.radius.lg)
        .border_1()
        .border_color(c.border_strong)
        .bg(c.surface_menu)
        .small(&t)
        .child(
            div()
                .px(px(8.0))
                .py(px(6.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.text)
                .child(title),
        )
        .children(rows)
        .child(base)
        .into_any_element()
}

/// Opens `key` from the stack as a click on its inbox row does: its
/// conversation, in the preview tab.
fn open_member(key: &PrKey, cx: &mut App) {
    let key = key.clone();
    Sidebar::global(cx).update(cx, |sidebar, cx| {
        sidebar.show_row(&key, PanelKind::Conversation, OpenMode::Preview, cx);
    });
}
