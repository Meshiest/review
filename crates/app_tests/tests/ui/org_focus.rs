//! The org focus: the title bar's picker lists every org by host and checks
//! several, the Merges inbox, the Issues section and the Repositories list
//! then show only the focused orgs' repositories, the clear button shows
//! everything again, a right-click on an org's header or a repository
//! focuses its org alone, and the settings keep the focus.

use std::time::Duration;

use app::appearance::Appearance;
use app::orgs::{self, Focus};
use app::settings::SettingsFile;
use gpui::{MouseButton, TestAppContext};

use crate::harness::{Options, Scratch, ShellWindow, open_shell};

/// The focused orgs, as the settings hold them.
fn focused(shell: &mut ShellWindow) -> Vec<String> {
    shell.update(|_, cx| cx.global::<Appearance>().settings.focused_orgs.clone())
}

/// What the picker's button says.
fn label(shell: &mut ShellWindow) -> String {
    shell.update(|_, cx| Focus::current(cx).label(&orgs::known(cx)))
}

/// A pull request of github.com's acme and one of another org, each with
/// its row drawn in the inbox.
fn drawn_pair(shell: &mut ShellWindow) -> (u64, u64) {
    let session = shell.session();
    let prs: Vec<(String, u64)> = shell.update(|_, cx| {
        let inbox = &session.read(cx).inbox;
        inbox
            .prs
            .iter()
            .map(|pr| {
                let org = app::inbox::org_id(&pr.key.repo.host, &pr.key.repo.owner);
                (org, pr.key.number.0)
            })
            .collect()
    });
    let mut find = |acme: bool| {
        prs.iter()
            .find(|(org, number)| {
                (org == "github.com/acme") == acme && shell.drawn(&format!("inbox-row-{number}"))
            })
            .map(|(_, number)| *number)
            .expect("a drawn row")
    };
    (find(true), find(false))
}

#[gpui::test]
fn the_badges_count_what_the_focus_shows(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let (session, issues) = (
        shell.session(),
        shell
            .update(|_, cx| app::issues::Issues::try_global(cx).expect("the issues are installed")),
    );
    let counts = |shell: &mut ShellWindow| {
        shell.update(|_, cx| {
            let focus = Focus::current(cx);
            (
                session.read(cx).awaiting_review(|repo| focus.shows(repo)),
                issues.read(cx).inbox().assigned(|repo| focus.shows(repo)),
            )
        })
    };
    let (all_reviews, all_issues) = counts(&mut shell);
    assert!(shell.drawn(&format!("activity-merges-badge:{all_reviews}")));
    assert!(shell.drawn(&format!("activity-issues-badge:{all_issues}")));

    shell.update(|_, cx| orgs::set(vec!["forgejo.example.com/cora".to_owned()], cx));
    shell.settle();
    let (reviews, assigned) = counts(&mut shell);
    assert!(
        (reviews, assigned) != (all_reviews, all_issues),
        "the fixtures have work outside cora"
    );
    for (badge, count) in [
        ("activity-merges-badge", reviews),
        ("activity-issues-badge", assigned),
    ] {
        if count == 0 {
            assert!(!shell.drawn(badge), "{badge}: none left");
        } else {
            assert!(shell.drawn(&format!("{badge}:{count}")), "{badge}: {count}");
        }
    }

    shell.update(|_, cx| orgs::clear(cx));
    shell.settle();
    assert!(shell.drawn(&format!("activity-issues-badge:{all_issues}")));
}

/// Right-clicks the element `selector` and picks entry `ix` of the `count`
/// in its menu.
fn menu_pick(shell: &mut ShellWindow, selector: &'static str, ix: usize, count: usize) {
    let at = shell.bounds_of(selector).center();
    shell.click_button_at(at, MouseButton::Right);
    assert!(shell.menu_items().is_some(), "{selector} has a menu");
    shell.click_menu_item(ix, count);
}

