//! An issue's tab: its conversation the way a pull request's Conversation
//! panel draws one. The title block stays put over the scrolling body (the
//! description, then the comments in time order, a GitLab discussion's
//! replies under its first comment), the comment box at the foot, Close
//! (with a reason where the forge takes one) or Reopen under the title,
//! and the side column with the assignee and label pickers and the issue's
//! links. `Ctrl+F` finds in it.
//!
//! What the user writes is kept per issue and thread while the app runs.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use chrono::Utc;
use diff_view::Step;
use forge::model::{
    CloseReason, Comment, ForgeKind, Issue, IssueState, ItemKind, ItemState, Thread, ThreadId,
};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::dock::{BasePanel, Panel, PanelInfo, PanelState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{Icon, h_flex, scroll::ScrollableElement as _, v_flex};
use scroll::HandleAutoscroll;
use store::DraftAnchor;
use theme::Theme;

use super::{IssueKey, Issues, OpenIssue};
use crate::composer::{Composer, ComposerEvent, ComposerInit};
use crate::conversation::find::{self, ConversationFind, FindHost};
use crate::conversation::{WIDE, activity_header, byline, comment_card, title_text};
use crate::find::{FindNext, FindPrev, OpenFind};
use crate::lifecycle::Load;
use crate::model::relative_time;
use crate::panels::{close_button, header, tab_label};
use crate::references::RefContext;
use crate::session::Session;
use crate::side_column::{self, SideColumn, item_style};
use crate::threads::{self, Bodies};
use crate::ui::{self, TextExt as _};

/// The name the dock saves an issue's tab under.
pub const ISSUE: &str = "Issue";

pub struct IssuePanel {
    focus: FocusHandle,
    id: EntityId,
    issues: Entity<Issues>,
    key: IssueKey,
    side: Entity<SideColumn>,
    bodies: Bodies,
    scroll: ScrollHandle,
    autoscroll: HandleAutoscroll,
    /// The panel's width at the last paint, and whether the last render
    /// laid it out wide.
    width: Rc<Cell<Pixels>>,
    wide: Rc<Cell<bool>>,
    find: ConversationFind,
    /// The comment box (`None`) and the open reply boxes, by thread.
    composers: HashMap<Option<ThreadId>, Entity<Composer>>,
    /// The boxes whose text is being sent: Ctrl+Enter reaches a composer
    /// both as its key and as its text box's Enter, and sends once.
    sending: HashSet<Option<ThreadId>>,
    _subscriptions: Vec<Subscription>,
}

crate::panels::dock_panel!(@common IssuePanel);

/// The `debug_selector` of an issue tab's title.
#[must_use]
pub fn tab_selector(key: &IssueKey) -> String {
    format!("tab-{}-{}-{ISSUE}", key.repo.name, key.number)
}

impl IssuePanel {
    /// A tab for `key`, which is opened if it is not.
    pub fn new(key: IssueKey, window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let issues = Issues::try_global(cx).expect("the issues are installed");
            let id = cx.entity_id();
            // A tab restored without its issue has nothing to read.
            if !key.repo.host.is_empty() {
                issues.update(cx, |issues, cx| {
                    issues.open(&key, cx);
                    issues.register_panel(id, key.clone());
                });
            }
            let subscriptions = vec![cx.observe(&issues, |_: &mut Self, _, cx| cx.notify())];
            let side = cx.new(|cx| {
                let mut side = SideColumn::new(window, cx);
                side.bind_issue(&key, cx);
                side
            });
            let scroll = ScrollHandle::new();
            Self {
                focus: cx.focus_handle(),
                id,
                issues,
                key,
                side,
                bodies: Bodies::default(),
                autoscroll: HandleAutoscroll::new(scroll.clone()),
                scroll,
                width: Rc::new(Cell::new(px(0.0))),
                wide: Rc::new(Cell::new(false)),
                find: ConversationFind::default(),
                composers: HashMap::new(),
                sending: HashSet::new(),
                _subscriptions: subscriptions,
            }
        })
    }

    #[must_use]
    pub fn key(&self) -> &IssueKey {
        &self.key
    }

    /// The assignees, labels and links column.
    #[must_use]
    pub fn side_column(&self) -> &Entity<SideColumn> {
        &self.side
    }

    /// The comment box (`None`) or the reply box of `thread`, once drawn.
    #[must_use]
    pub fn composer(&self, thread: Option<&ThreadId>) -> Option<&Entity<Composer>> {
        self.composers.get(&thread.cloned())
    }

    pub fn is_find_open(&self) -> bool {
        self.find.is_open()
    }

    /// Whether the side column sat beside the conversation at the last
    /// render.
    pub fn is_wide(&self) -> bool {
        self.wide.get()
    }

    /// The box for a new comment (`None`) or a reply in `thread`, made on
    /// first use from the draft kept for it.
    fn composer_for(
        &mut self,
        thread: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Composer> {
        if let Some(composer) = self.composers.get(&thread) {
            return composer.clone();
        }
        let text = self.issues.read(cx).draft(&self.key, thread.as_ref());
        let anchor = match &thread {
            Some(id) => DraftAnchor::Reply { thread: id.clone() },
            None => DraftAnchor::Conversation,
        };
        let init = ComposerInit {
            anchor,
            text,
            suggestion: None,
            place: None,
            focus: thread.is_some(),
            preview: false,
        };
        let composer = cx.new(|cx| Composer::new(init, window, cx));
        let slot = thread.clone();
        let subscription = cx.subscribe(&composer, move |this, composer, event, cx| {
            this.composer_event(slot.clone(), &composer, event, cx);
        });
        self._subscriptions.push(subscription);
        self.composers.insert(thread, composer.clone());
        composer
    }

    fn composer_event(
        &mut self,
        thread: Option<ThreadId>,
        composer: &Entity<Composer>,
        event: &ComposerEvent,
        cx: &mut Context<Self>,
    ) {
        let key = self.key.clone();
        match event {
            ComposerEvent::Edited(text) => {
                let text = text.clone();
                self.issues
                    .update(cx, |issues, _| issues.set_draft(&key, thread, text));
            }
            ComposerEvent::Submit(_) => {
                if !self.sending.insert(thread.clone()) {
                    return;
                }
                let body = composer.read(cx).text(cx);
                let sent = self.issues.update(cx, |issues, cx| {
                    issues.comment(&key, thread.clone(), body, cx)
                });
                cx.spawn(async move |this, cx| {
                    let sent = sent.await;
                    this.update(cx, |this, cx| {
                        this.sending.remove(&thread);
                        // A fresh, empty box takes its place.
                        if sent {
                            this.composers.remove(&thread);
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            // Esc closes a reply box; the draft stays for its return.
            ComposerEvent::Close => {
                if thread.is_some() {
                    self.composers.remove(&thread);
                    cx.notify();
                }
            }
            ComposerEvent::Discard => {
                self.issues.update(cx, |issues, _| {
                    issues.set_draft(&key, thread.clone(), String::new())
                });
                self.composers.remove(&thread);
                cx.notify();
            }
        }
    }

    /// Opens the reply box of `thread`, with the cursor in it.
    pub fn reply(&mut self, thread: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer_for(Some(thread.clone()), window, cx);
        composer.update(cx, Composer::request_focus);
        cx.notify();
    }

    fn markdown(&mut self, key: &str, text: &str, t: &Theme, cx: &mut App) -> AnyElement {
        let state = self.bodies.get(key, text, cx);
        self.find.drawn(&state);
        let scroll = self.scroll.clone();
        threads::body(&state, t)
            .on_reveal(move |line, window, _| find::reveal_line(&scroll, line, window))
            .into_any_element()
    }

    /// The tab's title: `name#12 Issue`, in italics while it is the preview,
    /// and the close button. A double click keeps it.
    fn tab_title(&self, cx: &App) -> AnyElement {
        let preview = self.issues.read(cx).is_preview(&self.key);
        let selector = tab_selector(&self.key);
        let (issues, key) = (self.issues.clone(), self.key.clone());
        let label = tab_label(div().id("issue-tab-title"))
            .debug_selector(move || selector)
            .cursor_pointer()
            .when(preview, |el| el.italic())
            .on_click(move |event, _, cx| {
                if event.click_count() >= 2 {
                    issues.update(cx, |issues, cx| issues.keep(&key, cx));
                }
            })
            .child(format!("{} {ISSUE}", self.key.label()));
        let close = close_button(self.id, format!("close-{}", tab_selector(&self.key)), cx);
        h_flex()
            .cursor_pointer()
            .gap(px(6.0))
            .items_center()
            .child(label)
            .child(close)
            .into_any_element()
    }

    /// Close (with the forge's reasons) or Reopen, and why the last change
    /// failed.
    fn state_actions(&self, issue: &Issue, open: &OpenIssue, t: &Theme, cx: &App) -> AnyElement {
        let busy = open.changing_state;
        let (issues, key) = (self.issues.clone(), self.key.clone());
        let reasons = self
            .issues
            .read(cx)
            .capabilities(&self.key, cx)
            .issue_close_reasons;
        let button = match issue.state {
            IssueState::Closed => ui::Button::toolbar("issue-reopen", "Reopen issue")
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    issues.update(cx, |issues, cx| issues.reopen(&key, cx));
                })
                .into_any_element(),
            IssueState::Open if reasons => {
                let (menu_issues, menu_key) = (issues.clone(), key.clone());
                ui::SplitButton::new("issue-close", "Close issue")
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        issues.update(cx, |issues, cx| {
                            issues.close(&key, Some(CloseReason::Completed), cx);
                        });
                    })
                    .menu(move |popup, _, _| {
                        let (issues, key) = (menu_issues.clone(), menu_key.clone());
                        popup.item(PopupMenuItem::new("Close as not planned").on_click(
                            move |_, _, cx| {
                                issues.update(cx, |issues, cx| {
                                    issues.close(&key, Some(CloseReason::NotPlanned), cx);
                                });
                            },
                        ))
                    })
                    .into_any_element()
            }
            IssueState::Open => ui::Button::toolbar("issue-close", "Close issue")
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    issues.update(cx, |issues, cx| issues.close(&key, None, cx));
                })
                .into_any_element(),
        };
        h_flex()
            .gap(px(8.0))
            .items_center()
            .child(button)
            .children(open.state_error.clone().map(|error| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .small(t)
                    .text_color(t.colors.danger)
                    .child(error)
            }))
            .into_any_element()
    }

    /// The meta row: the state, who opened it and when, how many comments.
    fn meta(issue: &Issue, threads: usize, t: &Theme, cx: &App) -> AnyElement {
        let c = &t.colors;
        let state = ItemState::from(issue.state);
        let (icon, color) = item_style(t, ItemKind::Issue, state);
        let words = match (issue.state, issue.close_reason) {
            (IssueState::Open, _) => "Open",
            (IssueState::Closed, Some(CloseReason::NotPlanned)) => "Closed as not planned",
            (IssueState::Closed, Some(CloseReason::Duplicate)) => "Closed as a duplicate",
            (IssueState::Closed, _) => "Closed",
        };
        let minutes = (Utc::now() - issue.created_at).num_minutes().max(0);
        let ago = relative_time(u32::try_from(minutes).unwrap_or(u32::MAX));
        h_flex()
            .debug_selector(|| "issue-meta".into())
            .gap(px(8.0))
            .items_center()
            .small(t)
            .text_color(c.text_muted)
            .child(
                ui::chip(cx, words, color)
                    .debug_selector(|| "issue-state".into())
                    .gap(px(4.0))
                    .child(Icon::new(icon).size(px(12.0))),
            )
            .child(ui::avatar(
                cx,
                &issue.repo.host,
                &issue.author,
                ui::avatar::ROW,
            ))
            .child(
                div()
                    .text_color(c.text_secondary)
                    .child(issue.author.login.clone()),
            )
            .child(format!("opened {ago} ago"))
            .child(format!(
                "{threads} comment{}",
                if threads == 1 { "" } else { "s" }
            ))
            .into_any_element()
    }

    /// One thread: a comment card, or on a forge with replies its comments
    /// in one card with a Reply button (or the reply box) at its foot;
    /// `(posting, error)` is how its last reply stands.
    fn thread(
        &mut self,
        thread: &Thread,
        replies: bool,
        (posting, error): (bool, Option<SharedString>),
        window: &mut Window,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host = self.key.repo.host.clone();
        let id = thread.id.clone();
        let selector = format!("issue-thread-{id}");
        if !replies {
            let Some(comment) = thread.comments.first() else {
                return div().into_any_element();
            };
            let body = self.markdown(comment.id.as_str(), &comment.body, t, cx);
            return comment_card(comment, &host, body, t, cx)
                .debug_selector(move || selector)
                .into_any_element();
        }
        let comments: Vec<AnyElement> = thread
            .comments
            .iter()
            .map(|comment| self.reply_row(comment, &host, t, cx))
            .collect();
        let open = self.composers.contains_key(&Some(id.clone()));
        let foot = if open {
            let composer = self.composer_for(Some(id.clone()), window, cx);
            composer.update(cx, |composer, cx| {
                composer.set_status(posting, error.clone(), cx);
            });
            div()
                .pl(px(ui::avatar::CARD + 8.0))
                .child(ui::card(cx).w_full().min_w_0().child(composer))
                .into_any_element()
        } else {
            let me = cx.weak_entity();
            div()
                .pl(px(ui::avatar::CARD + 8.0))
                .child(
                    ui::Button::toolbar(SharedString::from(format!("issue-reply-{id}")), "Reply")
                        .on_click(move |_, window, cx| {
                            me.update(cx, |this, cx| this.reply(&id, window, cx)).ok();
                        }),
                )
                .into_any_element()
        };
        ui::card(cx)
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(10.0))
            .children(comments)
            .child(foot)
            .into_any_element()
    }

    /// A comment inside a thread's card: its byline and body.
    fn reply_row(
        &mut self,
        comment: &Comment,
        host: &str,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = self.markdown(comment.id.as_str(), &comment.body, t, cx);
        let selector = format!("issue-comment-{}", comment.id);
        v_flex()
            .debug_selector(move || selector)
            .gap(px(4.0))
            .child(byline(comment, host, t, cx))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl(px(ui::avatar::CARD + 8.0))
                    .child(body),
            )
            .into_any_element()
    }

    /// What references in the issue's text may point at: its repository,
    /// and the pull requests and repositories the app knows on its host.
    fn refs(&self, forge: ForgeKind, cx: &App) -> RefContext {
        Session::try_global(cx).map_or_else(
            || RefContext::new(forge, self.key.repo.clone()),
            |session| session.read(cx).ref_context_on(forge, &self.key.repo),
        )
    }
}

