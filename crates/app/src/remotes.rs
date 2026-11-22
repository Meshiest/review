//! The sidebar's Remotes view: the workspaces "Review with agent" runs in,
//! and the machines a terminal opens on (this PC and the SSH config's
//! hosts), each folding out to the terminals open on it.
//!
//! Hiding a host takes it off this list only; the machine picker still
//! offers it. `hidden_hosts` in `config.toml` keeps the hidden ones, written
//! off the main thread as the workspaces are; a fixtures run without a
//! settings file keeps them in memory and writes nothing.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement, StatefulInteractiveElement as _, Styled, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{DockEvent, DockPlacement},
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use theme::Theme;

use crate::config::{self, WorkspaceEntry};
use crate::machines::Machine;
use crate::settings_panel::SettingsPanel;
use crate::shell::Shell;
use crate::sidebar::Sidebar;
use crate::sidebar_panels::{Section, View};
use crate::terminal_panel::TerminalPanel;
use crate::terminals::{TerminalSpec, Terminals, Where};
use crate::ui::TextExt as _;
use crate::workspaces::{self, Storage, WorkspaceId, Workspaces};

/// How far a host's terminals are indented under it: past its chevron and
/// icon.
const TERMINAL_INDENT: f32 = 22.0;

/// The hosts the Remotes view hides, and which host rows are unfolded.
pub struct Remotes {
    /// What the config file holds.
    saved: Vec<String>,
    /// `saved` with the changes on their way to the file: what the list
    /// leaves out.
    hidden: Vec<String>,
    storage: Storage,
    /// Hosts whose rows show their terminals.
    unfolded: HashSet<String>,
    /// A write runs.
    writing: bool,
    /// `hidden` changed while it ran: write again when it ends.
    again: bool,
    _save: Option<Task<()>>,
}

struct RemotesHandle(Entity<Remotes>);

impl Global for RemotesHandle {}

impl Remotes {
    /// Installs the global, hiding nothing until [`Self::loaded`], saving to
    /// `storage`.
    pub fn install(storage: Storage, cx: &mut App) -> Entity<Self> {
        let remotes = cx.new(|_| Self {
            saved: Vec::new(),
            hidden: Vec::new(),
            storage,
            unfolded: HashSet::new(),
            writing: false,
            again: false,
            _save: None,
        });
        cx.set_global(RemotesHandle(remotes.clone()));
        remotes
    }

    #[must_use]
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<RemotesHandle>()
            .map(|handle| handle.0.clone())
    }

    /// The hidden hosts as the config file holds them.
    pub fn loaded(&mut self, hidden: Vec<String>, cx: &mut Context<Self>) {
        self.saved.clone_from(&hidden);
        self.hidden = hidden;
        cx.notify();
    }

    /// Loads the hidden hosts of the config file saves go to, off the main
    /// thread, for a fixtures run whose config is its own: the live start
    /// loads the user's with the rest of the config.
    pub fn load_file_in_background(&mut self, cx: &mut Context<Self>) {
        let Storage::File(path) = self.storage.clone() else {
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { workspaces::read_config(&path) });
        cx.spawn(async move |this, cx| match read.await {
            Ok(config) if config.hidden_hosts.is_empty() => {}
            Ok(config) => {
                this.update(cx, |this, cx| this.loaded(config.hidden_hosts, cx))
                    .ok();
            }
            Err(error) => eprintln!("review: {error}"),
        })
        .detach();
    }

    /// The hosts the list leaves out.
    #[must_use]
    pub fn hidden(&self) -> &[String] {
        &self.hidden
    }

    #[must_use]
    pub fn is_hidden(&self, host: &str) -> bool {
        self.hidden.iter().any(|hidden| hidden == host)
    }

    /// Hides `host` from the list, or shows it again.
    pub fn set_hidden(&mut self, host: &str, hidden: bool, cx: &mut Context<Self>) {
        if self.is_hidden(host) == hidden {
            return;
        }
        if hidden {
            self.hidden.push(host.to_owned());
        } else {
            self.hidden.retain(|other| other != host);
        }
        self.write(cx);
    }

    /// Shows every hidden host again.
    pub fn show_all(&mut self, cx: &mut Context<Self>) {
        if self.hidden.is_empty() {
            return;
        }
        self.hidden.clear();
        self.write(cx);
    }

    #[must_use]
    pub fn is_unfolded(&self, host: &str) -> bool {
        self.unfolded.contains(host)
    }

    /// Shows `host`'s terminals under its row, or folds them away.
    pub fn toggle_unfolded(&mut self, host: &str, cx: &mut Context<Self>) {
        if !self.unfolded.remove(host) {
            self.unfolded.insert(host.to_owned());
        }
        cx.notify();
    }

    /// Writes `hidden` to the file in the background; a change made while
    /// one write runs is written after it.
    fn write(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let path = match &self.storage {
            Storage::File(path) => path.clone(),
            Storage::Memory => {
                self.saved.clone_from(&self.hidden);
                return;
            }
            Storage::Unavailable(why) => {
                eprintln!("review: the hidden hosts are not saved: {why}");
                return;
            }
        };
        if self.writing {
            self.again = true;
            return;
        }
        self.writing = true;
        self.again = false;
        let hosts = self.hidden.clone();
        let write = cx
            .background_executor()
            .spawn(async move { config::save_hidden_hosts(&path, &hosts).map(|()| hosts) });
        self._save = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| this.written(result, cx)).ok();
        }));
    }

    /// A write ended: the file holds what it wrote, or the list goes back
    /// to what the file holds.
    fn written(
        &mut self,
        result: Result<Vec<String>, config::ConfigError>,
        cx: &mut Context<Self>,
    ) {
        self.writing = false;
        match result {
            Ok(hosts) => {
                self.saved = hosts;
                if self.again {
                    self.write(cx);
                    return;
                }
            }
            Err(error) => {
                eprintln!("review: could not save the hidden hosts: {error}");
                self.again = false;
                self.hidden.clone_from(&self.saved);
            }
        }
        cx.notify();
    }
}

