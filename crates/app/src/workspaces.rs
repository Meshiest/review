//! The workspaces "Review with agent" runs in: the machine, the repository's
//! directory there, the agent's working directory, command and first
//! prompt. They come from `[[workspaces]]` in `config.toml` and are edited
//! on the settings page. Each lists the repositories it is used for, and
//! picking one for another repository adds that one. A repository may have
//! several; the one picked for it last (kept in the settings' `[workspaces]
//! defaults`) is the one a launch uses.
//!
//! Every change is written to the config file, off the main thread, and
//! only what the file holds is used: a change that cannot be written is
//! undone and says why. A save rewrites only those tables (the rest of the
//! config still loads at startup only). A fixtures run without a settings
//! file keeps its workspaces in memory and writes nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui::{App, AppContext as _, Context, Entity, Global, Task};

use crate::appearance::{self, Appearance};
use crate::claude_review::command::{self, check_template};
use crate::config::{self, WorkspaceEntry, pinned_repo, repo_matches, repo_pattern};
use crate::machines::{self, LOCAL_HOST};
use crate::model::RepoRef;
use crate::settings::WorkspaceSettings;
use crate::terminals::CommandLine;

/// A workspace's identity for this run, so a settings row follows its
/// workspace across saves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(u64);

/// A workspace and its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub id: WorkspaceId,
    pub entry: WorkspaceEntry,
}

/// A workspace offered for a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub id: WorkspaceId,
    pub entry: WorkspaceEntry,
    /// It lists the repository; picking one that does not adds it.
    pub listed: bool,
    /// A launch on the repository uses it.
    pub used: bool,
}

/// Where the last write stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SaveState {
    #[default]
    Idle,
    Saving,
    Saved,
    /// Not written, and why; the change was undone.
    Failed(String),
}

/// Which workspace a launch on a repository uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// There are no workspaces.
    Missing,
    /// The repository's default, or the only one that lists it: its index.
    One(usize),
    /// Several list it and none is its default, or none lists it: those
    /// that do, else every workspace, for the user to choose.
    Choose(Vec<usize>),
}

pub struct Workspaces {
    /// What the config file holds: what launches use.
    saved: Vec<Stored>,
    /// `saved` with the changes on their way to the file.
    wanted: Vec<Stored>,
    /// Where saves go.
    storage: Storage,
    state: SaveState,
    /// A write runs.
    writing: bool,
    /// `wanted` changed while it ran: write again when it ends.
    again: bool,
    next_id: u64,
    /// A row the settings page adds, for a repository that has none.
    requested: Option<WorkspaceEntry>,
    /// Counts loads from the config, which rebuild the settings rows.
    epoch: u64,
    /// The config's workspaces are in: a save rewrites every one of them,
    /// so none is written before.
    ready: bool,
    _save: Option<Task<()>>,
}

struct WorkspacesHandle(Entity<Workspaces>);

impl Global for WorkspacesHandle {}

/// Where a run saves its workspaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Storage {
    /// This config file.
    File(PathBuf),
    /// Nowhere but this process: a save is done at once.
    Memory,
    /// No file can be written, and why.
    Unavailable(String),
}

/// Where a run saves its workspaces: a live run in the user's config file;
/// a fixtures run in `config.toml` beside its `settings` file, or with none
/// in memory, never in the user's file.
#[must_use]
pub fn storage(fixtures: bool, settings: Option<&Path>) -> Storage {
    match (fixtures, settings) {
        (true, Some(settings)) => Storage::File(settings.with_file_name("config.toml")),
        (true, None) => Storage::Memory,
        (false, _) => config::Config::default_path().map_or_else(
            || Storage::Unavailable("this platform has no config directory".to_owned()),
            Storage::File,
        ),
    }
}

/// The workspaces of the config at `path`: none when it does not exist.
///
/// # Errors
/// If the file cannot be read or parsed.
pub fn read_file(path: &Path) -> Result<Vec<WorkspaceEntry>, config::ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(config::ConfigError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    config::Config::parse(&text)
        .map(|config| config.workspaces)
        .map_err(|source| config::ConfigError::Parse {
            path: path.to_owned(),
            source: Box::new(source),
        })
}

