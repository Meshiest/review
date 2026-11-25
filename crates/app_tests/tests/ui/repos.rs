//! The Repos view and a repository's tab: the repositories by host, with
//! their filter and folds; a click opening the repository's tab (once);
//! its pull requests and issues by state and search words, as each forge
//! lists them; a row opening its pull request or issue; and the live path,
//! where the pages come from the forge.

use std::sync::Arc;

use app::fixtures::Fixtures;
use app::issues::{IssueKey, Issues};
use app::model::{PrKey, RowReview};
use app::panels::PanelKind;
use app::repos::panel::RepoPanel;
use app::repos::{Kind, Repos};
use app::sidebar_panels::View;
use forge::model::{ForgeKind, IssueNumber, ListState, PrNumber, PrState, RepoRef};
use gpui::{Entity, TestAppContext};
use gpui_kit::component::dock::PanelId;

use crate::harness::{
    FakeForge, Options, Scratch, ShellWindow, fake_services, go_live, open_shell,
};

fn api() -> RepoRef {
    RepoRef::new("github.com", "acme", "api")
}

fn review() -> RepoRef {
    RepoRef::new("forgejo.example.com", "cora", "review")
}

fn repos(shell: &mut ShellWindow) -> Entity<Repos> {
    shell.update(|_, cx| Repos::try_global(cx).expect("the repositories are installed"))
}

/// The tab showing `repo`, if the dock holds one.
fn tab(shell: &mut ShellWindow, repo: &RepoRef) -> Option<Entity<RepoPanel>> {
    let repos = repos(shell);
    let dock = shell.dock();
    shell.update(|_, cx| {
        let id = PanelId::from(repos.read(cx).panel_of(repo)?);
        dock.read(cx).panel(id)?.view().downcast::<RepoPanel>().ok()
    })
}

/// The Repos view with `repo`'s tab open, as a click on its row opens it.
fn open_tab(shell: &mut ShellWindow, repo: &RepoRef) -> Entity<RepoPanel> {
    // A click on the view shown hides the sidebar.
    let shown =
        shell.read_shell(|shell, cx| shell.view() == View::Repos && shell.is_sidebar_open(cx));
    if !shown {
        shell.click("activity-repos");
    }
    shell.click_named(&format!("repos-row-{}/{}", repo.host, repo.path()));
    tab(shell, repo).expect("the repository has a tab")
}

/// Which of `numbers` have a row of `kind` drawn now.
fn rows(shell: &mut ShellWindow, kind: &str, numbers: &[u64]) -> Vec<u64> {
    numbers
        .iter()
        .copied()
        .filter(|n| shell.drawn(&format!("repo-{kind}-row-{n}")))
        .collect()
}

const API_OPEN: [u64; 5] = [1288, 1291, 1295, 1297, 1299];
const API_DONE: [u64; 2] = [1279, 1275];

#[gpui::test]
fn the_repos_icon_lists_every_repository_by_host(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.click("activity-repos");
    assert_eq!(shell.read_shell(|shell, _| shell.view()), View::Repos);
    assert!(shell.drawn("section-Repositories"));
    assert!(shell.drawn("repos-list"));
    let repos = repos(&mut shell);
    let known: Vec<String> = shell.update(|_, cx| {
        let repos = repos.read(cx);
        repos
            .known(cx)
            .iter()
            .map(|repo| format!("{}/{}", repo.host, repo.path()))
            .collect()
    });
    assert_eq!(
        known,
        [
            "forgejo.example.com/cora/review",
            "github.com/acme/api",
            "gitlab.com/acme/platform/deploy",
            "gitlab.com/acme/web",
        ],
        "each once, by host"
    );
    for host in ["forgejo.example.com", "github.com", "gitlab.com"] {
        assert!(shell.drawn(&format!("repos-host-{host}")), "{host}");
    }
    let api_row = "repos-row-github.com/acme/api";
    assert!(shell.drawn(api_row));

    shell.click_named("repos-host-github.com");
    assert!(!shell.drawn(api_row), "github.com folded");
    assert!(
        shell.drawn("repos-row-gitlab.com/acme/web"),
        "the others stay"
    );
    shell.click_named("repos-host-github.com");
    assert!(shell.drawn(api_row));

    shell.click("repos-filter");
    shell.type_text("web");
    assert!(shell.drawn("repos-row-gitlab.com/acme/web"));
    assert!(!shell.drawn(api_row), "the filter hides it");
    assert!(!shell.drawn("repos-host-github.com"), "and its host");
    shell.keys("escape");
    assert!(shell.drawn(api_row), "Esc empties the filter");

    // The key shows the view, and again hides the sidebar.
    shell.keys("ctrl-shift-e");
    assert!(!shell.read_shell(|shell, cx| shell.is_sidebar_open(cx)));
    shell.keys("ctrl-shift-e");
    assert!(shell.read_shell(|shell, cx| shell.is_sidebar_open(cx)));
}

