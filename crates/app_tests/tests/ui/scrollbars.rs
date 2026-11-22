//! Scrollbars stay over what they scroll: a sidebar section's (Stack,
//! Threads, Files, Issues, Workspaces, SSH remotes) and the Conversation's
//! are drawn over the scrolled list, not in it, so the thumb follows the
//! scroll position instead of scrolling away with the rows.

use app::panels::PanelKind;
use app::session::OpenMode;
use gpui::TestAppContext;

use crate::harness::{Options, ShellWindow, open_shell};

/// Scrolls `area` down and says where the scrollbar's layer and `row`
/// were before and after.
fn scroll(shell: &mut ShellWindow, area: &'static str, row: &'static str) -> [f32; 4] {
    let center = shell.bounds_of(area).center();
    let (bar, top) = (shell.bounds_of("scrollbar-overlay"), shell.bounds_of(row));
    shell.scroll_at(center, 300.0);
    let (bar_after, top_after) = (shell.bounds_of("scrollbar-overlay"), shell.bounds_of(row));
    [bar, bar_after, top, top_after].map(|bounds| f32::from(bounds.top()))
}

#[gpui::test]
fn a_tall_sections_scrollbar_stays_over_its_list(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.resize(900.0, 420.0);
    shell.keys("ctrl-shift-i");
    let [bar, bar_after, row, row_after] =
        scroll(&mut shell, "section-Issues", "issue-row-0-review-33");
    assert!(row_after < row, "the rows scrolled");
    assert_eq!(bar_after, bar, "the scrollbar did not scroll with them");
}

#[gpui::test]
fn the_conversations_scrollbar_stays_over_it(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.resize(900.0, 420.0);
    shell.keys("ctrl-b");
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let [bar, bar_after, row, row_after] =
        scroll(&mut shell, "conversation-body", "pr-description");
    assert!(row_after < row, "the conversation scrolled");
    assert_eq!(bar_after, bar, "the scrollbar did not scroll with it");
}