impl Workspaces {
    /// Installs the global, empty until [`Self::loaded`], saving to
    /// `storage`.
    pub fn install(storage: Storage, cx: &mut App) -> Entity<Self> {
        let ready = storage == Storage::Memory;
        let workspaces = cx.new(|_| Self {
            saved: Vec::new(),
            wanted: Vec::new(),
            storage,
            state: SaveState::Idle,
            writing: false,
            again: false,
            next_id: 0,
            requested: None,
            epoch: 0,
            ready,
            _save: None,
        });
        cx.set_global(WorkspacesHandle(workspaces.clone()));
        workspaces
    }

    #[must_use]
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<WorkspacesHandle>()
            .map(|handle| handle.0.clone())
    }

    /// The config's workspaces, as the file holds them.
    pub fn loaded(&mut self, entries: Vec<WorkspaceEntry>, cx: &mut Context<Self>) {
        self.saved = entries
            .into_iter()
            .map(|entry| Stored {
                id: self.new_id(),
                entry,
            })
            .collect();
        self.wanted.clone_from(&self.saved);
        self.epoch += 1;
        self.ready = true;
        cx.notify();
    }

    /// Saves to `storage` from now on.
    pub fn set_storage(&mut self, storage: Storage, cx: &mut Context<Self>) {
        self.storage = storage;
        cx.notify();
    }

    /// Loads the workspaces of the config file saves go to, off the main
    /// thread, for a fixtures run whose config is its own: the live start
    /// loads the user's with the rest of the config.
    pub fn load_file_in_background(&mut self, cx: &mut Context<Self>) {
        let Storage::File(path) = self.storage.clone() else {
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { read_file(&path) });
        cx.spawn(async move |this, cx| match read.await {
            Ok(entries) if entries.is_empty() => {
                this.update(cx, |this, _| this.ready = true).ok();
            }
            Ok(entries) => {
                this.update(cx, |this, cx| this.loaded(entries, cx)).ok();
            }
            Err(error) => eprintln!("review: {error}"),
        })
        .detach();
    }

    fn new_id(&mut self) -> WorkspaceId {
        self.next_id += 1;
        WorkspaceId(self.next_id)
    }

    /// The workspaces the config file holds.
    #[must_use]
    pub fn saved(&self) -> &[Stored] {
        &self.saved
    }

    /// The workspaces with the changes still being written.
    #[must_use]
    pub fn wanted(&self) -> &[Stored] {
        &self.wanted
    }

    /// The saved workspaces' entries, in order.
    pub fn entries(&self) -> impl Iterator<Item = &WorkspaceEntry> {
        self.saved.iter().map(|stored| &stored.entry)
    }

    #[must_use]
    pub fn saved_entry(&self, id: WorkspaceId) -> Option<&WorkspaceEntry> {
        find_id(&self.saved, id)
    }

    #[must_use]
    pub fn wanted_entry(&self, id: WorkspaceId) -> Option<&WorkspaceEntry> {
        find_id(&self.wanted, id)
    }

    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[must_use]
    pub fn state(&self) -> &SaveState {
        &self.state
    }

    /// Whether a write runs now.
    #[must_use]
    pub fn is_writing(&self) -> bool {
        self.writing
    }

    /// Where changes go.
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// The saved workspaces `repo`'s menus and pickers offer: those that
    /// list it, then the others, the one a launch uses marked.
    #[must_use]
    pub fn offers(&self, repo: &RepoRef, cx: &App) -> Vec<Offer> {
        let used = self.for_repo(repo, cx).map(|stored| stored.id);
        let (listed, others): (Vec<&Stored>, Vec<&Stored>) = self
            .saved
            .iter()
            .partition(|stored| stored.entry.is_for(repo));
        let listed = listed.into_iter().map(|stored| (stored, true));
        let others = others.into_iter().map(|stored| (stored, false));
        listed
            .chain(others)
            .map(|(stored, listed)| Offer {
                id: stored.id,
                entry: stored.entry.clone(),
                listed,
                used: used == Some(stored.id),
            })
            .collect()
    }

    /// The saved workspace a launch on `repo` uses (see [`pick`]): `None`
    /// when the user has to choose.
    #[must_use]
    pub fn for_repo(&self, repo: &RepoRef, cx: &App) -> Option<&Stored> {
        match self.pick(repo, cx) {
            Pick::One(ix) => self.saved.get(ix),
            Pick::Missing | Pick::Choose(_) => None,
        }
    }

    /// What a launch on `repo` does: see [`pick`].
    #[must_use]
    pub fn pick(&self, repo: &RepoRef, cx: &App) -> Pick {
        let entries: Vec<WorkspaceEntry> = self.entries().cloned().collect();
        pick(&entries, repo, &defaults(cx))
    }

    /// Asks the settings page for a new row for `repo`, on this PC, named
    /// after it.
    pub fn request(&mut self, repo: &RepoRef, cx: &mut Context<Self>) {
        let taken = |name: &str| {
            self.wanted
                .iter()
                .any(|stored| stored.entry.name.eq_ignore_ascii_case(name))
        };
        let name = if taken(&repo.name) {
            repo.path()
        } else {
            repo.name.clone()
        };
        self.requested = Some(WorkspaceEntry {
            name,
            repos: vec![repo_pattern(repo)],
            machine: LOCAL_HOST.to_owned(),
            ..WorkspaceEntry::default()
        });
        cx.notify();
    }

    /// The row asked for, once.
    pub fn take_request(&mut self) -> Option<WorkspaceEntry> {
        self.requested.take()
    }

    /// Saves one row: `entry` replaces workspace `id`, or is added (as `id`
    /// when given, so a row whose first save failed keeps its identity).
    /// An older config's preference stays as it was, and a new name stays
    /// the default of the repositories the old one was. Returns its
    /// identity.
    pub fn save_entry(
        &mut self,
        id: Option<WorkspaceId>,
        mut entry: WorkspaceEntry,
        cx: &mut Context<Self>,
    ) -> WorkspaceId {
        let id = id.unwrap_or_else(|| self.new_id());
        match self.wanted.iter_mut().find(|stored| stored.id == id) {
            Some(stored) => {
                entry.preferred = stored.entry.preferred;
                let (from, to) = (stored.entry.name.clone(), entry.name.clone());
                stored.entry = entry;
                if from != to {
                    change_defaults(cx, |defaults| {
                        for name in defaults.values_mut() {
                            if name.eq_ignore_ascii_case(&from) {
                                name.clone_from(&to);
                            }
                        }
                    });
                }
            }
            None => self.wanted.push(Stored { id, entry }),
        }
        self.write(cx);
        id
    }

    /// Removes workspace `id` from the config, and from the repositories it
    /// is the default for.
    pub fn remove(&mut self, id: WorkspaceId, cx: &mut Context<Self>) {
        if let Some(gone) = find_id(&self.wanted, id).map(|entry| entry.name.clone()) {
            change_defaults(cx, |defaults| {
                defaults.retain(|_, name| !name.eq_ignore_ascii_case(&gone));
            });
        }
        self.wanted.retain(|stored| stored.id != id);
        self.write(cx);
    }

    /// Takes `repo`, as workspace `id` lists it, off its list in the config
    /// at once, and drops the default it was for that repository. One it
    /// does not list changes nothing.
    pub fn forget(&mut self, id: WorkspaceId, repo: &str, cx: &mut Context<Self>) {
        let Some(stored) = self.wanted.iter_mut().find(|stored| stored.id == id) else {
            return;
        };
        let gone = repo.trim().trim_matches('/');
        let before = stored.entry.repos.len();
        stored
            .entry
            .repos
            .retain(|listed| !listed.trim().trim_matches('/').eq_ignore_ascii_case(gone));
        if stored.entry.repos.len() == before {
            return;
        }
        let entry = stored.entry.clone();
        change_defaults(cx, |defaults| forget_default(defaults, &entry, gone));
        self.write(cx);
    }

    /// Makes workspace `id` the one `repo` uses: its default in the
    /// settings, and listed in the workspace when it was not, which is
    /// saved in the config.
    pub fn prefer(&mut self, repo: &RepoRef, id: WorkspaceId, cx: &mut Context<Self>) {
        let Some(stored) = self.wanted.iter_mut().find(|stored| stored.id == id) else {
            return;
        };
        let added = remember(&mut stored.entry, repo);
        let name = stored.entry.name.clone();
        change_defaults(cx, |defaults| set_default(defaults, repo, name));
        if added {
            self.write(cx);
        } else {
            cx.notify();
        }
    }

    /// Moves an older config's `preferred` into the settings' defaults, for
    /// each repository its workspace lists that has none yet, so the config
    /// is written without it. Without settings it stays in the config.
    fn move_preferences(&mut self, cx: &mut App) {
        if !cx.has_global::<Appearance>() {
            return;
        }
        if !self.wanted.iter().any(|stored| stored.entry.preferred) {
            return;
        }
        let entries: Vec<WorkspaceEntry> = self.entries_wanted().cloned().collect();
        change_defaults(cx, |defaults| move_preferred(&entries, defaults));
        for stored in &mut self.wanted {
            stored.entry.preferred = false;
        }
    }

    fn entries_wanted(&self) -> impl Iterator<Item = &WorkspaceEntry> {
        self.wanted.iter().map(|stored| &stored.entry)
    }

    /// Writes `wanted` to the file in the background; a change made while
    /// one write runs is written after it.
    fn write(&mut self, cx: &mut Context<Self>) {
        if !self.ready {
            self.state = SaveState::Failed(
                "Not saved: the config's workspaces have not loaded yet.".to_owned(),
            );
            self.wanted.clone_from(&self.saved);
            cx.notify();
            return;
        }
        self.move_preferences(cx);
        let path = match &self.storage {
            Storage::File(path) => path.clone(),
            Storage::Memory => {
                self.saved.clone_from(&self.wanted);
                self.state = SaveState::Saved;
                cx.notify();
                return;
            }
            Storage::Unavailable(why) => {
                self.state = SaveState::Failed(format!("Not saved: {why}."));
                self.wanted.clone_from(&self.saved);
                cx.notify();
                return;
            }
        };
        if self.writing {
            self.again = true;
            cx.notify();
            return;
        }
        self.writing = true;
        self.again = false;
        self.state = SaveState::Saving;
        let snapshot = self.wanted.clone();
        let entries: Vec<WorkspaceEntry> = snapshot.iter().map(|s| s.entry.clone()).collect();
        let write = cx
            .background_executor()
            .spawn(async move { config::save_workspaces(&path, &entries) });
        self._save = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| this.written(snapshot, result, cx))
                .ok();
        }));
        cx.notify();
    }

    /// A write of `snapshot` ended: the file holds it, or every change not
    /// in the file is undone.
    fn written(
        &mut self,
        snapshot: Vec<Stored>,
        result: Result<(), config::ConfigError>,
        cx: &mut Context<Self>,
    ) {
        self.writing = false;
        match result {
            Ok(()) => {
                self.saved = snapshot;
                if self.again {
                    self.write(cx);
                    return;
                }
                self.state = SaveState::Saved;
            }
            Err(error) => {
                self.again = false;
                self.wanted.clone_from(&self.saved);
                self.state = SaveState::Failed(format!("Not saved: could not write {error}"));
            }
        }
        cx.notify();
    }
}