#[gpui::test]
fn grouped_by_org_each_host_lists_its_owners_which_fold(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.click("activity-repos");
    let repos = repos(&mut shell);
    let (acme, api_row) = ("repos-org-github.com/acme", "repos-row-github.com/acme/api");
    assert!(!shell.drawn(acme), "flat by default");

    shell.click("repos-group-by-org");
    assert!(
        shell.update(|_, cx| repos.read(cx).saved_ui().group_by_org),
        "saved"
    );
    assert!(shell.drawn(acme));
    assert!(
        shell.drawn("repos-org-gitlab.com/acme"),
        "an owner on each host apart"
    );
    assert!(shell.drawn("repos-org-forgejo.example.com/cora"));
    // A GitLab subgroup is its group's org, its row named below the org.
    assert!(!shell.drawn("repos-org-gitlab.com/acme/platform"));
    let (gitlab_acme, deploy) = (
        shell.bounds_of("repos-org-gitlab.com/acme"),
        shell.bounds_of("repos-row-gitlab.com/acme/platform/deploy"),
    );
    assert!(deploy.top() >= gitlab_acme.bottom(), "under acme");
    let in_acme = shell.update(|_, cx| {
        let repos = Repos::try_global(cx).expect("the repositories are installed");
        let listed = repos.read(cx).listed(cx);
        listed
            .iter()
            .filter(|repo| app::inbox::org_id(&repo.host, &repo.owner) == "gitlab.com/acme")
            .count()
    });
    assert_eq!(in_acme, 2, "web and platform/deploy in one org");
    let (org, row) = (shell.bounds_of(acme), shell.bounds_of(api_row));
    assert!(row.top() >= org.bottom(), "the repository under its owner");
    assert!(row.left() == org.left(), "rows span the section");

    shell.click_named(acme);
    assert!(!shell.drawn(api_row), "the owner folded");
    assert!(
        shell.drawn("repos-row-gitlab.com/acme/web"),
        "the other acme stays"
    );
    assert_eq!(
        shell.update(|_, cx| repos.read(cx).saved_ui().folded_orgs),
        ["github.com/acme"]
    );
    shell.click_named(acme);
    assert!(shell.drawn(api_row));

    shell.click_named(api_row);
    assert!(
        tab(&mut shell, &api()).is_some(),
        "a grouped row opens its tab"
    );

    shell.click("repos-group-by-org");
    assert!(!shell.drawn(acme), "flat again");
    assert!(shell.drawn(api_row));
}

#[gpui::test]
fn clicking_a_repository_opens_its_tab_once(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let panel = open_tab(&mut shell, &api());
    assert!(shell.drawn("tab-repo-acme/api"));
    assert!(shell.drawn("repo-title"));
    let (kind, state) = shell.update(|_, cx| (panel.read(cx).kind(), panel.read(cx).state()));
    assert_eq!((kind, state), (Kind::PullRequests, ListState::Open));
    assert_eq!(rows(&mut shell, "pr", &API_OPEN), API_OPEN, "the open ones");
    assert!(rows(&mut shell, "pr", &API_DONE).is_empty());
    let repos = repos(&mut shell);
    assert_eq!(
        shell.update(|_, cx| repos.read(cx).focused().cloned()),
        Some(api())
    );

    shell.click_named("repos-row-github.com/acme/api");
    let again = tab(&mut shell, &api()).expect("still a tab");
    assert_eq!(
        again.entity_id(),
        panel.entity_id(),
        "the same tab, not a second"
    );
}

