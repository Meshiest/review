//! The activity bar: Merges and Remotes swap the sidebar's sections and
//! each keeps its own layout, across restarts too; the view shown hides and
//! shows the sidebar; the cog opens the settings; Merges counts the reviews
//! waiting. Remotes lists the workspaces and the machines, with each one's
//! terminals; a host's menu starts a workspace on it in the settings; a
//! hidden host leaves the list (not the picker) until "Show hidden hosts"
//! brings it back, and `settings.toml` keeps it hidden.

use std::time::Duration;

use app::config::WorkspaceEntry;
use app::layout;
use app::settings::Settings;
use app::settings_panel::SettingsPanel;
use app::sidebar_panels::{Section, SectionPanel, View, beside_inbox};
use app::tab_menu::{self, TabAction};
use app::terminal_panel::TerminalPanel;
use app::terminals::{TerminalSpec, Terminals, Where};
use app::workspaces::Workspaces;
use gpui::{Entity, Modifiers, MouseButton, TestAppContext};
use gpui_kit::component::dock::{PanelId, PanelInfo, PanelState};

use crate::harness::{Options, Scratch, ShellWindow, StartLayout, open_shell};

/// The sidebar's arrangement, without sizes: splits by axis, tab groups by
/// their tabs and the one shown.
fn shape(state: &PanelState) -> String {
    match &state.info {
        PanelInfo::Stack { axis, .. } => {
            let children: Vec<String> = state.children.iter().map(shape).collect();
            let axis = if *axis == 0 { "h" } else { "v" };
            format!("{axis}({})", children.join(" "))
        }
        PanelInfo::Tabs { active_index } => {
            let tabs: Vec<&str> = state
                .children
                .iter()
                .map(|tab| tab.panel_name.as_str())
                .collect();
            format!("[{} @{active_index}]", tabs.join(","))
        }
        PanelInfo::Panel(_) => state.panel_name.clone(),
    }
}

fn view(shell: &mut ShellWindow) -> View {
    shell.read_shell(|shell, _| shell.view())
}

fn sidebar_open(shell: &mut ShellWindow) -> bool {
    shell.read_shell(|shell, cx| shell.is_sidebar_open(cx))
}

fn section_panel(shell: &mut ShellWindow, section: Section) -> Entity<SectionPanel> {
    let id = shell.section(section);
    let dock = shell.dock();
    shell.update(|_, cx| {
        dock.read(cx)
            .panel(id)
            .and_then(|panel| panel.view().downcast::<SectionPanel>().ok())
            .expect("a section panel")
    })
}

fn right_click(shell: &mut ShellWindow, selector: &str) {
    let at = shell.bounds_of(String::leak(selector.to_owned())).center();
    let none = Modifiers::none();
    shell.cx.simulate_mouse_move(at, None, none);
    shell.cx.simulate_mouse_down(at, MouseButton::Right, none);
    shell.cx.simulate_mouse_up(at, MouseButton::Right, none);
    shell.settle();
}

fn workspace(name: &str, repos: &[&str], machine: &str, path: &str) -> WorkspaceEntry {
    WorkspaceEntry {
        name: name.into(),
        repos: repos.iter().map(|&repo| repo.into()).collect(),
        machine: machine.into(),
        path: path.into(),
        ..WorkspaceEntry::default()
    }
}

/// Two workspaces of one repository, the second remembering one more, kept
/// in memory.
fn load_workspaces(shell: &mut ShellWindow) -> Entity<Workspaces> {
    shell.update(|_, cx| {
        let workspaces = Workspaces::global(cx).expect("workspaces are installed");
        workspaces.update(cx, |workspaces, cx| {
            workspaces.loaded(
                vec![
                    workspace("here", &[], "local", "C:/src/a"),
                    workspace("there", &["o/a", "o/b"], "buildbox", "~/src/a"),
                ],
                cx,
            );
        });
        workspaces
    })
}

fn settings_panel(shell: &mut ShellWindow) -> Entity<SettingsPanel> {
    shell.update(|_, cx| SettingsPanel::existing(cx).expect("the settings are open"))
}

