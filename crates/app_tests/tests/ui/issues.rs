//! The Issues view and an issue's tab, on fixtures: the inbox by section
//! with its badge, an issue opening in the preview tab with its comments,
//! commenting, replying in a GitLab discussion, closing and reopening, the
//! assignee and label pickers, the links in the side column (an issue's,
//! and the issues pull request #41 closes), and `#N` references in #41's
//! description and commit messages opening the issue's tab.

use app::issues::panel::{IssuePanel, tab_selector};
use app::issues::{IssueKey, Issues};
use app::panels::PanelKind;
use app::session::OpenMode;
use app::sidebar_panels::View;
use forge::model::{CloseReason, Issue, IssueNumber, IssueState, RepoRef};
use gpui::{Entity, TestAppContext};
use gpui_kit::component::dock::PanelId;

use crate::harness::{Options, ShellWindow, open_shell};

fn review(number: u64) -> IssueKey {
    IssueKey::new(
        RepoRef::new("forgejo.example.com", "cora", "review"),
        IssueNumber(number),
    )
}

fn api(number: u64) -> IssueKey {
    IssueKey::new(
        RepoRef::new("github.com", "acme", "api"),
        IssueNumber(number),
    )
}

fn web(number: u64) -> IssueKey {
    IssueKey::new(
        RepoRef::new("gitlab.com", "acme", "web"),
        IssueNumber(number),
    )
}

fn issues(shell: &mut ShellWindow) -> Entity<Issues> {
    shell.update(|_, cx| Issues::try_global(cx).expect("the issues are installed"))
}

/// The issue whose tab has the focus.
fn focused(shell: &mut ShellWindow) -> Option<IssueKey> {
    let issues = issues(shell);
    shell.update(|_, cx| issues.read(cx).focused().cloned())
}

/// What the open issue `key` reads as now.
fn issue(shell: &mut ShellWindow, key: &IssueKey) -> Issue {
    let issues = issues(shell);
    shell.update(|_, cx| {
        issues
            .read(cx)
            .get(key)
            .and_then(|open| open.issue.ready().cloned())
            .expect("the issue is open")
    })
}

/// How many comments the open issue `key` shows.
fn comments(shell: &mut ShellWindow, key: &IssueKey) -> usize {
    let issues = issues(shell);
    shell.update(|_, cx| {
        issues
            .read(cx)
            .get(key)
            .and_then(|open| open.threads.ready().cloned())
            .map_or(0, |threads| threads.iter().map(|t| t.comments.len()).sum())
    })
}

/// The dock panel showing `key`, if the dock holds one.
fn panel_of(shell: &mut ShellWindow, key: &IssueKey) -> Option<Entity<IssuePanel>> {
    let issues = issues(shell);
    let dock = shell.dock();
    shell.update(|_, cx| {
        let id = PanelId::from(issues.read(cx).panel_of(key)?);
        dock.read(cx)
            .panel(id)?
            .view()
            .downcast::<IssuePanel>()
            .ok()
    })
}

/// Opens `key` in a permanent tab, as a double click on its row does.
fn open_issue(shell: &mut ShellWindow, key: &IssueKey) {
    let issues = issues(shell);
    shell.update(|_, cx| {
        issues.update(cx, |issues, cx| issues.show(key, OpenMode::Permanent, cx));
    });
    shell.settle();
}

#[gpui::test]
fn the_issues_view_lists_the_fixture_issues_by_section(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    assert!(shell.drawn("activity-issues-badge"), "five assigned to me");
    shell.keys("ctrl-shift-i");
    assert_eq!(shell.read_shell(|shell, _| shell.view()), View::Issues);
    let issues = issues(&mut shell);
    let titles: Vec<String> = shell.update(|_, cx| {
        issues
            .read(cx)
            .inbox()
            .sections
            .iter()
            .map(|section| section.title.to_string())
            .collect()
    });
    assert_eq!(
        titles,
        [
            "Assigned to me",
            "Created by me",
            "Mentioning me",
            "cora/review: open",
            "acme/api: open",
            "acme/web: open",
        ]
    );
    assert!(shell.drawn("issue-section-0"));
    for row in [
        "issue-row-0-review-33",
        "issue-row-0-api-1280",
        "issue-row-0-web-57",
        "issue-row-1-review-36",
        "issue-row-2-api-1290",
    ] {
        assert!(shell.drawn(row), "{row} is listed");
    }
    assert!(
        !shell.drawn("issue-row-3-review-32"),
        "the closed #32 is left out"
    );

    shell.click("issue-section-0");
    assert!(!shell.drawn("issue-row-0-review-33"), "the section folded");
    shell.click("issue-section-0");
    assert!(shell.drawn("issue-row-0-review-33"));

    shell.click("issue-filter");
    shell.type_text("pagination");
    assert!(shell.drawn("issue-row-2-api-1290"));
    assert!(!shell.drawn("issue-row-2-review-37"), "the filter hides it");
    shell.keys("escape");
    assert!(
        shell.drawn("issue-row-2-review-37"),
        "Esc empties the filter"
    );
}

