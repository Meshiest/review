//! Relative times ("45m", "reviewed 4d") show the full date and time in the
//! local time zone on hover.

use app::ui::time::full_date;
use gpui::TestAppContext;

use crate::conversation::{open, reveal, threads};
use crate::harness::{Options, open_shell};

#[gpui::test]
fn an_inbox_rows_time_shows_its_full_date_on_hover(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = shell.key(42);
    let session = shell.session();
    let updated = shell.update(|_, cx| {
        let inbox = &session.read(cx).inbox;
        inbox
            .prs
            .iter()
            .find(|pr| pr.key == key)
            .expect("#42")
            .updated_at
    });
    let tip = format!("date-tooltip:{}", full_date(updated));
    assert!(!shell.drawn(&tip), "no tooltip before the hover");
    shell.hover("inbox-age-42");
    assert!(shell.drawn(&tip), "hovering the age shows {tip:?}");
}

#[gpui::test]
fn conversation_bylines_show_their_full_date_on_hover(cx: &mut TestAppContext) {
    let mut shell = open(42, cx);
    let threads = threads(&mut shell);
    let comments: Vec<_> = threads
        .iter()
        .filter(|t| t.anchor.is_none())
        .flat_map(|t| &t.comments)
        .collect();
    let review = comments
        .iter()
        .find(|c| c.verdict.is_some())
        .expect("a review in #42");
    let comment = comments
        .iter()
        .find(|c| c.verdict.is_none() && !c.body.trim().is_empty())
        .expect("a comment in #42");
    for comment in [comment, review] {
        let time = format!("comment-time-{}", comment.id);
        let tip = format!("date-tooltip:{}", full_date(comment.created_at));
        reveal(&mut shell, &time);
        shell.hover(&time);
        assert!(shell.drawn(&tip), "hovering {time} shows {tip:?}");
    }
}
