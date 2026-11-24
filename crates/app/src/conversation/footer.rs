//! The end of the Conversation, as GitHub ends it: after the timeline, the
//! merge box (the pipelines card, see [`super::pipelines`]; whether it can
//! merge, or what blocks it; Merge with its method; for a pull request with
//! others below it in a stack, merging them all with it and how that goes),
//! then the comment box with "Close pull request" on the left and "Comment"
//! on the right.
//! Both scroll with the timeline. The writes go through the same session
//! and composer paths as the header's buttons.

use std::rc::Rc;

use forge::model::{MergeBlocker, PrState};
use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use theme::Theme;

use super::ConversationPanel;
use super::pipelines::{LogTails, Pipelines};
use crate::composer::{Composer, Leading};
use crate::lifecycle::{Action, Load, blocker_label, method_label, stack_label};
use crate::model::PrKey;
use crate::pr_header::{Facts, method_id};
use crate::session::{OpenPr, Session};
use crate::stack_merge::StepState;
use crate::ui::spinner::SpinnerSlots;
use crate::ui::{self, Button, ButtonKind, CI_HEADER, TextExt as _};

/// What the footer shows open, kept on the panel.
#[derive(Clone, Debug, Default)]
pub(super) struct FooterState {
    /// The merge methods under the Merge button.
    pub methods_open: bool,
    /// The merge methods under the stack's merge button.
    pub stack_methods_open: bool,
    /// The action the footer asked for: its confirmation shows here, not
    /// in the header.
    pub asked: Option<Action>,
}

impl ConversationPanel {
    /// Asks for `action` from the footer, which then draws its confirmation.
    fn ask(&mut self, key: &PrKey, action: Action, cx: &mut gpui::Context<Self>) {
        self.footer.asked = Some(action.clone());
        self.footer.methods_open = false;
        self.footer.stack_methods_open = false;
        self.session.update(cx, |session, cx| {
            session.focus(key, cx);
            session.request_action(key, action, cx);
        });
        cx.notify();
    }

    /// Whether the pending confirmation is the footer's to draw; forgets
    /// the footer's request once nothing waits.
    pub(super) fn sync_footer(&mut self, confirm: Option<&Action>) -> bool {
        match confirm {
            Some(pending) => self.footer.asked.as_ref() == Some(pending),
            None => {
                self.footer.asked = None;
                false
            }
        }
    }
}

/// Edits the panel's footer state from a click.
fn edit(panel: &WeakEntity<ConversationPanel>, cx: &mut App, f: impl FnOnce(&mut FooterState)) {
    panel
        .update(cx, |panel, cx| {
            f(&mut panel.footer);
            cx.notify();
        })
        .ok();
}

/// What the footer draws from, read once a render.
pub(super) struct Footer<'a> {
    pub open: &'a OpenPr,
    pub facts: Option<&'a Facts>,
    pub state: &'a FooterState,
    /// The pending confirmation is the footer's.
    pub confirm_here: bool,
    pub panel: WeakEntity<ConversationPanel>,
    pub session: &'a Entity<Session>,
    pub tails: &'a Entity<LogTails>,
    pub spinners: &'a SpinnerSlots,
}

