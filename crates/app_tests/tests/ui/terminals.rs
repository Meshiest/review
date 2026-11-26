//! Terminals as dock panels: the machine picker (`Ctrl+\``), placement in a
//! split or beside the CI log, closing a tab ends its program, keys a
//! program uses reach it, the theme follows, a restored layout holds a
//! placeholder, and "Open on machine" makes the worktree first, then starts
//! Claude without the pull request's agent config unless the user trusts it,
//! and Cancel stops it while a step runs. Its picker lists the workspaces
//! before the machines, as "Review with agent"'s menu does; one opens a
//! shell in a worktree there, and the repository's default opens on a plain
//! click.
//!
//! The programs started here are local `cmd` sessions (`sh` off Windows);
//! nothing connects to another machine (a fixtures run lists invented ones).

use std::path::PathBuf;
use std::time::Duration;

use app::agent::{ConfigCheck, SAFE_CLAUDE_FLAGS};
use app::appearance;
use app::checklist::StepState;
use app::config::{Config, repo_pattern};
use app::machines::{self, Machine, MachineEntry};
use app::model::{ForgeKind, PrKey};
use app::panels::PanelKind;
use app::session::{ForgeState, ForgeStatus, OpenMode};
use app::terminal_panel::{RunState, TerminalPanel};
use app::terminals::{TerminalSpec, Terminals, Where, WorktreeState};
use app::workspaces::{self, SaveState, Workspaces};
use app::worktrees::Step;
use gpui::{Entity, SharedString, TestAppContext};
use gpui_kit::component::dock::{DockPlacement, PanelId};
use term::ExitState;

use crate::agent_review::{default_of, install_two_workspaces, stuck_job};
use crate::harness::{Options, Scratch, ShellWindow, StartLayout, open_shell};

fn terminals(shell: &mut ShellWindow) -> Entity<Terminals> {
    shell.update(|_, cx| Terminals::global(cx).expect("terminals are installed"))
}