#[gpui::test]
fn clicking_an_issue_opens_it_in_the_preview_tab_with_its_comments(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.keys("ctrl-shift-i");
    shell.click("issue-row-0-review-33");
    let key = review(33);
    assert_eq!(focused(&mut shell), Some(key.clone()));
    let issues = issues(&mut shell);
    assert!(shell.update(|_, cx| issues.read(cx).is_preview(&key)));
    assert!(panel_of(&mut shell, &key).is_some(), "it has a tab");
    assert!(shell.drawn(&tab_selector(&key)));
    assert_eq!(comments(&mut shell, &key), 2);
    assert!(shell.drawn("issue-description"));
    assert!(shell.drawn("issue-state"));

    // Another preview takes the tab's place.
    shell.click("issue-row-0-review-34");
    assert!(
        panel_of(&mut shell, &key).is_none(),
        "the preview was replaced"
    );
    assert_eq!(focused(&mut shell), Some(review(34)));
    shell.click("keep-tab");
    assert!(!shell.update(|_, cx| issues.read(cx).is_preview(&review(34))));
    shell.click("issue-row-0-review-35");
    assert!(
        panel_of(&mut shell, &review(34)).is_some(),
        "a kept tab stays when the next preview opens"
    );
    assert!(panel_of(&mut shell, &review(35)).is_some());
}

#[gpui::test]
fn commenting_adds_a_comment(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = review(36);
    open_issue(&mut shell, &key);
    assert_eq!(comments(&mut shell, &key), 0);
    shell.click("composer-input");
    shell.type_text("Screenshots are in the docs folder now.");
    shell.click_element("composer-send-now");
    assert_eq!(comments(&mut shell, &key), 1, "the comment was added");
    let panel = panel_of(&mut shell, &key).expect("the tab");
    let text = shell.update(|_, cx| {
        panel
            .read(cx)
            .composer(None)
            .map(|composer| composer.read(cx).text(cx))
    });
    assert_eq!(text.as_deref(), Some(""), "a fresh box takes its place");
    let issues = issues(&mut shell);
    assert_eq!(
        shell.update(|_, cx| issues.read(cx).draft(&key, None)),
        "",
        "and the draft is gone"
    );
}

#[gpui::test]
fn a_gitlab_discussion_takes_replies(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = web(57);
    open_issue(&mut shell, &key);
    assert_eq!(comments(&mut shell, &key), 4);
    shell.click_element("issue-reply-fixture-issue-web-57-0");
    shell.type_text("Fixed by the opener stack.");
    shell.keys("ctrl-enter");
    assert_eq!(comments(&mut shell, &key), 5);
    let issues = issues(&mut shell);
    let first = shell.update(|_, cx| {
        issues.read(cx).get(&key).and_then(|open| {
            let threads = open.threads.ready()?;
            Some(threads.first()?.comments.len())
        })
    });
    assert_eq!(first, Some(4), "the reply joined the discussion");
}

#[gpui::test]
fn an_issue_closes_and_reopens(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = review(35);
    open_issue(&mut shell, &key);
    shell.click_element("issue-close");
    assert_eq!(issue(&mut shell, &key).state, IssueState::Closed);
    let issues = issues(&mut shell);
    let listed = |shell: &mut ShellWindow| {
        shell.update(|_, cx| {
            issues
                .read(cx)
                .inbox()
                .issues
                .iter()
                .any(|issue| issue.number == key.number && issue.repo == key.repo)
        })
    };
    assert!(!listed(&mut shell), "a closed issue leaves the inbox");
    shell.click_element("issue-reopen");
    assert_eq!(issue(&mut shell, &key).state, IssueState::Open);
    assert!(listed(&mut shell));

    // GitHub takes a reason.
    let key = api(1284);
    open_issue(&mut shell, &key);
    shell.update(|_, cx| {
        issues.update(cx, |issues, cx| {
            issues.close(&key, Some(CloseReason::NotPlanned), cx);
        });
    });
    shell.settle();
    let closed = issue(&mut shell, &key);
    assert_eq!(closed.close_reason, Some(CloseReason::NotPlanned));
}

