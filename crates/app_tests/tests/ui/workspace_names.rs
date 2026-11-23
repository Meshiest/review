//! The Workspaces section's Name and Repositories fields: a workspace is
//! named freely and lists the repositories it is used for as chips, one
//! typed in and Enter adding a chip and × forgetting one at once, before
//! the row's other edits are saved. "Open terminal" tries a row's machine
//! and directory, and says why when it cannot.
//!
//! Every config is a scratch file; no `ssh` runs.

use app::appearance::{self, Appearance};
use app::config::{Config, WorkspaceEntry};
use app::settings_panel::{RowState, SettingsPanel};
use app::terminal_panel::TerminalPanel;
use app::workspaces::{SaveState, Storage, Workspaces};
use gpui::{Entity, TestAppContext};
use gpui_kit::component::dock::DockPlacement;

use crate::harness::{Options, Scratch, ShellWindow, open_shell};

/// The settings open with `entries` as the saved workspaces, which save to
/// `scratch`'s config.
fn settings_with(
    shell: &mut ShellWindow,
    scratch: &Scratch,
    entries: Vec<WorkspaceEntry>,
) -> Entity<SettingsPanel> {
    let file = scratch.join("config.toml");
    shell.update(|_, cx| {
        let workspaces = Workspaces::global(cx).expect("workspaces are installed");
        workspaces.update(cx, |workspaces, cx| {
            workspaces.set_storage(Storage::File(file), cx);
            workspaces.loaded(entries, cx);
        });
    });
    shell.keys("ctrl-,");
    let panel = shell
        .update(|_, cx| SettingsPanel::existing(cx))
        .expect("the settings are open");
    shell.update(|window, cx| panel.update(cx, |panel, cx| panel.reveal_workspaces(window, cx)));
    shell.settle();
    panel
}

fn states(shell: &mut ShellWindow, panel: &Entity<SettingsPanel>) -> Vec<RowState> {
    shell.update(|_, cx| panel.read(cx).workspace_states(cx))
}

/// Clicks row `ix`'s Save and waits for the file.
fn save(shell: &mut ShellWindow, scratch: &Scratch, ix: usize) -> Config {
    shell.scroll_into_view(String::leak(format!("workspace-state-{ix}")));
    shell.click_element(("workspace-save", ix));
    let workspaces = shell.update(|_, cx| Workspaces::global(cx).expect("installed"));
    shell.settle_until("the save", |cx| {
        *workspaces.read(cx).state() == SaveState::Saved
    });
    let text = std::fs::read_to_string(scratch.join("config.toml")).expect("written");
    Config::parse(&text).expect("valid config")
}

fn fandom(dir: &str) -> WorkspaceEntry {
    WorkspaceEntry {
        name: "fandom".into(),
        repos: vec!["octo/live-mcp".into(), "gitlab.com/g/flabs".into()],
        machine: "local".into(),
        path: dir.into(),
        ..WorkspaceEntry::default()
    }
}

#[gpui::test]
fn a_workspace_named_without_a_slash_saves_with_its_repositories(cx: &mut TestAppContext) {
    let scratch = Scratch::new("workspace-names");
    let mut shell = open_shell(cx, Options::default());
    let panel = settings_with(&mut shell, &scratch, Vec::new());

    shell.click_element("workspace-add");
    assert!(
        matches!(&states(&mut shell, &panel)[0], RowState::Invalid(why) if why.contains("name")),
        "the error names the field"
    );
    shell.scroll_into_view("workspace-name-0");
    shell.click("workspace-name-0");
    shell.type_text("fandom");
    shell.scroll_into_view("workspace-path-input-0");
    shell.click("workspace-path-input-0");
    shell.type_text("~/dev/fandom/live-mcp");
    assert_eq!(
        states(&mut shell, &panel),
        [RowState::Unsaved],
        "no repository needed"
    );

    // A repository typed and Enter is a chip; a bad one says what is wrong.
    shell.scroll_into_view("workspace-repo-input-0");
    shell.click("workspace-repo-input-0");
    shell.type_text("octo/live-mcp");
    shell.keys("enter");
    assert!(shell.drawn("workspace-0-repo-0"), "a chip");
    shell.type_text("flabs");
    shell.keys("enter");
    assert!(!shell.drawn("workspace-0-repo-1"), "not a repository");
    assert!(
        matches!(&states(&mut shell, &panel)[0], RowState::Invalid(why) if why.starts_with("Repositories: flabs")),
        "{:?}",
        states(&mut shell, &panel)
    );
    // Fixed, and still being typed, it is saved with the rest.
    shell.keys("home");
    shell.type_text("gitlab.com/g/");

    let config = save(&mut shell, &scratch, 0);
    assert_eq!(config.workspaces.len(), 1);
    let saved = &config.workspaces[0];
    assert_eq!(saved.name, "fandom");
    assert_eq!(saved.repos, ["octo/live-mcp", "gitlab.com/g/flabs"]);
    assert_eq!(saved.path, "~/dev/fandom/live-mcp");
    assert_eq!(states(&mut shell, &panel), [RowState::Saved]);
    assert!(shell.drawn("workspace-0-repo-1"), "it became a chip");

    // Names are unique, ignoring case.
    shell.click_element("workspace-add");
    shell.scroll_into_view("workspace-name-1");
    shell.click("workspace-name-1");
    shell.type_text("FANDOM");
    assert!(
        matches!(&states(&mut shell, &panel)[1], RowState::Invalid(why) if why.contains("another workspace is named")),
        "{:?}",
        states(&mut shell, &panel)
    );
}