#[gpui::test]
fn the_views_swap_the_sidebar_and_merges_comes_back_as_it_left(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.open_pr(41);
    let dock = shell.dock();
    shell.update(|window, cx| beside_inbox(&dock, Section::Threads, window, cx));
    shell.settle();
    let merges = shape(&shell.sidebar_layout());
    let inbox = shell.section(Section::Inbox);
    assert_eq!(view(&mut shell), View::Merges);

    shell.click("activity-remotes");
    assert_eq!(view(&mut shell), View::Remotes);
    assert!(sidebar_open(&mut shell));
    assert_eq!(
        shape(&shell.sidebar_layout()),
        "v([Workspaces @0] [SSH remotes @0])",
        "Remotes' own column"
    );
    assert!(shell.drawn("section-Workspaces"));
    assert!(shell.drawn("section-SSH remotes"));
    assert!(!shell.drawn("section-Inbox"), "Merges' sections went");
    assert!(shell.dock_lacks(inbox));

    shell.click("activity-merges");
    assert_eq!(view(&mut shell), View::Merges);
    assert_eq!(shape(&shell.sidebar_layout()), merges, "as it was left");
    assert_eq!(shell.section(Section::Inbox), inbox, "the same inbox");
    assert!(shell.drawn("section-Inbox"));
    assert!(!shell.drawn("section-Workspaces"));

    // The keys do the same, and the palette offers both.
    shell.keys("ctrl-shift-r");
    assert_eq!(view(&mut shell), View::Remotes);
    shell.keys("ctrl-shift-m");
    assert_eq!(view(&mut shell), View::Merges);
    assert_eq!(shape(&shell.sidebar_layout()), merges);
    let titles: Vec<&str> = app::commands::COMMANDS
        .iter()
        .filter(|command| command.action().is_some())
        .map(|command| command.title)
        .collect();
    assert!(titles.contains(&"Show Merges in the sidebar"));
    assert!(titles.contains(&"Show Remotes in the sidebar"));
}

#[gpui::test]
fn the_view_shown_hides_and_shows_the_sidebar(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    assert!(sidebar_open(&mut shell));
    shell.click("activity-merges");
    assert!(!sidebar_open(&mut shell), "hidden, as Ctrl+B does");
    assert_eq!(view(&mut shell), View::Merges);
    shell.click("activity-merges");
    assert!(sidebar_open(&mut shell), "and shown again");

    shell.click("activity-merges");
    shell.click("activity-remotes");
    assert!(sidebar_open(&mut shell), "another view opens it");
    assert_eq!(view(&mut shell), View::Remotes);
    shell.click("activity-remotes");
    assert!(!sidebar_open(&mut shell));
    shell.keys("ctrl-shift-r");
    assert!(sidebar_open(&mut shell));
}

#[gpui::test]
fn the_cog_opens_the_settings(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    assert!(
        !shell.shown_tabs().iter().any(|tab| tab == "Settings"),
        "not open yet"
    );
    shell.click("activity-settings");
    assert!(
        shell.shown_tabs().iter().any(|tab| tab == "Settings"),
        "{:?}",
        shell.shown_tabs()
    );
}

#[gpui::test]
fn merges_counts_the_reviews_waiting(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let session = shell.session();
    let waiting = shell.update(|_, cx| session.read(cx).awaiting_review());
    assert!(waiting > 0, "the fixtures ask the user for reviews");
    assert!(shell.drawn("activity-merges-badge"));

    // None left: no badge.
    shell.update(|_, cx| {
        session.update(cx, |session, cx| {
            session.inbox = std::sync::Arc::default();
            cx.notify();
        });
    });
    shell.settle();
    assert!(!shell.drawn("activity-merges-badge"));
}

#[gpui::test]
fn remotes_lists_the_workspaces_and_the_machines(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let workspaces = load_workspaces(&mut shell);
    shell.click("activity-remotes");
    assert!(shell.drawn("remote-workspace-0"));
    assert!(shell.drawn("remote-workspace-1"));
    assert!(
        !shell.drawn("remote-workspace-repos-0"),
        "it remembers none"
    );
    assert!(shell.drawn("remote-workspace-repos-1"));
    for host in ["This PC", "buildbox", "mac-mini"] {
        assert!(shell.drawn(&format!("host-row-{host}")), "{host} is listed");
    }
    right_click(&mut shell, "remote-workspace-1");
    assert!(
        !shell.drawn("workspace-prefer"),
        "a default is per repository"
    );

    // Edit in Settings: the settings, with the keys in its name.
    shell.click("workspace-edit");
    assert!(shell.shown_tabs().iter().any(|tab| tab == "Settings"));
    let id = shell.update(|_, cx| workspaces.read(cx).wanted()[1].id);
    let panel = settings_panel(&mut shell);
    let focused = shell.update(|window, cx| panel.read(cx).workspace_has_focus(id, window, cx));
    assert!(focused, "its row has the keys");
}