#[gpui::test]
fn the_org_picker_focuses_the_views_on_the_checked_orgs(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let (ours, other) = drawn_pair(&mut shell);
    assert_eq!(label(&mut shell), "All orgs");
    assert!(!shell.drawn("org-focus-clear"), "nothing to clear");

    shell.click("org-focus");
    assert!(shell.read_shell(|shell, _| shell.is_org_picker_open()));
    assert!(shell.drawn("org-picker"));
    for org in [
        "forgejo.example.com/cora",
        "github.com/acme",
        "gitlab.com/acme",
    ] {
        assert!(shell.drawn(&format!("org-pick-{org}")), "{org}");
    }
    assert!(
        !shell.drawn("org-pick-gitlab.com/acme/platform"),
        "a subgroup is its group's org"
    );

    shell.click_named("org-pick-github.com/acme");
    assert_eq!(focused(&mut shell), ["github.com/acme"]);
    assert!(
        shell.drawn("org-picker"),
        "the list stays open to check more"
    );
    assert_eq!(label(&mut shell), "acme");
    assert!(shell.drawn(&format!("inbox-row-{ours}")));
    assert!(
        !shell.drawn(&format!("inbox-row-{other}")),
        "another org's pull request is hidden"
    );
    let sidebar = shell.sidebar();
    let note = shell.update(|_, cx| sidebar.read(cx).section_note(0, cx));
    assert!(
        note.contains(" of "),
        "the header counts what shows: {note}"
    );
    let session = shell.session();
    assert!(
        shell.update(|_, cx| session.read(cx).inbox.prs.len() > 1),
        "still read: the focus is display only"
    );

    shell.click_named("org-pick-gitlab.com/acme");
    assert_eq!(focused(&mut shell), ["github.com/acme", "gitlab.com/acme"]);
    assert_eq!(label(&mut shell), "acme +1");
    shell.click_named("org-pick-gitlab.com/acme");
    assert_eq!(focused(&mut shell), ["github.com/acme"], "unchecked again");

    shell.click("org-focus");
    assert!(!shell.drawn("org-picker"), "the button closes the list");

    shell.keys("ctrl-shift-i");
    shell.click("issue-group-by-org");
    assert!(shell.drawn("issue-org-github.com/acme"));
    assert!(!shell.drawn("issue-org-gitlab.com/acme"));
    assert!(!shell.drawn("issue-org-forgejo.example.com/cora"));

    shell.click("activity-repos");
    assert!(shell.drawn("repos-row-github.com/acme/api"));
    assert!(!shell.drawn("repos-row-gitlab.com/acme/web"));
    assert!(!shell.drawn("repos-host-gitlab.com"));

    shell.click("org-focus-clear");
    assert!(focused(&mut shell).is_empty());
    assert_eq!(label(&mut shell), "All orgs");
    assert!(!shell.drawn("org-picker"), "clearing opens no list");
    assert!(
        shell.drawn("repos-row-gitlab.com/acme/web"),
        "everything again"
    );
    assert!(shell.drawn("repos-row-forgejo.example.com/cora/review"));
}

#[gpui::test]
fn a_focus_that_hides_everything_says_so_and_clears(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.update(|_, cx| orgs::set(vec!["example.com/nobody".into()], cx));
    shell.settle();
    assert_eq!(label(&mut shell), "nobody");
    assert!(shell.drawn("inbox-org-focus-clear-note"));
    shell.click_element("inbox-org-focus-clear");
    assert!(focused(&mut shell).is_empty());
    assert!(!shell.drawn("inbox-org-focus-clear-note"));

    shell.update(|_, cx| orgs::set(vec!["example.com/nobody".into()], cx));
    shell.keys("ctrl-shift-i");
    assert!(shell.drawn("issues-org-focus-clear-note"));
    shell.click("activity-repos");
    assert!(shell.drawn("repos-org-focus-clear-note"));
    shell.click_element("repos-org-focus-clear");
    assert!(focused(&mut shell).is_empty());
    assert!(shell.drawn("repos-row-github.com/acme/api"));
}