/// The terminal panels in the main dock.
fn terminal_panels(shell: &mut ShellWindow) -> Vec<(PanelId, Entity<TerminalPanel>)> {
    let dock = shell.dock();
    shell.update(|_, cx| {
        let dock = dock.read(cx);
        dock.layout(DockPlacement::Center)
            .map(|tree| {
                tree.panels()
                    .filter_map(|id| {
                        let panel = dock.panel(id)?.view().downcast::<TerminalPanel>().ok()?;
                        Some((id, panel))
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// The terminal panels whose program started: not a launch tab still
/// showing its steps.
fn programs(shell: &mut ShellWindow) -> Vec<(PanelId, Entity<TerminalPanel>)> {
    let panels = terminal_panels(shell);
    shell.update(|_, cx| {
        panels
            .into_iter()
            .filter(|(_, panel)| panel.read(cx).checklist().is_none())
            .collect()
    })
}

/// A shell that is quick to start and to end.
const SHELL: &str = if cfg!(windows) { "cmd" } else { "sh" };

/// A command that is not Claude, so it has no safe launch.
const ECHO_READY: &str = if cfg!(windows) {
    "cmd /c echo ready"
} else {
    "echo ready"
};

/// A [`SHELL`] on this PC.
fn shell_spec() -> TerminalSpec {
    TerminalSpec {
        machine: machines::THIS_PC.to_owned(),
        shell: Some(SHELL.to_owned()),
        ..TerminalSpec::default()
    }
}

fn add_terminal(shell: &mut ShellWindow, spec: TerminalSpec, at: Where) {
    let entity = shell.shell.clone();
    shell.update(|window, cx| {
        entity.update(cx, |shell, cx| shell.add_terminal(spec, at, window, cx));
    });
    shell.settle();
}

#[gpui::test]
fn ctrl_backtick_picks_a_machine_and_opens_a_split(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.open_pr(41);
    let terminals = terminals(&mut shell);

    shell.keys("ctrl-`");
    assert!(shell.update(|_, cx| terminals.read(cx).is_picking()));
    assert!(shell.drawn("machine-picker"));
    let names: Vec<String> = shell.update(|_, cx| {
        terminals
            .read(cx)
            .listed()
            .iter()
            .map(|machine| machine.name.clone())
            .collect()
    });
    assert_eq!(names[0], machines::THIS_PC, "this PC first");
    assert!(names.len() > 1, "and the machines");
    shell.keys("escape");
    assert!(!shell.update(|_, cx| terminals.read(cx).is_picking()));
    assert!(terminal_panels(&mut shell).is_empty(), "Esc opens nothing");

    // A split beside the diff, as picking does.
    add_terminal(&mut shell, shell_spec(), Where::Split);
    let groups = shell.groups();
    assert!(
        groups.iter().any(|group| group == &["Terminal"]),
        "a group of its own: {groups:?}"
    );
    assert!(
        groups
            .iter()
            .any(|group| group.contains(&"Diff".to_owned())),
        "beside the diff: {groups:?}"
    );
    let (id, panel) = terminal_panels(&mut shell).remove(0);
    assert_eq!(
        shell.update(|_, cx| panel.read(cx).state().clone()),
        RunState::Running
    );

    // Keys a program uses go to it, not to the window.
    shell.keys("ctrl-w ctrl-b");
    assert!(
        !shell.dock_lacks(id),
        "Ctrl+W reached the shell, not the tab"
    );
    assert!(
        shell.drawn("section-Inbox"),
        "Ctrl+B did not hide the sidebar"
    );
    let goes_back = shell.update(|window, _| {
        let alt_left = gpui::Keystroke::parse("alt-left").expect("a keystroke");
        window
            .possible_bindings_for_input(&[alt_left])
            .iter()
            .any(|binding| binding.action().partial_eq(&app::shell::GoBack))
    });
    assert!(!goes_back, "Alt+Left stays with the program, not Back");

    // Closing the tab ends the program.
    let view = shell.update(|_, cx| panel.read(cx).view().cloned().expect("running"));
    shell.click_named(&format!("close-terminal-{}", panel.entity_id().as_u64()));
    assert!(shell.dock_lacks(id), "the tab is gone");
    shell.settle_until("the program to end", |cx| {
        view.read(cx).session().exit_state() != ExitState::Running
    });
}

#[gpui::test]
fn the_right_pane_is_the_logs_group(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.open_pr(41);
    let session = shell.session();
    shell.update(|_, cx| session.update(cx, |s, cx| s.show_panel(PanelKind::Log, cx)));
    shell.settle();
    add_terminal(&mut shell, shell_spec(), Where::RightPane);
    let groups = shell.groups();
    assert!(
        groups.iter().any(
            |group| group.contains(&"Log".to_owned()) && group.contains(&"Terminal".to_owned())
        ),
        "a tab beside the log: {groups:?}"
    );
    for (_, panel) in terminal_panels(&mut shell) {
        let view = shell.update(|_, cx| panel.read(cx).view().cloned().expect("running"));
        shell.update(|_, cx| view.update(cx, |view, cx| view.close(cx)));
    }
}

#[gpui::test]
fn the_style_follows_the_theme(cx: &mut TestAppContext) {
    let mut shell = open_shell(
        cx,
        Options {
            theme: crate::harness::flat(),
            ..Options::default()
        },
    );
    add_terminal(&mut shell, shell_spec(), Where::Tab);
    let (_, panel) = terminal_panels(&mut shell).remove(0);
    let view = shell.update(|_, cx| panel.read(cx).view().cloned().expect("running"));
    let style = |shell: &mut ShellWindow| shell.update(|_, cx| view.read(cx).style().clone());
    let before = style(&mut shell);
    shell.update(|_, cx| {
        app::appearance::update(cx, |settings| {
            settings.mode = theme::ModeSetting::Light;
            settings.buffer_font.size = Some(19.0);
        });
    });
    shell.settle();
    let after = style(&mut shell);
    assert_ne!(
        before.background, after.background,
        "a light theme, a light terminal"
    );
    assert_ne!(
        before.font_size, after.font_size,
        "and the buffer font's size"
    );
    shell.update(|_, cx| view.update(cx, |view, cx| view.close(cx)));
}

#[gpui::test]
fn a_restored_terminal_waits_to_be_reopened(first: &mut TestAppContext, next: &mut TestAppContext) {
    let scratch = Scratch::new("restored-terminal");
    let mut shell = open_shell(first, Options::default());
    let spec = TerminalSpec {
        cwd: Some(scratch.join("").to_string_lossy().into_owned()),
        ..shell_spec()
    };
    add_terminal(&mut shell, spec.clone(), Where::Tab);
    let dock = shell.dock();
    let saved = shell.update(|_, cx| dock.read(cx).dump(cx));
    for (_, panel) in terminal_panels(&mut shell) {
        let view = shell.update(|_, cx| panel.read(cx).view().cloned().expect("running"));
        shell.update(|_, cx| view.update(cx, |view, cx| view.close(cx)));
    }

    let mut restored = open_shell(
        next,
        Options {
            layout: StartLayout::Saved(Box::new(saved)),
            ..Options::default()
        },
    );
    let panels = terminal_panels(&mut restored);
    assert_eq!(panels.len(), 1, "the layout keeps its place");
    let panel = &panels[0].1;
    let (state, kept) = restored.update(|_, cx| {
        let panel = panel.read(cx);
        (panel.state().clone(), panel.spec().clone())
    });
    assert_eq!(state, RunState::NotStarted, "nothing runs after a restart");
    assert_eq!(kept, spec, "it remembers what it ran");
    assert!(
        restored.element("terminal-reopen").is_some(),
        "and offers to reopen"
    );
}

#[gpui::test]
fn open_on_machine_makes_the_worktree_then_starts_the_command(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on");
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let terminals = terminals(&mut shell);
    let root = scratch.join("worktrees");
    shell.update(|_, cx| terminals.update(cx, |t, _| t.set_fixture_root(root.clone())));

    // The header's button opens the picker for this pull request.
    shell.click_element(SharedString::from("open-on-machine"));
    assert!(shell.update(|_, cx| terminals.read(cx).is_picking()));
    // An invented machine is never connected to.
    shell.keys("down enter");
    let state = shell.update(|_, cx| terminals.read(cx).worktree(&key).cloned());
    assert!(
        matches!(&state, Some(WorktreeState::Failed { error, .. }) if error.contains("invented")),
        "{state:?}"
    );
    assert!(programs(&mut shell).is_empty());
    let tabs = terminal_panels(&mut shell);
    assert_eq!(tabs.len(), 1, "its tab shows the failed step");
    let failed = shell.update(|_, cx| {
        tabs[0]
            .1
            .read(cx)
            .checklist()
            .and_then(|list| list.error().map(str::to_owned))
    });
    assert!(failed.is_some_and(|error| error.contains("invented")));
    assert!(shell.element("launch-retry").is_some(), "Retry");

    // This PC, with a stand-in Claude: the pull request changes no agent
    // config, so it starts at once, with the safe flags.
    let claude = fake_claude(&scratch);
    let machine = this_pc(&claude);
    shell.update(|_, cx| {
        terminals.update(cx, |t, cx| {
            t.open_on(key.clone(), machine, Where::Split, cx)
        });
    });
    shell.settle_until("the worktree", |cx| {
        matches!(
            terminals.read(cx).worktree(&key),
            Some(WorktreeState::Ready(_))
        )
    });
    shell.advance(Duration::from_millis(50));
    let Some(WorktreeState::Ready(info)) =
        shell.update(|_, cx| terminals.read(cx).worktree(&key).cloned())
    else {
        panic!("the worktree was ready a moment ago");
    };
    assert!(info.path.ends_with("pr-41"), "{}", info.path);
    assert!(std::path::Path::new(&info.path).is_dir());
    assert!(
        !shell.drawn("worktree-state"),
        "no status line in the header"
    );
    assert!(!shell.drawn("agent-config-dialog"), "nothing to ask");

    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 1, "a terminal opened");
    let spec = shell.update(|_, cx| panels[0].1.read(cx).spec().clone());
    assert_eq!(
        spec.command,
        Some(format!("{claude} {}", SAFE_CLAUDE_FLAGS.join(" "))),
        "Claude with the safe flags"
    );
    assert_eq!(spec.cwd.as_deref(), Some(info.path.as_str()));
    assert_absolute_programs(&spec);
    close_terminals(&mut shell);
}

/// Cancel in the tab, as "Review with agent" has: the step under way
/// stops, nothing starts and the tab says so; Retry then opens it.
#[gpui::test]
fn cancel_stops_open_on_machine_and_starts_nothing(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on-cancel");
    let claude = fake_claude(&scratch);
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let terminals = terminals(&mut shell);
    let root = scratch.join("worktrees");
    shell.update(|_, cx| terminals.update(cx, |t, _| t.set_fixture_root(root.clone())));
    let (alive, dropped) = std::sync::mpsc::channel();
    shell.update(|_, cx| terminals.update(cx, |t, _| t.queue_job(stuck_job(alive))));
    let machine = this_pc(&claude);
    shell.update(|_, cx| {
        terminals.update(cx, |t, cx| {
            t.open_on(key.clone(), machine, Where::Split, cx)
        });
    });
    let panel = terminal_panels(&mut shell)[0].1.clone();
    shell.settle_until("the fetch", |cx| {
        panel
            .read(cx)
            .checklist()
            .is_some_and(|list| list.steps()[0] == (Step::Fetch, StepState::Running))
    });
    assert!(!shell.drawn("launch-canceling"));
    shell.click_element(SharedString::from("launch-cancel"));
    shell.settle_until("the job to be dropped", |_| {
        matches!(
            dropped.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        )
    });
    shell.settle_until("the cancel to end", |cx| {
        panel
            .read(cx)
            .checklist()
            .is_some_and(|list| !list.canceling())
    });
    let steps = shell.update(|_, cx| {
        panel
            .read(cx)
            .checklist()
            .map(|list| list.steps().to_vec())
            .unwrap_or_default()
    });
    assert!(
        matches!(&steps[0], (Step::Fetch, StepState::Failed(text)) if text.contains("You canceled")),
        "{steps:?}"
    );
    assert!(
        shell.element("launch-cancel").is_none(),
        "nothing to cancel"
    );
    assert!(programs(&mut shell).is_empty(), "nothing started");
    assert!(matches!(
        shell.update(|_, cx| terminals.read(cx).worktree(&key).cloned()),
        Some(WorktreeState::Failed { .. })
    ));

    // Retry opens it in the same tab, and the command starts.
    shell.click_element("launch-retry");
    shell.settle_until("the command to start", |cx| {
        panel.read(cx).checklist().is_none()
    });
    assert_eq!(terminal_panels(&mut shell).len(), 1, "the same tab");
    assert!(
        shell
            .update(|_, cx| panel.read(cx).spec().cwd.clone())
            .is_some_and(|cwd| cwd.ends_with("pr-41"))
    );
    close_terminals(&mut shell);
}

/// Opens 41's conversation with "Review with agent"'s two workspaces for
/// its repository and one for another, worktree folders under `scratch`.
fn open_with_workspaces(
    shell: &mut ShellWindow,
    scratch: &Scratch,
) -> (PrKey, Entity<Terminals>, PathBuf) {
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let terminals = terminals(shell);
    let root = scratch.join("worktrees");
    shell.update(|_, cx| terminals.update(cx, |t, _| t.set_fixture_root(root.clone())));
    let file = install_two_workspaces(shell, &key, scratch);
    shell.settle();
    (key, terminals, file)
}

/// The launch's shell once it runs: nothing but a shell, in the worktree.
fn opened_shell(shell: &mut ShellWindow, terminals: &Entity<Terminals>, key: &PrKey) -> String {
    shell.settle_until("the worktree", |cx| {
        matches!(
            terminals.read(cx).worktree(key),
            Some(WorktreeState::Ready(_))
        )
    });
    shell.advance(Duration::from_millis(50));
    assert!(!shell.drawn("agent-config-dialog"), "a shell asks nothing");
    let panels = programs(shell);
    assert_eq!(panels.len(), 1, "its tab runs it");
    let spec = shell.update(|_, cx| panels[0].1.read(cx).spec().clone());
    assert_eq!(spec.command, None, "only a shell");
    let cwd = spec.cwd.expect("in the worktree");
    assert!(cwd.ends_with("pr-41"), "{cwd}");
    cwd
}

#[gpui::test]
fn open_on_lists_the_workspaces_then_the_machines_and_remembers_the_pick(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on-workspaces");
    let mut shell = open_shell(cx, Options::default());
    let (key, terminals, file) = open_with_workspaces(&mut shell, &scratch);

    // Two list the repository and neither is its default: the button asks.
    shell.click_element(SharedString::from("open-on-machine"));
    assert!(shell.update(|_, cx| terminals.read(cx).is_picking()));
    let offers: Vec<(String, bool, bool)> = shell.update(|_, cx| {
        terminals
            .read(cx)
            .listed_workspaces()
            .iter()
            .map(|offer| (offer.entry.name.clone(), offer.listed, offer.used))
            .collect()
    });
    assert_eq!(
        offers,
        [
            ("here".to_owned(), true, false),
            ("buildbox".to_owned(), true, false),
            ("elsewhere".to_owned(), false, false),
        ]
    );
    let order = [
        "picker-label-workspaces",
        "picker-workspace-0",
        "picker-workspace-1",
        "picker-label-others",
        "picker-workspace-2",
        "picker-label-machines",
        "machine-row-0",
        "machine-row-1",
    ];
    let tops: Vec<f32> = order
        .iter()
        .map(|selector| f32::from(shell.bounds_of(selector).origin.y))
        .collect();
    assert!(tops.is_sorted(), "{order:?} at {tops:?}");

    // Picking the one for another repository lists the repository in it,
    // saved in the config, makes it the default, and opens a shell in a
    // worktree there.
    shell.click("picker-workspace-2");
    assert!(!shell.update(|_, cx| terminals.read(cx).is_picking()));
    assert_eq!(default_of(&mut shell, &key).as_deref(), Some("elsewhere"));
    let workspaces = shell.update(|_, cx| Workspaces::global(cx).expect("installed"));
    shell.settle_until("the save", |cx| {
        *workspaces.read(cx).state() == SaveState::Saved
    });
    let text = std::fs::read_to_string(&file).expect("written");
    let config = Config::parse(&text).expect("valid config");
    let elsewhere = config
        .workspaces
        .iter()
        .find(|entry| entry.name == "elsewhere")
        .expect("saved");
    assert_eq!(
        elsewhere.repos,
        ["someone/else".to_owned(), repo_pattern(&key.repo)]
    );
    opened_shell(&mut shell, &terminals, &key);
    close_terminals(&mut shell);

    // Now the button opens there, and its chevron opens the picker with
    // the default checked, among those that list the repository now.
    assert!(shell.drawn("open-on-machine-menu"));
    shell.click("open-on-machine-menu");
    assert!(shell.update(|_, cx| terminals.read(cx).is_picking()));
    let offers: Vec<(bool, bool)> = shell.update(|_, cx| {
        terminals
            .read(cx)
            .listed_workspaces()
            .iter()
            .map(|offer| (offer.listed, offer.used))
            .collect()
    });
    assert_eq!(offers, [(true, false), (true, false), (true, true)]);
    assert!(!shell.drawn("picker-label-others"));
    shell.keys("escape");
}

#[gpui::test]
fn a_plain_click_opens_in_the_default_and_a_machine_still_works(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on-default");
    let mut shell = open_shell(cx, Options::default());
    let (key, terminals, _) = open_with_workspaces(&mut shell, &scratch);
    shell.update(|_, cx| {
        appearance::update(cx, |settings| {
            workspaces::set_default(&mut settings.workspaces.defaults, &key.repo, "here".into());
        });
    });
    shell.settle();

    shell.click_element(SharedString::from("open-on-machine"));
    assert!(
        !shell.update(|_, cx| terminals.read(cx).is_picking()),
        "no picker"
    );
    opened_shell(&mut shell, &terminals, &key);
    close_terminals(&mut shell);

    // A machine from the chevron's picker: its worktree in the repository
    // the app owns, as before. The invented one is never connected to.
    shell.click("open-on-machine-menu");
    shell.click("machine-row-2");
    let state = shell.update(|_, cx| terminals.read(cx).worktree(&key).cloned());
    assert!(
        matches!(&state, Some(WorktreeState::Failed { machine, error })
            if machine == "mac-mini" && error.contains("invented")),
        "{state:?}"
    );
    assert_eq!(default_of(&mut shell, &key).as_deref(), Some("here"));
}

/// Cancel in a workspace's launch tab, as for a machine: nothing starts,
/// and Retry opens the shell in the same tab.
#[gpui::test]
fn cancel_stops_open_on_in_a_workspace(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on-workspace-cancel");
    let mut shell = open_shell(cx, Options::default());
    let (key, terminals, _) = open_with_workspaces(&mut shell, &scratch);
    let (alive, dropped) = std::sync::mpsc::channel();
    shell.update(|_, cx| terminals.update(cx, |t, _| t.queue_job(stuck_job(alive))));

    shell.click_element(SharedString::from("open-on-machine"));
    shell.click("picker-workspace-0");
    let panel = terminal_panels(&mut shell)[0].1.clone();
    shell.settle_until("the fetch", |cx| {
        panel
            .read(cx)
            .checklist()
            .is_some_and(|list| list.steps()[0] == (Step::Fetch, StepState::Running))
    });
    shell.click_element(SharedString::from("launch-cancel"));
    shell.settle_until("the job to be dropped", |_| {
        matches!(
            dropped.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        )
    });
    shell.settle_until("the cancel to end", |cx| {
        panel
            .read(cx)
            .checklist()
            .is_some_and(|list| !list.canceling())
    });
    let failed = shell.update(|_, cx| {
        panel
            .read(cx)
            .checklist()
            .and_then(|list| list.error().map(str::to_owned))
    });
    assert!(
        failed.is_some_and(|error| error.contains("You canceled")),
        "the tab says so"
    );
    assert!(programs(&mut shell).is_empty(), "nothing started");

    shell.click_element("launch-retry");
    opened_shell(&mut shell, &terminals, &key);
    assert_eq!(terminal_panels(&mut shell).len(), 1, "the same tab");
    close_terminals(&mut shell);
}

#[gpui::test]
fn another_agent_never_starts_by_itself(cx: &mut TestAppContext) {
    let scratch = Scratch::new("open-on-other");
    let mut shell = open_shell(cx, Options::default());
    shell.show(41, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(41);
    let terminals = terminals(&mut shell);
    let root = scratch.join("worktrees");
    shell.update(|_, cx| terminals.update(cx, |t, _| t.set_fixture_root(root.clone())));
    let open = |shell: &mut ShellWindow| {
        let machine = this_pc(ECHO_READY);
        shell.update(|_, cx| {
            terminals.update(cx, |t, cx| {
                t.open_on(key.clone(), machine, Where::Split, cx)
            });
        });
        shell.settle_until("the choice", |cx| {
            matches!(
                terminals.read(cx).worktree(&key),
                Some(WorktreeState::Choosing(_))
            )
        });
    };

    // No agent config changed, but the command has no safe launch: it asks.
    open(&mut shell);
    let check = shell.update(|_, cx| {
        terminals
            .read(cx)
            .pending()
            .map(|pending| pending.prepared.check.clone())
    });
    assert_eq!(check, Some(ConfigCheck::Clean));
    assert!(shell.drawn("agent-config-dialog"));
    assert!(programs(&mut shell).is_empty(), "nothing started yet");

    // The default opens a shell there, without the command.
    shell.click_element("agent-start-safe");
    shell.advance(Duration::from_millis(50));
    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 1, "a shell opened");
    let spec = shell.update(|_, cx| panels[0].1.read(cx).spec().clone());
    assert_eq!(spec.command, None, "only a shell");
    assert!(
        spec.cwd
            .as_deref()
            .is_some_and(|cwd| cwd.ends_with("pr-41"))
    );
    close_terminals(&mut shell);

    // Running it takes the confirmation, which names it and the worktree.
    open(&mut shell);
    shell.click_element("agent-trust");
    assert!(shell.drawn("agent-trust-question"));
    assert_eq!(programs(&mut shell).len(), 1, "nothing new yet");
    shell.click_element("agent-trust-confirm");
    shell.advance(Duration::from_millis(50));
    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 2, "the command's terminal opened");
    let specs: Vec<TerminalSpec> = shell.update(|_, cx| {
        panels
            .iter()
            .map(|(_, panel)| panel.read(cx).spec().clone())
            .collect()
    });
    let spec = specs
        .into_iter()
        .find(|spec| spec.command.is_some())
        .expect("one runs the command");
    assert_eq!(spec.command.as_deref(), Some(ECHO_READY));
    assert_absolute_programs(&spec);
    close_terminals(&mut shell);
}

/// A stand-in `claude` that prints its arguments and ends, at an absolute
/// path, so a test never starts the real one.
fn fake_claude(scratch: &Scratch) -> String {
    let dir = scratch.join("bin");
    std::fs::create_dir_all(&dir).expect("create the bin dir");
    let program = if cfg!(windows) {
        let program = dir.join("claude.cmd");
        std::fs::write(&program, "@echo claude %*\r\n").expect("write the stand-in");
        program
    } else {
        let program = dir.join("claude");
        std::fs::write(&program, "#!/bin/sh\necho claude \"$@\"\n").expect("write the stand-in");
        make_executable(&program);
        program
    };
    std::path::absolute(program)
        .expect("an absolute path")
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
fn make_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("mark the stand-in executable");
}

#[cfg(not(unix))]
fn make_executable(_: &std::path::Path) {}

/// This PC running `command` in [`SHELL`].
fn this_pc(command: &str) -> Machine {
    Machine {
        extras: MachineEntry {
            host: machines::LOCAL_HOST.to_owned(),
            command: Some(command.to_owned()),
            shell: Some(SHELL.to_owned()),
            ..MachineEntry::default()
        },
        ..Machine::this_pc(None)
    }
}

/// Opens fixture pull request 43, which changes `.claude/settings.json` and
/// adds `.mcp.json`, on this PC, and waits for the agent config dialog.
fn open_config_changing_pr(
    shell: &mut ShellWindow,
    scratch: &Scratch,
    claude: &str,
) -> Entity<Terminals> {
    shell.show(43, PanelKind::Conversation, OpenMode::Permanent);
    let key = shell.key(43);
    let terminals = terminals(shell);
    let root = scratch.join("worktrees");
    shell.update(|_, cx| terminals.update(cx, |t, _| t.set_fixture_root(root.clone())));
    let machine = this_pc(claude);
    shell.update(|_, cx| {
        terminals.update(cx, |t, cx| {
            t.open_on(key.clone(), machine, Where::Split, cx)
        });
    });
    shell.settle_until("the worktree", |cx| {
        matches!(
            terminals.read(cx).worktree(&key),
            Some(WorktreeState::Choosing(_))
        )
    });
    terminals
}

/// The programs the panel starts for `spec` are absolute paths: the shell,
/// and the command's program inside the shell's quotes (double for `cmd`,
/// single or none for a POSIX shell).
fn assert_absolute_programs(spec: &TerminalSpec) {
    let config = spec.session_config().expect("the programs are on the PATH");
    assert!(
        std::path::Path::new(&config.program).is_absolute(),
        "{}",
        config.program
    );
    let line = config.args.last().cloned().unwrap_or_default();
    let program = match line.chars().next() {
        // cmd's whole line is quoted around the program's own quotes.
        Some(quote @ ('"' | '\'')) => line.trim_start_matches(quote).split(quote).next(),
        _ => line.split([' ', ';']).next(),
    }
    .unwrap_or_default();
    assert!(
        std::path::Path::new(program).is_absolute(),
        "the command's program: {line}"
    );
}

fn close_terminals(shell: &mut ShellWindow) {
    for (_, panel) in programs(shell) {
        shell.settle_until("the program to start", |cx| panel.read(cx).view().is_some());
        let view = shell.update(|_, cx| panel.read(cx).view().cloned().expect("running"));
        shell.update(|_, cx| view.update(cx, |view, cx| view.close(cx)));
    }
}

#[gpui::test]
fn a_pr_that_changes_agent_config_starts_without_it_by_default(cx: &mut TestAppContext) {
    let scratch = Scratch::new("agent-config-safe");
    let claude = fake_claude(&scratch);
    let mut shell = open_shell(cx, Options::default());
    let terminals = open_config_changing_pr(&mut shell, &scratch, &claude);

    assert!(shell.drawn("agent-config-dialog"), "the warning shows");
    assert!(programs(&mut shell).is_empty(), "nothing started yet");
    let check = shell.update(|_, cx| {
        terminals
            .read(cx)
            .pending()
            .map(|pending| pending.prepared.check.clone())
    });
    let Some(ConfigCheck::Changed(changes)) = check else {
        panic!("a change to the agent config: {check:?}");
    };
    let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, [".claude/settings.json", ".mcp.json"]);
    assert!(
        shell.drawn("agent-worktree-place"),
        "it says where the worktree is"
    );
    assert!(
        shell.element("agent-trust").is_some(),
        "trusting is offered"
    );

    // "View diff" shows the file in the diff and leaves the dialog up.
    shell.click_element(("agent-config-diff", 0usize));
    let session = shell.session();
    let selected = shell.update(|_, cx| session.read(cx).selected_file().cloned());
    assert_eq!(selected.as_deref(), Some(".claude/settings.json"));
    assert!(shell.drawn("agent-config-dialog"));

    shell.click_element("agent-start-safe");
    assert!(!shell.drawn("agent-config-dialog"), "answered");
    shell.advance(Duration::from_millis(50));
    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 1, "a terminal opened");
    let spec = shell.update(|_, cx| panels[0].1.read(cx).spec().clone());
    let command = spec.command.clone().expect("claude runs");
    assert!(command.starts_with(&claude), "{command}");
    assert!(
        command.contains(&SAFE_CLAUDE_FLAGS.join(" ")),
        "with the safe flags: {command}"
    );
    assert_absolute_programs(&spec);
    let key = shell.key(43);
    assert!(matches!(
        shell.update(|_, cx| terminals.read(cx).worktree(&key).cloned()),
        Some(WorktreeState::Ready(_))
    ));
    close_terminals(&mut shell);
}

#[gpui::test]
fn trusting_a_prs_agent_config_takes_a_confirmation(cx: &mut TestAppContext) {
    let scratch = Scratch::new("agent-config-trust");
    let claude = fake_claude(&scratch);
    let mut shell = open_shell(cx, Options::default());
    let terminals = open_config_changing_pr(&mut shell, &scratch, &claude);

    shell.click_element("agent-trust");
    assert!(shell.drawn("agent-trust-question"), "it asks again");
    assert!(programs(&mut shell).is_empty(), "nothing started yet");
    assert!(shell.element("agent-trust-confirm").is_some());
    let asked = shell.update(|_, cx| {
        terminals
            .read(cx)
            .pending()
            .is_some_and(|pending| pending.confirming)
    });
    assert!(asked);

    // Back returns to the choice, which starts nothing by itself.
    shell.click_element("agent-trust-back");
    assert!(!shell.drawn("agent-trust-question"));
    assert!(shell.element("agent-start-safe").is_some());
    assert!(programs(&mut shell).is_empty());

    shell.click_element("agent-trust");
    shell.click_element("agent-trust-confirm");
    shell.advance(Duration::from_millis(50));
    let panels = terminal_panels(&mut shell);
    assert_eq!(panels.len(), 1, "a terminal opened");
    let spec = shell.update(|_, cx| panels[0].1.read(cx).spec().clone());
    assert_eq!(
        spec.command.as_deref(),
        Some(claude.as_str()),
        "the command as configured, without the safe flags"
    );
    assert_absolute_programs(&spec);
    close_terminals(&mut shell);
}

#[gpui::test]
fn a_remembered_trust_starts_with_the_prs_config_until_it_changes(cx: &mut TestAppContext) {
    let scratch = Scratch::new("agent-config-remember");
    let claude = fake_claude(&scratch);
    let mut shell = open_shell(cx, Options::default());
    let terminals = open_config_changing_pr(&mut shell, &scratch, &claude);

    shell.click_element("agent-trust");
    assert!(
        shell.element("agent-trust-remember").is_some(),
        "the confirmation offers to remember"
    );
    shell.click_element("agent-trust-remember");
    let remember = shell.update(|_, cx| {
        terminals
            .read(cx)
            .pending()
            .is_some_and(|pending| pending.remember)
    });
    assert!(remember);
    shell.click_element("agent-trust-confirm");
    shell.advance(Duration::from_millis(50));
    let trusted = shell.update(|_, cx| {
        cx.global::<appearance::Appearance>()
            .settings
            .agent
            .trusted_config
            .clone()
    });
    let key = shell.key(43);
    let pr = format!("{}#43", app::inbox::repo_id(&key.repo));
    assert_eq!(trusted.len(), 1, "{trusted:?}");
    assert!(trusted[0].starts_with(&format!("{pr} ")), "{trusted:?}");
    close_terminals(&mut shell);

    // The same pull request with the same files starts trusted at once.
    let before: Vec<PanelId> = programs(&mut shell).into_iter().map(|(id, _)| id).collect();
    shell.update(|_, cx| {
        terminals.update(cx, |t, cx| {
            t.open_on(key.clone(), this_pc(&claude), Where::Split, cx);
        });
    });
    shell.settle_until("the launch", |cx| {
        matches!(
            terminals.read(cx).worktree(&key),
            Some(WorktreeState::Ready(_))
        )
    });
    assert!(!shell.drawn("agent-config-dialog"), "nothing asked");
    let started: Vec<_> = programs(&mut shell)
        .into_iter()
        .filter(|(id, _)| !before.contains(id))
        .collect();
    assert_eq!(started.len(), 1, "a terminal opened");
    let spec = shell.update(|_, cx| started[0].1.read(cx).spec().clone());
    assert_eq!(
        spec.command.as_deref(),
        Some(claude.as_str()),
        "with the pull request's config"
    );
    close_terminals(&mut shell);

    // A trust for other content holds for nothing: it asks again.
    shell.update(|_, cx| {
        appearance::update_quiet(cx, |settings| {
            settings
                .agent
                .trust(&pr, "00000000000000000000000000000000");
        });
    });
    shell.update(|_, cx| {
        terminals.update(cx, |t, cx| {
            t.open_on(key.clone(), this_pc(&claude), Where::Split, cx);
        });
    });
    shell.settle_until("the dialog", |cx| {
        matches!(
            terminals.read(cx).worktree(&key),
            Some(WorktreeState::Choosing(_))
        )
    });
    assert!(shell.drawn("agent-config-dialog"));
    shell.click_element("agent-cancel");
}

/// Not clicked: it would start the real `glab auth login`.
#[gpui::test]
fn a_forge_with_an_auth_error_offers_to_sign_in(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    let session = shell.session();
    shell.update(|_, cx| {
        session.update(cx, |session, cx| {
            session.forges = vec![
                ForgeStatus {
                    host: "gitlab.com".into(),
                    kind: ForgeKind::GitLab,
                    state: ForgeState::AuthError("invalid_grant".into()),
                    account: None,
                },
                ForgeStatus {
                    host: "github.com".into(),
                    kind: ForgeKind::GitHub,
                    state: ForgeState::Ok,
                    account: None,
                },
            ];
            cx.notify();
        });
    });
    shell.redraw();
    assert!(shell.drawn("sign-in-gitlab.com"));
    assert!(!shell.drawn("sign-in-github.com"), "signed in already");
}

#[gpui::test]
fn the_wheel_over_the_machine_picker_leaves_the_diff_behind_it(cx: &mut TestAppContext) {
    let mut shell = open_shell(cx, Options::default());
    shell.open_pr(41);
    shell.show(41, PanelKind::Diff, OpenMode::Permanent);
    let view = shell.diff_view();
    let scrolled = |shell: &mut ShellWindow| shell.update(|_, cx| view.read(cx).scroll_y());
    let body = shell.bounds_of("diff-body");

    shell.keys("ctrl-`");
    assert!(shell.drawn("machine-picker"));
    let picker = shell.bounds_of("machine-picker");
    for (place, at) in [
        ("the picker", picker.center()),
        ("the backdrop", body.center()),
    ] {
        shell.scroll_at(at, 600.0);
        assert_eq!(scrolled(&mut shell), 0.0, "the wheel over {place}");
    }

    shell.keys("escape");
    shell.scroll_at(body.center(), 600.0);
    assert!(
        scrolled(&mut shell) > 0.0,
        "with the picker closed the diff scrolls"
    );
}