fn find_id(stored: &[Stored], id: WorkspaceId) -> Option<&WorkspaceEntry> {
    stored
        .iter()
        .find(|stored| stored.id == id)
        .map(|stored| &stored.entry)
}

/// Workspace `id` picked for `repo` in a menu or picker: it becomes the
/// repository's default, listing it when it did not ([`Workspaces::prefer`]).
/// Returns it as saved, to start in.
pub fn choose(repo: &RepoRef, id: WorkspaceId, cx: &mut App) -> Option<WorkspaceEntry> {
    let workspaces = Workspaces::global(cx)?;
    let entry = workspaces.read(cx).saved_entry(id).cloned()?;
    workspaces.update(cx, |workspaces, cx| workspaces.prefer(repo, id, cx));
    Some(entry)
}

/// The settings' per-repository defaults, empty without settings.
fn defaults(cx: &App) -> WorkspaceSettings {
    cx.try_global::<Appearance>()
        .map(|state| state.settings.workspaces.clone())
        .unwrap_or_default()
}

/// Changes the settings' per-repository defaults, when there are settings.
fn change_defaults(cx: &mut App, change: impl FnOnce(&mut BTreeMap<String, String>)) {
    if cx.has_global::<Appearance>() {
        appearance::update_quiet(cx, |settings| change(&mut settings.workspaces.defaults));
    }
}