/// What a Remotes section draws from, for its panel and body to follow:
/// the workspaces, the machines, the hidden hosts, and for the hosts the
/// terminals coming and going in the dock. Nothing for another section.
pub fn observe<T: 'static>(section: Section, cx: &mut Context<T>) -> Vec<Subscription> {
    if section.view() != View::Remotes {
        return Vec::new();
    }
    let mut subscriptions = Vec::new();
    if let Some(workspaces) = Workspaces::global(cx) {
        subscriptions.push(cx.observe(&workspaces, |_, _, cx| cx.notify()));
    }
    if let Some(terminals) = Terminals::global(cx) {
        subscriptions.push(cx.observe(&terminals, |_, _, cx| cx.notify()));
    }
    if let Some(remotes) = Remotes::global(cx) {
        subscriptions.push(cx.observe(&remotes, |_, _, cx| cx.notify()));
    }
    if section == Section::Hosts
        && let Some(dock) = Sidebar::global(cx).read(cx).dock()
    {
        subscriptions.push(cx.subscribe(&dock, |_, _, event: &DockEvent, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                cx.notify();
            }
        }));
    }
    subscriptions
}

/// What a Remotes section's tab says after its name: how many workspaces,
/// or how many hosts it lists and hides.
#[must_use]
pub fn note(section: Section, cx: &App) -> String {
    match section {
        Section::Workspaces => Workspaces::global(cx)
            .map(|workspaces| workspaces.read(cx).wanted().len())
            .filter(|count| *count > 0)
            .map(|count| count.to_string())
            .unwrap_or_default(),
        Section::Hosts => {
            let hidden = hidden_count(cx);
            let shown = listed_machines(cx).len();
            match hidden {
                0 => shown.to_string(),
                hidden => format!("{shown}, {hidden} hidden"),
            }
        }
        _ => String::new(),
    }
}

/// How many hosts the list hides.
#[must_use]
pub fn hidden_count(cx: &App) -> usize {
    Remotes::global(cx).map_or(0, |remotes| remotes.read(cx).hidden().len())
}

/// Shows every hidden host again.
pub fn show_hidden_hosts(cx: &mut App) {
    if let Some(remotes) = Remotes::global(cx) {
        remotes.update(cx, Remotes::show_all);
    }
}

/// The machines the list shows: this PC, then the SSH hosts not hidden.
fn listed_machines(cx: &App) -> Vec<Machine> {
    let Some(terminals) = Terminals::global(cx) else {
        return Vec::new();
    };
    let remotes = Remotes::global(cx);
    let hidden = |name: &str| remotes.as_ref().is_some_and(|r| r.read(cx).is_hidden(name));
    terminals
        .read(cx)
        .machines(cx)
        .into_iter()
        .filter(|machine| machine.is_local() || !hidden(&machine.name))
        .collect()
}

/// The machine workspace `entry` runs on, as the picker lists it.
fn machine_of(entry: &WorkspaceEntry, cx: &App) -> Option<Machine> {
    Terminals::global(cx)?
        .read(cx)
        .machines(cx)
        .into_iter()
        .find(|machine| workspaces::machine_key(machine) == entry.machine)
}