#[gpui::test]
fn a_host_starts_a_new_workspace_in_the_settings(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let workspaces = load_workspaces(&mut shell);
    shell.click("activity-remotes");
    right_click(&mut shell, "host-row-buildbox");
    shell.click("host-new-workspace");
    assert!(shell.shown_tabs().iter().any(|tab| tab == "Settings"));
    let panel = settings_panel(&mut shell);
    let machines: Vec<String> = shell.update(|_, cx| {
        let entries = panel.read(cx).workspace_entries(cx);
        entries.into_iter().map(|entry| entry.machine).collect()
    });
    assert_eq!(machines, ["local", "buildbox", "buildbox"], "a row on it");
    let focused = shell.update(|window, cx| panel.read(cx).workspace_row_has_focus(2, window, cx));
    assert!(focused, "its name has the keys");
    let name = shell.bounds_of("workspace-name-2");
    let height = shell.update(|window, _| window.viewport_size().height);
    assert!(
        name.top() >= gpui::px(0.0) && name.bottom() <= height,
        "scrolled into view: {name:?} in {height:?}"
    );
    let saved = shell.update(|_, cx| workspaces.read(cx).wanted().len());
    assert_eq!(saved, 2, "nothing saved before Save");

    // This PC's menu offers one too, as the local machine.
    right_click(&mut shell, "host-row-This PC");
    shell.click("host-new-workspace");
    let machines: Vec<String> = shell.update(|_, cx| {
        let entries = panel.read(cx).workspace_entries(cx);
        entries.into_iter().map(|entry| entry.machine).collect()
    });
    assert_eq!(machines.last().map(String::as_str), Some("local"));
    let focused = shell.update(|window, cx| panel.read(cx).workspace_row_has_focus(3, window, cx));
    assert!(focused);
}

#[gpui::test]
fn a_click_on_a_workspace_edits_it_in_the_settings(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let workspaces = load_workspaces(&mut shell);
    shell.click("activity-remotes");
    shell.click("remote-workspace-0");
    assert!(shell.shown_tabs().iter().any(|tab| tab == "Settings"));
    let id = shell.update(|_, cx| workspaces.read(cx).wanted()[0].id);
    let panel = settings_panel(&mut shell);
    let focused = shell.update(|window, cx| panel.read(cx).workspace_has_focus(id, window, cx));
    assert!(focused, "as Edit in Settings does");
}

#[gpui::test]
fn a_hidden_host_leaves_the_list_until_shown_again(cx: &mut TestAppContext) {
    let scratch = Scratch::new("hidden-hosts");
    let settings = scratch.join("settings.toml");
    let mut shell = open_shell(
        cx,
        Options {
            settings: Some(settings.clone()),
            ..Options::default()
        },
    );
    shell.click("activity-remotes");
    assert!(shell.drawn("host-row-buildbox"));
    right_click(&mut shell, "host-row-This PC");
    assert!(!shell.drawn("host-hide"), "this PC does not hide");
    shell.keys("escape");

    right_click(&mut shell, "host-row-buildbox");
    shell.click("host-hide");
    assert!(!shell.drawn("host-row-buildbox"), "off the list");
    assert!(shell.drawn("host-row-mac-mini"));
    let read = |settings: &std::path::Path| {
        std::fs::read_to_string(settings)
            .ok()
            .and_then(|text| Settings::parse(&text).ok())
            .map(|settings| settings.remotes.hidden_hosts)
    };
    // Past the settings' save debounce.
    shell.advance(Duration::from_secs(1));
    shell.settle_until("the settings to hide buildbox", |_| {
        read(&settings).is_some_and(|hidden| hidden == ["buildbox"])
    });
    let picker: Vec<String> = shell.update(|_, cx| {
        let terminals = Terminals::global(cx).expect("terminals are installed");
        let names = terminals.read(cx).machines(cx);
        names.into_iter().map(|machine| machine.name).collect()
    });
    assert!(
        picker.contains(&"buildbox".to_owned()),
        "the picker still offers it"
    );

    // The section's header menu brings it back.
    let hosts = shell.section(Section::Hosts);
    right_click(&mut shell, &tab_menu::tab_selector(hosts));
    assert!(shell.menu_items().is_some(), "the header has a menu");
    shell.keys("escape");
    let entry = shell.update(|_, cx| {
        tab_menu::entries(hosts, cx)
            .into_iter()
            .flatten()
            .find(|entry| entry.action == TabAction::ShowHiddenHosts)
            .expect("the menu offers the hidden hosts")
    });
    assert_eq!(entry.label.as_ref(), "Show hidden hosts (1)");
    assert!(entry.enabled);
    shell.update(|window, cx| tab_menu::run(TabAction::ShowHiddenHosts, hosts, window, cx));
    shell.settle();
    assert!(shell.drawn("host-row-buildbox"), "listed again");
    shell.advance(Duration::from_secs(1));
    shell.settle_until("the settings to hide nothing", |_| {
        read(&settings).is_some_and(|hidden| hidden.is_empty())
    });
    let entry = shell.update(|_, cx| {
        tab_menu::entries(hosts, cx)
            .into_iter()
            .flatten()
            .find(|entry| entry.action == TabAction::ShowHiddenHosts)
    });
    assert!(
        entry.is_some_and(|entry| !entry.enabled),
        "none left to show"
    );
}