#[gpui::test]
fn the_lists_and_states_change_the_rows(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let panel = open_tab(&mut shell, &api());

    // GitHub tells merged pull requests apart from closed ones.
    shell.click("repo-state-merged");
    assert_eq!(rows(&mut shell, "pr", &API_DONE), [1279]);
    assert!(rows(&mut shell, "pr", &API_OPEN).is_empty());
    shell.click("repo-state-closed");
    assert_eq!(rows(&mut shell, "pr", &API_DONE), [1275]);

    // Issues have no merged state; acme/api has no closed issue.
    shell.click("repo-kind-issues");
    assert_eq!(shell.update(|_, cx| panel.read(cx).kind()), Kind::Issues);
    assert!(!shell.drawn("repo-state-merged"));
    assert!(shell.drawn("repo-empty"));
    shell.click("repo-state-open");
    assert_eq!(
        rows(&mut shell, "issue", &[1280, 1284, 1290]),
        [1280, 1284, 1290]
    );

    // Search words narrow the list.
    shell.click("repo-kind-pulls");
    shell.click("repo-search");
    shell.type_text("webhook");
    shell.keys("enter");
    assert_eq!(rows(&mut shell, "pr", &API_OPEN), [1295]);
    shell.click("repo-state-merged");
    assert!(shell.drawn("repo-empty"), "no merged one matches");

    // Forgejo lists merged pull requests with the closed ones, and does
    // not search them.
    let forgejo = open_tab(&mut shell, &review());
    assert!(!shell.drawn("repo-state-merged"));
    assert!(!shell.drawn("repo-search"));
    assert_eq!(
        shell.update(|_, cx| forgejo.read(cx).state()),
        ListState::Open
    );
    shell.click("repo-state-closed");
    assert_eq!(rows(&mut shell, "pr", &[31, 30, 29, 41]), [31, 30, 29]);
    shell.click("repo-kind-issues");
    assert!(shell.drawn("repo-search"), "its issues take search words");
    assert_eq!(rows(&mut shell, "issue", &[32, 33]), [32], "the closed #32");
}

#[gpui::test]
fn a_row_opens_its_pull_request_or_issue(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    open_tab(&mut shell, &api());
    let session = shell.session();

    let open = PrKey::new(api(), PrNumber(1291));
    shell.click("repo-pr-row-1291");
    assert_eq!(
        shell.update(|_, cx| session.read(cx).open_key().cloned()),
        Some(open.clone())
    );
    assert!(shell.update(|_, cx| {
        session
            .read(cx)
            .panel_of(Some(&open), PanelKind::Conversation)
            .is_some()
    }));

    // One the inbox does not list opens from its row.
    open_tab(&mut shell, &api());
    shell.click("repo-state-merged");
    let merged = PrKey::new(api(), PrNumber(1279));
    shell.click("repo-pr-row-1279");
    let (title, state) = shell.update(|_, cx| {
        let pr = session.read(cx).pr(&merged).expect("it is open");
        (pr.pr.title.to_string(), pr.pr.state)
    });
    assert_eq!(title, "Cache the token scopes per host");
    assert_eq!(state, PrState::Merged);

    open_tab(&mut shell, &api());
    shell.click("repo-kind-issues");
    shell.click("repo-state-open");
    shell.click("repo-issue-row-1290");
    let issues = shell.update(|_, cx| Issues::try_global(cx).expect("the issues"));
    let key = IssueKey::new(api(), IssueNumber(1290));
    assert_eq!(
        shell.update(|_, cx| issues.read(cx).focused().cloned()),
        Some(key.clone())
    );
    assert!(shell.update(|_, cx| issues.read(cx).panel_of(&key).is_some()));
}