/// Lists `repo` in `entry` when it does not list it yet, as
/// `host/owner/name`; returns whether it did that.
pub fn remember(entry: &mut WorkspaceEntry, repo: &RepoRef) -> bool {
    if entry.is_for(repo) {
        return false;
    }
    entry.repos.push(repo_pattern(repo));
    true
}

/// Makes `name` `repo`'s default workspace in `defaults`, in place of any
/// other key that names the repository.
pub fn set_default(defaults: &mut BTreeMap<String, String>, repo: &RepoRef, name: String) {
    defaults.retain(|pattern, _| !repo_matches(pattern, repo));
    defaults.insert(repo_pattern(repo), name);
}

/// Drops the defaults in `defaults` that name `entry` for a repository
/// `gone` named and none of its remaining repositories does.
pub fn forget_default(defaults: &mut BTreeMap<String, String>, entry: &WorkspaceEntry, gone: &str) {
    defaults.retain(|key, name| {
        !name.eq_ignore_ascii_case(&entry.name)
            || !names_key(gone, key)
            || entry.repos.iter().any(|repo| names_key(repo, key))
    });
}

/// Whether workspace repository `pattern` names the repository a defaults
/// `key` is for: a `host/owner/name` key as [`repo_matches`] reads it, an
/// older `owner/name` one by its path on any forge.
fn names_key(pattern: &str, key: &str) -> bool {
    if let Some(repo) = pinned_repo(key) {
        return repo_matches(pattern, &repo);
    }
    let path = pinned_repo(pattern).map_or_else(
        || pattern.trim().trim_matches('/').to_owned(),
        |repo| repo.path(),
    );
    path.eq_ignore_ascii_case(key.trim().trim_matches('/'))
}