impl FindHost for IssuePanel {
    fn find_state(&mut self) -> &mut ConversationFind {
        &mut self.find
    }

    fn find_focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// Issue threads never fold.
    fn unfold(&mut self, _: &ThreadId, _: &mut Context<Self>) {}
}

impl BasePanel for IssuePanel {
    fn panel_name(&self) -> &'static str {
        ISSUE
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        let (id, key) = (self.id, self.key.clone());
        self.issues.update(cx, |issues, cx| {
            issues.set_panel_active(id, active);
            if active {
                issues.focus(&key, cx);
            }
        });
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let id = self.id;
        self.issues
            .update(cx, |issues, cx| issues.panel_removed(id, cx));
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState {
            panel_name: ISSUE.to_owned(),
            children: Vec::new(),
            info: PanelInfo::panel(serde_json::json!({
                "repo": self.key.repo,
                "number": self.key.number.0,
            })),
        }
    }
}

impl Panel for IssuePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_title(cx)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// The issue a saved tab was showing, from what [`IssuePanel`] dumps.
#[must_use]
pub fn restore(info: &PanelInfo) -> Option<IssueKey> {
    let PanelInfo::Panel(value) = info else {
        return None;
    };
    let repo = serde_json::from_value(value.get("repo")?.clone()).ok()?;
    let number = value.get("number")?.as_u64()?;
    Some(IssueKey::new(repo, forge::model::IssueNumber(number)))
}