#[gpui::test]
fn a_right_click_focuses_the_org_of_a_header_or_a_repository(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let (_, other) = drawn_pair(&mut shell);

    // The Merges inbox's repository header: hide, open, focus.
    shell.click("group-by-repo");
    menu_pick(&mut shell, "repo-group-0-api", 2, 3);
    assert_eq!(focused(&mut shell), ["github.com/acme"]);
    assert!(!shell.drawn(&format!("inbox-row-{other}")));

    // An org's header in the Repositories tree, with no focus: focus.
    shell.click("activity-repos");
    shell.click("repos-group-by-org");
    shell.click("org-focus-clear");
    menu_pick(&mut shell, "repos-org-gitlab.com/acme", 0, 1);
    assert_eq!(focused(&mut shell), ["gitlab.com/acme"], "in place of acme");
    assert!(!shell.drawn("repos-row-github.com/acme/api"));

    // A repository row: open, focus, clear.
    menu_pick(
        &mut shell,
        "repos-row-gitlab.com/acme/platform/deploy",
        2,
        3,
    );
    assert!(focused(&mut shell).is_empty(), "Clear org focus");
    menu_pick(
        &mut shell,
        "repos-row-forgejo.example.com/cora/review",
        1,
        2,
    );
    assert_eq!(focused(&mut shell), ["forgejo.example.com/cora"]);

    // An org's header in the Issues tree.
    shell.click("activity-issues");
    shell.click("issue-group-by-org");
    menu_pick(&mut shell, "issue-org-forgejo.example.com/cora", 1, 2);
    assert!(focused(&mut shell).is_empty());
    menu_pick(&mut shell, "issue-org-github.com/acme", 0, 1);
    assert_eq!(focused(&mut shell), ["github.com/acme"]);
    assert!(!shell.drawn("issue-org-gitlab.com/acme"));
}

#[gpui::test]
fn the_focus_is_saved_in_the_settings(first: &mut TestAppContext, next: &mut TestAppContext) {
    let scratch = Scratch::new("org-focus-settings");
    let path = scratch.join("settings.toml");
    let mut shell = open_shell(
        first,
        Options {
            settings: Some(path.clone()),
            ..Options::default()
        },
    );
    shell.click("org-focus");
    shell.click_named("org-pick-gitlab.com/acme");
    shell.advance(Duration::from_secs(1));
    assert_eq!(
        SettingsFile::load(path.clone()).settings.focused_orgs,
        ["gitlab.com/acme"],
        "written to the file"
    );

    let mut restarted = open_shell(
        next,
        Options {
            settings: Some(path),
            ..Options::default()
        },
    );
    assert_eq!(focused(&mut restarted), ["gitlab.com/acme"]);
    assert_eq!(label(&mut restarted), "acme");
    restarted.click("activity-repos");
    assert!(restarted.drawn("repos-row-gitlab.com/acme/web"));
    assert!(!restarted.drawn("repos-row-github.com/acme/api"));
}

#[gpui::test]
fn the_inbox_tab_counts_what_its_sections_list(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let (session, sidebar) = (shell.session(), shell.sidebar());
    // Each pull request of `repo` the sections list, once.
    let listed = |shell: &mut ShellWindow, repo: &str| {
        shell.update(|_, cx| {
            let inbox = &session.read(cx).inbox;
            let mut prs: Vec<usize> = inbox
                .sections
                .iter()
                .flat_map(|section| section.items.iter().copied())
                .filter(|&ix| app::inbox::repo_id(&inbox.prs[ix].key.repo) == repo)
                .collect();
            prs.sort_unstable();
            prs.dedup();
            prs.len()
        })
    };
    let note = |shell: &mut ShellWindow| shell.update(|_, cx| sidebar.read(cx).inbox_shown(cx));

    let focus = vec![
        "forgejo.example.com/cora".to_owned(),
        "github.com/acme".to_owned(),
    ];
    shell.update(|_, cx| orgs::set(focus, cx));
    shell.settle();
    let both = note(&mut shell);
    assert!(shell.drawn(&format!("section-note-Inbox:{both} open")));
    let api = listed(&mut shell, "github.com/acme/api");
    let review = listed(&mut shell, "forgejo.example.com/cora/review");
    assert!(api > 0 && review > 0, "the fixtures list both");
    assert_eq!(both, api + review, "the focused orgs' alone");

    shell.update(|_, cx| {
        sidebar.update(cx, |sidebar, cx| {
            sidebar.set_repo_hidden("github.com/acme/api", true, cx)
        });
    });
    shell.settle();
    assert_eq!(
        note(&mut shell),
        both - api,
        "a hidden repository's are left out"
    );
    assert!(shell.drawn(&format!("section-note-Inbox:{} open", both - api)));
}