/// An older config's `preferred` workspaces as `defaults`: each the
/// default of the repositories it lists that have none yet.
pub fn move_preferred(entries: &[WorkspaceEntry], defaults: &mut BTreeMap<String, String>) {
    for entry in entries.iter().filter(|entry| entry.preferred) {
        for repo in &entry.repos {
            let repo = repo.trim().trim_matches('/');
            if !defaults.keys().any(|key| key.eq_ignore_ascii_case(repo)) {
                defaults.insert(repo.to_owned(), entry.name.clone());
            }
        }
    }
}

/// The name of `repo`'s default workspace in `defaults`: under its own
/// `host/owner/name` before an older workspace's `owner/name`.
#[must_use]
pub fn default_for<'a>(defaults: &'a WorkspaceSettings, repo: &RepoRef) -> Option<&'a str> {
    defaults
        .defaults
        .iter()
        .filter(|(pattern, _)| repo_matches(pattern, repo))
        .max_by_key(|(pattern, _)| pattern.matches('/').count())
        .map(|(_, name)| name.as_str())
}

/// Which of `entries` a launch on `repo` uses: among those that list it,
/// its default in `defaults`, else one an older config prefers, else the
/// only one; with several, or with none listing it, the user chooses.
#[must_use]
pub fn pick(entries: &[WorkspaceEntry], repo: &RepoRef, defaults: &WorkspaceSettings) -> Pick {
    let matching: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.is_for(repo))
        .map(|(ix, _)| ix)
        .collect();
    let default = default_for(defaults, repo);
    let named = |ix: usize| default.is_some_and(|name| entries[ix].name.eq_ignore_ascii_case(name));
    let chosen = matching.iter().find(|&&ix| named(ix));
    if let Some(&ix) = chosen.or_else(|| matching.iter().find(|&&ix| entries[ix].preferred)) {
        return Pick::One(ix);
    }
    match matching.as_slice() {
        [] if entries.is_empty() => Pick::Missing,
        [] => Pick::Choose((0..entries.len()).collect()),
        [one] => Pick::One(*one),
        _ => Pick::Choose(matching),
    }
}

/// How the button's menu names a workspace: its name, machine and
/// directory.
#[must_use]
pub fn describe(entry: &WorkspaceEntry) -> String {
    format!("{} \u{b7} {}", entry.name, place(entry))
}

/// Where a workspace is: its machine and directory.
#[must_use]
pub fn place(entry: &WorkspaceEntry) -> String {
    let machine = if entry.machine == LOCAL_HOST {
        machines::THIS_PC
    } else {
        entry.machine.as_str()
    };
    format!("{machine}: {}", entry.path)
}