impl Render for IssuePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.find.begin();
        let t = ui::theme(cx);
        let c = &t.colors;
        let root = v_flex()
            .key_context(crate::conversation::KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &OpenFind, window, cx| find::open(this, window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| find::step(this, Step::Next, cx)))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| find::step(this, Step::Prev, cx)))
            .size_full()
            .relative()
            .bg(c.surface)
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                let key = this.key.clone();
                this.issues.update(cx, |issues, cx| issues.focus(&key, cx));
                if !this.focus.contains_focused(window, cx) {
                    window.focus(&this.focus, cx);
                }
            }));
        let issues = self.issues.read(cx);
        let Some(open) = issues.get(&self.key) else {
            return root.child(ui::empty_note(cx, "No issue open"));
        };
        let issue = match &open.issue {
            Load::Ready(issue) => issue.clone(),
            Load::Failed(error) => {
                let note = format!("Could not read {}: {error}", self.key.label());
                return root.child(ui::empty_note(cx, &note));
            }
            Load::Idle | Load::Loading | Load::Unsupported => {
                return root.child(ui::empty_note(cx, "Reading the issue"));
            }
        };
        let forge = open.forge;
        let replies = issues.capabilities(&self.key, cx).issue_thread_replies;
        let threads: Arc<[Thread]> = open.threads.ready().cloned().unwrap_or_default();
        let threads_note = match &open.threads {
            Load::Failed(error) => Some(format!("Comments not read: {error}")),
            Load::Loading | Load::Idle => Some("Reading the comments".to_owned()),
            Load::Unsupported | Load::Ready(_) => None,
        };
        let posting = open.posting.clone();
        let post_error = open.post_error.clone();
        let preview = issues.is_preview(&self.key);
        let actions = self.state_actions(&issue, open, &t, cx);
        let comment_count: usize = threads.iter().map(|t| t.comments.len()).sum();
        let meta = Self::meta(&issue, comment_count, &t, cx);
        let refs = self.refs(forge, cx);
        self.bodies.set_refs(Some(refs));

        let title_block = v_flex()
            .debug_selector(|| "issue-title-block".into())
            .gap(px(8.0))
            .px(px(16.0))
            .pt(px(12.0))
            .pb(px(12.0))
            .border_b_1()
            .border_color(c.border)
            .child(meta)
            .child(title_text(issue.title.clone(), &t))
            .child(actions);
        let description = if issue.body.trim().is_empty() {
            div()
                .text_color(c.text_muted)
                .child("No description provided.")
                .into_any_element()
        } else {
            self.markdown("description", &issue.body, &t, cx)
        };
        let mut ordered: Vec<&Thread> = threads.iter().collect();
        ordered.sort_by_key(|thread| thread.comments.first().map(|c| c.created_at));
        let rendered: Vec<AnyElement> = ordered
            .into_iter()
            .map(|thread| {
                let here = Some(thread.id.clone());
                let busy = posting.as_ref() == Some(&here);
                let error = post_error
                    .as_ref()
                    .filter(|(at, _)| *at == here)
                    .map(|(_, text)| text.clone());
                self.thread(thread, replies, (busy, error), window, &t, cx)
            })
            .collect();
        let composer = self.composer_for(None, window, cx);
        let new_error = post_error
            .as_ref()
            .filter(|(at, _)| at.is_none())
            .map(|(_, text)| text.clone());
        composer.update(cx, |composer, cx| {
            composer.set_status(posting == Some(None), new_error, cx);
        });
        let comment_box = v_flex()
            .debug_selector(|| "issue-comment-box".into())
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(c.text_secondary)
                    .child("Add a comment"),
            )
            .child(ui::card(cx).w_full().min_w_0().child(composer));
        let summary = format!(
            "{comment_count} comment{}",
            if comment_count == 1 { "" } else { "s" }
        );
        let body = v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .gap(px(12.0))
            .p(px(16.0))
            .text_color(c.text)
            .child(
                div()
                    .debug_selector(|| "issue-description".into())
                    .w_full()
                    .min_w_0()
                    .child(description),
            )
            .child(ui::divider(cx))
            .child(activity_header(summary, &t))
            .children(threads_note.map(|note| div().small(&t).text_color(c.text_muted).child(note)))
            .children(rendered)
            .child(div().pt(px(8.0)).child(comment_box));
        find::sync(self, cx);

        let wide = self.width.get() >= px(WIDE);
        self.wide.set(wide);
        let scroll = v_flex()
            .id("issue-scroll")
            .debug_selector(|| "issue-body".into())
            .size_full()
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .when(!wide, |el| {
                el.child(
                    div()
                        .px(px(16.0))
                        .pt(px(12.0))
                        .pb(px(4.0))
                        .border_b_1()
                        .border_color(c.border)
                        .child(self.side.clone()),
                )
            })
            .child(body);
        // The scrollbar over the scrolled element, not in it, where it
        // would scroll away with the conversation.
        let scrolled = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(scroll)
            .vertical_scrollbar(&self.scroll)
            .child(self.autoscroll.overlay(ui::scroll_style(&t).autoscroll))
            .children(self.find.overlay());
        let content = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(scrolled)
            .when(wide, |el| {
                el.child(
                    div()
                        .id("issue-side")
                        .debug_selector(|| "issue-side".into())
                        .w(px(side_column::WIDTH))
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .pt(px(16.0))
                        .pr(px(16.0))
                        .child(self.side.clone()),
                )
            });
        // A width that crosses the line is drawn again in the other layout.
        let (width, laid_wide, me) = (self.width.clone(), self.wide.clone(), cx.entity_id());
        let measure = canvas(
            move |bounds, _, cx| {
                width.set(bounds.size.width);
                if (bounds.size.width >= px(WIDE)) != laid_wide.get() {
                    cx.notify(me);
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let keep = preview.then(|| {
            let (issues, key) = (self.issues.clone(), self.key.clone());
            ui::icon_button(
                cx,
                "keep-tab",
                gpui_kit::assets::IconName::Pin,
                move |_, _, cx| {
                    issues.update(cx, |issues, cx| issues.keep(&key, cx));
                },
            )
            .debug_selector(|| "keep-tab".into())
        });
        let (state_icon, state_color) =
            item_style(&t, ItemKind::Issue, ItemState::from(issue.state));
        root.child(measure)
            .child(header(
                cx,
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .child(div().mono(&t).child(self.key.label()))
                    .children(keep),
                Icon::new(state_icon).size(px(14.0)).text_color(state_color),
            ))
            .child(title_block)
            .child(content)
    }
}