impl Footer<'_> {
    /// The merge box: the pipelines card, mergeability, the Merge button.
    pub fn merge_box(&self, t: &Theme, cx: &App) -> AnyElement {
        let c = &t.colors;
        let mut card = ui::card(cx)
            .debug_selector(|| "merge-box".into())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .small(t)
            .child(
                Pipelines {
                    open: self.open,
                    session: self.session,
                    tails: self.tails,
                    spinners: self.spinners,
                }
                .render(t, cx),
            )
            .child(ui::divider(cx))
            .child(self.mergeability(t));
        if let Some(merge) = self.merge_row(t, cx) {
            card = card.child(ui::divider(cx)).child(merge);
        }
        if let Some(stack) = self.stack_row(t, cx) {
            card = card.child(ui::divider(cx)).child(stack);
        }
        if let Some(progress) = self.stack_progress(t) {
            card = card.child(progress);
        }
        let notice = self
            .facts
            .and_then(|facts| facts.notice.clone())
            .map(|(text, error)| {
                div()
                    .debug_selector(|| "merge-box-notice".into())
                    .px(px(12.0))
                    .pb(px(10.0))
                    .text_color(if error { c.danger } else { c.ok })
                    .child(text)
            });
        let confirm = self
            .facts
            .zip(self.facts.and_then(|facts| facts.confirm.as_ref()))
            .filter(|_| self.confirm_here)
            .map(|(facts, action)| self.confirmation(facts, action, t));
        card.children(notice).children(confirm).into_any_element()
    }

    /// Whether it can merge: no conflicts, or what blocks it.
    fn mergeability(&self, t: &Theme) -> AnyElement {
        let c = &t.colors;
        let conflicts = blocker_label(MergeBlocker::Conflicts);
        let (icon, color, headline, note): (IconName, _, SharedString, Option<SharedString>) =
            match self.facts {
                None => (
                    IconName::CircleDashed,
                    c.text_muted,
                    "Checking whether it can merge".into(),
                    None,
                ),
                Some(facts) => match (facts.state, &facts.mergeable) {
                    (PrState::Merged, _) => {
                        (IconName::CircleCheck, c.accent_fg, "Merged".into(), None)
                    }
                    (PrState::Closed, _) => (
                        IconName::CircleX,
                        c.danger,
                        "Closed without merging".into(),
                        None,
                    ),
                    (_, Load::Ready((true, _, _))) => (
                        IconName::CircleCheck,
                        c.ok,
                        "No conflicts with the base branch".into(),
                        Some("It can be merged".into()),
                    ),
                    (_, Load::Ready((false, reasons, _)))
                        if reasons.iter().any(|reason| reason.as_ref() == conflicts) =>
                    {
                        let rest: Vec<_> = reasons
                            .iter()
                            .filter(|reason| reason.as_ref() != conflicts)
                            .collect();
                        let rest = joined(&rest);
                        (
                            IconName::CircleX,
                            c.danger,
                            "This branch has conflicts that must be resolved".into(),
                            (!rest.is_empty()).then(|| format!("Also: {rest}").into()),
                        )
                    }
                    (_, Load::Ready((false, reasons, _))) => (
                        IconName::TriangleAlert,
                        c.warn,
                        "Merging is blocked".into(),
                        Some(if reasons.is_empty() {
                            "The forge refuses it".into()
                        } else {
                            capitalized(&joined(&reasons.iter().collect::<Vec<_>>())).into()
                        }),
                    ),
                    (_, Load::Idle | Load::Loading) => (
                        IconName::CircleDashed,
                        c.text_muted,
                        "Checking whether it can merge".into(),
                        None,
                    ),
                    (_, Load::Failed(error)) => (
                        IconName::TriangleAlert,
                        c.danger,
                        "Mergeability not read".into(),
                        Some(error.clone()),
                    ),
                    (_, Load::Unsupported) => (
                        IconName::CircleMinus,
                        c.text_muted,
                        "This forge cannot merge from here".into(),
                        None,
                    ),
                },
            };
        h_flex()
            .debug_selector(|| "merge-box-status".into())
            .px(px(12.0))
            .py(px(10.0))
            .gap(px(10.0))
            .items_center()
            .child(
                Icon::new(icon)
                    .size(px(CI_HEADER))
                    .text_color(color)
                    .flex_none(),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text)
                            .child(headline),
                    )
                    .children(note.map(|note| div().text_color(c.text_muted).child(note))),
            )
            .into_any_element()
    }

    /// Merge with its method, while the pull request is open and the forge
    /// merges from here.
    fn merge_row(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        let facts = self.facts?;
        if !facts.caps.merge || !facts.state.is_open() {
            return None;
        }
        let c = &t.colors;
        let disabled = facts.merge_disabled();
        let label = match (&facts.busy, facts.method) {
            (Some(action), _) => format!("{}...", action.label()),
            (None, Some(method)) => method_label(method).to_owned(),
            (None, None) => "Merge".to_owned(),
        };
        let merge = {
            let (panel, key, action) =
                (self.panel.clone(), facts.key.clone(), facts.merge_action());
            Button::new("merge-box-merge", label, ButtonKind::Primary)
                .disabled(disabled.is_some())
                .on_click(move |_, _, cx| {
                    let Some(action) = action.clone() else {
                        return;
                    };
                    panel
                        .update(cx, |panel, cx| panel.ask(&key, action, cx))
                        .ok();
                })
        };
        // The stack's merges are in the list too, so it opens with one method.
        let listed = facts.allowed.len() > 1 || !facts.stack_merges().is_empty();
        let choose = listed.then(|| {
            let panel = self.panel.clone();
            ui::icon_button(
                cx,
                "merge-box-method",
                IconName::ChevronDown,
                move |_, _, cx| {
                    edit(&panel, cx, |state| state.methods_open = !state.methods_open);
                },
            )
            .debug_selector(|| "merge-box-method".into())
        });
        let methods =
            (self.state.methods_open && listed).then(|| self.methods(facts, Methods::Merge, t, cx));
        let why = disabled
            .filter(|_| facts.busy.is_none())
            .map(|why| div().text_color(c.text_muted).child(why));
        Some(
            v_flex()
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(8.0))
                .child(
                    h_flex()
                        .gap(px(6.0))
                        .items_center()
                        .child(merge)
                        .children(choose)
                        .child(div().flex_1()),
                )
                .children(why)
                .children(methods)
                .into_any_element(),
        )
    }

    /// Merge as a stack, when the pull request has others below it in its
    /// stack and the forge can: what it does, and the stack's merge with the
    /// same method choices as Merge.
    fn stack_row(&self, t: &Theme, cx: &App) -> Option<AnyElement> {
        let facts = self.facts?;
        let stack = facts.stack.as_ref()?;
        if !facts.caps.merge || !facts.state.is_open() {
            return None;
        }
        if let Some(action) = facts.stack_merge_action()
            && facts.unsupported(&action).is_some()
        {
            return None;
        }
        let c = &t.colors;
        let disabled = facts.stack_merge_disabled();
        let able = disabled.is_none();
        let count = stack.lines.len();
        let label = match (&facts.busy, facts.method) {
            (Some(Action::MergeStack { .. }), _) => "Merging stack...".to_owned(),
            (_, Some(method)) => stack_label(method, count),
            (_, None) => format!("Merge stack ({count})"),
        };
        let merge = {
            let (panel, key, action) = (
                self.panel.clone(),
                facts.key.clone(),
                facts.stack_merge_action(),
            );
            Button::new("merge-box-merge-stack", label, ButtonKind::Primary)
                .disabled(disabled.is_some())
                .on_click(move |_, _, cx| {
                    let Some(action) = action.clone() else {
                        return;
                    };
                    panel
                        .update(cx, |panel, cx| panel.ask(&key, action, cx))
                        .ok();
                })
        };
        let choose = (facts.allowed.len() > 1).then(|| {
            let panel = self.panel.clone();
            ui::icon_button(
                cx,
                "merge-box-stack-method",
                IconName::ChevronDown,
                move |_, _, cx| {
                    edit(&panel, cx, |state| {
                        state.stack_methods_open = !state.stack_methods_open;
                    });
                },
            )
            .debug_selector(|| "merge-box-stack-method".into())
        });
        let methods = (self.state.stack_methods_open && facts.allowed.len() > 1)
            .then(|| self.methods(facts, Methods::Stack, t, cx));
        let below = stack.below();
        let note = if below == 1 {
            "Merging this pull request will also merge the pull request below it".to_owned()
        } else {
            format!("Merging this pull request will also merge the {below} pull requests below it")
        };
        let headline = if able {
            "Able to merge as a stack"
        } else {
            "Merge as a stack"
        };
        let why = disabled.filter(|_| facts.busy.is_none()).map(|why| {
            div()
                .debug_selector(|| "merge-box-stack-why".into())
                .text_color(c.text_muted)
                .child(why)
        });
        Some(
            v_flex()
                .debug_selector(|| "merge-box-stack".into())
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(8.0))
                .child(
                    h_flex()
                        .gap(px(10.0))
                        .items_center()
                        .child(
                            Icon::new(IconName::Layers)
                                .size(px(CI_HEADER))
                                .text_color(if able { c.ok } else { c.text_muted })
                                .flex_none(),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(c.text)
                                        .child(headline),
                                )
                                .child(div().text_color(c.text_muted).child(note)),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(6.0))
                        .items_center()
                        .child(merge)
                        .children(choose)
                        .child(div().flex_1()),
                )
                .children(why)
                .children(methods)
                .into_any_element(),
        )
    }

    /// The last stack merge, a line per pull request from the bottom: where
    /// it is, merged, or why it stopped.
    fn stack_progress(&self, t: &Theme) -> Option<AnyElement> {
        let facts = self.facts?;
        let progress = facts.stack_progress.as_ref()?;
        let c = &t.colors;
        let sigil = facts.forge.sigil();
        let rows = progress.steps.iter().map(|step| {
            let (icon, color) = match &step.state {
                StepState::Waiting => (IconName::Circle, c.text_faint),
                StepState::Retargeting
                | StepState::Checking
                | StepState::Merging
                | StepState::Queued => (IconName::CircleDashed, c.warn),
                StepState::Merged => (IconName::CircleCheck, c.accent_fg),
                StepState::Failed(_) => (IconName::CircleX, c.danger),
                StepState::NotMerged => (IconName::CircleMinus, c.text_muted),
            };
            let number = step.number;
            h_flex()
                .debug_selector(move || format!("stack-step-{number}"))
                .gap(px(8.0))
                .items_center()
                .min_w_0()
                .child(Icon::new(icon).size(px(12.0)).text_color(color).flex_none())
                .child(
                    div()
                        .mono(t)
                        .flex_none()
                        .text_color(c.text_secondary)
                        .child(format!("{sigil}{number}")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(c.text)
                        .child(step.title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .max_w(px(320.0))
                        .truncate()
                        .text_color(if matches!(step.state, StepState::Failed(_)) {
                            c.danger
                        } else {
                            c.text_muted
                        })
                        .child(step.state.label()),
                )
        });
        Some(
            v_flex()
                .debug_selector(|| "merge-box-stack-progress".into())
                .px(px(12.0))
                .pb(px(10.0))
                .gap(px(4.0))
                .children(rows)
                .into_any_element(),
        )
    }

    /// The methods to choose from; under Merge, then the stack's merges by
    /// each, asked for as the stack button asks.
    fn methods(&self, facts: &Facts, which: Methods, t: &Theme, cx: &App) -> AnyElement {
        let c = &t.colors;
        let hover = c.hover;
        let prefix = which.prefix();
        let rows = facts.allowed.iter().map(|&method| {
            let chosen = facts.method == Some(method);
            let id = format!("{prefix}-method-{}", method_id(method));
            let selector = id.clone();
            let (session, panel, key) =
                (self.session.clone(), self.panel.clone(), facts.key.clone());
            h_flex()
                .id(SharedString::from(id))
                .debug_selector(move || selector)
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .items_center()
                .rounded(t.radius.sm)
                .when(chosen, |el| el.bg(c.selected))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(move |_, _, cx| {
                    session.update(cx, |session, cx| session.set_merge_method(&key, method, cx));
                    edit(&panel, cx, |state| {
                        state.methods_open = false;
                        state.stack_methods_open = false;
                    });
                })
                .child(
                    Icon::new(if chosen {
                        IconName::CircleCheck
                    } else {
                        IconName::Circle
                    })
                    .size(px(12.0))
                    .text_color(c.text_muted),
                )
                .child(div().text_color(c.text).child(method_label(method)))
        });
        let stack = match which {
            Methods::Merge => self.stack_merges(facts, t, cx),
            Methods::Stack => None,
        };
        v_flex()
            .debug_selector(move || format!("{prefix}-methods"))
            .w(px(260.0))
            .p(px(4.0))
            .rounded(t.radius.md)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface_menu)
            .children(rows)
            .children(stack)
            .into_any_element()
    }

    /// The stack's merge by each method, under a rule: each asks for its
    /// confirmation, or all are dimmed with the stack button's reason.
    fn stack_merges(&self, facts: &Facts, t: &Theme, cx: &App) -> Option<AnyElement> {
        let merges = facts.stack_merges();
        if merges.is_empty() {
            return None;
        }
        let c = &t.colors;
        let hover = c.hover;
        let count = facts.stack.as_ref().map_or(0, |stack| stack.lines.len());
        let blocked = facts.stack_merge_disabled();
        let disabled = blocked.is_some();
        let rows = merges.into_iter().map(|(method, action)| {
            let id = format!("merge-box-stack-merge-{}", method_id(method));
            let selector = id.clone();
            let (panel, key) = (self.panel.clone(), facts.key.clone());
            h_flex()
                .id(SharedString::from(id))
                .debug_selector(move || selector)
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(4.0))
                .items_center()
                .rounded(t.radius.sm)
                .when_some(action.filter(|_| !disabled), |el, action| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(move |_, _, cx| {
                            panel
                                .update(cx, |panel, cx| panel.ask(&key, action.clone(), cx))
                                .ok();
                        })
                })
                .child(
                    Icon::new(IconName::Layers)
                        .size(px(12.0))
                        .text_color(if disabled { c.text_faint } else { c.text_muted }),
                )
                .child(
                    div()
                        .text_color(if disabled { c.text_faint } else { c.text })
                        .child(stack_label(method, count)),
                )
        });
        let why = blocked.map(|why| {
            div()
                .debug_selector(|| "merge-box-stack-merge-why".into())
                .px(px(8.0))
                .py(px(2.0))
                .text_color(c.text_muted)
                .child(why)
        });
        Some(
            v_flex()
                .pt(px(4.0))
                .child(div().pb(px(4.0)).child(ui::divider(cx)))
                .children(rows)
                .children(why)
                .into_any_element(),
        )
    }

    /// The confirmation of what the footer asked: the question naming the
    /// pull request and the head, Confirm and Cancel.
    fn confirmation(&self, facts: &Facts, action: &Action, t: &Theme) -> AnyElement {
        let c = &t.colors;
        let danger = matches!(action, Action::Close);
        let (confirm_session, cancel_session) = (self.session.clone(), self.session.clone());
        let (confirm_key, cancel_key) = (facts.key.clone(), facts.key.clone());
        v_flex()
            .debug_selector(|| "merge-box-confirm-card".into())
            .mx(px(12.0))
            .mb(px(10.0))
            .p(px(10.0))
            .gap(px(8.0))
            .rounded(t.radius.md)
            .border_1()
            .border_color(if danger { c.danger } else { c.warn })
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .child(action.question(&facts.key, facts.forge)),
            )
            .child(
                h_flex()
                    .gap(px(8.0))
                    .child(
                        Button::new(
                            "merge-box-confirm",
                            action.label(),
                            if danger {
                                ButtonKind::Danger
                            } else {
                                ButtonKind::Primary
                            },
                        )
                        .on_click(move |_, _, cx| {
                            confirm_session.update(cx, |session, cx| {
                                session.confirm_action(&confirm_key, cx);
                            });
                        }),
                    )
                    .child(
                        Button::new("merge-box-cancel", "Cancel", ButtonKind::Ghost).on_click(
                            move |_, _, cx| {
                                cancel_session.update(cx, |session, cx| {
                                    session.cancel_action(&cancel_key, cx);
                                });
                            },
                        ),
                    ),
            )
            .into_any_element()
    }

    /// The comment box: the Conversation's composer, which carries
    /// [`close_button`] at the start of its buttons.
    pub fn comment_box(&self, composer: &Entity<Composer>, t: &Theme, cx: &App) -> AnyElement {
        v_flex()
            .debug_selector(|| "comment-box".into())
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.colors.text_secondary)
                    .child("Add a comment"),
            )
            .child(ui::card(cx).w_full().min_w_0().child(composer.clone()))
            .into_any_element()
    }
}