#[gpui::test]
fn a_host_folds_out_to_its_terminals(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.open_pr(41);
    // A terminal tab on buildbox that never starts: the fixture machine is
    // invented.
    let spec = TerminalSpec {
        machine: "buildbox".into(),
        host: Some("buildbox".into()),
        ..TerminalSpec::default()
    };
    let panel = shell.update(|_, cx| TerminalPanel::placeholder(spec, cx));
    let entity = shell.shell.clone();
    shell.update(|window, cx| {
        entity.update(cx, |shell, cx| {
            shell.show_terminal(panel.clone(), Where::Tab, window, cx)
        });
    });
    shell.settle();
    let id = PanelId::from(panel.entity_id());
    let row = format!("host-terminal-{}", panel.entity_id().as_u64());

    shell.click("activity-remotes");
    assert!(!shell.drawn(&row), "folded at first");
    shell.click("host-row-buildbox");
    assert!(shell.drawn(&row), "its terminal under it");

    // Another tab in front; the row brings the terminal's back.
    shell.show(
        41,
        app::panels::PanelKind::Diff,
        app::session::OpenMode::Permanent,
    );
    assert!(!shell.is_shown(id));
    shell.click_named(&row);
    assert!(shell.is_shown(id), "the terminal's tab is shown");

    shell.click("host-row-buildbox");
    assert!(!shell.drawn(&row), "folded again");
}

#[gpui::test]
fn the_view_and_both_layouts_survive_a_restart(
    first: &mut TestAppContext,
    next: &mut TestAppContext,
) {
    let scratch = Scratch::new("activity-views");
    let file = scratch.join("layout.json");
    let mut shell = open_shell(
        first,
        Options {
            layout_file: Some(file.clone()),
            ..Options::default()
        },
    );
    let dock = shell.dock();
    shell.update(|window, cx| beside_inbox(&dock, Section::Threads, window, cx));
    shell.settle();
    let merges = shape(&shell.sidebar_layout());
    shell.click("activity-remotes");
    let remotes = shape(&shell.sidebar_layout());
    let hosts = section_panel(&mut shell, Section::Hosts);
    shell.update(|window, cx| hosts.update(cx, |panel, cx| panel.toggle_collapsed(window, cx)));
    shell.settle();
    assert!(shell.update(|_, cx| hosts.read(cx).is_collapsed()));
    shell.advance(Duration::from_secs(1));
    let saved = layout::load_from(&file).expect("the shell saved the layout");
    assert!(
        layout::views_path(&file).exists(),
        "and the view it does not show"
    );

    let mut restored = open_shell(
        next,
        Options {
            layout: StartLayout::Saved(Box::new(saved)),
            layout_file: Some(file),
            ..Options::default()
        },
    );
    assert_eq!(view(&mut restored), View::Remotes, "the view it showed");
    assert_eq!(shape(&restored.sidebar_layout()), remotes);
    let hosts = section_panel(&mut restored, Section::Hosts);
    assert!(
        restored.update(|_, cx| hosts.read(cx).is_collapsed()),
        "the fold it had"
    );
    restored.click("activity-merges");
    assert_eq!(
        shape(&restored.sidebar_layout()),
        merges,
        "Merges as it was"
    );
    assert!(restored.drawn("section-Inbox"));
}