/// What is wrong with one of a workspace's repositories, if anything: it
/// is `owner/name` or `host/owner/name`, where a GitLab owner may be a
/// nested group.
///
/// # Errors
/// The problem, naming the field.
pub fn check_repo(repo: &str) -> Result<(), String> {
    let trimmed = repo.trim().trim_matches('/');
    let mut parts = trimmed.split('/');
    let named = trimmed.contains('/') && parts.all(|part| !part.is_empty());
    if !named || trimmed.contains(char::is_whitespace) {
        return Err(format!(
            "Repositories: {} is not owner/name or host/owner/name.",
            repo.trim()
        ));
    }
    Ok(())
}

/// What is wrong with `entry`, if anything: `machines` are the machine
/// names the settings offer (`local` for this PC), `others` the other
/// workspaces' names.
///
/// # Errors
/// The first problem, for the row.
pub fn validate(
    entry: &WorkspaceEntry,
    machines: &[String],
    others: &[&str],
) -> Result<(), String> {
    let name = entry.name.trim();
    if name.is_empty() {
        return Err("The name is empty.".to_owned());
    }
    if name.contains(char::is_control) {
        return Err("The name has control characters.".to_owned());
    }
    if others
        .iter()
        .any(|other| other.trim().eq_ignore_ascii_case(name))
    {
        return Err(format!("The name: another workspace is named {name}."));
    }
    let mut seen: Vec<String> = Vec::new();
    for repo in &entry.repos {
        check_repo(repo)?;
        let key = repo.trim().trim_matches('/').to_ascii_lowercase();
        if seen.contains(&key) {
            return Err(format!("Repositories: {} is listed twice.", repo.trim()));
        }
        seen.push(key);
    }
    if !machines.contains(&entry.machine) {
        return Err(format!("{} is not a machine listed here.", entry.machine));
    }
    if entry.path.trim().is_empty() {
        return Err("The directory is empty.".to_owned());
    }
    if entry.path.contains(char::is_control) {
        return Err("The directory has control characters.".to_owned());
    }
    CommandLine::parse(entry.command()).map_err(|error| format!("The command: {error}."))?;
    if let Some(prompt) = entry.prompt.as_deref() {
        check_template(prompt).map_err(|error| format!("The prompt: {error}."))?;
    }
    if let Some(workdir) = entry.workdir() {
        let fold = entry.machine == LOCAL_HOST && cfg!(windows);
        if command::within(&entry.path, workdir, fold) {
            return Err(
                "The repository's directory is inside the working directory, so the pull \
                 request's own agent config would load with yours. Pick directories apart."
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// The name a workspace stores for `machine`: `local` for this PC.
#[must_use]
pub fn machine_key(machine: &machines::Machine) -> String {
    if machine.is_local() {
        LOCAL_HOST.to_owned()
    } else {
        machine.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(repo: &str, machine: &str, path: &str) -> WorkspaceEntry {
        WorkspaceEntry {
            name: format!("{repo} on {machine}"),
            repos: vec![repo.into()],
            machine: machine.into(),
            path: path.into(),
            ..WorkspaceEntry::default()
        }
    }

    fn defaults(pairs: &[(&str, &str)]) -> WorkspaceSettings {
        WorkspaceSettings {
            defaults: pairs
                .iter()
                .map(|(repo, name)| ((*repo).to_owned(), (*name).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn a_fixtures_run_saves_beside_its_settings_or_in_memory() {
        let settings = Path::new("run").join("settings.toml");
        assert_eq!(
            storage(true, Some(&settings)),
            Storage::File(Path::new("run").join("config.toml"))
        );
        assert_eq!(storage(true, None), Storage::Memory);
        assert_ne!(
            storage(false, Some(&settings)),
            Storage::File(Path::new("run").join("config.toml")),
            "a live run uses the user's config"
        );
        assert_eq!(
            read_file(Path::new("no-such-dir/config.toml")).ok(),
            Some(Vec::new())
        );
    }

    #[test]
    fn rows_are_checked_before_they_are_saved() {
        let machines = ["local".to_owned(), "devbox".to_owned()];
        let none: [&str; 0] = [];
        assert_eq!(
            validate(&entry("o/r", "local", "C:/src/r"), &machines, &none),
            Ok(())
        );
        let fandom = WorkspaceEntry {
            name: "fandom".into(),
            repos: vec!["gitlab.com/group/sub/r".into(), "o/live-mcp".into()],
            ..entry("o/r", "devbox", "~/r")
        };
        assert_eq!(validate(&fandom, &machines, &["other"]), Ok(()));
        let unlisted = WorkspaceEntry {
            repos: Vec::new(),
            ..fandom.clone()
        };
        assert_eq!(
            validate(&unlisted, &machines, &none),
            Ok(()),
            "no repositories yet"
        );
        assert!(
            validate(&fandom, &machines, &["Fandom"])
                .is_err_and(|why| why.contains("name") && why.contains("another")),
            "names are unique ignoring case"
        );
        for (bad, says) in [
            (
                WorkspaceEntry {
                    name: "  ".into(),
                    ..entry("o/r", "local", "/r")
                },
                "name is empty",
            ),
            (
                entry("r", "local", "/r"),
                "Repositories: r is not owner/name",
            ),
            (entry("o/", "local", "/r"), "Repositories"),
            (entry("a//b", "local", "/r"), "Repositories"),
            (entry("o/my repo", "local", "/r"), "Repositories"),
            (
                WorkspaceEntry {
                    repos: vec!["o/r".into(), "O/R/".into()],
                    ..entry("o/r", "local", "/r")
                },
                "listed twice",
            ),
            (entry("o/r", "elsewhere", "/r"), "not a machine"),
            (entry("o/r", "local", "  "), "directory is empty"),
            (
                WorkspaceEntry {
                    prompt: Some("review {title}".into()),
                    ..entry("o/r", "local", "/r")
                },
                "unknown placeholder",
            ),
            (
                WorkspaceEntry {
                    workdir: Some("/home/u/me".into()),
                    ..entry("o/r", "devbox", "/home/u/me/r")
                },
                "inside the working directory",
            ),
            (
                WorkspaceEntry {
                    command: Some("\"unclosed".into()),
                    ..entry("o/r", "local", "/r")
                },
                "command",
            ),
        ] {
            let error = validate(&bad, &machines, &none).unwrap_err();
            assert!(error.contains(says), "{bad:?}: {error}");
        }
    }

    #[test]
    fn a_launch_uses_the_repositorys_default_or_its_only_workspace() {
        let repo = RepoRef::new("github.com", "o", "r");
        let none = WorkspaceSettings::default();
        let other = entry("o/other", "local", "/x");
        let any_forge = entry("o/r", "local", "/any");
        let on_github = entry("github.com/o/r", "devbox", "/github");
        let on_gitlab = entry("gitlab.com/o/r", "local", "/gitlab");
        assert_eq!(pick(&[], &repo, &none), Pick::Missing);
        assert_eq!(
            pick(std::slice::from_ref(&other), &repo, &none),
            Pick::Choose(vec![0]),
            "none lists it: every workspace is offered"
        );
        assert_eq!(
            pick(
                &[other.clone(), any_forge.clone(), on_gitlab.clone()],
                &repo,
                &none
            ),
            Pick::One(1),
            "the only match; another forge's does not count"
        );
        let several = [other.clone(), any_forge.clone(), on_github.clone()];
        assert_eq!(pick(&several, &repo, &none), Pick::Choose(vec![1, 2]));
        let chosen = defaults(&[("github.com/o/r", &on_github.name.to_uppercase())]);
        assert_eq!(
            pick(&several, &repo, &chosen),
            Pick::One(2),
            "the default wins"
        );
        let elsewhere = defaults(&[("github.com/o/r", &other.name)]);
        assert_eq!(
            pick(&several, &repo, &elsewhere),
            Pick::Choose(vec![1, 2]),
            "a default that does not list the repository does not count"
        );
        let preferred = WorkspaceEntry {
            preferred: true,
            ..on_github.clone()
        };
        let older = [other, any_forge.clone(), preferred];
        assert_eq!(
            pick(&older, &repo, &none),
            Pick::One(2),
            "an older config's preference"
        );
        let either = defaults(&[
            ("o/r", &on_github.name),
            ("github.com/o/r", &any_forge.name),
        ]);
        assert_eq!(
            pick(&older, &repo, &either),
            Pick::One(1),
            "the default under host/owner/name before owner/name, and before a preference"
        );
    }

    #[test]
    fn picking_a_workspace_remembers_the_repository_and_makes_it_the_default() {
        let repo = RepoRef::new("gitlab.com", "group/sub", "live-mcp");
        let mut fandom = WorkspaceEntry {
            name: "fandom".into(),
            repos: Vec::new(),
            ..entry("", "fandom", "~/dev/fandom/live-mcp")
        };
        assert!(remember(&mut fandom, &repo));
        assert_eq!(fandom.repos, ["gitlab.com/group/sub/live-mcp"]);
        assert!(!remember(&mut fandom, &repo), "listed once");
        let mut listed = entry("group/sub/live-mcp", "local", "/x");
        assert!(
            !remember(&mut listed, &repo),
            "owner/name lists it on any forge"
        );

        let mut map = defaults(&[("group/sub/live-mcp", "older"), ("o/n", "kept")]).defaults;
        set_default(&mut map, &repo, "fandom".into());
        assert_eq!(
            map,
            defaults(&[("gitlab.com/group/sub/live-mcp", "fandom"), ("o/n", "kept")]).defaults,
            "one key per repository"
        );
    }

    #[test]
    fn forgetting_a_repository_drops_only_its_default_for_that_workspace() {
        let fandom = WorkspaceEntry {
            name: "fandom".into(),
            repos: vec!["gitlab.com/g/flabs".into()],
            ..entry("", "local", "/x")
        };
        let mut map = defaults(&[
            ("github.com/octo/live-mcp", "Fandom"),
            ("octo/live-mcp", "fandom"),
            ("gitlab.com/g/flabs", "fandom"),
            ("github.com/o/r", "other"),
        ])
        .defaults;
        let mut elsewhere = map.clone();
        forget_default(&mut map, &fandom, "octo/live-mcp");
        assert_eq!(
            map,
            defaults(&[
                ("gitlab.com/g/flabs", "fandom"),
                ("github.com/o/r", "other")
            ])
            .defaults
        );
        forget_default(&mut elsewhere, &fandom, "github.com/o/r");
        assert_eq!(elsewhere.len(), 4, "another workspace's default stays");
        let still = WorkspaceEntry {
            repos: vec!["github.com/octo/live-mcp".into()],
            ..fandom
        };
        let mut map = defaults(&[("github.com/octo/live-mcp", "fandom")]).defaults;
        forget_default(&mut map, &still, "octo/live-mcp");
        assert_eq!(map.len(), 1, "still listed another way");
    }

    #[test]
    fn an_older_preference_becomes_the_default_of_its_repositories() {
        let preferred = WorkspaceEntry {
            preferred: true,
            ..entry("o/a", "devbox", "/a")
        };
        let plain = entry("o/b", "local", "/b");
        let mut map = defaults(&[("O/A", "picked since")]).defaults;
        move_preferred(&[preferred.clone(), plain], &mut map);
        assert_eq!(
            map,
            defaults(&[("O/A", "picked since")]).defaults,
            "a default stays"
        );
        let mut map = BTreeMap::new();
        let two = WorkspaceEntry {
            repos: vec!["o/a".into(), "gitlab.com/o/c/".into()],
            ..preferred
        };
        move_preferred(std::slice::from_ref(&two), &mut map);
        assert_eq!(
            map,
            defaults(&[("o/a", &two.name), ("gitlab.com/o/c", &two.name)]).defaults
        );
        let migrated = WorkspaceSettings { defaults: map };
        let entries = [entry("o/a", "local", "/x"), two];
        assert_eq!(
            pick(&entries, &RepoRef::new("github.com", "o", "a"), &migrated),
            Pick::One(1)
        );
    }

    #[test]
    fn workspaces_describe_their_name_machine_and_directory() {
        assert_eq!(
            describe(&entry("o/r", "local", "C:/src/r")),
            format!("o/r on local \u{b7} {}: C:/src/r", machines::THIS_PC)
        );
        let remote = WorkspaceEntry {
            name: "fandom".into(),
            ..entry("o/r", "devbox", "~/r")
        };
        assert_eq!(describe(&remote), "fandom \u{b7} devbox: ~/r");
    }
}