/// Every terminal tab in the dock, wherever it is.
fn open_terminals(cx: &App) -> Vec<Entity<TerminalPanel>> {
    let Some(shell) = Shell::global(cx) else {
        return Vec::new();
    };
    let dock = shell.read(cx).dock().read(cx);
    [
        DockPlacement::Center,
        DockPlacement::Left,
        DockPlacement::Right,
        DockPlacement::Bottom,
    ]
    .into_iter()
    .filter_map(|region| dock.layout(region))
    .flat_map(|tree| tree.panels().collect::<Vec<_>>())
    .filter_map(|id| dock.panel(id)?.view().downcast::<TerminalPanel>().ok())
    .collect()
}

/// Opens a terminal tab with a shell on `machine` in the main area, in
/// `cwd` when given. An invented machine of a fixtures run is never
/// connected to, so nothing opens there.
fn open_terminal(machine: &Machine, cwd: Option<String>, window: &mut Window, cx: &mut App) {
    if machine.fixture {
        return;
    }
    let spec = TerminalSpec {
        cwd,
        ..TerminalSpec::shell_on(machine)
    };
    if let Some(shell) = Shell::global(cx) {
        shell.update(cx, |shell, cx| {
            shell.add_terminal(spec, Where::Tab, window, cx)
        });
    }
}

/// A menu entry the tests find by its `debug_selector`.
fn menu_item(selector: &'static str, label: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| {
        div()
            .debug_selector(move || selector.to_owned())
            .child(label)
    })
}

/// A row per workspace: its repository, then its machine and directory; a
/// star on the preferred one. Its right-click menu opens a terminal there,
/// edits it in the settings or makes it the preferred one.
pub fn workspaces_body(t: &Theme, cx: &App) -> AnyElement {
    let c = &t.colors;
    let stored = Workspaces::global(cx)
        .map(|workspaces| workspaces.read(cx).wanted().to_vec())
        .unwrap_or_default();
    if stored.is_empty() {
        return div()
            .debug_selector(|| "workspaces-empty".into())
            .px(px(10.0))
            .py(px(6.0))
            .small(t)
            .text_color(c.text_muted)
            .child("No workspaces yet. The settings (Ctrl+,) add them.")
            .into_any_element();
    }
    let hover = c.hover;
    let rows = stored.into_iter().enumerate().map(|(ix, stored)| {
        let (id, entry) = (stored.id, stored.entry);
        let place = workspaces::describe(&entry);
        let mark = if entry.preferred {
            Icon::new(IconName::Star)
                .size(px(12.0))
                .text_color(c.accent_fg)
                .into_any_element()
        } else {
            div().size(px(12.0)).into_any_element()
        };
        let repo = entry.repo.clone();
        h_flex()
            .id(("workspace-row", ix))
            .debug_selector(move || format!("workspace-row-{ix}"))
            .py(px(4.0))
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .hover(move |s| s.bg(hover))
            .child(
                div()
                    .flex_none()
                    .when(entry.preferred, |el| {
                        el.debug_selector(move || format!("workspace-preferred-{ix}"))
                    })
                    .child(mark),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_color(c.text).child(repo))
                    .child(
                        div()
                            .truncate()
                            .mono(t)
                            .tiny(t)
                            .text_color(c.text_muted)
                            .child(place),
                    ),
            )
            .context_menu(move |menu, _, cx| workspace_menu(menu, id, &entry, cx))
            .into_any_element()
    });
    v_flex()
        .w_full()
        .py(px(4.0))
        .children(rows)
        .into_any_element()
}

fn workspace_menu(menu: PopupMenu, id: WorkspaceId, entry: &WorkspaceEntry, cx: &App) -> PopupMenu {
    let machine = machine_of(entry, cx).filter(|machine| !machine.fixture);
    let reachable = machine.is_some();
    let path = entry.path.clone();
    menu.item(
        menu_item("workspace-open-terminal", "Open terminal here")
            .disabled(!reachable)
            .on_click(move |_, window, cx| {
                if let Some(machine) = &machine {
                    open_terminal(machine, Some(path.clone()), window, cx);
                }
            }),
    )
    .item(
        menu_item("workspace-edit", "Edit in Settings")
            .on_click(move |_, window, cx| edit_in_settings(id, window, cx)),
    )
    .item(
        menu_item("workspace-prefer", "Make preferred")
            .disabled(entry.preferred)
            .on_click(move |_, _, cx| {
                if let Some(workspaces) = Workspaces::global(cx) {
                    workspaces.update(cx, |workspaces, cx| workspaces.prefer_id(id, cx));
                }
            }),
    )
}