#[gpui::test]
fn live_the_pages_come_from_the_forge(cx: &mut TestAppContext) {
    let scratch = Scratch::new("repos-live");
    let fixtures = Fixtures::load();
    let mut open = fixtures
        .forge_pr(&PrKey::new(api(), PrNumber(1291)))
        .expect("a fixture pull request");
    open.comment_count = Some(5);
    open.unresolved_threads = Some(2);
    open.review_decision = forge::model::ReviewDecision::ChangesRequested;
    let mut merged = open.clone();
    merged.number = PrNumber(1200);
    merged.title = "An old merged change".to_owned();
    merged.state = PrState::Merged;
    let fake = FakeForge::with_pull_request(
        ForgeKind::GitHub,
        "github.com",
        Vec::new(),
        Some(open.clone()),
    );
    fake.add_pull_request(merged);
    let services = fake_services(
        &scratch,
        vec![fake.clone() as Arc<dyn forge::Forge>],
        std::slice::from_ref(&open.repo),
    );
    let mut shell = open_shell(cx, Options::default());
    go_live(&mut shell, services, vec![open.clone()], ForgeKind::GitHub);

    open_tab(&mut shell, &api());
    shell.settle_until("the open page", |_| !fake.repo_queries().is_empty());
    shell.settle();
    assert_eq!(rows(&mut shell, "pr", &[1291, 1200]), [1291]);
    assert!(
        shell.drawn("repo-pr-counts-1291"),
        "its comments and unresolved threads"
    );
    assert!(shell.drawn("repo-pr-review-1291:changes requested"));
    shell.click("repo-state-merged");
    shell.settle_until("the merged page", |_| fake.repo_queries().len() >= 2);
    shell.settle();
    assert_eq!(rows(&mut shell, "pr", &[1291, 1200]), [1200]);
    let states: Vec<ListState> = fake.repo_queries().iter().map(|q| q.state).collect();
    assert_eq!(states, [ListState::Open, ListState::Merged]);
    assert!(
        fake.repo_queries()
            .iter()
            .all(|q| q.repo == api() && q.after.is_none())
    );

    // Back to open: from the cache, without asking again.
    shell.click("repo-state-open");
    assert_eq!(rows(&mut shell, "pr", &[1291, 1200]), [1291]);
    assert_eq!(fake.repo_queries().len(), 2);
    shell.click("repo-refresh");
    shell.settle_until("the read again", |_| fake.repo_queries().len() >= 3);
}

#[gpui::test]
fn a_pull_request_row_says_its_stack_place_review_and_checks(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    open_tab(&mut shell, &review());
    // #38 to #41 stack by base branch, bottom first.
    for (number, place) in [(38, "1/4"), (39, "2/4"), (40, "3/4"), (41, "4/4")] {
        assert!(
            shell.drawn(&format!("repo-pr-stack-{number}:{place}")),
            "#{number} is {place}"
        );
    }
    assert!(
        !shell.drawn("repo-pr-stack-42:1/1"),
        "one on its own is not a stack"
    );
    for (number, ci) in [(41, "failing"), (40, "running"), (42, "passing")] {
        assert!(
            shell.drawn(&format!("repo-pr-ci-{number}:{ci}")),
            "#{number}"
        );
    }
    // The viewer's own status where they review it, as its inbox row says.
    let (session, repos) = (shell.session(), repos(&mut shell));
    let tab = tab(&mut shell, &review()).expect("its tab");
    let label = shell.update(|_, cx| {
        let listing = repos.read(cx).listing(&tab.read(cx).key()).expect("read");
        let pr = listing.pulls.iter().find(|pr| pr.number == PrNumber(42));
        let viewer = session.read(cx).account("forgejo.example.com");
        RowReview::of(pr.expect("#42"), viewer).label()
    });
    assert!(
        shell.drawn(&format!("repo-pr-review-42:{label}")),
        "an open one says its review"
    );
    assert!(
        !shell.drawn("repo-pr-review-41:draft"),
        "a draft's icon says so already"
    );
}