#[gpui::test]
fn the_cross_on_a_chip_forgets_the_repository_at_once(cx: &mut TestAppContext) {
    let scratch = Scratch::new("workspace-chips");
    let mut shell = open_shell(cx, Options::default());
    let panel = settings_with(&mut shell, &scratch, vec![fandom("C:/src/live-mcp")]);
    shell.update(|_, cx| {
        appearance::update(cx, |settings| {
            let defaults = &mut settings.workspaces.defaults;
            defaults.insert("github.com/octo/live-mcp".into(), "fandom".into());
            defaults.insert("gitlab.com/g/flabs".into(), "fandom".into());
        });
    });
    assert_eq!(states(&mut shell, &panel), [RowState::Saved]);
    assert!(shell.drawn("workspace-0-repo-1"));

    // Another edit first, which waits for Save.
    shell.scroll_into_view("workspace-name-0");
    shell.click("workspace-name-0");
    shell.keys("end");
    shell.type_text(" two");
    let file = scratch.join("config.toml");
    assert!(!file.exists(), "not saved yet");

    // The cross writes only its own change, without Save.
    shell.scroll_into_view("workspace-0-repo-0-forget");
    shell.click("workspace-0-repo-0-forget");
    let workspaces = shell.update(|_, cx| Workspaces::global(cx).expect("installed"));
    shell.settle_until("the write", |cx| {
        *workspaces.read(cx).state() == SaveState::Saved
    });
    assert!(!shell.drawn("workspace-0-repo-1"), "one chip left");
    let text = std::fs::read_to_string(&file).expect("written");
    let config = Config::parse(&text).expect("valid config");
    assert_eq!(config.workspaces[0].repos, ["gitlab.com/g/flabs"]);
    assert_eq!(
        config.workspaces[0].name, "fandom",
        "the name waits for Save"
    );
    let defaults = shell.update(|_, cx| {
        cx.global::<Appearance>()
            .settings
            .workspaces
            .defaults
            .clone()
    });
    assert_eq!(
        defaults.keys().collect::<Vec<_>>(),
        ["gitlab.com/g/flabs"],
        "its default went with it"
    );
    assert_eq!(states(&mut shell, &panel), [RowState::Unsaved]);

    let config = save(&mut shell, &scratch, 0);
    assert_eq!(config.workspaces[0].repos, ["gitlab.com/g/flabs"]);
    assert_eq!(config.workspaces[0].name, "fandom two");

    // A new row's chip only goes away: nothing on disk lists it.
    shell.click_element("workspace-add");
    shell.scroll_into_view("workspace-repo-input-1");
    shell.click("workspace-repo-input-1");
    shell.type_text("octo/new");
    shell.keys("enter");
    assert!(shell.drawn("workspace-1-repo-0"));
    shell.scroll_into_view("workspace-1-repo-0-forget");
    shell.click("workspace-1-repo-0-forget");
    assert!(!shell.drawn("workspace-1-repo-0"));
    let text = std::fs::read_to_string(&file).expect("written");
    assert_eq!(Config::parse(&text).expect("valid").workspaces.len(), 1);
}