/// Opens the settings at workspace `id`'s row.
fn edit_in_settings(id: WorkspaceId, window: &mut Window, cx: &mut App) {
    if let Some(shell) = Shell::global(cx) {
        shell.update(cx, |shell, cx| shell.show_settings(window, cx));
    }
    if let Some(panel) = SettingsPanel::existing(cx) {
        panel.update(cx, |panel, cx| panel.reveal_workspace(id, window, cx));
    }
}

/// A row per machine, this PC first: a click folds its terminals out under
/// it, a click on one of those shows its tab. Its right-click menu opens a
/// terminal there or hides an SSH host.
pub fn hosts_body(t: &Theme, cx: &App) -> AnyElement {
    let c = &t.colors;
    let hover = c.hover;
    let terminals = open_terminals(cx);
    let remotes = Remotes::global(cx);
    let mut rows: Vec<AnyElement> = Vec::new();
    for (ix, machine) in listed_machines(cx).into_iter().enumerate() {
        let open: Vec<Entity<TerminalPanel>> = terminals
            .iter()
            .filter(|panel| panel.read(cx).spec().machine == machine.name)
            .cloned()
            .collect();
        let unfolded = !open.is_empty()
            && remotes
                .as_ref()
                .is_some_and(|remotes| remotes.read(cx).is_unfolded(&machine.name));
        let chevron = if open.is_empty() {
            div().size(px(12.0)).into_any_element()
        } else {
            Icon::new(if unfolded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(px(12.0))
            .text_color(c.text_muted)
            .into_any_element()
        };
        let icon = if machine.is_local() {
            IconName::Monitor
        } else {
            IconName::Server
        };
        let (name, toggled) = (machine.name.clone(), machine.name.clone());
        let count = open.len();
        rows.push(
            h_flex()
                .id(("host-row", ix))
                .debug_selector(move || format!("host-row-{name}"))
                .h(px(crate::sidebar::ROW))
                .px(px(10.0))
                .gap(px(6.0))
                .items_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(move |_, _, cx| {
                    if let Some(remotes) = Remotes::global(cx) {
                        remotes.update(cx, |remotes, cx| remotes.toggle_unfolded(&toggled, cx));
                    }
                })
                .child(chevron)
                .child(Icon::new(icon).size(px(14.0)).text_color(c.text_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(c.text)
                        .child(machine.name.clone()),
                )
                .when(count > 0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .mono(t)
                            .tiny(t)
                            .text_color(c.text_muted)
                            .child(count.to_string()),
                    )
                })
                .context_menu(move |menu, _, _| host_menu(menu, &machine))
                .into_any_element(),
        );
        if !unfolded {
            continue;
        }
        for panel in open {
            let id = panel.entity_id().as_u64();
            let title = panel.read(cx).spec().title();
            rows.push(
                h_flex()
                    .id(("host-terminal", id))
                    .debug_selector(move || format!("host-terminal-{id}"))
                    .h(px(24.0))
                    .pl(px(10.0 + TERMINAL_INDENT))
                    .pr(px(10.0))
                    .gap(px(6.0))
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| {
                        if let Some(shell) = Shell::global(cx) {
                            shell.update(cx, |shell, cx| shell.focus_terminal(&panel, window, cx));
                        }
                    })
                    .child(
                        Icon::new(IconName::SquareTerminal)
                            .size(px(12.0))
                            .text_color(c.text_muted),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .small(t)
                            .text_color(c.text_secondary)
                            .child(title),
                    )
                    .into_any_element(),
            );
        }
    }
    v_flex()
        .w_full()
        .py(px(4.0))
        .children(rows)
        .into_any_element()
}

fn host_menu(menu: PopupMenu, machine: &Machine) -> PopupMenu {
    let open = machine.clone();
    let menu = menu.item(
        menu_item("host-open-terminal", "Open terminal")
            .disabled(machine.fixture)
            .on_click(move |_, window, cx| open_terminal(&open, None, window, cx)),
    );
    if machine.is_local() {
        return menu;
    }
    let name = machine.name.clone();
    menu.item(menu_item("host-hide", "Hide").on_click(move |_, _, cx| {
        if let Some(remotes) = Remotes::global(cx) {
            remotes.update(cx, |remotes, cx| remotes.set_hidden(&name, true, cx));
        }
    }))
}