#[gpui::test]
fn assignees_and_labels_change_from_the_side_column(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = review(36);
    open_issue(&mut shell, &key);
    assert!(!shell.drawn("side-reviewers"), "an issue has no reviewers");
    shell.click("picker-assignees");
    shell.click_named("pick-assignees-mira");
    let logins = |shell: &mut ShellWindow| -> Vec<String> {
        issue(shell, &key)
            .assignees
            .iter()
            .map(|user| user.login.clone())
            .collect()
    };
    assert_eq!(logins(&mut shell), ["mira"]);
    shell.click_named("pick-assignees-mira");
    assert!(logins(&mut shell).is_empty(), "and off again");

    shell.click("picker-labels");
    shell.type_text("bug");
    shell.click_named("pick-label-bug");
    let labels: Vec<String> = issue(&mut shell, &key)
        .labels
        .iter()
        .map(|label| label.name.clone())
        .collect();
    assert_eq!(labels, ["documentation", "bug"]);
    assert!(shell.drawn("label-bug"));
}

#[gpui::test]
fn a_linked_issue_opens_from_the_side_column(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    open_issue(&mut shell, &review(34));
    assert!(shell.drawn("side-links"));
    assert!(shell.drawn("link-closed-by-41"), "#41 closes it");
    shell.click("link-blocks-36");
    assert_eq!(focused(&mut shell), Some(review(36)));
    assert!(panel_of(&mut shell, &review(36)).is_some());

    // A pull request link opens its Conversation.
    open_issue(&mut shell, &review(34));
    shell.click("link-closed-by-41");
    assert_eq!(shell.focused(), Some(41));
    assert!(shell.panel_of(41, PanelKind::Conversation).is_some());
}

#[gpui::test]
fn the_issues_a_pull_request_closes_are_in_its_side_column(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    assert!(shell.drawn("side-links"));
    assert!(shell.drawn("link-closes-34"));
    assert!(shell.drawn("link-mentioned-33"));
    shell.click("link-closes-34");
    assert_eq!(focused(&mut shell), Some(review(34)));
    assert!(panel_of(&mut shell, &review(34)).is_some());
}

#[gpui::test]
fn a_reference_in_a_description_opens_the_issue(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let session = shell.session();
    let linked = shell.update(|_, cx| {
        let session = session.read(cx);
        let refs = app::references::context_for(session, &key).expect("a context");
        let body = session.pr(&key).expect("open").pr.description.clone();
        app::references::linkify_markdown(&body, &refs).into_owned()
    });
    let url = "https://forgejo.example.com/cora/review/issues/34";
    assert!(linked.contains(&format!("(<{url}>)")), "{linked}");
    assert!(
        linked.contains("(<https://forgejo.example.com/cora/review/pulls/40>)"),
        "a pull request it knows stays one"
    );
    shell.update(|_, cx| app::references::open_link(url, cx));
    shell.settle();
    assert_eq!(focused(&mut shell), Some(review(34)));
    assert!(panel_of(&mut shell, &review(34)).is_some());
    assert_eq!(shell.cx.opened_url(), None, "not in the browser");
    assert_eq!(
        shell.read_shell(|shell, _| shell.view()),
        View::Merges,
        "the sidebar stays on Merges"
    );

    // An issue's own text links the same way: #34 names #41.
    shell.update(|_, cx| {
        app::references::open_link("https://forgejo.example.com/cora/review/issues/41", cx);
    });
    shell.settle();
    assert_eq!(shell.focused(), Some(41), "a pull request opens as one");
}

#[gpui::test]
fn a_reference_in_a_commit_message_opens_the_issue(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let session = shell.session();
    let short = shell.update(|_, cx| {
        let open = session.read(cx).pr(&key).expect("open");
        let commits = open.commits.as_ref().expect("fixture commits");
        commits.list[0].short().to_owned()
    });
    shell.click("commits-chip");
    shell.click_named(&format!("ref-{short}-33"));
    assert_eq!(focused(&mut shell), Some(review(33)));
    assert!(panel_of(&mut shell, &review(33)).is_some());
    assert!(
        shell.read_shell(|shell, cx| shell.is_sidebar_open(cx)),
        "the sidebar is left as it was"
    );
    let shown = shell.update(|_, cx| {
        session
            .read(cx)
            .pr(&key)
            .and_then(|open| open.shown_commit().cloned())
    });
    assert_eq!(shown, None, "the click did not open the commit");
}

#[gpui::test]
fn find_searches_the_issue(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let key = review(33);
    open_issue(&mut shell, &key);
    shell.click("issue-description");
    shell.keys("ctrl-f");
    let panel = panel_of(&mut shell, &key).expect("the tab");
    assert!(shell.update(|_, cx| panel.read(cx).is_find_open()));
    shell.type_text("150%");
    shell.keys("escape");
    assert!(!shell.update(|_, cx| panel.read(cx).is_find_open()));
}