/// "Close pull request" (or "Reopen pull request") for the comment box,
/// when the state allows it and the forge does it from here.
pub(super) fn close_button(
    facts: Option<&Facts>,
    panel: &WeakEntity<ConversationPanel>,
) -> Option<Leading> {
    let facts = facts?;
    let action = facts
        .state_actions()
        .into_iter()
        .find(|action| matches!(action, Action::Close | Action::Reopen))
        .filter(|action| facts.unsupported(action).is_none())?;
    let (id, label) = match action {
        Action::Reopen => ("composer-reopen-pr", "Reopen pull request"),
        _ => ("composer-close-pr", "Close pull request"),
    };
    let (panel, key) = (panel.clone(), facts.key.clone());
    Some(Leading {
        id,
        label: label.into(),
        on_click: Rc::new(move |_: &mut Window, cx: &mut App| {
            panel
                .update(cx, |panel, cx| panel.ask(&key, action.clone(), cx))
                .ok();
        }),
    })
}

/// Which merge button a method list hangs under.
#[derive(Clone, Copy)]
enum Methods {
    Merge,
    Stack,
}

impl Methods {
    /// The start of the list's and its rows' selectors.
    fn prefix(self) -> &'static str {
        match self {
            Self::Merge => "merge-box",
            Self::Stack => "merge-box-stack",
        }
    }
}

fn joined(parts: &[&SharedString]) -> String {
    parts
        .iter()
        .map(|part| part.as_ref())
        .collect::<Vec<&str>>()
        .join(", ")
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blockers_read_as_a_sentence() {
        assert_eq!(capitalized("it is a draft"), "It is a draft");
        assert_eq!(capitalized(""), "");
    }
}