/// The terminal panels in the main area, in order.
fn terminal_panels(shell: &mut ShellWindow) -> Vec<Entity<TerminalPanel>> {
    let dock = shell.dock();
    shell.update(|_, cx| {
        let dock = dock.read(cx);
        dock.layout(DockPlacement::Center)
            .map(|tree| {
                tree.panels()
                    .filter_map(|id| dock.panel(id)?.view().downcast::<TerminalPanel>().ok())
                    .collect()
            })
            .unwrap_or_default()
    })
}

#[gpui::test]
fn open_terminal_starts_a_shell_in_the_rows_directory(cx: &mut TestAppContext) {
    let scratch = Scratch::new("workspace-terminal");
    let dir = scratch.join("live-mcp");
    std::fs::create_dir_all(&dir).expect("the directory");
    let dir = dir.to_string_lossy().into_owned();
    let mut shell = open_shell(cx, Options::default());
    let remote = WorkspaceEntry {
        name: "buildbox".into(),
        machine: "buildbox".into(),
        ..fandom("~/src")
    };
    let empty = WorkspaceEntry {
        name: "empty".into(),
        ..fandom("")
    };
    let panel = settings_with(&mut shell, &scratch, vec![fandom(&dir), remote, empty]);
    let blockers = shell.update(|_, cx| {
        let panel = panel.read(cx);
        let states = panel.workspace_states(cx);
        (0..3)
            .map(|ix| panel.terminal_blocker(ix, &states[ix], cx))
            .collect::<Vec<_>>()
    });
    assert_eq!(blockers[0], None);
    assert!(
        blockers[1]
            .as_deref()
            .is_some_and(|why| why.contains("invented machine")),
        "{blockers:?}"
    );
    assert_eq!(blockers[2].as_deref(), Some("Fill in the directory first."));
    assert!(shell.drawn("workspace-terminal-2"), "drawn, disabled");

    // A disabled one opens nothing.
    shell.scroll_into_view("workspace-terminal-2");
    shell.click_element(("workspace-terminal", 2usize));
    assert!(terminal_panels(&mut shell).is_empty());

    shell.scroll_into_view("workspace-terminal-0");
    shell.click_element(("workspace-terminal", 0usize));
    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 1, "a terminal opened");
    let spec = shell.update(|_, cx| panels[0].read(cx).spec().clone());
    assert_eq!(spec.cwd.as_deref(), Some(dir.as_str()), "in the directory");
    assert_eq!(spec.host, None, "on this PC");
    assert_eq!(spec.command, None, "a plain shell");
    if let Some(view) = shell.update(|_, cx| panels[0].read(cx).view().cloned()) {
        shell.update(|_, cx| view.update(cx, |view, cx| view.close(cx)));
    }
}

/// A save before the config's workspaces are in would write the new one
/// alone over the file's, so it is refused until they load.
#[gpui::test]
fn nothing_is_saved_before_the_configs_workspaces_load(cx: &mut TestAppContext) {
    let scratch = Scratch::new("workspaces-not-loaded");
    let file = scratch.join("config.toml");
    let kept = "[[workspaces]]
name = \"kept\"
machine = \"local\"
path = \"C:/src\"
";
    std::fs::write(&file, kept).unwrap();
    let workspaces = cx.update(|cx| Workspaces::install(Storage::File(file.clone()), cx));
    let entry = |name: &str| WorkspaceEntry {
        name: name.to_owned(),
        machine: "local".to_owned(),
        path: "C:/new".to_owned(),
        ..WorkspaceEntry::default()
    };
    workspaces.update(cx, |workspaces, cx| {
        workspaces.save_entry(None, entry("new"), cx);
    });
    cx.run_until_parked();
    workspaces.read_with(cx, |workspaces, _| {
        assert!(
            matches!(workspaces.state(), SaveState::Failed(why) if why.contains("not loaded")),
            "{:?}",
            workspaces.state()
        );
        assert!(workspaces.saved().is_empty());
    });
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        kept,
        "the file is untouched"
    );

    let loaded = Config::parse(kept).unwrap().workspaces;
    workspaces.update(cx, |workspaces, cx| {
        workspaces.loaded(loaded, cx);
        workspaces.save_entry(None, entry("new"), cx);
    });
    cx.run_until_parked();
    let names: Vec<String> = app::workspaces::read_file(&file)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        names,
        ["kept", "new"],
        "once loaded, a save keeps the others"
    );
}
