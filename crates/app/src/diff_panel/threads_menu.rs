//! The header's "N open threads" chip and its menu: one entry per open
//! thread in diff order, each jumping to its card the way `]t` does. A thread
//! on a file this diff does not have is listed, disabled.

use diff::Anchor;
use forge::model::{Thread, ThreadId};
use gpui::{
    AnyElement, App, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, div, px,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};

use super::drafts_menu::{excerpt, row};
use crate::session::Session;
use crate::threads::{Placement, ThreadCards, line_label};
use crate::ui::{self, MenuTrigger};

/// One open thread as its menu entry shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThreadEntry {
    pub id: ThreadId,
    /// Where it is: `src/a.rs  line 31`.
    pub place: SharedString,
    /// Who started it and the first line of what they wrote.
    pub excerpt: SharedString,
    /// Its card is in the diff, so the entry can jump to it.
    pub shown: bool,
}

/// Whether `thread` is counted and listed: on code, and not resolved.
pub(crate) fn is_open(thread: &Thread) -> bool {
    thread.anchor.is_some() && !thread.is_resolved()
}

/// The open threads, in the order the diff shows them.
pub(crate) fn entries(cards: &ThreadCards) -> Vec<ThreadEntry> {
    let threads = cards.threads();
    diff_order(threads, cards.placements())
        .into_iter()
        .map(|ix| {
            let thread = &threads[ix];
            ThreadEntry {
                id: thread.id.clone(),
                place: place(thread),
                excerpt: first_comment(thread),
                shown: cards.block_of(ix).is_some(),
            }
        })
        .collect()
}

/// The indexes of the open threads by file in diff order, then line; the
/// ones on files the diff does not have go last, by path and line.
fn diff_order(threads: &[Thread], placements: &[Placement]) -> Vec<usize> {
    let mut open: Vec<_> = threads
        .iter()
        .enumerate()
        .filter(|(_, thread)| is_open(thread))
        .map(|(ix, thread)| {
            let placed = placements.iter().find(|p| p.thread == ix);
            let file = placed.map_or(u32::MAX, |p| p.anchor.file().0);
            let line = match placed.map(|p| p.anchor) {
                Some(Anchor::Line { line, .. }) => line + 1,
                Some(Anchor::FileTop { .. }) => 0,
                None => thread
                    .anchor
                    .as_ref()
                    .and_then(|anchor| anchor.best_position())
                    .map_or(0, |position| position.line.line),
            };
            let path = match placed {
                Some(_) => "",
                None => thread.anchor.as_ref().map_or("", |a| a.path.as_str()),
            };
            ((file, path, line), ix)
        })
        .collect();
    open.sort_by(|a, b| a.0.cmp(&b.0));
    open.into_iter().map(|(_, ix)| ix).collect()
}

/// `src/a.rs  line 31`, marked when the thread is outdated.
fn place(thread: &Thread) -> SharedString {
    let path = thread
        .anchor
        .as_ref()
        .map_or("", |anchor| anchor.path.as_str());
    let mut place = match line_label(thread) {
        Some(line) => format!("{path}  {line}"),
        None => path.to_owned(),
    };
    if thread.outdated {
        place.push_str("  (outdated)");
    }
    place.into()
}

/// `login: first line`, cut short.
fn first_comment(thread: &Thread) -> SharedString {
    let Some(first) = thread.comments.first() else {
        return SharedString::default();
    };
    excerpt(&format!(
        "{}: {}",
        first.author.login,
        first_line(&first.body)
    ))
}

fn first_line(body: &str) -> &str {
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// The "N open threads" chip. A click, or Enter or Space while it has the
/// focus, opens the menu of open threads; picking one scrolls the diff to it
/// and Back returns.
pub(super) fn chip(
    count: usize,
    focus: &FocusHandle,
    cards: Entity<ThreadCards>,
    session: Entity<Session>,
    cx: &App,
) -> AnyElement {
    let t = ui::theme(cx);
    let c = &t.colors;
    let label = format!("{count} open thread{}", if count == 1 { "" } else { "s" });
    let ring = c.focus;
    let base = div()
        .id("threads-chip")
        .debug_selector(|| "threads-chip".into())
        .flex_none()
        // A ring in the bar's color, the focus color while it has the focus.
        .border_1()
        .border_color(c.surface)
        .rounded(t.radius.md)
        .cursor_pointer()
        .track_focus(focus)
        .focus_visible(move |s| s.border_color(ring))
        .child(ui::chip(cx, label, c.info));
    MenuTrigger::new(base)
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, cx| {
            let menu = menu.min_w(px(240.0)).max_w(px(420.0));
            entries(cards.read(cx))
                .into_iter()
                .enumerate()
                .fold(menu, |menu, (ix, entry)| {
                    let session = session.clone();
                    let ThreadEntry {
                        id,
                        place,
                        excerpt,
                        shown,
                    } = entry;
                    let selector = SharedString::from(format!("thread-entry-{ix}"));
                    menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            row(selector.clone(), &place, &excerpt, cx)
                        })
                        .disabled(!shown)
                        .on_click(move |_, _, cx| {
                            let id = id.clone();
                            session.update(cx, |session, cx| session.jump_to_thread(id, true, cx));
                        }),
                    )
                })
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use diff::{FileIx, Side};
    use forge::model::{LineRef, Position, Resolution};

    use super::*;

    fn thread(path: &str, line: u32) -> Thread {
        Thread {
            id: ThreadId::new(format!("{path}:{line}")),
            anchor: Some(forge::model::Anchor {
                path: path.into(),
                old_path: None,
                position: Some(Position {
                    line: LineRef {
                        side: forge::model::Side::New,
                        line,
                    },
                    start: None,
                    commit: None,
                }),
                original: None,
            }),
            resolution: Resolution::Unresolved,
            outdated: false,
            comments: Vec::new(),
        }
    }

    fn at(thread: usize, file: u32, line: Option<u32>) -> Placement {
        let file = FileIx(file);
        Placement {
            thread,
            anchor: match line {
                Some(line) => Anchor::Line {
                    file,
                    side: Side::New,
                    line: line - 1,
                },
                None => Anchor::FileTop { file },
            },
            first_line: None,
            outdated_group: line.is_none(),
        }
    }

    #[test]
    fn threads_are_listed_in_diff_order() {
        let mut resolved = thread("b.rs", 1);
        resolved.resolution = Resolution::Resolved { by: None };
        // As the forge lists them: newest first, across files.
        let threads = [
            thread("b.rs", 40),
            thread("gone.rs", 9),
            thread("a.rs", 12),
            resolved,
            thread("b.rs", 3),
            thread("a.rs", 7),
            thread("b.rs", 20),
            thread("also-gone.rs", 2),
        ];
        // b.rs comes before a.rs in the diff; the b.rs line 20 thread is
        // outdated, at the top of its file.
        let placements = [
            at(0, 0, Some(40)),
            at(2, 1, Some(12)),
            at(3, 0, Some(1)),
            at(4, 0, Some(3)),
            at(5, 1, Some(7)),
            at(6, 0, None),
        ];
        assert_eq!(diff_order(&threads, &placements), [6, 4, 0, 5, 2, 7, 1]);
    }
}
